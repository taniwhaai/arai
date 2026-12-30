use crate::parser::KNOWN_TOOLS;
use crate::store::Guardrail;
use aho_corasick::{AhoCorasick, MatchKind};
use serde_json::Value;
use std::sync::OnceLock;

/// Tools that never need guardrails — fast exit, no DB query.
const SKIP_TOOLS: &[&str] = &["Read", "Glob", "Agent", "ToolSearch"];

/// Canonical internal tool names used throughout Arai's matching and intent logic.
/// These are the names that appear in SKIP_TOOLS, extract_terms dispatch, etc.
/// This list serves as the single source of truth for tool names coming from
/// any supported coding agent hook (Claude Code, Grok Build, etc.).
pub const CANONICAL_TOOLS: &[&str] = &[
    "Bash",
    "Edit",
    "Write",
    "Read",
    "Glob",
    "Agent",
    "ToolSearch",
    "Grep",
    "NotebookEdit",
    "MultiEdit",
];

/// Normalizes raw `tool_name` values from any supported coding agent's hook payload
/// into Arai's canonical internal names.
///
/// This is the single place that knows about provider-specific naming (e.g. Grok
/// Build's `run_terminal_command` vs Claude's `Bash`). Call this immediately
/// after reading `tool_name` from JSON, before passing the value anywhere else.
///
/// Designed for minimal impact: all existing match arms, `.contains()`, and `==`
/// checks continue to work unchanged after normalization.
pub fn normalize_tool_name(raw: &str) -> String {
    normalize_tool_name_ref(raw).to_owned()
}

/// Input-aware normalization, for the tools whose canonical name depends on
/// what they were asked to do rather than on their name alone.
///
/// Only `Monitor` needs this today: its command form executes a shell command
/// (so Bash-scoped policy must apply), while its WebSocket form does not.
/// Name-only callers cannot make that distinction and get the conservative
/// name-only answer from [`normalize_tool_name`].
///
/// Everything else falls through unchanged, so wiring a call site over to this
/// function is behaviour-preserving for every tool but `Monitor`.
pub(crate) fn normalize_tool_name_for_input<'a>(raw: &'a str, input: &Value) -> &'a str {
    if raw.eq_ignore_ascii_case("Monitor")
        && monitor_field(input, "command").is_some_and(Value::is_string)
        && monitor_field(input, "ws").is_none()
    {
        return "Bash";
    }
    normalize_tool_name_ref(raw)
}

/// Reads one of `Monitor`'s two mutually exclusive operation fields, treating
/// an explicit JSON `null` as absent.
///
/// Serializers that emit every field of a tagged union write the unused arm as
/// `null`, so `{"command": "...", "ws": null}` is the command form.  Without
/// this, that payload is ambiguous on PreToolUse (rejected, fail-closed) but
/// merely uncanonical on PostToolUse, where nothing validates it — the same
/// call would then be enforced and yet contribute no compliance terms.
pub(crate) fn monitor_field<'a>(input: &'a Value, key: &str) -> Option<&'a Value> {
    input.get(key).filter(|value| !value.is_null())
}

fn normalize_tool_name_ref(raw: &str) -> &str {
    match raw {
        // Grok Build names from docs.x.ai and live hook samples.  Grok also
        // auto-maps some tools to Claude names for some events, so canonical
        // names may arrive directly — the pass-through arm below covers that.
        //
        // `run_terminal_command` is the live Grok Build tool name (see
        // docs.x.ai PreToolUse examples and issue #161 live verify). The
        // older `run_terminal_cmd` alias is kept for compatibility.
        "run_terminal_command" | "run_terminal_cmd" | "bash" => "Bash",
        // PowerShell is the primary shell on Windows hosts and always
        // executes a command — without this arm it stays uncanonical, and
        // the domain-rules-only gate drops every Bash-scoped rule on it.
        "PowerShell" | "powershell" | "pwsh" => "Bash",
        "search_replace" | "edit_file" | "apply_patch" => "Edit",
        "read_file" => "Read",
        "list_dir" => "Glob",
        "grep_search" => "Grep",
        // File-creation variants.  Without these, Write-scoped rules
        // ("never hand-write migration files") silently never fire on a
        // host that names its file tool this way — the domain-rules-only
        // gate drops unknown tools.
        "write_file" | "create_file" => "Write",

        // Claude Code + existing canonical names (pass-through for idempotency)
        "Bash" | "Edit" | "Write" | "Read" | "Glob" | "Agent" | "ToolSearch" | "Grep"
        | "NotebookEdit" | "MultiEdit" => raw,

        // Future-proof fallback for common variants
        other => {
            let lower = other.to_ascii_lowercase();
            match lower.as_str() {
                "run_terminal_command" | "run_terminal_cmd" | "bash" => "Bash",
                "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe" => "Bash",
                "write" | "notebookedit" | "notebook_edit" | "write_file" | "writefile"
                | "create_file" | "createfile" => "Write",
                "edit_file" | "editfile" | "apply_patch" | "applypatch" => "Edit",
                "multiedit" | "multi_edit" => "MultiEdit",
                "tool_search" | "toolsearch" => "ToolSearch",
                _ => other,
            }
        }
    }
}

/// Noise words to skip when extracting terms from Bash commands.
const NOISE_WORDS: &[&str] = &[
    "run", "sudo", "cd", "echo", "python", "bash", "sh", "cat", "head", "tail", "ls", "mkdir",
    "rm", "cp", "mv", "true", "false", "set", "export", "source", "exec", "xargs", "env", "time",
    "nice", "nohup", "eval",
];

/// Short tokens that are valid tool names (allowlisted despite < 3 chars).
const SHORT_TOOL_ALLOWLIST: &[&str] = &["go", "gh", "uv", "mv", "rm", "ls", "cd", "nix"];

/// Tokens that disqualify a `<tool> <next>` adjacency from forming a
/// `tool subcommand` phrase.  These are the prepositions / articles /
/// connectors that show up between a tool name and its real context in
/// English rule prose ("never use docker **for** production",
/// "always use cargo **with** --release").  When we see one of these
/// immediately after a tool, the rule is talking about the tool generically
/// — there is no subcommand to gate on, so the phrase isn't extracted and
/// the rule falls through to bag-of-words scoring.  Kept short and
/// preposition-only on purpose: short verbs like `run`, `test`, `build`
/// MUST remain extractable as subcommands.
pub(crate) const PHRASE_STOPWORDS: &[&str] = &[
    "for", "in", "with", "to", "the", "a", "an", "as", "from", "into", "on", "of", "by", "at",
    "is", "are", "or", "and", "via",
];

/// Check if a tool should skip guardrail matching entirely.
pub fn should_skip_tool(tool_name: &str) -> bool {
    SKIP_TOOLS.contains(&tool_name)
}

/// Extract matching terms from a tool call's context.
pub fn extract_terms(tool_name: &str, tool_input: &Value) -> Vec<String> {
    match tool_name {
        "Bash" => extract_bash_terms(tool_input),
        "Edit" | "Write" | "MultiEdit" => extract_file_terms(tool_input),
        "NotebookEdit" => {
            let mut input = tool_input.clone();
            if let Some(path) = tool_input.get("notebook_path") {
                input["file_path"] = path.clone();
            }
            extract_file_terms(&input)
        }
        "Grep" => extract_grep_terms(tool_input),
        _ => extract_generic_terms(tool_input),
    }
}

/// Enrich terms with tools discovered from the code graph.
/// For file-based operations, queries what tools sibling files import.
pub fn enrich_terms_from_graph(
    terms: &mut Vec<String>,
    tool_name: &str,
    tool_input: &Value,
    store: &crate::store::Store,
) {
    // Only enrich for file-based operations
    let file_path = match tool_name {
        "Edit" | "Write" | "MultiEdit" => tool_input.get("file_path").and_then(|v| v.as_str()),
        "NotebookEdit" => tool_input
            .get("notebook_path")
            .or_else(|| tool_input.get("file_path"))
            .and_then(|v| v.as_str()),
        _ => None,
    };

    if let Some(path) = file_path {
        if let Ok(graph_tools) = store.query_tools_for_path(path) {
            for tool in graph_tools {
                if !terms.contains(&tool) {
                    terms.push(tool);
                }
            }
        }
    }
}

fn extract_bash_terms(tool_input: &Value) -> Vec<String> {
    let command = match tool_input.get("command").and_then(|v| v.as_str()) {
        Some(cmd) => cmd,
        None => return Vec::new(),
    };

    let mut terms = Vec::new();

    // Split on pipes, &&, ;
    for segment in command.split(['|', ';']) {
        let segment = segment.trim();
        // Also split on &&
        for sub in segment.split("&&") {
            let sub = sub.trim();
            extract_tokens_from_segment(sub, &mut terms);
        }
    }
    for segment in shell_boundary_segments(command) {
        extract_tokens_from_segment(&segment, &mut terms);
    }

    terms.sort();
    terms.dedup();
    terms
}

fn extract_tokens_from_segment(segment: &str, terms: &mut Vec<String>) {
    for token in shell_tokenize(segment) {
        // Quoted strings may contain multiple words — split further
        for word in token.split_whitespace() {
            classify_token(word, terms);
        }
    }
}

fn classify_token(token: &str, terms: &mut Vec<String>) {
    // Strip path prefixes, and the `!` of an alias: `alias.p '!git push'`
    let base = token.rsplit('/').next().unwrap_or(token);
    let base = base.trim_start_matches('!');
    let lower = base.to_lowercase();

    // Skip flags
    if lower.starts_with('-') {
        return;
    }

    // Skip pure digits
    if lower.chars().all(|c| c.is_ascii_digit()) {
        return;
    }

    // Skip noise words
    if NOISE_WORDS.contains(&lower.as_str()) {
        return;
    }

    // Check short token allowlist
    if lower.len() < 3 {
        if SHORT_TOOL_ALLOWLIST.contains(&lower.as_str()) {
            terms.push(lower);
        }
        return;
    }

    terms.push(lower);
}

fn extract_file_terms(tool_input: &Value) -> Vec<String> {
    let mut terms = Vec::new();

    if let Some(path) = tool_input.get("file_path").and_then(|v| v.as_str()) {
        #[cfg(windows)]
        let normalized = path.replace('\\', "/");
        #[cfg(windows)]
        let path = normalized.as_str();
        for component in path.split('/') {
            // Take stem (strip extension)
            let stem = if component.contains('.') {
                component.split('.').next().unwrap_or(component)
            } else {
                component
            };

            let lower = stem.to_lowercase();

            if lower.len() < 3 {
                if SHORT_TOOL_ALLOWLIST.contains(&lower.as_str()) {
                    terms.push(lower);
                }
                continue;
            }

            terms.push(lower);
        }
    }

    // Content sniffing: scan file content for known tool names
    // This catches e.g. "from alembic import op" in a migration being written
    let content_fields = ["content", "new_string", "old_string", "new_source"];
    for field in &content_fields {
        if let Some(content) = tool_input.get(*field).and_then(|v| v.as_str()) {
            sniff_content_for_tools(content, &mut terms);
        }
    }
    if let Some(edits) = tool_input.get("edits").and_then(Value::as_array) {
        for edit in edits {
            for field in ["old_string", "new_string"] {
                if let Some(content) = edit.get(field).and_then(Value::as_str) {
                    sniff_content_for_tools(content, &mut terms);
                }
            }
        }
    }

    terms.sort();
    terms.dedup();
    terms
}

/// Compiled Aho-Corasick automaton over `KNOWN_TOOLS`, ASCII-case-insensitive.
/// Built once per process (the hook is a fresh process per Claude Code tool
/// call, so "per process" is "per call" — the build cost is paid once instead
/// of every loop iteration).  `MatchKind::LeftmostLongest` ensures `pytest`
/// is preferred over `py` when both happen to be in the pattern set.
static KNOWN_TOOLS_AUTOMATON: OnceLock<AhoCorasick> = OnceLock::new();

fn known_tools_automaton() -> &'static AhoCorasick {
    KNOWN_TOOLS_AUTOMATON.get_or_init(|| {
        AhoCorasick::builder()
            .ascii_case_insensitive(true)
            .match_kind(MatchKind::LeftmostLongest)
            .build(KNOWN_TOOLS)
            .expect("KNOWN_TOOLS is a const &[&str] of valid ASCII patterns")
    })
}

/// Scan text content for known tool/library names.  Single Aho-Corasick pass
/// over the original (non-lowercased) bytes — replaces the old O(N_tools ×
/// content_len) loop that lowercased the entire content first.  Word
/// boundaries are checked on the byte before/after each match using
/// `is_ascii_alphanumeric`; non-ASCII bytes count as boundaries (which is
/// what we want — `KNOWN_TOOLS` are all ASCII).
pub(crate) fn sniff_content_for_tools(content: &str, terms: &mut Vec<String>) {
    let bytes = content.as_bytes();
    let automaton = known_tools_automaton();
    // Keep "found once is enough" semantics — track which patterns have
    // already been pushed via a small bitset over pattern indices.
    let mut seen = vec![false; KNOWN_TOOLS.len()];
    for m in automaton.find_iter(content) {
        let idx = m.start();
        let after = m.end();
        let before_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        let after_ok = after >= bytes.len() || !bytes[after].is_ascii_alphanumeric();
        if before_ok && after_ok {
            let pat = m.pattern().as_usize();
            if !seen[pat] {
                seen[pat] = true;
                terms.push(KNOWN_TOOLS[pat].to_string());
            }
        }
    }
}

fn extract_grep_terms(tool_input: &Value) -> Vec<String> {
    let mut terms = vec!["grep".to_string()];

    // Also extract from pattern and path if present
    if let Some(path) = tool_input.get("path").and_then(|v| v.as_str()) {
        for component in path.split('/') {
            let stem = if component.contains('.') {
                component.split('.').next().unwrap_or(component)
            } else {
                component
            };
            let lower = stem.to_lowercase();
            if lower.len() >= 3 {
                terms.push(lower);
            }
        }
    }

    terms.sort();
    terms.dedup();
    terms
}

fn extract_generic_terms(tool_input: &Value) -> Vec<String> {
    let mut terms = Vec::new();

    // Extract string values from tool_input
    if let Some(obj) = tool_input.as_object() {
        for (_key, val) in obj {
            if let Some(s) = val.as_str() {
                for word in s.split_whitespace() {
                    let lower = word.to_lowercase();
                    let clean = lower.trim_matches(|c: char| !c.is_alphanumeric());
                    if clean.len() >= 3 && !NOISE_WORDS.contains(&clean) {
                        terms.push(clean.to_string());
                    }
                }
            }
        }
    }

    terms.sort();
    terms.dedup();
    terms
}

/// Extract `<tool> <subcommand>` adjacency phrases from a tool call.  Each
/// phrase is the lowercase string `"<tool> <subcommand>"` where `tool` is a
/// member of `KNOWN_TOOLS` and `subcommand` is the next non-flag,
/// non-empty token.  Used together with `extract_terms` to gate rules that
/// name a specific tool subcommand: a rule whose object mentions
/// `docker run` should fire on `docker run -it ubuntu` but NOT on
/// `docker compose up`.  See `relevance_score`'s phrase-gate for the
/// matching contract.
///
/// Returns an empty vec for non-Bash tools (file operations have no
/// subcommand structure).  Empty result also means "no informative phrases
/// available" — the gate inside `relevance_score` does the right thing
/// either way: a rule with phrases against a phrase-less command drops,
/// which mirrors the existing verb-mismatch behaviour for rules that
/// name a specific action.
pub fn extract_command_phrases(tool_name: &str, tool_input: &Value) -> Vec<String> {
    if tool_name != "Bash" {
        return Vec::new();
    }
    let command = match tool_input.get("command").and_then(|v| v.as_str()) {
        Some(cmd) => cmd,
        None => return Vec::new(),
    };

    let mut phrases = Vec::new();
    for segment in command.split(['|', ';']) {
        for sub in segment.split("&&") {
            extract_phrases_from_segment(sub.trim(), &mut phrases);
        }
    }
    for segment in shell_boundary_segments(command) {
        extract_phrases_from_segment(&segment, &mut phrases);
    }
    phrases.sort();
    phrases.dedup();
    phrases
}

/// Walk one shell segment and emit a phrase whenever a `KNOWN_TOOLS` token
/// is followed by a non-flag, non-empty subcommand token.  Skips intervening
/// flags so that `git -c user.name=foo push origin` still produces the
/// `git push` phrase.
fn extract_phrases_from_segment(segment: &str, phrases: &mut Vec<String>) {
    let raw_tokens: Vec<String> = shell_tokenize(segment)
        .into_iter()
        .flat_map(|t| {
            t.split_whitespace()
                .map(|w| w.to_string())
                .collect::<Vec<_>>()
        })
        .collect();
    phrases_in_words(&raw_tokens, phrases);
}

/// [`extract_phrases_from_segment`] for words that are already split.
pub(crate) fn phrases_in_words(raw_tokens: &[String], phrases: &mut Vec<String>) {
    let mut i = 0;
    while i + 1 < raw_tokens.len() {
        let tool = raw_tokens[i]
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&raw_tokens[i])
            .trim_start_matches('!')
            .to_lowercase();
        if KNOWN_TOOLS.contains(&tool.as_str()) {
            let mut j = i + 1;
            while j < raw_tokens.len() && raw_tokens[j].starts_with('-') {
                j += 1;
                // Defensively skip the flag's value too only if the flag was
                // a single dash with a single letter (e.g. `-c value`).  The
                // alternative — guessing arity per binary — is more wrong
                // than missing the occasional `git -c user.name=foo push`
                // phrase, and `=`-style flags don't burn a token anyway.
                if j < raw_tokens.len()
                    && !raw_tokens[j - 1].contains('=')
                    && raw_tokens[j - 1].len() == 2
                {
                    j += 1;
                }
            }
            if j < raw_tokens.len() {
                let sub = raw_tokens[j].to_lowercase();
                let clean: String = sub.trim_matches(|c: char| !c.is_alphanumeric()).to_string();
                if !clean.is_empty() {
                    phrases.push(format!("{tool} {clean}"));
                }
            }
        }
        i += 1;
    }
}

/// Extract `<tool> <subcommand>` phrases from a rule's object text.  Same
/// shape as `extract_command_phrases` but operates on English prose: there
/// are no flags to skip, and the next-token check filters preposition /
/// article stopwords (`for`, `with`, `to`, …) so a generic rule like
/// "never use docker for production" produces NO phrase and therefore
/// falls through to bag-of-words scoring.  A rule that mentions an
/// explicit subcommand — "never use docker run for local dev" — produces
/// `"docker run"` and gets gated against the command's phrases.
fn extract_rule_phrases(object: &str) -> Vec<String> {
    let lower = object.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
        .filter(|w| !w.is_empty())
        .collect();
    let mut phrases = Vec::new();
    for i in 0..words.len().saturating_sub(1) {
        let tool = words[i];
        if !KNOWN_TOOLS.contains(&tool) {
            continue;
        }
        let next = words[i + 1];
        if next.len() < 2 || PHRASE_STOPWORDS.contains(&next) {
            continue;
        }
        phrases.push(format!("{tool} {next}"));
    }
    phrases.sort();
    phrases.dedup();
    phrases
}

/// Match guardrails against extracted terms, filtering by classified intent and timing.
/// Results are ranked by relevance — rules whose object text overlaps with the
/// command terms are ranked higher.
///
/// # Tier-provenance semantics (AC9, AC10, AC11)
///
/// - **Strict** (`tier=Some(Tier::Strict)`): upstream rules whose subject
///   matches a local rule are not suppressed by the low-relevance filter.
///   The upstream strict rule remains in the output even when a local rule
///   with the same subject also matches and scores higher.
///
/// - **Advisory** (`tier=Some(Tier::Advisory)`): advisory upstream rules are
///   ranked lower by halving their effective score before sorting.  They
///   remain in the output but appear after peer/strict matches.
///
/// - **Override** (`tier=Some(Tier::Override)`): upstream rules whose
///   subject-predicate-object triple exactly matches any local rule's SPO
///   are dropped before scoring.  Local rules are surfaced normally.
///
/// - **Peer** (`tier=None` or `tier=Some(Tier::Peer)`): no behavioural change
///   (AC1 backward-compat invariant).
pub fn match_guardrails(
    guardrails: &[Guardrail],
    terms: &[String],
    command_phrases: &[String],
    tool_name: &str,
    hook_event: &str,
) -> Vec<(Guardrail, u8)> {
    match_guardrails_for_action(
        guardrails,
        terms,
        command_phrases,
        None,
        tool_name,
        hook_event,
    )
}

/// [`match_guardrails`] with the parsed shell command, so that a prohibition
/// naming flags or a nested subcommand only fires when the command uses them.
/// Affirmative rules are unaffected: "always pass --locked" matters most when
/// the flag is missing.
pub(crate) fn match_guardrails_for_action(
    guardrails: &[Guardrail],
    terms: &[String],
    command_phrases: &[String],
    action: Option<&crate::rule_target::ToolAction>,
    tool_name: &str,
    hook_event: &str,
) -> Vec<(Guardrail, u8)> {
    use crate::extends::Tier;

    // ── AC11 override pre-filter ──────────────────────────────────────────
    // Build the set of (subject, predicate, object) triples from local rules
    // (tier absent = Peer).  Any upstream override-tier rule whose SPO
    // exactly matches a local triple is dropped.
    let local_spo: std::collections::HashSet<(&str, &str, &str)> = guardrails
        .iter()
        .filter(|g| g.tier.is_none() || matches!(g.tier, Some(Tier::Peer)))
        .map(|g| (g.subject.as_str(), g.predicate.as_str(), g.object.as_str()))
        .collect();

    let pre_filtered: Vec<&Guardrail> = guardrails
        .iter()
        .filter(|g| {
            // Drop upstream override rules whose SPO matches a local rule.
            if matches!(g.tier, Some(Tier::Override)) {
                let spo = (g.subject.as_str(), g.predicate.as_str(), g.object.as_str());
                if local_spo.contains(&spo) {
                    return false; // AC11 sub-case A: drop matched upstream rule
                }
            }
            true
        })
        .collect();

    let mut matched: Vec<(Guardrail, usize)> = pre_filtered
        .iter()
        .map(|g| (*g, crate::rule_target::read(&g.predicate, &g.object)))
        .filter(|(g, target)| {
            // A rule that names its target is compared with the call itself,
            // so its subject (often just the section heading) says nothing.
            // Without the call, only its wording is left to go by.
            let by_subject = |terms: &[String]| match (target, action) {
                (Some(_), Some(_)) => true,
                (Some(_), None) => {
                    subject_matches_terms(&g.subject, terms)
                        && !crate::intent::is_inert(&crate::intent::classify_by_wording(
                            &g.predicate,
                            &g.object,
                            Some(&g.subject),
                        ))
                }
                (None, _) => subject_matches_terms(&g.subject, terms),
            };
            // Check timing — only fire rules meant for this hook event.  Intent
            // is already attached to the guardrail by `load_guardrails` (LEFT
            // JOIN), so no per-rule DB round trip here.
            if let Some(intent) = g.intent.as_ref() {
                // Rule must match the current hook event
                if intent.timing.hook_event() != hook_event {
                    return false;
                }

                // For tool-call-timed rules, also check subject and tool scope
                if intent.timing == crate::intent::Timing::ToolCall {
                    by_subject(terms) && crate::intent::tool_matches_intent(intent, tool_name)
                } else {
                    true
                }
            } else {
                if hook_event != "PreToolUse" {
                    return false;
                }
                by_subject(terms)
            }
        })
        .filter_map(|(g, target)| {
            if let (Some(target), Some(action)) = (&target, action) {
                return target
                    .matches(action, command_phrases)
                    .then(|| (g.clone(), NAMED_TARGET_SCORE));
            }
            // `None` means the rule names a specific command verb the
            // command doesn't perform — drop it rather than fire on
            // substring overlap from the subject alone.  See `relevance_score`
            // for the verb-mismatch and phrase-gate contracts.
            let score = relevance_score(&g.object, terms, command_phrases)?;
            if let Some(command) = action.and_then(|action| action.command.as_ref()) {
                if crate::intent::is_prohibition(&g.predicate)
                    && (!crate::command_match::may_violate(
                        &g.subject,
                        &g.object,
                        command,
                        command_phrases,
                    ) || (crate::rule_target::needs_sudo(&g.object)
                        && command.runs(&["sudo"]).next().is_none()))
                {
                    return None;
                }
            }

            // AC10 advisory deprioritisation: halve the score so advisory
            // rules sort below peer/strict rules with the same base score.
            // They remain present but rank lower.  Score is floored at 0
            // (already usize so it can't go negative).
            let effective_score = if matches!(g.tier, Some(Tier::Advisory)) {
                score / 2
            } else {
                score
            };

            Some((g.clone(), effective_score))
        })
        .collect();

    // Sort by relevance score (highest first), then by confidence
    matched.sort_by(|a, b| {
        b.1.cmp(&a.1).then(
            b.0.confidence
                .partial_cmp(&a.0.confidence)
                .unwrap_or(std::cmp::Ordering::Equal),
        )
    });

    // If we have high-relevance matches, suppress low-relevance advisories.
    // A matching prohibition remains enforceable regardless of another
    // rule's score. Use effective severity so stored overrides are respected.
    //
    // Tier exceptions to the low-relevance filter:
    //
    //   AC9 (strict): A strict-tier upstream rule must NOT be suppressed by
    //   this filter, even if a same-subject local rule outscores it.  The
    //   upstream strict rule is always retained once it has passed relevance
    //   scoring.
    //
    //   AC10 (advisory): An advisory-tier rule must NOT be dropped by this
    //   filter — it is still surfaced, just ranked lower.  The deprioritised
    //   score may push it below the top_score threshold, but the rule must
    //   remain in the output.
    let top_score = matched.first().map(|(_, s)| *s).unwrap_or(0);
    if top_score > 1 {
        matched.retain(|(g, s)| {
            if *s >= top_score {
                return true;
            }
            let severity = g
                .intent
                .as_ref()
                .map(|intent| intent.severity)
                .unwrap_or_else(|| crate::intent::Severity::from_predicate(&g.predicate));
            if severity == crate::intent::Severity::Block {
                return true;
            }
            // Strict-tier upstream rules: retain regardless of score (AC9).
            if matches!(g.tier, Some(Tier::Strict)) {
                return true;
            }
            // Advisory-tier upstream rules: retain regardless of score (AC10).
            // They already have their score halved — that's the deprioritisation.
            // The filter must not additionally drop them.
            if matches!(g.tier, Some(Tier::Advisory)) {
                return true;
            }
            false
        });
    }

    matched
        .into_iter()
        .map(|(g, score)| {
            let pct = relevance_percentage(score, terms.len(), g.confidence);
            (g, pct)
        })
        .collect()
}

/// Score of a rule whose named command or file is exactly what a call uses.
/// Enough to count as a full match in [`relevance_percentage`].
const NAMED_TARGET_SCORE: usize = 5;

/// Convert raw relevance score into a confidence percentage (0-100).
/// Combines term overlap ratio with the base rule confidence.
fn relevance_percentage(score: usize, total_terms: usize, base_confidence: f64) -> u8 {
    if total_terms == 0 {
        return (base_confidence * 100.0) as u8;
    }
    let overlap_ratio = (score as f64) / (total_terms as f64).min(5.0);
    let combined = (overlap_ratio * 0.6 + base_confidence * 0.4) * 100.0;
    (combined.clamp(1.0, 100.0)) as u8
}

/// Score how relevant a rule's object text is to the extracted terms.
/// Higher score = more term overlap = more relevant.
/// Command verbs that are semantically distinct — if a rule mentions one,
/// the command should contain that same verb for a high relevance score.
/// Command verbs that, when present in a rule's object, gate the rule by
/// requiring at least one of them to also appear in the extracted command
/// terms.  See `relevance_score` for the contract.
///
/// **Why `"run"` is intentionally absent.**  `run` is also in `NOISE_WORDS`
/// (filtered from extracted command terms — `cargo run`, `docker run`,
/// `npm run` all share the wrapper word, which carries no signal on its
/// own).  If `run` lived in both lists the verb-mismatch check would
/// permanently drop any rule whose only command-verb is `run`, because
/// the term is structurally absent from every command.  That broke
/// rules of the shape `Never use docker run for X` against the matching
/// `docker run …` command.  The trade-off: a rule whose only verb is
/// `run` no longer gets verb-mismatch protection against sibling
/// subcommands of the same tool — `Never use docker run for X` will
/// fire on `docker compose up` too.  The proper fix is adjacency-aware
/// multi-word verb matching (treat `docker run` as a phrase); tracked
/// separately.
const COMMAND_VERBS: &[&str] = &[
    "push",
    "pull",
    "commit",
    "merge",
    "rebase",
    "checkout",
    "clone",
    "fetch",
    "stash",
    "reset",
    "revert",
    "cherry",
    "bisect",
    "tag",
    "branch",
    "install",
    "uninstall",
    "build",
    "test",
    "deploy",
    "publish",
    "start",
    "stop",
    "create",
    "delete",
    "remove",
    "add",
    "update",
    "upgrade",
];

/// Check whether a rule's subject overlaps with any extracted command term as
/// a *whole word*.  Replaces an earlier `subj.contains(term)` substring check
/// which leaked across word boundaries: subject "git" matched any subject
/// containing "git" as a substring (e.g. `github`) and any rule subject also
/// containing "git" as a substring fired on every `git *` command.  The
/// substring leak in the opposite direction (term-inside-subject) was the
/// proximate cause of issue #86 — single-token subjects like "Git" matched
/// every `git <subcommand>` regardless of whether the rule was about that
/// subcommand.  Token-boundary matching closes the leak; the verb-mismatch
/// contract in `relevance_score` does the rest of the disambiguation.
fn subject_matches_terms(subject: &str, terms: &[String]) -> bool {
    let subj_lower = subject.to_lowercase();
    let subj_tokens: Vec<&str> = subj_lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    if subj_tokens.is_empty() {
        return false;
    }
    subj_tokens.iter().any(|st| terms.iter().any(|t| t == st))
}

/// Score a rule's object text against the extracted command terms and
/// `<tool> <subcommand>` adjacency phrases.
///
/// Returns `None` in two cases:
///
/// 1. **Phrase mismatch (#98)** — the rule names a tool-subcommand
///    adjacency (`docker run`, `git push`, `cargo test`) and the command
///    contains no matching phrase.  This catches the case the
///    word-overlap matcher cannot: `docker run` and `docker compose`
///    share the same single-word terms (`docker`), so word overlap
///    alone can't tell the two subcommands apart.  Checked first
///    because it is the most specific.
/// 2. **Verb mismatch (#86)** — the rule names a `COMMAND_VERB`
///    (push, commit, install, …) that does NOT appear in the command
///    terms.  This lets a rule about `git push` not fire on
///    `git status` / `git diff` / `git log`.  Runs second so a rule
///    that survives the phrase gate isn't double-jeopardied by the
///    coarser verb check.
///
/// `Some(n)` is the count of overlapping words when neither gate
/// fires; `n` may be zero for general rules whose object names no
/// command verbs and no command-term overlap (e.g. "hand-write
/// migration files" firing on a Write because the *subject* matched).
fn relevance_score(object: &str, terms: &[String], command_phrases: &[String]) -> Option<usize> {
    let object_words: Vec<String> = object
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 2)
        .map(String::from)
        .collect();

    // Phrase gate (#98): if the rule's object names a `<tool> <subcommand>`
    // adjacency, the command must contain that same phrase.  Skip the gate
    // when the rule has no phrase (generic rule, falls through to bag-of-
    // words) — `extract_rule_phrases` already filters preposition stopwords
    // so "never use docker for production" produces no phrase.
    let rule_phrases = extract_rule_phrases(object);
    if !rule_phrases.is_empty() {
        let phrase_match = rule_phrases
            .iter()
            .any(|p| command_phrases.iter().any(|c| c == p));
        if !phrase_match {
            return None;
        }
    }

    let base_score: usize = terms
        .iter()
        .filter(|t| object_words.iter().any(|w| w == *t))
        .count();

    // Verb mismatch: rule object contains specific command verbs and NONE of
    // them appear in the command terms.  Previously this halved the score
    // (min 1) so the rule still fired; that let a `git push` rule block
    // every `git status`.  Now: drop the match entirely.
    let rule_verbs: Vec<&String> = object_words
        .iter()
        .filter(|w| COMMAND_VERBS.contains(&w.as_str()))
        .collect();
    let has_verb_mismatch = !rule_verbs.is_empty() && !rule_verbs.iter().any(|v| terms.contains(v));

    if has_verb_mismatch {
        None
    } else {
        Some(base_score)
    }
}

/// Maximum number of rules to include in a single hook response.
const MAX_RULES_PER_HOOK: usize = 5;

/// Format matched guardrails as additionalContext string.
/// Limits output to the top N rules by confidence to avoid context bloat.
///
/// When `seen_set` contains a rule's `triple_id`, that rule was already
/// fully injected earlier in the same session and the model has its full
/// text in context.  We emit a compact one-liner for it instead — saves
/// roughly 50 tokens per re-fire and reduces attention dilution from
/// repeated re-reads of the same rule.  Pass `&Default::default()` if
/// seen-tracking is unavailable (e.g. unit tests, empty session_id).
pub fn format_context(
    matched: &[(Guardrail, u8)],
    seen_set: &std::collections::HashSet<i64>,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push("Arai rules:".to_string());
    let limit = matched.len().min(MAX_RULES_PER_HOOK);
    for (g, pct) in &matched[..limit] {
        if seen_set.contains(&g.triple_id) {
            // Compact form: model already has the full text from earlier
            // in this session; just remind it the rule is still active.
            lines.push(format!(
                "- still: {} {} {} ({}% match)",
                g.subject, g.predicate, g.object, pct
            ));
        } else {
            let trace = format_trace(g);
            lines.push(format!(
                "- {} {}: {} ({}% match){}",
                g.subject, g.predicate, g.object, pct, trace
            ));
        }
    }
    if matched.len() > MAX_RULES_PER_HOOK {
        lines.push(format!(
            "  ({} more suppressed)",
            matched.len() - MAX_RULES_PER_HOOK
        ));
    }
    lines.join("\n")
}

/// Short "source:line layer-N" suffix appended to each rule line.  Empty when
/// neither field is populated (e.g. manually-added rules before the trace
/// existed).  Kept compact so the hook additionalContext stays readable.
fn format_trace(g: &Guardrail) -> String {
    let src = if !g.file_path.is_empty() {
        g.file_path.as_str()
    } else if !g.source_file.is_empty() {
        g.source_file.as_str()
    } else {
        ""
    };
    let mut bits = String::new();
    if !src.is_empty() {
        bits.push_str(src);
        if let Some(line) = g.line_start {
            bits.push(':');
            bits.push_str(&line.to_string());
        }
    }
    if let Some(layer) = g.layer {
        if !bits.is_empty() {
            bits.push(' ');
        }
        bits.push_str(&format!("layer-{layer}"));
    }
    if bits.is_empty() {
        String::new()
    } else {
        format!(" [{bits}]")
    }
}

/// Supplement the existing command lexer with executable shell boundaries.
/// `$(cargo clean)`, backticks and groups must expose `cargo clean` rather
/// than the unrecognisable words `$(cargo` and `clean)`. Quotes/escapes keep
/// literal examples from acquiring new command matches; double-quoted
/// substitutions still execute and get their own quote context.
///
/// This recognises common POSIX shell syntax, not arbitrary shell programs
/// or dynamically assembled command names. Keep the existing extraction
/// path as well, including its handling of quoted `sh -c` command strings.
fn shell_boundary_segments(input: &str) -> Vec<String> {
    if !input.contains(['(', ')', '{', '}', '`']) {
        return Vec::new();
    }
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    // Closing delimiter and the surrounding quote context to restore.
    let mut contexts: Vec<(char, Option<char>)> = Vec::new();
    let mut chars = input.chars().peekable();
    let flush = |current: &mut String, segments: &mut Vec<String>| {
        if !current.trim().is_empty() {
            segments.push(std::mem::take(current));
        } else {
            current.clear();
        }
    };

    while let Some(ch) = chars.next() {
        if quote == Some('\'') {
            current.push(ch);
            if ch == '\'' {
                quote = None;
            }
            continue;
        }
        if ch == '\\' {
            match chars.next() {
                // A shell continuation joins the word across the newline.
                Some('\n') => {}
                Some(next) => {
                    current.push(ch);
                    current.push(next);
                }
                None => current.push(ch),
            }
            continue;
        }
        if ch == '$' && chars.peek() == Some(&'(') {
            chars.next();
            flush(&mut current, &mut segments);
            contexts.push((')', quote));
            quote = None;
            continue;
        }
        if ch == '`' {
            flush(&mut current, &mut segments);
            if quote.is_none() && contexts.last().is_some_and(|(end, _)| *end == '`') {
                quote = contexts.pop().and_then(|(_, quote)| quote);
            } else {
                contexts.push(('`', quote));
                quote = None;
            }
            continue;
        }
        if ch == '"' {
            quote = if quote == Some('"') { None } else { Some('"') };
            current.push(ch);
            continue;
        }
        if quote.is_none() {
            match ch {
                '\'' => quote = Some('\''),
                '(' | '{' => {
                    flush(&mut current, &mut segments);
                    contexts.push((if ch == '(' { ')' } else { '}' }, None));
                    continue;
                }
                ')' | '}' => {
                    flush(&mut current, &mut segments);
                    if contexts.last().is_some_and(|(end, _)| *end == ch) {
                        quote = contexts.pop().and_then(|(_, quote)| quote);
                    }
                    continue;
                }
                '|' | ';' | '&' | '\n' | '\r' => {
                    flush(&mut current, &mut segments);
                    continue;
                }
                _ => {}
            }
        }
        current.push(ch);
    }
    flush(&mut current, &mut segments);
    segments
}

/// Simple shell tokenizer — splits on whitespace, respects quotes.
pub(crate) fn shell_tokenize(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_single_quote = false;
    let mut in_double_quote = false;
    let mut escaped = false;

    for ch in input.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }

        match ch {
            '\\' if !in_single_quote => {
                escaped = true;
            }
            '\'' if !in_double_quote => {
                in_single_quote = !in_single_quote;
            }
            '"' if !in_single_quote => {
                in_double_quote = !in_double_quote;
            }
            ' ' | '\t' if !in_single_quote && !in_double_quote => {
                if !current.is_empty() {
                    tokens.push(current.clone());
                    current.clear();
                }
            }
            _ => {
                current.push(ch);
            }
        }
    }

    if !current.is_empty() {
        tokens.push(current);
    }

    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_tool_name_grok_terminal_aliases() {
        // Live Grok Build name (docs.x.ai + issue #161) and legacy short form.
        assert_eq!(normalize_tool_name("run_terminal_command"), "Bash");
        assert_eq!(normalize_tool_name("run_terminal_cmd"), "Bash");
        assert_eq!(normalize_tool_name("bash"), "Bash");
        assert_eq!(normalize_tool_name("Bash"), "Bash");
        // Case-insensitive fallback path
        assert_eq!(normalize_tool_name("Run_Terminal_Command"), "Bash");
    }

    #[test]
    fn powershell_is_canonicalised_by_name_alone() {
        // PowerShell has no non-executing form, so unlike Monitor it needs no
        // input to classify.  Canonicalising by name means every call site —
        // including name-only ones such as `arai why` — sees a shell tool.
        // Before this, PowerShell stayed uncanonical and the domain-rules-only
        // gate silently dropped every Bash-scoped rule on Windows hosts.
        for raw in [
            "PowerShell",
            "powershell",
            "pwsh",
            "POWERSHELL",
            "powershell.exe",
            "pwsh.exe",
        ] {
            assert_eq!(normalize_tool_name(raw), "Bash", "name-only: {raw}");
            assert_eq!(
                normalize_tool_name_for_input(raw, &Value::Null),
                "Bash",
                "input-aware: {raw}"
            );
        }
    }

    #[test]
    fn monitor_is_a_shell_only_in_its_command_form() {
        // Monitor's command form runs a shell command; its ws form watches a
        // socket and executes nothing.  Only the input distinguishes them, so
        // anything ambiguous or malformed stays uncanonical rather than being
        // guessed into Bash scope.
        assert_eq!(
            normalize_tool_name_for_input("Monitor", &serde_json::json!({"command": "rm -rf /"})),
            "Bash"
        );
        for ambiguous in [
            serde_json::json!({"ws": {"url": "wss://example.test/events"}}),
            serde_json::json!({"command": "cargo test", "ws": {"url": "wss://example.test/e"}}),
            serde_json::json!({"command": 42}),
            serde_json::json!({}),
            Value::Null,
        ] {
            assert_eq!(
                normalize_tool_name_for_input("Monitor", &ambiguous),
                "Monitor",
                "should not guess: {ambiguous}"
            );
        }
        // Name-only callers cannot see the input, so they get the
        // conservative answer and the existing public API is unchanged.
        assert_eq!(normalize_tool_name("Monitor"), "Monitor");
    }

    #[test]
    fn aliasing_to_a_narrower_extractor_would_loosen_enforcement() {
        // Canonicalising a host's tool name is only a fix when the canonical
        // extractor sees at least what the unknown-tool path did.  Unknown
        // tools take `extract_generic_terms`, which keeps every word of every
        // string field.  `grep` -> Grep would narrow that to "grep" plus path
        // components, dropping the search pattern; `spawn_subagent` -> Agent
        // would hit SKIP_TOOLS and extract nothing at all.  Either alias would
        // silently stop rules that fire today, so both stay uncanonical until
        // the target extractor covers the fields they would lose.
        let input = serde_json::json!({"pattern": "DATABASE_PASSWORD", "path": "src"});
        for raw in ["grep", "spawn_subagent"] {
            assert_eq!(normalize_tool_name(raw), raw);
            assert!(
                extract_terms(&normalize_tool_name(raw), &input)
                    .contains(&"database_password".to_string()),
                "{raw} lost the pattern term"
            );
        }
    }

    #[test]
    fn input_aware_normalization_is_unchanged_for_every_other_tool() {
        // The wiring change at six call sites is only safe if the two
        // functions agree everywhere except Monitor.
        let inputs = [
            Value::Null,
            serde_json::json!({}),
            serde_json::json!({"command": "git push --force"}),
            serde_json::json!({"ws": {"url": "wss://example.test/events"}}),
        ];
        for raw in CANONICAL_TOOLS.iter().copied().chain([
            "run_terminal_command",
            "search_replace",
            "write_file",
            "read_file",
            "list_dir",
            "grep_search",
            "apply_patch",
            "PowerShell",
            "totally_unknown_tool",
            "",
        ]) {
            for input in &inputs {
                assert_eq!(
                    normalize_tool_name_for_input(raw, input),
                    normalize_tool_name(raw),
                    "diverged for {raw} on {input}"
                );
            }
        }
    }

    #[test]
    fn test_skip_tools() {
        assert!(should_skip_tool("Read"));
        assert!(should_skip_tool("Glob"));
        assert!(should_skip_tool("Agent"));
        assert!(should_skip_tool("ToolSearch"));
        assert!(!should_skip_tool("Bash"));
        assert!(!should_skip_tool("Edit"));
    }

    #[test]
    fn test_bash_term_extraction() {
        let input = serde_json::json!({"command": "uv run alembic revision -m 'add users'"});
        let terms = extract_bash_terms(&input);
        assert!(terms.contains(&"alembic".to_string()));
        assert!(terms.contains(&"revision".to_string()));
        assert!(terms.contains(&"uv".to_string())); // allowlisted short tool
        assert!(!terms.contains(&"run".to_string())); // noise word
    }

    #[test]
    fn test_bash_pipeline() {
        let input = serde_json::json!({"command": "git log | grep 'fix' && cargo test"});
        let terms = extract_bash_terms(&input);
        assert!(terms.contains(&"git".to_string()));
        assert!(terms.contains(&"grep".to_string()));
        assert!(terms.contains(&"cargo".to_string()));
    }

    #[test]
    fn shell_substitutions_and_groups_match_the_executed_command() {
        let mut rule = mk_local(1, "Cargo", "never", "run cargo clean");
        rule.intent = Some(crate::intent::classify_rule_with_subject(
            "never",
            "run cargo clean",
            Some("Cargo"),
        ));
        for command in [
            "arai why $(cargo clean)",
            "echo prefix$(cargo clean)suffix",
            "arai why \"$(cargo clean)\"",
            "arai why `cargo clean`",
            "echo \"prefix`cargo clean`suffix\"",
            "echo $(echo \"$(cargo clean)\")",
            "echo $(cargo check; cargo clean)",
            "(cargo clean)",
            "{ cargo clean; }",
            "diff <(cargo clean) other.txt",
            "echo $(cargo c\\\nlean)",
        ] {
            let input = serde_json::json!({"command": command});
            let terms = extract_terms("Bash", &input);
            let phrases = extract_command_phrases("Bash", &input);
            assert!(terms.contains(&"cargo".to_string()), "{command}: {terms:?}");
            assert!(terms.contains(&"clean".to_string()), "{command}: {terms:?}");
            assert!(
                phrases.contains(&"cargo clean".to_string()),
                "{command}: {phrases:?}"
            );
            let matched = match_guardrails(
                std::slice::from_ref(&rule),
                &terms,
                &phrases,
                "Bash",
                "PreToolUse",
            );
            assert_eq!(matched.len(), 1, "{command}");
        }
    }

    #[test]
    fn literal_shell_substitution_examples_do_not_gain_command_matches() {
        for command in [
            "arai why '$(cargo clean)'",
            "arai why '`cargo clean`'",
            "arai why \"\\$(cargo clean)\"",
            "arai why \"\\`cargo clean\\`\"",
        ] {
            let input = serde_json::json!({"command": command});
            assert!(
                !extract_command_phrases("Bash", &input).contains(&"cargo clean".to_string()),
                "literal example was treated as executable: {command}",
            );
        }
        // Existing lexical support for quoted shell command strings remains.
        let input = serde_json::json!({"command": "sh -c 'cargo build; git push'"});
        assert!(extract_terms("Bash", &input).contains(&"build".to_string()));
        assert!(extract_command_phrases("Bash", &input).contains(&"cargo build".to_string()));
        assert!(extract_command_phrases("Bash", &input).contains(&"git push".to_string()));
    }

    #[test]
    fn test_file_term_extraction() {
        let input = serde_json::json!({"file_path": "migrations/versions/001_add_users.py"});
        let terms = extract_file_terms(&input);
        assert!(terms.contains(&"migrations".to_string()));
        assert!(terms.contains(&"versions".to_string()));
        assert!(terms.contains(&"001_add_users".to_string()));
    }

    #[test]
    fn test_grep_terms() {
        let input = serde_json::json!({"pattern": "import alembic", "path": "src/"});
        let terms = extract_grep_terms(&input);
        assert!(terms.contains(&"grep".to_string()));
        assert!(terms.contains(&"src".to_string()));
    }

    #[test]
    fn sniff_finds_tool_at_word_boundary_case_insensitively() {
        let mut terms = Vec::new();
        sniff_content_for_tools("Git pull origin main", &mut terms);
        assert!(
            terms.contains(&"git".to_string()),
            "case-insensitive prefix match: {terms:?}"
        );
    }

    #[test]
    fn sniff_rejects_substring_inside_word() {
        // "github" contains "git" but is its own word — must NOT match `git`.
        let mut terms = Vec::new();
        sniff_content_for_tools("see github.com/foo", &mut terms);
        assert!(
            !terms.contains(&"git".to_string()),
            "substring leak: {terms:?}"
        );
    }

    #[test]
    fn sniff_dedupes_repeat_occurrences() {
        let mut terms = Vec::new();
        sniff_content_for_tools("cargo build && cargo test && cargo run", &mut terms);
        assert_eq!(
            terms.iter().filter(|t| t.as_str() == "cargo").count(),
            1,
            "should push each tool once: {terms:?}"
        );
    }

    #[test]
    fn sniff_handles_non_ascii_content_without_panicking() {
        let mut terms = Vec::new();
        sniff_content_for_tools("café résumé — git checkout", &mut terms);
        // The ASCII bytes around `git` are spaces/punctuation; still matches.
        assert!(terms.contains(&"git".to_string()), "got: {terms:?}");
    }

    proptest::proptest! {
        /// Three properties on `sniff_content_for_tools`, each generated with
        /// arbitrary Unicode strings:
        ///   1. Never panics.  Aho-Corasick + the byte-level boundary check
        ///      must handle multi-byte sequences without indexing past a
        ///      char boundary or reading past the buffer.
        ///   2. Every term in the output IS in `KNOWN_TOOLS` — the function
        ///      can't invent strings that weren't in the haystack-pattern
        ///      table.
        ///   3. Each term appears at most once — the dedupe bitset works
        ///      regardless of how many times the substring appears.
        #[test]
        fn prop_sniff_invariants(s in ".{0,300}") {
            let mut terms = Vec::new();
            sniff_content_for_tools(&s, &mut terms);

            // 2: every produced term is a known tool.
            for t in &terms {
                proptest::prop_assert!(
                    KNOWN_TOOLS.iter().any(|k| k == t),
                    "sniff produced {t:?} which is not in KNOWN_TOOLS (input={s:?})"
                );
            }
            // 3: dedup — sorting + dedup must not shrink the list.
            let mut sorted = terms.clone();
            sorted.sort();
            sorted.dedup();
            proptest::prop_assert_eq!(sorted.len(), terms.len(),
                "duplicates leaked through dedupe bitset (input={:?}, terms={:?})",
                s, terms);
        }

        /// Idempotence: appending the same content's matches to an already-
        /// populated terms vec must not introduce duplicates of tools the
        /// vec already contained from a prior sniff call.  This is the
        /// invariant the public extract_file_terms relies on when sniffing
        /// `content`, `new_string`, and `old_string` in sequence.
        ///
        /// Note: the function pushes without checking whether the term is
        /// already in `terms` — dedup happens at the call site via
        /// `sort` + `dedup` after all sniffs.  So the property here is
        /// "calling sniff twice on the same input produces matched terms
        /// from each call independently"; each individual call is dedup'd
        /// internally.  We verify that property: 2nd call's terms are a
        /// subset of 1st call's set.
        #[test]
        fn prop_sniff_repeat_call_produces_subset(s in ".{0,300}") {
            let mut a = Vec::new();
            sniff_content_for_tools(&s, &mut a);
            let mut b = Vec::new();
            sniff_content_for_tools(&s, &mut b);
            proptest::prop_assert_eq!(&a, &b, "deterministic on same input");
        }
    }

    #[test]
    fn test_match_guardrails_with_intent() {
        use crate::store::Store;
        use std::sync::atomic::{AtomicU64, Ordering};
        static CTR: AtomicU64 = AtomicU64::new(100);

        let id = CTR.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("arai_guard_test_{}", id));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("test.db");
        let store = Store::open(&db_path).unwrap();

        // Insert test triples
        let triples = vec![
            crate::parser::Triple {
                subject: "Alembic".to_string(),
                predicate: "forbids".to_string(),
                object: "hand-write migration files".to_string(),
                confidence: 0.92,
                domain: "test".to_string(),
                source_file: "CLAUDE.md".to_string(),
                line_start: Some(1),
                line_end: Some(1),
                layer: None,
                expires_at: None,
                noenrich: false,

                tier: None,

                source_label: None,
            },
            crate::parser::Triple {
                subject: "Git".to_string(),
                predicate: "never".to_string(),
                object: "force-push to main".to_string(),
                confidence: 0.92,
                domain: "test".to_string(),
                source_file: "CLAUDE.md".to_string(),
                line_start: Some(2),
                line_end: Some(2),
                layer: None,
                expires_at: None,
                noenrich: false,

                tier: None,

                source_label: None,
            },
        ];

        store
            .upsert_file("CLAUDE.md", "test content", &triples, "test")
            .unwrap();
        store.classify_all_guardrails().unwrap();

        let guardrails = store.load_guardrails().unwrap();

        // Alembic "hand-write" rule: ToolCall timing, create scope.  Rule
        // object has no `<tool> <subcommand>` adjacency so command_phrases
        // is irrelevant — pass &[] across the board.
        let terms = vec!["alembic".to_string()];
        let matched = match_guardrails(&guardrails, &terms, &[], "Write", "PreToolUse");
        assert_eq!(
            matched.len(),
            1,
            "hand-write rule should fire on Write/PreToolUse"
        );

        let matched = match_guardrails(&guardrails, &terms, &[], "Bash", "PreToolUse");
        assert_eq!(matched.len(), 0, "hand-write rule should not fire on Bash");

        let matched = match_guardrails(&guardrails, &terms, &[], "Edit", "PreToolUse");
        assert_eq!(
            matched.len(),
            0,
            "hand-write rule should not fire on Edit (allow_inverse)"
        );

        // Git "force-push" rule: principle timing → doesn't fire on any hook
        // (principles are already in CLAUDE.md, Arai doesn't repeat them)
        let terms = vec!["git".to_string()];
        let matched = match_guardrails(&guardrails, &terms, &[], "Bash", "PreToolUse");
        assert_eq!(
            matched.len(),
            0,
            "principle rule should not fire on PreToolUse"
        );

        let matched = match_guardrails(&guardrails, &terms, &[], "Bash", "UserPromptSubmit");
        assert_eq!(
            matched.len(),
            0,
            "principle rule should not fire on UserPromptSubmit either"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_short_tool_allowlist() {
        let input = serde_json::json!({"command": "go test ./..."});
        let terms = extract_bash_terms(&input);
        assert!(terms.contains(&"go".to_string()));
    }

    #[test]
    fn test_shell_tokenize_quotes() {
        let tokens = shell_tokenize("echo 'hello world' foo");
        assert_eq!(tokens, vec!["echo", "hello world", "foo"]);
    }

    #[test]
    fn test_relevance_score() {
        // "push" and "main" both overlap, phrase matches, no verb mismatch
        let terms = vec![
            "git".to_string(),
            "push".to_string(),
            "origin".to_string(),
            "main".to_string(),
        ];
        let phrases = vec!["git push".to_string()];
        let score = relevance_score("git push to main without a PR", &terms, &phrases)
            .expect("push verb matches — should score Some");
        assert!(score >= 3, "should match git, push, main — got {score}");

        // commit ≠ push: phrase mismatch (#98) drops first; even without
        // phrases the verb-mismatch fallback would also drop.
        let score = relevance_score("git commit with signed commits", &terms, &phrases);
        assert!(
            score.is_none(),
            "commit-verb rule should be dropped for a push command — got {score:?}"
        );
    }

    #[test]
    fn test_relevance_verb_mismatch_drops_rule() {
        // Rule says "push" but command is "pull" — phrase mismatch drops.
        let pull_terms = vec![
            "git".to_string(),
            "pull".to_string(),
            "origin".to_string(),
            "main".to_string(),
        ];
        let pull_phrases = vec!["git pull".to_string()];
        assert!(
            relevance_score("git push to main without a PR", &pull_terms, &pull_phrases).is_none()
        );
        assert!(
            relevance_score("git commit with signed commits", &pull_terms, &pull_phrases).is_none()
        );

        // Rule says "install" but command is "uninstall" — phrase mismatch.
        let terms = vec![
            "npm".to_string(),
            "uninstall".to_string(),
            "package".to_string(),
        ];
        let phrases = vec!["npm uninstall".to_string()];
        assert!(relevance_score("npm install with --save-exact", &terms, &phrases).is_none());
    }

    #[test]
    fn test_relevance_no_penalty_when_verb_matches() {
        // Exact phrase match — kept and scored
        let terms = vec!["cargo".to_string(), "test".to_string()];
        let phrases = vec!["cargo test".to_string()];
        let score = relevance_score("run cargo test before pushing", &terms, &phrases)
            .expect("test verb matches");
        assert!(
            score >= 2,
            "exact verb match should score high — got {score}"
        );
    }

    #[test]
    fn test_relevance_no_verb_in_rule() {
        // Rule has no command verb AND no tool-subcommand phrase — pure term
        // overlap, no gating.  Pass &[] for phrases since the rule has none
        // and the gate is therefore inert.
        let terms = vec!["git".to_string(), "push".to_string(), "main".to_string()];
        let score = relevance_score("always use feature branches for main", &terms, &[])
            .expect("no command verb in rule → no mismatch path");
        assert!(
            score >= 1,
            "should match 'main' without penalty — got {score}"
        );
    }

    #[test]
    fn test_relevance_zero_overlap() {
        // No terms match at all AND no command verbs in rule → Some(0)
        let terms = vec![
            "docker".to_string(),
            "compose".to_string(),
            "up".to_string(),
        ];
        let score = relevance_score("hand-write migration files", &terms, &[])
            .expect("no command verb in rule → keep, score 0");
        assert_eq!(score, 0, "no overlap should score 0 — got {score}");
    }

    /// `run` is a `NOISE_WORD` (filtered from extracted command terms) so it
    /// can't be a `COMMAND_VERB` for the verb-mismatch check — the term
    /// would be structurally absent from every command and the gate would
    /// permanently fire.  `run` was removed from `COMMAND_VERBS` to fix
    /// that.  Disambiguation between `docker run` and `docker compose` is
    /// instead provided by the adjacency-aware phrase gate (#98) inside
    /// `relevance_score`: the rule's `<tool> <subcommand>` phrase must
    /// match a phrase in the command.
    #[test]
    fn test_relevance_run_no_longer_blocks_docker_run_rule() {
        // Real `docker run` command — phrase matches, rule keeps.
        let docker_run_terms = vec!["docker".to_string(), "ubuntu".to_string()];
        let docker_run_phrases = vec!["docker run".to_string()];
        let score = relevance_score(
            "use docker run for local dev",
            &docker_run_terms,
            &docker_run_phrases,
        )
        .expect("phrase docker run matches the command — rule must keep");
        assert!(score >= 1, "docker term should overlap — got {score}");

        // Sibling subcommand — phrase mismatch (#98) drops the rule.  This
        // is the assertion that flipped from `Some(>=1)` to `is_none()`
        // when adjacency matching landed; the issue's acceptance criteria
        // call this out explicitly.
        let docker_compose_terms = vec!["docker".to_string(), "compose".to_string()];
        let docker_compose_phrases = vec!["docker compose".to_string()];
        let result = relevance_score(
            "use docker run for local dev",
            &docker_compose_terms,
            &docker_compose_phrases,
        );
        assert!(
            result.is_none(),
            "docker run rule must NOT fire on docker compose — got {result:?}"
        );
    }

    #[test]
    fn extract_rule_phrases_basic() {
        assert_eq!(
            extract_rule_phrases("use docker run for local dev"),
            vec!["docker run".to_string()]
        );
        assert_eq!(
            extract_rule_phrases("Always run cargo test before pushing"),
            vec!["cargo test".to_string()]
        );
        // Multiple phrases in one rule are deduplicated and sorted.
        let phrases = extract_rule_phrases("prefer cargo test over cargo run");
        assert_eq!(
            phrases,
            vec!["cargo run".to_string(), "cargo test".to_string()]
        );
    }

    #[test]
    fn extract_rule_phrases_skips_preposition_stopwords() {
        // "for", "with", "as", "in", "to", "from" are preposition stopwords —
        // a rule that mentions a tool followed by one of these is generic
        // and should NOT produce a phrase, so the rule falls through to
        // bag-of-words instead of being phrase-gated.
        assert!(extract_rule_phrases("never use docker for production").is_empty());
        assert!(extract_rule_phrases("always use cargo with --release").is_empty());
        assert!(extract_rule_phrases("never run docker as root").is_empty());
    }

    #[test]
    fn extract_rule_phrases_no_tool_no_phrase() {
        assert!(extract_rule_phrases("hand-write migration files").is_empty());
        assert!(extract_rule_phrases("always use feature branches for main").is_empty());
    }

    #[test]
    fn extract_command_phrases_bash_basic() {
        let input = serde_json::json!({"command": "docker run -it ubuntu"});
        assert_eq!(
            extract_command_phrases("Bash", &input),
            vec!["docker run".to_string()]
        );
        let input = serde_json::json!({"command": "git push --force origin main"});
        assert_eq!(
            extract_command_phrases("Bash", &input),
            vec!["git push".to_string()]
        );
    }

    #[test]
    fn extract_command_phrases_skips_flag_clusters() {
        // `git -c user.name=foo push origin` — the `-c` flag and its `=`-style
        // value should not break the `git push` phrase.
        let input = serde_json::json!({"command": "git -c user.name=foo push origin main"});
        let phrases = extract_command_phrases("Bash", &input);
        assert!(
            phrases.contains(&"git push".to_string()),
            "expected git push in {phrases:?}"
        );
    }

    #[test]
    fn extract_command_phrases_pipeline_segments() {
        // Pipelines, semicolons, and `&&` all produce independent segments;
        // each can contribute its own phrase.
        let input = serde_json::json!({"command": "git status && docker run -it ubuntu"});
        let phrases = extract_command_phrases("Bash", &input);
        assert!(
            phrases.contains(&"git status".to_string()),
            "got {phrases:?}"
        );
        assert!(
            phrases.contains(&"docker run".to_string()),
            "got {phrases:?}"
        );
    }

    #[test]
    fn extract_command_phrases_non_bash_is_empty() {
        // File operations have no `<tool> <subcommand>` structure — phrase
        // gating is intentionally Bash-only.
        let input = serde_json::json!({"file_path": "/tmp/docker-compose.yml"});
        assert!(extract_command_phrases("Write", &input).is_empty());
        assert!(extract_command_phrases("Edit", &input).is_empty());
    }

    #[test]
    fn extract_command_phrases_path_prefixed_tool() {
        // Absolute path to the binary is still recognised as the tool.
        let input = serde_json::json!({"command": "/usr/local/bin/docker run -it ubuntu"});
        assert_eq!(
            extract_command_phrases("Bash", &input),
            vec!["docker run".to_string()]
        );
    }

    /// Phrase-gate locks the sibling-subcommand case for *every* tool we
    /// extract phrases for, not just docker.  `npm install` rule must not
    /// fire on `npm test`; `cargo test` rule must not fire on `cargo build`.
    #[test]
    fn phrase_gate_blocks_sibling_subcommands_across_tools() {
        // npm install rule vs npm test command
        let result = relevance_score(
            "always pin npm install with --save-exact",
            &["npm".to_string(), "test".to_string()],
            &["npm test".to_string()],
        );
        assert!(
            result.is_none(),
            "npm install rule must drop on npm test — got {result:?}"
        );

        // cargo test rule vs cargo build command
        let result = relevance_score(
            "always run cargo test in release mode",
            &["cargo".to_string(), "build".to_string()],
            &["cargo build".to_string()],
        );
        assert!(
            result.is_none(),
            "cargo test rule must drop on cargo build — got {result:?}"
        );

        // Same rules survive against the matching command.
        assert!(
            relevance_score(
                "always pin npm install with --save-exact",
                &["npm".to_string(), "install".to_string()],
                &["npm install".to_string()],
            )
            .is_some(),
            "npm install rule must keep on npm install"
        );
        assert!(
            relevance_score(
                "always run cargo test in release mode",
                &["cargo".to_string(), "test".to_string()],
                &["cargo test".to_string()],
            )
            .is_some(),
            "cargo test rule must keep on cargo test"
        );
    }

    /// A generic rule (no tool-subcommand phrase) is unaffected by the
    /// phrase gate — falls through to bag-of-words scoring.  This is what
    /// keeps rules like "Always use feature branches for main" working
    /// against any command whose subject matches.
    #[test]
    fn phrase_gate_is_inert_for_phraseless_rules() {
        // Rule has no tool-subcommand phrase; phrase gate skipped entirely.
        let score = relevance_score(
            "always use feature branches for main",
            &["git".to_string(), "push".to_string(), "main".to_string()],
            &["git push".to_string()],
        )
        .expect("phraseless rule should not be gated");
        assert!(score >= 1);
    }

    #[test]
    fn subject_matches_terms_uses_token_boundary() {
        // Single-token subject only matches an exact token in the command terms,
        // never a substring or hyphen-fragment.
        let subj = "git";
        assert!(subject_matches_terms(
            subj,
            &["git".to_string(), "status".to_string()]
        ));
        // The actual term "git-level" was produced by `gh issue create --title
        // "...git-level..."` in issue #86; subject "git" must NOT match it.
        assert!(!subject_matches_terms(subj, &["git-level".to_string()]));
        // A rule subject "github" must not match a `git ...` command via substring.
        assert!(!subject_matches_terms(
            "github",
            &["git".to_string(), "status".to_string()]
        ));
        // Multi-word subject — any constituent word can match.
        assert!(subject_matches_terms("force-push", &["force".to_string()]));
        assert!(subject_matches_terms("git push", &["push".to_string()]));
    }

    #[test]
    fn test_relevance_percentage() {
        // High overlap: 3 of 4 terms match → high percentage
        let pct = relevance_percentage(3, 4, 0.92);
        assert!(
            pct >= 70,
            "3/4 overlap + 0.92 confidence should be >= 70% — got {pct}%"
        );

        // Low overlap: 1 of 4 terms match → lower percentage
        let pct = relevance_percentage(1, 4, 0.92);
        assert!(pct < 60, "1/4 overlap should be < 60% — got {pct}%");

        // Zero terms → falls back to base confidence
        let pct = relevance_percentage(0, 0, 0.90);
        assert_eq!(
            pct, 90,
            "zero terms should use base confidence — got {pct}%"
        );

        // High overlap should always beat low overlap at same confidence
        let high = relevance_percentage(3, 4, 0.90);
        let low = relevance_percentage(1, 4, 0.90);
        assert!(
            high > low,
            "high overlap ({high}%) should beat low overlap ({low}%)"
        );
    }

    #[test]
    fn test_relevance_ranking_with_db() {
        use crate::store::Store;
        use std::sync::atomic::{AtomicU64, Ordering};
        static CTR2: AtomicU64 = AtomicU64::new(200);

        let id = CTR2.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("arai_rank_test_{}", id));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("test.db");
        let store = Store::open(&db_path).unwrap();

        let triples = vec![
            crate::parser::Triple {
                subject: "Git".to_string(),
                predicate: "always".to_string(),
                object: "git commit with signed commits".to_string(),
                confidence: 0.95,
                domain: "test".to_string(),
                source_file: "test".to_string(),
                line_start: Some(1),
                line_end: Some(1),
                layer: None,
                expires_at: None,
                noenrich: false,

                tier: None,

                source_label: None,
            },
            crate::parser::Triple {
                subject: "Git".to_string(),
                predicate: "never".to_string(),
                object: "git push to main without a PR".to_string(),
                confidence: 0.95,
                domain: "test".to_string(),
                source_file: "test".to_string(),
                line_start: Some(2),
                line_end: Some(2),
                layer: None,
                expires_at: None,
                noenrich: false,

                tier: None,

                source_label: None,
            },
        ];

        store.upsert_file("test", "test", &triples, "test").unwrap();
        store.classify_all_guardrails().unwrap();

        let guardrails = store.load_guardrails().unwrap();

        // "git push origin main" should ONLY fire the push rule
        let terms = vec![
            "git".to_string(),
            "push".to_string(),
            "origin".to_string(),
            "main".to_string(),
        ];
        let phrases = vec!["git push".to_string()];
        let matched = match_guardrails(&guardrails, &terms, &phrases, "Bash", "PreToolUse");
        assert_eq!(matched.len(), 1, "only the relevant rule should fire");
        assert!(
            matched[0].0.object.contains("push"),
            "push rule should fire, got: {}",
            matched[0].0.object
        );

        // "git commit -m test" should ONLY fire the commit rule
        let terms = vec!["git".to_string(), "commit".to_string(), "test".to_string()];
        let phrases = vec!["git commit".to_string()];
        let matched = match_guardrails(&guardrails, &terms, &phrases, "Bash", "PreToolUse");
        assert_eq!(matched.len(), 1, "only the relevant rule should fire");
        assert!(
            matched[0].0.object.contains("commit"),
            "commit rule should fire, got: {}",
            matched[0].0.object
        );

        // "git pull origin main" — both rules should be suppressed (pull ≠ push, pull ≠ commit)
        let terms = vec![
            "git".to_string(),
            "pull".to_string(),
            "origin".to_string(),
            "main".to_string(),
        ];
        let phrases = vec!["git pull".to_string()];
        let matched = match_guardrails(&guardrails, &terms, &phrases, "Bash", "PreToolUse");
        assert!(
            matched.is_empty(),
            "neither push nor commit rule should fire for pull command — got {matched:?}"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    fn mk_guardrail(triple_id: i64, subject: &str, predicate: &str, object: &str) -> Guardrail {
        Guardrail {
            triple_id,
            subject: subject.to_string(),
            predicate: predicate.to_string(),
            object: object.to_string(),
            confidence: 0.9,
            source_file: "CLAUDE.md".to_string(),
            file_path: "CLAUDE.md".to_string(),
            layer: Some(1),
            line_start: Some(42),
            expires_at: None,
            noenrich: false,
            intent: None,

            tier: None,

            source_label: None,
        }
    }

    #[test]
    fn format_context_emits_full_form_for_unseen_rules() {
        let matched = vec![(mk_guardrail(1, "git", "never", "force-push to main"), 95u8)];
        let seen: std::collections::HashSet<i64> = std::collections::HashSet::new();
        let ctx = format_context(&matched, &seen);
        // Full form carries the source trace.
        assert!(
            ctx.contains("CLAUDE.md:42"),
            "full form should cite source: {ctx:?}"
        );
        assert!(
            ctx.contains("layer-1"),
            "full form should cite layer: {ctx:?}"
        );
        assert!(
            !ctx.contains("still:"),
            "first injection should NOT use compact prefix"
        );
    }

    #[test]
    fn format_context_emits_compact_form_for_seen_rules() {
        let matched = vec![(mk_guardrail(7, "git", "never", "force-push to main"), 95u8)];
        let seen: std::collections::HashSet<i64> = [7i64].iter().copied().collect();
        let ctx = format_context(&matched, &seen);
        // Compact form drops source/layer trace; uses "still:" prefix.
        assert!(
            ctx.contains("still:"),
            "repeat injection should use compact prefix"
        );
        assert!(
            !ctx.contains("CLAUDE.md:42"),
            "compact form should NOT re-cite source"
        );
        assert!(
            !ctx.contains("layer-1"),
            "compact form should NOT re-cite layer"
        );
        // Compact form is shorter — the whole point.
        let unseen_ctx = format_context(&matched, &std::collections::HashSet::new());
        assert!(
            ctx.len() < unseen_ctx.len(),
            "compact form should be shorter than full form ({} vs {})",
            ctx.len(),
            unseen_ctx.len(),
        );
    }

    #[test]
    fn format_context_mixes_full_and_compact_per_rule() {
        // Two rules, only one already seen — output should have one full
        // line and one compact line.
        let matched = vec![
            (
                mk_guardrail(1, "alembic", "must_not", "hand-write migrations"),
                90u8,
            ),
            (mk_guardrail(2, "git", "never", "force-push to main"), 95u8),
        ];
        let seen: std::collections::HashSet<i64> = [1i64].iter().copied().collect();
        let ctx = format_context(&matched, &seen);
        // alembic is seen → compact; git is fresh → full.
        assert!(ctx.contains("- still: alembic must_not hand-write migrations"));
        assert!(ctx.contains("git never: force-push to main"));
        assert!(ctx.contains("[CLAUDE.md:42 layer-1]"));
    }

    // ── Tier-provenance acceptance criteria (AC9, AC10, AC11, AC1) ─────────

    /// Helper: guardrail with an explicit tier.
    fn mk_tiered(
        triple_id: i64,
        subject: &str,
        predicate: &str,
        object: &str,
        tier: crate::extends::Tier,
        source_label: &str,
    ) -> Guardrail {
        Guardrail {
            triple_id,
            subject: subject.to_string(),
            predicate: predicate.to_string(),
            object: object.to_string(),
            confidence: 0.9,
            source_file: source_label.to_string(),
            file_path: source_label.to_string(),
            layer: Some(1),
            line_start: Some(1),
            expires_at: None,
            noenrich: false,
            intent: Some(crate::intent::RuleIntent {
                action: crate::intent::Action::General,
                timing: crate::intent::Timing::ToolCall,
                tools: vec!["*".to_string()],
                allow_inverse: false,
                enriched_by: "taxonomy".to_string(),
                severity: crate::intent::Severity::Block,
            }),
            tier: Some(tier),
            source_label: Some(source_label.to_string()),
        }
    }

    /// Helper: local (Peer-tier) guardrail — no tier, no source_label.
    fn mk_local(triple_id: i64, subject: &str, predicate: &str, object: &str) -> Guardrail {
        Guardrail {
            triple_id,
            subject: subject.to_string(),
            predicate: predicate.to_string(),
            object: object.to_string(),
            confidence: 0.9,
            source_file: "CLAUDE.md".to_string(),
            file_path: "CLAUDE.md".to_string(),
            layer: Some(1),
            line_start: Some(1),
            expires_at: None,
            noenrich: false,
            intent: Some(crate::intent::RuleIntent {
                action: crate::intent::Action::General,
                timing: crate::intent::Timing::ToolCall,
                tools: vec!["*".to_string()],
                allow_inverse: false,
                enriched_by: "taxonomy".to_string(),
                severity: crate::intent::Severity::Block,
            }),
            tier: None,
            source_label: None,
        }
    }

    #[test]
    fn higher_scoring_advisory_cannot_suppress_a_block() {
        use crate::intent::{classify_rule_with_subject, Severity};

        let mut prohibition = mk_local(1, "Cargo", "never", "execute cargo");
        prohibition.intent = Some(classify_rule_with_subject(
            "never",
            "execute cargo",
            Some("Cargo"),
        ));
        let mut advisory = mk_local(2, "Cargo", "always", "run cargo clean");
        advisory.intent = Some(classify_rule_with_subject(
            "always",
            "run cargo clean",
            Some("Cargo"),
        ));
        let input = serde_json::json!({"command": "cargo clean"});
        let terms = extract_terms("Bash", &input);
        let phrases = extract_command_phrases("Bash", &input);

        // Cover classified rules and the predicate fallback used by legacy rows.
        for intent in [prohibition.intent.clone(), None] {
            prohibition.intent = intent;
            let matched = match_guardrails(
                &[prohibition.clone(), advisory.clone()],
                &terms,
                &phrases,
                "Bash",
                "PreToolUse",
            );
            assert_eq!(matched.len(), 2, "both applicable rules must survive");
            assert_eq!(crate::hooks::highest_severity(&matched), Severity::Block);
        }
    }

    #[test]
    fn relevance_filter_respects_severity_overrides() {
        use crate::intent::Severity;

        let mut low = mk_local(1, "Cargo", "always", "execute cargo");
        let mut high = mk_local(2, "Cargo", "always", "run cargo clean");
        high.intent.as_mut().unwrap().severity = Severity::Warn;
        let terms = vec!["cargo".to_string(), "clean".to_string()];
        let phrases = vec!["cargo clean".to_string()];

        // A promoted advisory must block even though its predicate is softer.
        let matched = match_guardrails(
            &[low.clone(), high.clone()],
            &terms,
            &phrases,
            "Bash",
            "PreToolUse",
        );
        assert!(matched.iter().any(|(g, _)| g.triple_id == 1));
        assert_eq!(crate::hooks::highest_severity(&matched), Severity::Block);

        // A demoted prohibition remains an advisory and may be condensed.
        low.predicate = "never".to_string();
        low.intent.as_mut().unwrap().severity = Severity::Inform;
        let matched = match_guardrails(&[low, high], &terms, &phrases, "Bash", "PreToolUse");
        assert_eq!(matched.len(), 1);
        assert_eq!(crate::hooks::highest_severity(&matched), Severity::Warn);
    }

    /// AC9 — strict tier: upstream rule is not shadowed by a same-subject
    /// local rule.
    ///
    /// The test constructs a scenario where the local rule scores higher than
    /// the strict upstream rule.  Without tier-aware filtering the score-based
    /// suppress logic would drop the strict rule.  With AC9 enforcement it
    /// must survive.
    #[test]
    fn ac9_strict_upstream_not_shadowed_by_local() {
        use crate::extends::Tier;

        // Local rule: high-overlap object ("force-push to main" scores 3
        // against ["git", "push", "main"]).
        let local = mk_local(1, "Git", "never", "force-push to main");
        // Upstream strict rule: lower-overlap object ("review PR before
        // merging" scores 0 against those terms).  Normally the score
        // filter would drop this, but AC9 says strict rules survive.
        let upstream_strict = mk_tiered(
            2,
            "Git",
            "requires",
            "review PR before merging",
            Tier::Strict,
            "https://example.com/policy.md",
        );

        let guardrails = vec![local, upstream_strict];
        let terms = vec!["git".to_string(), "push".to_string(), "main".to_string()];
        let phrases = vec!["git push".to_string()];

        let matched = match_guardrails(&guardrails, &terms, &phrases, "Bash", "PreToolUse");

        let ids: Vec<i64> = matched.iter().map(|(g, _)| g.triple_id).collect();

        // Local high-scorer must be present.
        assert!(
            ids.contains(&1),
            "AC9: local rule must fire; got ids={ids:?}"
        );
        // Strict upstream rule must NOT be dropped by the score filter (AC9).
        assert!(
            ids.contains(&2),
            "AC9: strict upstream rule must survive score-filter shadow; got ids={ids:?}"
        );
    }

    /// AC10 — advisory tier: advisory upstream rule appears lower priority
    /// than a local peer rule with the same subject, and is not dropped.
    ///
    /// Score design: local "push without failing tests" scores 2 (push+tests);
    /// advisory "push and tests must pass" has base 2, halved to 1.
    /// top_score = 2; local ranks first; advisory is filter-protected and
    /// must rank second.
    #[test]
    fn ac10_advisory_upstream_deprioritised_vs_local_peer() {
        use crate::extends::Tier;

        // Upstream advisory rule: base score 2 → halved to 1.
        let upstream = mk_tiered(
            1,
            "Cargo",
            "prefers",
            "push and tests must pass",
            Tier::Advisory,
            "https://example.com/policy.md",
        );
        // Local peer rule: score 2 (no halving).
        let local = mk_local(2, "Cargo", "never", "push without failing tests");

        let guardrails = vec![upstream.clone(), local.clone()];
        // "tests" is in both objects; "push" is in both; terms chosen to
        // produce score 2 for both before advisory halving.
        let terms = vec!["cargo".to_string(), "push".to_string(), "tests".to_string()];
        let phrases: Vec<String> = vec![];

        let matched = match_guardrails(&guardrails, &terms, &phrases, "Bash", "PreToolUse");

        // Advisory rule must be present (not absent — just lower priority).
        let advisory_pos = matched.iter().position(|(g, _)| g.triple_id == 1);
        let local_pos = matched.iter().position(|(g, _)| g.triple_id == 2);

        assert!(
            advisory_pos.is_some(),
            "AC10: advisory upstream rule must still appear in output (not dropped)"
        );
        assert!(
            local_pos.is_some(),
            "AC10: local peer rule must appear in output"
        );

        // The advisory rule should sort after the local rule — deprioritisation.
        let ap = advisory_pos.unwrap();
        let lp = local_pos.unwrap();
        assert!(
            ap > lp,
            "AC10: advisory rule (pos={ap}) must rank after local peer rule (pos={lp})"
        );
    }

    /// AC11 sub-case A — override tier: upstream rule whose SPO exactly matches
    /// a local rule is dropped.
    #[test]
    fn ac11a_override_upstream_dropped_when_spo_matches_local() {
        use crate::extends::Tier;

        // Upstream override rule: (Git, never, force-push to main).
        let upstream = mk_tiered(
            1,
            "Git",
            "never",
            "force-push to main",
            Tier::Override,
            "https://example.com/policy.md",
        );
        // Local rule with EXACTLY the same SPO.
        let local = mk_local(2, "Git", "never", "force-push to main");

        let guardrails = vec![upstream, local];
        let terms = vec!["git".to_string(), "push".to_string(), "main".to_string()];
        let phrases = vec!["git push".to_string()];

        let matched = match_guardrails(&guardrails, &terms, &phrases, "Bash", "PreToolUse");

        let ids: Vec<i64> = matched.iter().map(|(g, _)| g.triple_id).collect();

        // Upstream override rule must be DROPPED.
        assert!(
            !ids.contains(&1),
            "AC11A: upstream override rule matching local SPO must be dropped; ids={ids:?}"
        );
        // Local rule is still surfaced.
        assert!(
            ids.contains(&2),
            "AC11A: local rule must still be surfaced; ids={ids:?}"
        );
    }

    /// AC11 sub-case B — override tier: upstream rule whose SPO does NOT match
    /// any local rule is retained.
    #[test]
    fn ac11b_override_upstream_retained_when_no_local_spo_match() {
        use crate::extends::Tier;

        // Upstream override rule: (Git, never, force-push to main).
        let upstream = mk_tiered(
            1,
            "Git",
            "never",
            "force-push to main",
            Tier::Override,
            "https://example.com/policy.md",
        );
        // Local rule with DIFFERENT SPO — no match, so upstream should be retained.
        let local = mk_local(2, "Git", "requires", "signed commits");

        let guardrails = vec![upstream, local];
        let terms = vec!["git".to_string(), "push".to_string(), "main".to_string()];
        let phrases = vec!["git push".to_string()];

        let matched = match_guardrails(&guardrails, &terms, &phrases, "Bash", "PreToolUse");

        let ids: Vec<i64> = matched.iter().map(|(g, _)| g.triple_id).collect();

        // Upstream rule retained — no local rule has the same SPO.
        assert!(
            ids.contains(&1),
            "AC11B: upstream override rule with no local SPO match must be retained; ids={ids:?}"
        );
    }

    /// AC11 sub-case C — override tier with no upstream rule to drop is a no-op.
    /// Local-only rules are unaffected even when the local SPO appears nowhere
    /// upstream.  No error, no warning, no spurious drop.
    #[test]
    fn ac11c_override_no_upstream_to_drop_is_noop() {
        // Only local rules — no upstream override rules present.
        let local1 = mk_local(1, "Cargo", "never", "push without tests");
        let local2 = mk_local(2, "Git", "requires", "signed commits");

        let guardrails = vec![local1, local2];
        let terms = vec!["cargo".to_string(), "push".to_string()];
        let phrases: Vec<String> = vec![];

        let matched = match_guardrails(&guardrails, &terms, &phrases, "Bash", "PreToolUse");

        // Both local rules should match; nothing is spuriously dropped.
        assert!(
            matched.iter().any(|(g, _)| g.triple_id == 1),
            "AC11C: local rule 1 must still fire"
        );
    }

    /// AC1 (tier-provenance half) — Peer tier (absent) produces no behavioural
    /// change vs today.  Matching with all-Peer guardrails must behave
    /// byte-identically to the pre-slice path (regression test).
    #[test]
    fn ac1_peer_tier_absent_produces_no_behaviour_change() {
        // Three local rules, all with tier=None (Peer default).
        let g1 = mk_local(1, "Git", "never", "force-push to main");
        let g2 = mk_local(2, "Cargo", "always", "run tests before push");
        let g3 = mk_local(3, "Alembic", "forbids", "hand-write migrations");

        let guardrails = vec![g1, g2, g3];
        let terms = vec!["git".to_string(), "push".to_string(), "main".to_string()];
        let phrases = vec!["git push".to_string()];

        let matched = match_guardrails(&guardrails, &terms, &phrases, "Bash", "PreToolUse");

        // Git rule matches; nothing is spuriously dropped, deprioritised, or
        // retained due to tier logic.
        let git_matched = matched.iter().any(|(g, _)| g.triple_id == 1);
        assert!(
            git_matched,
            "AC1: local (Peer) git rule must still fire with no tier-provenance changes"
        );

        // Cargo and Alembic rules don't match these terms — behaviour unchanged.
        let cargo_matched = matched.iter().any(|(g, _)| g.triple_id == 2);
        assert!(
            !cargo_matched,
            "AC1: cargo rule should not fire on git push terms"
        );
    }

    /// AC9 regression: strict upstream rule with a score below the top score
    /// is NOT suppressed by the low-relevance filter.
    #[test]
    fn ac9_strict_not_suppressed_by_score_filter() {
        use crate::extends::Tier;

        // High-scoring local rule.
        let local = mk_local(1, "Git", "never", "force-push to main branch");
        // Strict upstream rule with same subject but lower-scoring object text.
        let upstream_strict = mk_tiered(
            2,
            "Git",
            "requires",
            "PR review",
            Tier::Strict,
            "https://example.com/p.md",
        );

        let guardrails = vec![local, upstream_strict];
        // Terms chosen so the local rule scores highly (4 overlapping words)
        // and the strict rule scores lower (1 word overlap on "git").
        let terms = vec![
            "git".to_string(),
            "push".to_string(),
            "main".to_string(),
            "branch".to_string(),
        ];
        let phrases = vec!["git push".to_string()];

        let matched = match_guardrails(&guardrails, &terms, &phrases, "Bash", "PreToolUse");

        let ids: Vec<i64> = matched.iter().map(|(g, _)| g.triple_id).collect();

        // Local high-scorer should be present.
        assert!(ids.contains(&1), "local high-score rule must fire: {ids:?}");
        // Strict upstream must NOT be suppressed by the score filter (AC9).
        assert!(
            ids.contains(&2),
            "AC9 strict upstream must survive score filter: {ids:?}"
        );
    }
}
