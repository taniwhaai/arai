use crate::config::Config;
use crate::intent::Severity;
use crate::store::{Guardrail, Store};
use crate::{audit, compliance, config, guardrails, prompt_collector, session, store, style};
use serde_json::Value;
use std::io::Read;

/// Hard cap on the size of a hook payload from stdin.  Real Claude Code hook
/// invocations are well under 100 KB; 1 MiB is generous.  Without a cap, a
/// malicious or runaway tool that pipes gigabytes into our hook handler
/// would OOM the binary on the hot path.
const MAX_HOOK_INPUT_BYTES: u64 = 1024 * 1024;

/// Environment variable that, when set to `off` or `0`, forces Arai into
/// advise-only mode — even `Block`-severity rules fall back to
/// `permissionDecision: "allow"` with the rule attached as context.  Useful
/// when rolling Arai out incrementally: ingest rules, measure compliance for
/// a week, then flip deny mode on once you trust the rule set.
const DENY_MODE_ENV: &str = "ARAI_DENY_MODE";

/// Hard kill switch: `ARAI_DISABLED` short-circuits the hook entirely.
/// Different from `ARAI_DENY_MODE=off` (which still injects rules as
/// advisories) — `ARAI_DISABLED` is the "Arai is causing a problem,
/// turn it OFF right now" emergency lever.  We still write a single
/// `bypassed` audit entry so post-hoc inspection can tell "no rules fired"
/// from "Arai was disabled".
const DISABLED_ENV: &str = "ARAI_DISABLED";

pub(crate) fn deny_mode_enabled() -> bool {
    match std::env::var(DENY_MODE_ENV) {
        Ok(v) => {
            let v = v.to_lowercase();
            v != "off" && v != "0" && v != "false" && v != "no"
        }
        Err(_) => true,
    }
}

pub(crate) fn is_disabled_via_env() -> bool {
    match std::env::var(DISABLED_ENV) {
        Ok(v) => {
            let v = v.to_lowercase();
            matches!(v.as_str(), "1" | "true" | "on" | "yes")
        }
        Err(_) => false,
    }
}

/// Supported coding agent hosts that can invoke Arai's hook handler.
/// Detection is best-effort via environment variables injected by the host
/// (Grok Build sets GROK_* vars; Claude Code sets CLAUDE_* vars).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Host {
    Claude,
    Grok,
    Cursor,
    Copilot,
    Unknown,
}

fn detect_host(hook: &Value) -> Host {
    // Payload evidence only.  Cursor exports CLAUDE_PROJECT_DIR as a
    // compatibility alias and any CLI launched from its terminal inherits
    // CURSOR_VERSION, so the environment cannot tell Cursor apart from
    // Claude Code, Codex or Grok running inside Cursor.  Getting this wrong
    // is fail-open: a Cursor-shaped deny is invisible to Claude Code.
    // Copilot's CLI can also inherit CLAUDE_PROJECT_DIR, and its camelCase
    // payload has no event name, so the Copilot marker is checked before
    // the Claude environment.
    if crate::cursor::is_cursor_payload(hook) {
        return Host::Cursor;
    }
    if crate::copilot::is_copilot_payload(hook) {
        return Host::Copilot;
    }
    // Grok Build injects these on hook invocations.
    if std::env::var("GROK_HOOK_EVENT").is_ok() || std::env::var("GROK_SESSION_ID").is_ok() {
        return Host::Grok;
    }
    // Claude Code compatibility / native path.
    if std::env::var("CLAUDE_PROJECT_DIR").is_ok()
        || hook.get("hook_event_name").is_some()
        || hook.get("hookEventName").is_some()
        || std::env::var("CLAUDE_PLUGIN_ROOT").is_ok()
    {
        return Host::Claude;
    }
    Host::Unknown
}

/// Allow-list for hook event names that are safe to propagate from the
/// inner JSON to the outer fail-closed gate's `event_hint`.  Any other
/// string (typo, spoofed input, future-event-we-don't-know-yet) leaves
/// `event_hint` at its safe `"PreToolUse"` default so a downstream error
/// still fails closed instead of being silently treated as a non-deny
/// event.  Returns `Some(canonical_str)` for recognised events so the
/// caller stores the static literal rather than a heap copy of the JSON.
///
/// Grok Build 1.0+ delivers native events in **snake_case**
/// (`pre_tool_use`) while Claude Code and Arai's internal matcher use
/// **PascalCase** (`PreToolUse`).  Both spellings map to the same
/// canonical form.  Without this, live Grok payloads match zero rules
/// (timing gate compares against `"PreToolUse"`) and the hook exits 0
/// with empty stdout — fail-open.  Diagnosed on 2026-08-10 via a wrapper
/// that logged stdin from a real `grok -p` session (#173).
fn known_hook_event(event: &str) -> Option<&'static str> {
    match event {
        // Claude Code / Arai-internal (PascalCase)
        "PreToolUse" => Some("PreToolUse"),
        "PostToolUse" => Some("PostToolUse"),
        "UserPromptSubmit" => Some("UserPromptSubmit"),
        // Grok Build native (snake_case) — live host payload 1.0.0
        "pre_tool_use" => Some("PreToolUse"),
        "post_tool_use" => Some("PostToolUse"),
        "user_prompt_submit" => Some("UserPromptSubmit"),
        // Observability-only events that keep Arai's rule set in sync with
        // disk and context.  Handled in `handle_stdin_impl` before the
        // match pipeline — they never produce a `permissionDecision`.
        "FileChanged" | "file_changed" => Some("FileChanged"),
        "InstructionsLoaded" | "instructions_loaded" => Some("InstructionsLoaded"),
        "CwdChanged" | "cwd_changed" => Some("CwdChanged"),
        "PostToolBatch" | "post_tool_batch" => Some("PostToolBatch"),
        // PermissionDenied is decision-bearing (can return retry: true)
        // but isn't a tool-call event; handled in its own dispatch
        // branch alongside the observability events.
        "PermissionDenied" | "permission_denied" => Some("PermissionDenied"),
        // Additional Grok-native passive events (recognised, no matching)
        "session_start" | "SessionStart" => Some("SessionStart"),
        "session_end" | "SessionEnd" => Some("SessionEnd"),
        "post_tool_use_failure" | "PostToolUseFailure" => Some("PostToolUseFailure"),
        "stop" | "Stop" => Some("Stop"),
        "stop_failure" | "StopFailure" => Some("StopFailure"),
        "notification" | "Notification" => Some("Notification"),
        "subagent_start" | "SubagentStart" => Some("SubagentStart"),
        "subagent_stop" | "SubagentStop" => Some("SubagentStop"),
        "pre_compact" | "PreCompact" => Some("PreCompact"),
        "post_compact" | "PostCompact" => Some("PostCompact"),
        _ => None,
    }
}

/// Canonical event name for matching and response emission.
/// Unknown/unrecognised names fall back to `"PreToolUse"` so a typo in a
/// fail-closed payload still denies rather than fail-opens.
fn canonical_hook_event(raw: &str) -> &'static str {
    known_hook_event(raw).unwrap_or("PreToolUse")
}

/// Use the same host translation and event defaults as matching, without IO.
pub(crate) fn replay_event(hook: &Value) -> &'static str {
    let mut canonical = hook.clone();
    crate::cursor::canonicalize(&mut canonical);
    crate::copilot::canonicalize(&mut canonical);
    canonical_hook_event(
        hook_field_str(&canonical, "hook_event_name", "hookEventName").unwrap_or("PreToolUse"),
    )
}

/// Does this absolute path look like an AI-coding-assistant instruction
/// file Arai cares about?  Used by the FileChanged / InstructionsLoaded
/// handlers to decide whether to trigger a background rescan.  Kept
/// permissive: a false positive (rescan when we didn't strictly need to)
/// costs a few ms of background CPU; a false negative leaves Arai with a
/// stale rule set, which is the bug we're fixing.
pub(crate) fn is_instruction_file(path: &str) -> bool {
    crate::source_scope::is_instruction_path(path)
}

/// Is this host-supplied path a real directory we can safely root a
/// background `arai scan` at?  `new_cwd` arrives from the `CwdChanged`
/// hook payload and is handed straight to `Command::current_dir`, so it
/// must be validated before it reaches that filesystem call.  Gating on
/// `is_dir` keeps the "host strings never reach an unguarded filesystem
/// call" invariant true by construction (the same way `valid_session_id`
/// guards the sessions path), and stops a flood of `CwdChanged` events
/// from forking doomed `arai scan` processes at non-existent paths.
pub(crate) fn is_scan_dir(new_cwd: &str) -> bool {
    !new_cwd.is_empty() && std::path::Path::new(new_cwd).is_dir()
}

/// Spawn a detached `arai scan` so the rule set picks up the edited /
/// loaded instruction file (or the new monorepo package after a `cd`)
/// before the next tool call.  Best-effort: any failure (binary not
/// found, fork EAGAIN) is silently dropped — the existing stale rule
/// set is still better than a panic on the hook path.  Both stdout
/// and stderr are nulled so the child's output doesn't leak into
/// Claude Code's hook-stdout-as-context channel.
///
/// `cwd` lets the caller scope the scan to a specific directory (used
/// by the `CwdChanged` handler so the per-project DB at the *new*
/// working directory gets populated, not the hook's launch dir).
/// `None` means "inherit the current process's CWD".
///
/// Concurrent invocations (rapid CLAUDE.md saves; FileChanged plus
/// InstructionsLoaded firing on the same edit; CwdChanged on every
/// tab-toggle in a monorepo) are safe — SQLite serialises writes, so
/// the worst case is a wasted scan, not corruption.  Worth adding a
/// debounce later if telemetry shows it matters.
fn spawn_background_scan(cwd: Option<&str>) {
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => return,
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("scan")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let _ = cmd.spawn();
}

/// Highest severity among the matched rules, if any.
///
/// This is the deny/inject calculus [`match_hook`] uses on PreToolUse.
/// Embedders that consume `HookMatch.matched` must call this rather than
/// reimplementing it — `Block` short-circuits, classified intent wins over
/// the predicate, and a missing intent falls back to
/// [`Severity::from_predicate`] so pre-migration stores still block on
/// `never` rules.
pub fn highest_severity(matched: &[(Guardrail, u8)]) -> Severity {
    let mut highest = Severity::Inform;
    for (g, _) in matched {
        let sev = match g.intent.as_ref() {
            Some(intent) => intent.severity,
            // No classified intent — fall back to predicate-derived severity
            // so pre-migration stores still block on obvious `never` rules.
            None => Severity::from_predicate(&g.predicate),
        };
        if sev == Severity::Block {
            return Severity::Block;
        }
        if sev == Severity::Warn && highest == Severity::Inform {
            highest = Severity::Warn;
        }
    }
    highest
}

/// Policy outcome only; transport and production effects belong to the caller.
pub(crate) fn effective_disposition(result: &HookMatch) -> Option<&'static str> {
    if result.event != "PreToolUse" {
        return None;
    }
    Some(
        if is_disabled_via_env() || result.skipped || result.matched.is_empty() {
            "allow"
        } else if deny_mode_enabled() && highest_severity(&result.matched) == Severity::Block {
            "deny"
        } else {
            "advise"
        },
    )
}

/// Result of matching a hook payload against the current guardrail set.
/// Pure — no audit write, no telemetry, no stdout.
pub struct HookMatch {
    pub event: String,
    pub tool_name: String,
    pub session_id: String,
    pub terms: Vec<String>,
    pub matched: Vec<(Guardrail, u8)>,
    /// True if the tool is in the skip list — matching was bypassed entirely.
    pub skipped: bool,
    /// True if the caller should emit the UserPromptSubmit summary instead of
    /// a match response.
    pub is_prompt_summary: bool,
    /// Domain rules for the UserPromptSubmit summary (populated only when
    /// `is_prompt_summary` is true).
    pub domain_rules: Vec<Guardrail>,
}

/// Read a hook payload field that may arrive under either its snake_case
/// name (Claude Code protocol, and Grok's Claude-compat layer) or its
/// camelCase name (Grok Build native hooks per docs.x.ai — `hookEventName`,
/// `toolName`, `toolInput`, `sessionId`).  snake_case wins when both are
/// present so the Claude path is byte-for-byte unchanged.
fn hook_field<'a>(hook: &'a Value, snake: &str, camel: &str) -> Option<&'a Value> {
    hook.get(snake).or_else(|| hook.get(camel))
}

fn hook_field_str<'a>(hook: &'a Value, snake: &str, camel: &str) -> Option<&'a str> {
    hook_field(hook, snake, camel).and_then(|v| v.as_str())
}

/// Validate the decision-bearing envelope before any no-rule or skip-tool
/// fast path. Syntactically valid JSON such as `null` is not a valid tool
/// invocation. Unknown/MCP tools remain extensible: their input need only
/// be an object; we validate specific fields only for known tool schemas.
fn validate_hook_input(hook: &Value) -> Result<(), String> {
    if !hook.is_object() {
        return Err("Hook payload must be a JSON object".into());
    }
    let event = match hook_field(hook, "hook_event_name", "hookEventName") {
        Some(value) => value.as_str().ok_or("Hook event name must be a string")?,
        None => "PreToolUse",
    };
    if canonical_hook_event(event) != "PreToolUse" {
        return Ok(());
    }
    let raw_tool = hook_field_str(hook, "tool_name", "toolName")
        .filter(|name| !name.trim().is_empty() && !name.chars().any(char::is_control))
        .ok_or("PreToolUse requires a nonempty tool_name string")?;
    let input = hook_field(hook, "tool_input", "toolInput")
        .filter(|value| value.is_object())
        .ok_or("PreToolUse requires a tool_input object")?;
    // Monitor carries either a `command` string (runs a shell command, so
    // Bash policy applies) or a `ws` object (a WebSocket watch, which
    // executes nothing).  Exactly one must be present and well-formed, or we
    // cannot tell which scope to enforce and must not guess.
    if raw_tool.eq_ignore_ascii_case("Monitor") {
        let command = guardrails::monitor_field(input, "command");
        let ws = guardrails::monitor_field(input, "ws");
        if command.is_some() == ws.is_some()
            || command.is_some_and(|v| !v.is_string())
            || ws.is_some_and(|v| !v.is_object() || !v.get("url").is_some_and(Value::is_string))
        {
            return Err(
                "Monitor requires a command string or a ws object with a url string".into(),
            );
        }
    }
    let tool = guardrails::normalize_tool_name_for_input(raw_tool, input);
    if tool == "Bash" || crate::codex::is_patch_tool(raw_tool, input) {
        input
            .get("command")
            .and_then(Value::as_str)
            .filter(|command| !command.contains('\0'))
            .ok_or("Command tools require a command string without NUL bytes")?;
    } else if matches!(tool, "Edit" | "Write" | "MultiEdit" | "NotebookEdit") {
        let path = if tool == "NotebookEdit" {
            input
                .get("notebook_path")
                .or_else(|| input.get("file_path"))
        } else {
            input.get("file_path")
        };
        path.and_then(Value::as_str)
            .filter(|path| !path.trim().is_empty() && !path.contains('\0'))
            .ok_or("File tools require a nonempty path string without NUL bytes")?;
    }
    Ok(())
}

/// Apply the full match pipeline to a parsed hook payload.
///
/// Mirrors the behaviour of `handle_stdin` without performing any IO:
/// caller owns stdout, audit log, and telemetry.  Used by the hook handler
/// *and* by the `arai test` scenario runner — both paths see the same
/// matching logic so scenarios stay faithful to production.
pub fn match_hook(hook: &Value, cfg: &Config, db: &Store) -> Result<HookMatch, String> {
    // Host payload translation is part of matching, not of the stdio
    // handler, so `arai test` scenarios and library embedders see exactly
    // what the live hook sees.  Only Cursor-shaped input pays for the clone.
    let canonical: Value;
    let hook =
        if crate::cursor::needs_canonicalize(hook) || crate::copilot::needs_canonicalize(hook) {
            let mut rewritten = hook.clone();
            crate::cursor::canonicalize(&mut rewritten);
            crate::copilot::canonicalize(&mut rewritten);
            canonical = rewritten;
            &canonical
        } else {
            hook
        };
    validate_hook_input(hook)?;
    // Canonicalise before any timing/response comparison.  Grok Build
    // sends snake_case (`pre_tool_use`); the matcher and deny path are
    // keyed on PascalCase (`PreToolUse`).
    let event = canonical_hook_event(
        hook_field_str(hook, "hook_event_name", "hookEventName").unwrap_or("PreToolUse"),
    )
    .to_string();
    let raw_tool_name = hook_field_str(hook, "tool_name", "toolName").unwrap_or("");
    let tool_name = guardrails::normalize_tool_name_for_input(
        raw_tool_name,
        hook_field(hook, "tool_input", "toolInput").unwrap_or(&Value::Null),
    )
    .to_string();
    // Sanitize session_id at the boundary — anything that wouldn't survive
    // path-traversal validation is treated as no-session (session features
    // silently disable, the rest of the hook still works).  See
    // `session::valid_session_id` for the accepted shape.
    let session_id = hook_field_str(hook, "session_id", "sessionId")
        .filter(|s| session::valid_session_id(s))
        .unwrap_or("")
        .to_string();

    let mut out = HookMatch {
        event: event.clone(),
        tool_name: tool_name.clone(),
        session_id: session_id.clone(),
        terms: Vec::new(),
        matched: Vec::new(),
        skipped: false,
        is_prompt_summary: false,
        domain_rules: Vec::new(),
    };

    // Fast exit for tools that never need guardrails
    if !tool_name.is_empty() && guardrails::should_skip_tool(&tool_name) {
        out.skipped = true;
        return Ok(out);
    }

    let tool_input = hook_field(hook, "tool_input", "toolInput")
        .cloned()
        .unwrap_or(Value::Object(serde_json::Map::new()));

    // Codex sends a whole patch as tool_input.command, including additions,
    // edits, moves and deletions. Match each file action separately so a
    // Write-only prohibition cannot be lost behind the apply_patch -> Edit
    // alias or another file's higher-scored advisory match.
    if crate::codex::is_patch_tool(raw_tool_name, &tool_input) {
        for action in crate::codex::file_actions(&tool_input)? {
            let mut file_hook = hook.clone();
            file_hook["tool_name"] = Value::String(action.tool.into());
            file_hook["tool_input"] = action.input;
            let file_match = match_hook(&file_hook, cfg, db)?;
            out.terms.extend(file_match.terms);
            for (guard, score) in file_match.matched {
                if let Some((_, previous_score)) = out
                    .matched
                    .iter_mut()
                    .find(|(previous, _)| previous.triple_id == guard.triple_id)
                {
                    *previous_score = (*previous_score).max(score);
                } else {
                    out.matched.push((guard, score));
                }
            }
        }
        out.terms.sort();
        out.terms.dedup();
        out.matched.sort_by_key(|entry| std::cmp::Reverse(entry.1));
        return Ok(out);
    }

    // Self-exemption: `arai` CLI commands (`arai why`, `arai severity`, `arai
    // add`, `arai status`, …) are diagnostic / rule-management.  They read or
    // mutate the rule set itself and shouldn't be blocked by it.  Issue #86:
    // `arai why "git status"` was being denied by the very rule it was being
    // asked to explain, and `arai severity "git push" block` was being denied
    // when the user tried to pin a rule's severity.  Treat any Bash command
    // that is a standalone literal invocation of `arai` as a skip. Shell
    // chains, substitutions and redirections must still be checked.
    if tool_name == "Bash" && is_arai_self_command(&tool_input) {
        out.skipped = true;
        return Ok(out);
    }

    let mut terms = guardrails::extract_terms(&tool_name, &tool_input);

    // PostToolUse: sniff results but don't mutate session state here (that's a
    // side effect the hook handler owns, not the scenario runner)
    if event == "PostToolUse" {
        sniff_hook_response(hook, &mut terms);
        terms.sort();
        terms.dedup();
    }

    // File names can carry no lexical terms (for example x.py), but their
    // scanned siblings can still identify the domain that owns the file.
    enrich_hook_terms_from_graph(&mut terms, &tool_name, &tool_input, hook, cfg, db);

    let is_timing_event = event == "UserPromptSubmit";
    let action = crate::rule_target::ToolAction::new(
        &tool_name,
        &tool_input,
        hook.get("cwd").and_then(Value::as_str),
        &cfg.project_root.to_string_lossy(),
    );
    // `rm -rf x` and `.env` have no terms, but rules can name them.
    if terms.is_empty() && !is_timing_event && !action.names_something() {
        return Ok(out);
    }

    out.terms = terms.clone();

    let all_guardrails = rules_in_scope(hook, cfg, db)?;

    // UserPromptSubmit: brief summary of active domain guardrails
    if event == "UserPromptSubmit" {
        let domain_rules: Vec<Guardrail> = all_guardrails
            .iter()
            .filter(|g| {
                g.intent
                    .as_ref()
                    .map(|i| i.timing == crate::intent::Timing::ToolCall)
                    .unwrap_or(false)
            })
            .cloned()
            .collect();
        out.is_prompt_summary = true;
        out.domain_rules = domain_rules;
        return Ok(out);
    }

    let command_phrases = guardrails::extract_command_phrases(&tool_name, &tool_input);
    let matched = guardrails::match_guardrails_for_action(
        &all_guardrails,
        &terms,
        &command_phrases,
        Some(&action),
        &tool_name,
        &event,
    );

    // Filter out rules whose prerequisites have already been met
    let matched: Vec<_> = if !session_id.is_empty() && event == "PreToolUse" {
        matched
            .into_iter()
            .filter(|(g, _)| {
                let prereqs = session::extract_prerequisite(&g.object);
                if prereqs.is_empty() {
                    true
                } else {
                    !session::prerequisite_met(&cfg.arai_base_dir, &session_id, &prereqs)
                }
            })
            .collect()
    } else {
        matched
    };

    out.matched = matched;
    Ok(out)
}

/// Active rules whose instruction file covers what `hook` works on.
pub(crate) fn rules_in_scope(
    hook: &Value,
    cfg: &Config,
    db: &Store,
) -> Result<Vec<Guardrail>, String> {
    let scopes = db.source_scopes().map_err(|e| e.to_string())?;
    let mut rules = db.load_guardrails().map_err(|e| e.to_string())?;
    rules.retain(|guard| {
        scopes
            .get(&guard.file_path)
            .is_none_or(|scope| scope.matches(&guard.file_path, cfg, hook))
    });
    Ok(rules)
}

/// Code scans store native absolute directory paths. Resolve only the lookup
/// path here, preserving the original tool input for matching and audit text.
fn enrich_hook_terms_from_graph(
    terms: &mut Vec<String>,
    tool_name: &str,
    input: &Value,
    hook: &Value,
    cfg: &Config,
    db: &Store,
) {
    use std::path::{Component, Path, PathBuf};

    if !matches!(tool_name, "Edit" | "Write" | "MultiEdit" | "NotebookEdit") {
        return;
    }
    let path = if tool_name == "NotebookEdit" {
        input
            .get("notebook_path")
            .or_else(|| input.get("file_path"))
    } else {
        input.get("file_path")
    };
    let Some(path) = path.and_then(Value::as_str) else {
        return;
    };
    let cwd = hook
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|cwd| !cwd.chars().any(char::is_control))
        .map(Path::new)
        .filter(|cwd| cwd.is_absolute() && cwd.is_dir())
        .unwrap_or(&cfg.project_root);
    let resolved = cwd.join(path);
    // Rebuilding from components uses native Windows separators; it also
    // removes lexical '.'/'..' segments before the exact DB directory lookup.
    let mut native = PathBuf::new();
    for component in resolved.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                native.pop();
            }
            other => native.push(other.as_os_str()),
        }
    }
    let lookup = serde_json::json!({"file_path": native.to_string_lossy()});
    guardrails::enrich_terms_from_graph(terms, tool_name, &lookup, db);
}

// Claude Code and Codex use tool_response (which can be structured JSON),
// Cursor uses tool_output (a JSON-stringified result), and older hosts use
// tool_result/toolResult.  Only derive matching terms here.
fn sniff_hook_response(hook: &Value, terms: &mut Vec<String>) {
    if let Some(result) = hook_field(hook, "tool_result", "toolResult")
        .or_else(|| hook.get("tool_response"))
        .or_else(|| hook.get("tool_output"))
    {
        match result {
            Value::String(text) => guardrails::sniff_content_for_tools(text, terms),
            Value::Null => {}
            other => guardrails::sniff_content_for_tools(&other.to_string(), terms),
        }
    }
}

fn observed_terms(raw_tool_name: &str, tool_input: &Value) -> Result<Vec<String>, String> {
    if crate::codex::is_patch_tool(raw_tool_name, tool_input) {
        let mut terms = Vec::new();
        for action in crate::codex::file_actions(tool_input)? {
            terms.extend(guardrails::extract_terms(action.tool, &action.input));
        }
        Ok(terms)
    } else {
        Ok(guardrails::extract_terms(
            guardrails::normalize_tool_name_for_input(raw_tool_name, tool_input),
            tool_input,
        ))
    }
}

/// Events `handle_stdin_impl` acts on.  Everything else recognised by
/// [`known_hook_event`] is a passive lifecycle notification that exits
/// before config or the store is touched.
const ACTIVE_EVENTS: &[&str] = &[
    "PreToolUse",
    "PostToolUse",
    "UserPromptSubmit",
    "FileChanged",
    "InstructionsLoaded",
    "CwdChanged",
    "PermissionDenied",
    "PostToolBatch",
    "SessionStart",
];

/// Fallback deny reason when no matched rule supplies one.
const DENY_FALLBACK: &str = "Arai: a rule blocked this action.";

/// Deny reason on the fail-closed error path.  The triggering error is
/// appended so an unrecognised host payload shape can be reported rather
/// than presenting as a silent hook crash.
const INTERNAL_ERROR_DENY: &str = "Arai: internal error while evaluating this action; blocking it";

/// The only writer to stdout on the hook path.  Owned by [`handle_stdin`]
/// and lent to the implementation so the process-level decisions (Cursor's
/// mandatory allow, exit code) are made from what was actually emitted
/// rather than from shared state.
#[derive(Default)]
struct Emitter {
    emitted: bool,
}

impl Emitter {
    fn emit(&mut self, response: &Value) -> Result<(), String> {
        println!(
            "{}",
            serde_json::to_string(response).map_err(|e| e.to_string())?
        );
        self.emitted = true;
        Ok(())
    }
}

/// PreToolUse decision envelope in the calling host's shape.  Every
/// deny/allow the hook writes, including the fail-closed error path, goes
/// through here so adding a host is one arm, not three.
fn decision_for(host: Host, allow: bool, reason: Option<&str>, context: &str) -> Value {
    match host {
        Host::Grok => emit_grok_decision(allow, reason, context),
        Host::Cursor => {
            if allow {
                crate::cursor::allow()
            } else {
                crate::cursor::deny(reason.unwrap_or(DENY_FALLBACK), context)
            }
        }
        // An explicit allow suppresses Copilot's own permission prompt, so
        // the allow arm stays empty. Deny carries the rule quote in
        // `permissionDecisionReason` and nothing else.
        Host::Copilot => {
            if allow {
                if context.is_empty() {
                    serde_json::json!({})
                } else {
                    crate::copilot::additional_context(context)
                }
            } else {
                crate::copilot::deny(reason.unwrap_or(DENY_FALLBACK))
            }
        }
        Host::Claude | Host::Unknown => emit_claude_decision(allow, reason, context),
    }
}

/// Has an instruction file been added, removed or modified since the last
/// scan?  Cheap enough for session start: one directory walk plus a
/// metadata call per instruction file, no `arai:extends` resolution and
/// therefore no network.  Errs on the side of "changed": a failed check
/// costs one background scan, a wrong "unchanged" costs enforcement.
fn instruction_files_changed(cfg: &Config, db: &Store) -> bool {
    let last_scan = match db.get_meta("last_scan") {
        Ok(Some(value)) => value.parse::<u64>().ok(),
        _ => None,
    };
    let Some(last_scan) = last_scan else {
        return true;
    };
    let Ok(discovered) = crate::discovery::discover_unresolved(cfg) else {
        return true;
    };
    // A file on disk the store has never seen under any owner is new; a
    // discovery-owned source no longer on disk was deleted.  Externally
    // supplied (Kete) or retained legacy sources are known but not
    // discovery-owned, so they must not count as "new" every session.
    let (Ok(all_known), Ok(discovery_owned)) = (db.list_files(), db.discovered_sources()) else {
        return true;
    };
    let current: std::collections::HashSet<&str> =
        discovered.iter().map(|f| f.path.as_str()).collect();
    if discovered.iter().any(|f| !all_known.contains(&f.path))
        || discovery_owned
            .iter()
            .any(|path| !current.contains(path.as_str()))
    {
        return true;
    }
    // `last_scan` is captured before the scan reads its files and compared
    // inclusively: a save landing in the same second as the scan start, or
    // during a slow enrichment pass, still triggers one refresh.
    discovered.iter().any(|file| {
        std::fs::metadata(&file.path)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|age| age.as_secs() >= last_scan)
            .unwrap_or(true)
    })
}

/// One-line summary of the active domain rules for prompt-time and
/// session-start injection.  `None` when there is nothing to say, so the
/// caller emits no output at all rather than an empty context.
fn prompt_summary(result: &HookMatch) -> Option<String> {
    if result.domain_rules.is_empty() {
        return None;
    }
    let mut subjects: Vec<String> = result
        .domain_rules
        .iter()
        .map(|g| g.subject.clone())
        .collect();
    subjects.sort();
    subjects.dedup();
    Some(format!(
        "Arai: {} active rule(s) for: {}. Rules fire on relevant tool calls.",
        result.domain_rules.len(),
        subjects.join(", ")
    ))
}

/// Pure truth table: map (host, event, deny_outcome) → desired process exit
/// code.  Returns 2 iff all three conditions are met: the invoking host is
/// Grok TUI, the event is PreToolUse, and the match pipeline produced a
/// Block-severity deny.  All other combinations → 0.
///
/// This function has no side effects, performs no I/O, and never calls
/// `process::exit`.  The sole caller, `handle_stdin`, owns process-exit.
fn desired_exit_code(host: Host, event: &str, deny_outcome: bool) -> i32 {
    if host == Host::Grok && event == "PreToolUse" && deny_outcome {
        2
    } else {
        0
    }
}

struct ReadFailure {
    message: String,
    raw: String,
}

enum HookProgress {
    Value(Value),
    NeedMore,
    Oversize,
    Invalid(String),
}

fn read_failure(buf: &[u8], message: impl Into<String>) -> ReadFailure {
    ReadFailure {
        message: message.into(),
        raw: String::from_utf8_lossy(buf).into_owned(),
    }
}

fn hook_input_cap_message() -> String {
    format!("Hook input exceeded {MAX_HOOK_INPUT_BYTES}-byte cap")
}

/// Parse progress for one JSON value. Objects are self-delineated, so the
/// iterator returns the value without reading past it and without requiring
/// EOF. Trailing bytes in the same read are left unparsed.
fn classify_hook_bytes(buf: &[u8]) -> HookProgress {
    let mut stream = serde_json::Deserializer::from_slice(buf).into_iter::<Value>();
    match stream.next() {
        Some(Ok(value)) => {
            if stream.byte_offset() as u64 > MAX_HOOK_INPUT_BYTES {
                HookProgress::Oversize
            } else {
                HookProgress::Value(value)
            }
        }
        Some(Err(err)) if err.is_eof() => HookProgress::NeedMore,
        Some(Err(err)) => HookProgress::Invalid(format!("Invalid hook JSON: {err}")),
        None => HookProgress::NeedMore,
    }
}

/// Read one hook value without waiting for EOF. A complete value is returned
/// as soon as it parses. The cap is the value's own size, not the size of
/// whatever else is still in the pipe.
fn read_hook_value() -> Result<Value, ReadFailure> {
    let mut stdin = std::io::stdin().lock();
    let mut buf: Vec<u8> = Vec::with_capacity(8192);
    let mut chunk = [0u8; 8192];
    loop {
        let n = stdin
            .read(&mut chunk)
            .map_err(|e| read_failure(&buf, format!("Could not read stdin: {e}")))?;
        if n == 0 {
            if buf.is_empty() {
                return Err(read_failure(&buf, "Invalid hook JSON: empty input"));
            }
            return match classify_hook_bytes(&buf) {
                HookProgress::Value(value) => Ok(value),
                HookProgress::NeedMore => Err(read_failure(
                    &buf,
                    "Invalid hook JSON: unexpected end of input",
                )),
                HookProgress::Oversize => Err(read_failure(&buf, hook_input_cap_message())),
                HookProgress::Invalid(message) => Err(read_failure(&buf, message)),
            };
        }
        let room = (MAX_HOOK_INPUT_BYTES as usize)
            .saturating_add(1)
            .saturating_sub(buf.len());
        if room == 0 {
            return Err(read_failure(&buf, hook_input_cap_message()));
        }
        let take = n.min(room);
        buf.extend_from_slice(&chunk[..take]);
        match classify_hook_bytes(&buf) {
            HookProgress::Value(value) => return Ok(value),
            HookProgress::NeedMore => {
                if buf.len() as u64 > MAX_HOOK_INPUT_BYTES {
                    return Err(read_failure(&buf, hook_input_cap_message()));
                }
            }
            HookProgress::Oversize => return Err(read_failure(&buf, hook_input_cap_message())),
            HookProgress::Invalid(message) => return Err(read_failure(&buf, message)),
        }
    }
}

/// Unparseable bytes can still name the host. Cursor's deny shape and
/// Copilot's deny shape are different, and a truncated payload should get
/// the one the bytes asked for.
///
/// `"toolArgs"` alone is not enough. A Claude or Grok tool argument can
/// carry that key, and those hosts' error paths must keep their own deny
/// shape. Claude Code ignores a non-zero hook exit, so labeling that
/// failure as Copilot (exit 2) would fail open.
fn host_from_raw(raw: &str) -> Option<Host> {
    if raw.contains("\"cursor_version\"") {
        Some(Host::Cursor)
    } else if raw_names_copilot(raw) {
        Some(Host::Copilot)
    } else {
        None
    }
}

fn raw_names_copilot(raw: &str) -> bool {
    raw.contains("\"toolArgs\"")
        && ![
            "\"hook_event_name\"",
            "\"hookEventName\"",
            "\"cursor_version\"",
            "\"tool_input\"",
            "\"toolInput\"",
        ]
        .iter()
        .any(|marker| raw.contains(marker))
}

/// Read one hook payload from stdin, run the match pipeline, and emit the
/// hook response on stdout — the side-effectful counterpart of
/// [`match_hook`].  Owns everything the pure path doesn't: the audit write,
/// telemetry, session state, compliance correlation, and the process exit
/// code.  This is what `arai guardrails --match-stdin` (the registered hook
/// command) calls.
pub fn handle_stdin() -> Result<(), String> {
    // Default to PreToolUse so a bad payload (oversize / non-UTF8 / non-JSON)
    // — which we can't parse to know the real event — is treated as a
    // PreToolUse failure and gets the safe-by-default deny response.
    let mut event_hint = String::from("PreToolUse");
    // Until the payload is parsed only the environment can name the host
    // (Grok's own markers); the implementation replaces this with payload
    // evidence as soon as it has any, so a validation failure on a Cursor
    // payload is denied in Cursor's shape.
    let mut host_hint = detect_host(&Value::Null);
    let mut out = Emitter::default();

    let exit_code = match handle_stdin_impl(&mut event_hint, &mut host_hint, &mut out) {
        Ok(code) => {
            // Cursor is registered with `failClosed: true` on preToolUse,
            // and under that flag Cursor treats empty stdout as a failed
            // hook and blocks the call.  Every PreToolUse that produced no
            // decision (skipped tool, no store yet, nothing matched)
            // therefore answers with an explicit allow.
            if code == 0 && host_hint == Host::Cursor && event_hint == "PreToolUse" && !out.emitted
            {
                let _ = out.emit(&crate::cursor::allow());
            }
            code
        }
        Err(e) => {
            // Diagnostics on stderr.
            eprintln!("arai hook error: {e}");
            // Fail-closed on PreToolUse: emit a deny JSON to stdout so the
            // host blocks the tool call.  Without this, an attacker who can
            // induce a hook error (oversize input, malformed JSON, DB lock)
            // would slip past every Block-severity rule.  PostToolUse and
            // UserPromptSubmit tolerate empty stdout — those events don't have
            // a permissionDecision surface and the tool already ran (or is
            // about to be summarized).
            if event_hint == "PreToolUse" {
                let detail: String = e.chars().take(200).collect();
                let reason = format!("{INTERNAL_ERROR_DENY} ({detail}).");
                let _ = out.emit(&decision_for(host_hint, false, Some(&reason), ""));
                // Grok PreToolUse error: fail-closed with exit 2.
                // Copilot preToolUse treats a non-zero exit as deny even when
                // stdout is unusable, so the error path exits 2 as well as
                // writing the deny object. A successful deny stays at exit 0.
                // Claude/Unknown/Cursor: always exit 0 (Claude treats
                // non-zero as "hook broken", defeating the deny above).
                if host_hint == Host::Copilot {
                    2
                } else {
                    desired_exit_code(host_hint, "PreToolUse", true)
                }
            } else {
                0
            }
        }
    };

    // Flush stdout so every byte is visible to the host before we exit.
    use std::io::Write;
    let _ = std::io::stdout().flush();

    // Cursor can finish a PreToolUse hook before draining its stdout pipe.
    // Give the host time to read the decision, especially for parallel calls.
    if host_hint == Host::Cursor && event_hint == "PreToolUse" && out.emitted {
        std::thread::sleep(std::time::Duration::from_millis(150));
    }

    if exit_code == 2 {
        std::process::exit(2);
    }
    Ok(())
}

fn handle_stdin_impl(
    event_hint: &mut String,
    host_hint: &mut Host,
    out: &mut Emitter,
) -> Result<i32, String> {
    let start = std::time::Instant::now();
    // One JSON value, not a read-to-EOF. Copilot's CLI has left the hook
    // stdin write-end open (github.com/github/copilot-cli/issues/4034); a
    // reader that waits for EOF then sits until the host's fail-open timeout.
    let mut hook = match read_hook_value() {
        Ok(value) => value,
        Err(failure) => {
            if let Some(host) = host_from_raw(&failure.raw) {
                *host_hint = host;
            }
            return Err(failure.message);
        }
    };
    // Cursor and Copilot payloads are rewritten into the canonical envelope
    // here, and again (idempotently) inside `match_hook`, so the side-effect
    // paths below (session recording, event gating) and the pure matcher agree.
    crate::cursor::canonicalize(&mut hook);
    crate::copilot::canonicalize(&mut hook);
    // Detect the calling host once, from the payload, before validation:
    // a fail-closed deny for a malformed Cursor payload must be Cursor-
    // shaped.  Grok expects a flat {"decision", "reason"} shape, Cursor a
    // flat {"permission", ...} shape, Claude Code and Codex the
    // hookSpecificOutput + permissionDecision shape.
    let host = detect_host(&hook);
    *host_hint = host;
    validate_hook_input(&hook)?;

    let raw_tool_name = hook_field_str(&hook, "tool_name", "toolName").unwrap_or("");
    let tool_name = guardrails::normalize_tool_name_for_input(
        raw_tool_name,
        hook_field(&hook, "tool_input", "toolInput").unwrap_or(&Value::Null),
    )
    .to_string();
    let raw_event = hook_field(&hook, "hook_event_name", "hookEventName")
        .and_then(|v| v.as_str())
        .unwrap_or("PreToolUse");
    // Tell the outer wrapper what event we're processing so a later error
    // (DB lock, store-open failure) is fail-closed only when appropriate.
    // Only propagate KNOWN events — a spoofed value like "PreToolUseFOO"
    // would cause `event_hint != "PreToolUse"` later, suppressing the deny
    // emit and letting the tool through (the very behaviour C10 fixed for
    // the byte-flip / oversize cases).  Unknown events leave event_hint at
    // its safe default so the wrapper still fails closed.
    //
    // Canonical form (PascalCase) is what the rest of this function uses —
    // Grok's live snake_case (`pre_tool_use`) must not leak into the
    // match/deny path or every rule fails the timing gate silently.
    if let Some(known) = known_hook_event(raw_event) {
        event_hint.clear();
        event_hint.push_str(known);
    }
    let event = canonical_hook_event(raw_event);
    // Sanitize session_id (see `session::valid_session_id`).  Hostile
    // payloads with `..` or `/` bytes in the id no longer reach the
    // session-file writer.
    let session_id = hook_field_str(&hook, "session_id", "sessionId")
        .filter(|s| session::valid_session_id(s))
        .unwrap_or("");

    // Global emergency short-circuit.  When `ARAI_DISABLED` is set to a
    // truthy value we skip rule matching entirely but still log a single
    // `decision="bypassed"` audit entry per invocation so `arai stats`
    // continues to see when Arai was off vs simply quiet.  No telemetry
    // and no stdout response — the model behaves exactly as if no hook
    // were installed.
    if is_disabled_via_env() {
        match config::Config::load() {
            Ok(cfg) => audit::record_bypass(&cfg, event, &tool_name, session_id),
            // Surface the config failure to stderr so an operator can
            // correlate "Arai was off but stats has no bypass entry".  The
            // hook still exits 0 — the user explicitly chose `ARAI_DISABLED`
            // so the model must proceed.
            Err(e) => {
                eprintln!("arai: ARAI_DISABLED set but could not load config to record bypass: {e}")
            }
        }
        return Ok(0);
    }

    // Passive lifecycle events (Stop, Notification, SessionEnd, PreCompact,
    // ...) carry no decision surface and nothing to match.  Exit before
    // touching config or the store; the output would be ignored anyway.
    if !ACTIVE_EVENTS.contains(&event) {
        return Ok(0);
    }

    // Fast exit mirrors match_hook — avoids loading config/db for skipped tools
    if !tool_name.is_empty() && guardrails::should_skip_tool(&tool_name) {
        return Ok(0);
    }

    // FileChanged / InstructionsLoaded: observability events Claude Code
    // fires when an instruction file is edited on disk or loaded into
    // context.  Arai's job here is to refresh its own rule set so the
    // next tool-call hook sees the updated guardrails — *not* to gate
    // anything (no `permissionDecision` surface on these events).
    //
    // Dispatched before the match pipeline because they don't have a
    // `tool_name`/`tool_input` payload to match against, and they should
    // be cheap: the steady-state behaviour on an unrelated file change
    // is "spend 1ms checking the path, exit".
    if event == "FileChanged" || event == "InstructionsLoaded" {
        let file_path = hook.get("file_path").and_then(|v| v.as_str()).unwrap_or("");
        if !is_instruction_file(file_path) {
            return Ok(0);
        }
        // Load config best-effort — if it fails (uninitialised project)
        // we still want to silently no-op rather than break the hook.
        if let Ok(cfg) = config::Config::load() {
            audit::record_event(
                &cfg,
                event,
                "",
                session_id,
                serde_json::json!({
                    "file_path": file_path,
                    "trigger": "instruction_file_touched",
                }),
            );
            spawn_background_scan(None);
        }
        return Ok(0);
    }

    // CwdChanged: Claude Code's working directory moved (e.g. the model
    // ran `cd packages/api`).  In a monorepo, the project_slug Arai
    // derives from CWD is now wrong — the next tool-call hook would
    // load guardrails for the new dir's slug, which may have never
    // been scanned.  Trigger a scan rooted at `new_cwd` so the
    // destination dir's per-project DB is populated.
    //
    // Observability-only: no permissionDecision surface.  Logs the
    // transition into the audit trail so `arai audit --event=CwdChanged`
    // shows the per-session navigation history.
    if event == "CwdChanged" {
        let new_cwd = hook.get("new_cwd").and_then(|v| v.as_str()).unwrap_or("");
        if new_cwd.is_empty() {
            return Ok(0);
        }
        let old_cwd = hook.get("old_cwd").and_then(|v| v.as_str()).unwrap_or("");
        if let Ok(cfg) = config::Config::load() {
            audit::record_event(
                &cfg,
                "CwdChanged",
                "",
                session_id,
                serde_json::json!({
                    "old_cwd": old_cwd,
                    "new_cwd": new_cwd,
                }),
            );
            // Only root a background scan at `new_cwd` if it's a real
            // directory.  `new_cwd` is host-supplied and flows into
            // `Command::current_dir`; gating on `is_scan_dir` keeps that
            // filesystem call from ever receiving an unvalidated host
            // string and stops `CwdChanged` floods from forking doomed
            // scans.  The audit event above is recorded regardless so
            // per-session navigation history stays complete.
            if is_scan_dir(new_cwd) {
                spawn_background_scan(Some(new_cwd));
            }
        }
        return Ok(0);
    }

    // SessionStart: registered on Codex (matcher `startup|resume`), Grok
    // Build, Cursor and Copilot, none of which emit FileChanged /
    // InstructionsLoaded. When an instruction file changed since the last
    // scan, refresh the rule set in the background so an AGENTS.md edited
    // between sessions is enforced without a manual `arai scan`. Cursor and
    // Copilot get a one-line summary of the active domain rules here:
    // Cursor's prompt event has no model-visible slot, and Copilot drops
    // command output on userPromptSubmitted. Codex already receives that
    // summary on every UserPromptSubmit and Grok ignores stdout on passive
    // events.
    if event == "SessionStart" {
        let Ok(cfg) = config::Config::load() else {
            return Ok(0);
        };
        let db_path = cfg.db_path();
        if !db_path.exists() {
            // Never initialised: nothing to refresh and no hooks to serve.
            return Ok(0);
        }
        let db = store::Store::open(&db_path)?;
        // Read before any scan is spawned so the summary never races the
        // child's writes.  The probe is the real payload with only the event
        // renamed, so `cwd` still selects directory-scoped rules.
        if host == Host::Cursor || host == Host::Copilot {
            let mut probe = hook.clone();
            probe["hook_event_name"] = Value::String("UserPromptSubmit".into());
            let result = match_hook(&probe, &cfg, &db)?;
            if let Some(summary) = prompt_summary(&result) {
                let response = if host == Host::Cursor {
                    crate::cursor::context(&summary)
                } else {
                    crate::copilot::additional_context(&summary)
                };
                out.emit(&response)?;
            }
        }
        if instruction_files_changed(&cfg, &db) {
            let source = hook.get("source").and_then(Value::as_str).unwrap_or("");
            audit::record_event(
                &cfg,
                "SessionStart",
                "",
                session_id,
                serde_json::json!({ "source": source, "trigger": "instruction_files_changed" }),
            );
            spawn_background_scan(None);
        }
        return Ok(0);
    }

    // PermissionDenied: Claude Code's auto-mode classifier denied a
    // tool call.  Arai's role here is twofold:
    //   1. Log the denial into the audit trail so the unified record
    //      shows both classifiers' decisions (no silent disagreement).
    //   2. If Arai's own policy for this tool call is *Warn* (not
    //      Block) — i.e. Arai would have inject-with-warning rather
    //      than denied — return `{retry: true}` to override the
    //      auto-deny so the call proceeds.
    //
    // We deliberately do NOT retry when Arai has no matching rule
    // (Arai has no opinion → Anthropic's classifier stands) or when
    // Arai matches at Block severity (we agree with the deny).
    if event == "PermissionDenied" {
        let cfg = match config::Config::load() {
            Ok(c) => c,
            Err(_) => return Ok(0),
        };
        let db_path = cfg.db_path();
        // Synthesize a PreToolUse-shaped payload from the denied call so
        // we run through the exact same match pipeline as a normal
        // pre-call gate.  Lets us reuse extract_terms, code-graph
        // enrichment, severity-from-rule logic without forking.
        let raw_denied_tool_name = hook_field_str(&hook, "tool_name", "toolName").unwrap_or("");
        let denied_tool_name = guardrails::normalize_tool_name_for_input(
            raw_denied_tool_name,
            hook_field(&hook, "tool_input", "toolInput").unwrap_or(&Value::Null),
        )
        .to_string();
        let synthesized = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": denied_tool_name,
            "tool_input": hook_field(&hook, "tool_input", "toolInput")
                .cloned()
                .unwrap_or(Value::Object(serde_json::Map::new())),
            "session_id": session_id,
        });

        let arai_top_severity: Option<Severity> = if db_path.exists() {
            match store::Store::open(&db_path) {
                Ok(db) => match match_hook(&synthesized, &cfg, &db) {
                    Ok(r) if !r.matched.is_empty() => Some(highest_severity(&r.matched)),
                    _ => None,
                },
                Err(_) => None,
            }
        } else {
            None
        };

        // Retry iff Arai matched at Warn (and deny mode is enabled —
        // if the operator has flipped `ARAI_DENY_MODE=off`, Arai is in
        // advise-only mode and shouldn't be overriding Anthropic's
        // classifier in any direction).
        let retry = deny_mode_enabled() && arai_top_severity == Some(Severity::Warn);

        // Documented field is `reason` (code.claude.com/docs/en/hooks
        // #permissiondenied); `denial_reason` was an earlier guess and is
        // kept only so a host that still sends it isn't recorded as empty.
        let denial_reason = hook
            .get("reason")
            .or_else(|| hook.get("denial_reason"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        audit::record_event(
            &cfg,
            "PermissionDenied",
            &denied_tool_name,
            session_id,
            serde_json::json!({
                "denial_reason": denial_reason,
                "arai_matched": arai_top_severity.is_some(),
                "arai_severity": arai_top_severity.map(|s| s.as_str()),
                "retry": retry,
            }),
        );

        if retry {
            let response = serde_json::json!({
                "hookSpecificOutput": {
                    "hookEventName": "PermissionDenied",
                    "retry": true,
                }
            });
            out.emit(&response)?;
        }
        return Ok(0);
    }

    // PostToolBatch: fires once per batch of parallel tool calls (e.g.
    // a multi-Edit or several parallel Bash invocations).  Today's
    // PostToolUse correlator pairs single Pre/Post events, which under-
    // counts compliance verdicts on parallel workloads — every tool in
    // the batch shares the *batch* Post event, not individual ones.
    //
    // Strategy: iterate `tool_calls[] + tool_results[]` from the
    // payload and feed each pair through the same compliance pipeline
    // PostToolUse uses.  That way every parallel tool gets its own
    // Obeyed/Ignored/Unclear verdict against any PreToolUse firings in
    // the same session.  Observability-only — we don't block the loop
    // here; gating happened at PreToolUse already.
    if event == "PostToolBatch" {
        if let Ok(cfg) = config::Config::load() {
            let empty = Vec::new();
            let tool_calls = hook
                .get("tool_calls")
                .and_then(|v| v.as_array())
                .unwrap_or(&empty);
            // Documented shape (code.claude.com/docs/en/hooks#posttoolbatch):
            // each entry carries its own tool_name, tool_input, tool_use_id
            // and tool_response — the serialised tool_result content the
            // model saw.  There is no parallel results array.
            for call in tool_calls.iter() {
                let raw_tool_name = hook_field_str(call, "tool_name", "toolName").unwrap_or("");
                let tool_name = guardrails::normalize_tool_name_for_input(
                    raw_tool_name,
                    hook_field(call, "tool_input", "toolInput").unwrap_or(&Value::Null),
                )
                .to_string();
                if tool_name.is_empty() || guardrails::should_skip_tool(&tool_name) {
                    continue;
                }
                let tool_input = hook_field(call, "tool_input", "toolInput")
                    .cloned()
                    .unwrap_or(Value::Object(serde_json::Map::new()));
                let mut terms = guardrails::extract_terms(&tool_name, &tool_input);
                // Content-sniff the call's own response (a `from alembic
                // import op` written by tool N seeds tool N's compliance
                // pass).
                sniff_hook_response(call, &mut terms);
                terms.sort();
                terms.dedup();
                if !session_id.is_empty() {
                    session::record_tool_call(&cfg.arai_base_dir, session_id, &tool_name, &terms);
                }
                let preview = summarize_tool_input(&tool_name, &tool_input);
                compliance::record_post_compliance_for_input(
                    &cfg,
                    session_id,
                    &tool_name,
                    &tool_input,
                    &terms,
                    &preview,
                );
            }
            // Single audit entry per batch — keeps the log readable
            // when a batch contains dozens of tools.  Per-tool
            // compliance verdicts already get their own entries via
            // record_post_compliance.
            audit::record_event(
                &cfg,
                "PostToolBatch",
                "",
                session_id,
                serde_json::json!({
                    "tool_count": tool_calls.len(),
                }),
            );
        }
        return Ok(0);
    }

    // PostToolUse still has a side effect: it records the call into session
    // state for prerequisite tracking.  Do that *before* match_hook so scenarios
    // running through the same path don't corrupt real sessions.
    if event == "PostToolUse" && !session_id.is_empty() {
        if let Ok(cfg) = config::Config::load() {
            let tool_input = hook_field(&hook, "tool_input", "toolInput")
                .cloned()
                .unwrap_or(Value::Object(serde_json::Map::new()));
            let mut terms = observed_terms(raw_tool_name, &tool_input)?;
            sniff_hook_response(&hook, &mut terms);
            terms.sort();
            terms.dedup();
            session::record_tool_call(&cfg.arai_base_dir, session_id, &tool_name, &terms);

            // Compliance tracking: correlate this PostToolUse against any
            // recent PreToolUse firings in the same session and emit one
            // Compliance audit entry per rule.  Done here (not in match_hook)
            // because scenario replays should not pollute the audit log.
            let preview = summarize_tool_input(&tool_name, &tool_input);
            compliance::record_post_compliance_for_input(
                &cfg,
                session_id,
                &tool_name,
                &tool_input,
                &terms,
                &preview,
            );
        }
    }

    let cfg = config::Config::load()?;

    // Prompt-collector: runs on UserPromptSubmit regardless of whether Arai's
    // rule DB has been initialised.  The collector uses only the compiled-in
    // seed ruleset and the prompt text from the hook payload — no DB needed.
    // Best-effort: the collector is pure; only the record_event calls perform
    // I/O, and those are already silent-on-failure.
    // The hook response (stdout) is built separately below and is NOT mutated
    // here.
    if event == "UserPromptSubmit" {
        let prompt_text = hook.get("prompt").and_then(|v| v.as_str()).unwrap_or("");
        if !prompt_text.is_empty() {
            let ts = prompt_event_timestamp();
            let slug = cfg.project_slug();
            let seed = prompt_collector::seed_rules();
            let (receipts, _skipped) =
                prompt_collector::collect_prompt_matches(prompt_text, &seed, &slug, &ts);
            for receipt in receipts {
                audit::record_event(
                    &cfg,
                    receipt.event,
                    "",
                    session_id,
                    serde_json::json!({
                        "prompt_hash": receipt.prompt_hash,
                        "matched_label": receipt.matched_label,
                        "timestamp_iso": receipt.timestamp_iso,
                        "project_slug": receipt.project_slug,
                        "did_any_tool_call_follow": receipt.did_any_tool_call_follow,
                    }),
                );
            }
        }
    }

    let db_path = cfg.db_path();
    if !db_path.exists() {
        return Ok(0);
    }
    let db = store::Store::open(&db_path)?;

    let result = match_hook(&hook, &cfg, &db)?;
    if result.skipped {
        return Ok(0);
    }

    // UserPromptSubmit summary — domain-rules context injected into the response.
    // The prompt-collector already ran above (before the DB gate) so there is
    // no collector work to do here.
    if result.is_prompt_summary {
        // Cursor's beforeSubmitPrompt has no model-visible output slot (only
        // `continue` / `user_message`); the summary reaches Cursor through
        // sessionStart instead, so stay silent rather than emit a shape the
        // host would reject.
        if host == Host::Cursor {
            return Ok(0);
        }
        let Some(summary) = prompt_summary(&result) else {
            return Ok(0);
        };
        let response = serde_json::json!({
            "hookSpecificOutput": {
                "hookEventName": "UserPromptSubmit",
                "additionalContext": summary
            }
        });
        out.emit(&response)?;
        return Ok(0);
    }

    if result.matched.is_empty() {
        return Ok(0);
    }

    // Telemetry — aggregate counters only
    let latency = start.elapsed().as_millis();
    crate::telemetry::track_hook_latency(&cfg.arai_base_dir, &result.event, latency, true);
    for (g, pct) in &result.matched {
        let severity = g
            .intent
            .as_ref()
            .map(|i| i.severity.as_str())
            .unwrap_or_else(|| Severity::from_predicate(&g.predicate).as_str());
        crate::telemetry::track_rule_fired(
            &cfg.arai_base_dir,
            &g.subject,
            &g.predicate,
            &result.tool_name,
            &result.event,
            *pct,
            severity,
        );
    }

    // Decide whether to deny before writing the audit line so the audit log
    // reflects the actual outcome the hook emitted.
    let top_severity = highest_severity(&result.matched);
    let is_pretooluse = result.event == "PreToolUse";
    let blocking = effective_disposition(&result) == Some("deny");

    // Local audit log — records every firing for `arai audit` / `arai stats`
    let tool_input = hook_field(&hook, "tool_input", "toolInput")
        .cloned()
        .unwrap_or(Value::Object(serde_json::Map::new()));
    let prompt_preview = summarize_tool_input(&result.tool_name, &tool_input);
    let decision = match (result.event.as_str(), blocking) {
        ("PreToolUse", true) => "deny",
        ("PreToolUse", false) => "inject",
        ("PostToolUse", _) => "review",
        (other, _) => other,
    };
    // Per-session seen-rule tracking.  Rules already fully injected earlier
    // in this session emit a compact one-liner instead of re-injecting the
    // full source/layer/severity payload — saves tokens on long sessions
    // and avoids attention dilution from repeat re-reads.  Empty session_id
    // means we can't track, so all matches behave as first-time injections.
    let triple_ids: Vec<i64> = result.matched.iter().map(|(g, _)| g.triple_id).collect();
    let (unseen, seen) =
        session::partition_seen_rules(&cfg.arai_base_dir, &result.session_id, &triple_ids);
    let seen_set: std::collections::HashSet<i64> = seen.iter().copied().collect();

    audit::record_firing(
        &cfg,
        &result.event,
        &result.tool_name,
        &result.session_id,
        &prompt_preview,
        &result.matched,
        decision,
        Some(&db),
        &seen_set,
    );

    let context = guardrails::format_context(&result.matched, &seen_set);

    // Mark the unseen rules as seen now that we've emitted full context for
    // them.  Done after the audit write so a panic between match and write
    // doesn't permanently suppress a rule the model never actually saw.
    // Cursor drops advisory context on an allowed call (`agent_message` is
    // deny-only). Copilot's preToolUse command hook has no advisory field,
    // and an explicit allow would suppress Copilot's own prompt, so a
    // non-blocking PreToolUse stays silent. Neither is a delivery: leave
    // the rules unseen so the post-tool context still carries them in full.
    let delivered =
        !((host == Host::Cursor || host == Host::Copilot) && is_pretooluse && !blocking);
    if !unseen.is_empty() && delivered {
        session::mark_rules_seen(&cfg.arai_base_dir, &result.session_id, &unseen);
    }
    // Gateway glyphs on the hook path: colorize=false ALWAYS (no ANSI colour
    // ever emitted on the hook path — carve-out #1).  unicode derived from
    // locale/env in the usual way; the glyph characters themselves are safe
    // when piped.
    let hook_unicode = style::should_use_unicode();
    // Outcome for the additionalContext glyph: Block when deny, Warn when at
    // least one matched rule has block/warn severity, Inform otherwise.
    let ctx_outcome = if blocking {
        style::Outcome::Block
    } else {
        match top_severity {
            Severity::Block | Severity::Warn => style::Outcome::Warn,
            Severity::Inform => style::Outcome::Inform,
        }
    };
    let ctx_glyph = style::outcome_glyph(ctx_outcome, hook_unicode, false);
    let prefixed_context = format!("{ctx_glyph} {context}");

    let response = match (result.event.as_str(), blocking) {
        ("PreToolUse", true) => {
            let raw_reason = deny_reason(&result.matched);
            let block_glyph = style::outcome_glyph(style::Outcome::Block, hook_unicode, false);
            let reason = format!("{block_glyph} {raw_reason}");
            decision_for(host, false, Some(&reason), &prefixed_context)
        }
        ("PreToolUse", false) => {
            // Silence is the non-blocking Copilot answer. Emitting
            // `permissionDecision: allow` would skip Copilot's own prompt.
            if host == Host::Copilot {
                return Ok(0);
            }
            decision_for(host, true, None, &prefixed_context)
        }
        ("PostToolUse", _) => {
            let text = format!("[Post-action] {prefixed_context}");
            match host {
                Host::Cursor => crate::cursor::context(&text),
                Host::Copilot => crate::copilot::additional_context(&text),
                _ => serde_json::json!({
                    "hookSpecificOutput": {
                        "hookEventName": "PostToolUse",
                        "additionalContext": text
                    }
                }),
            }
        }
        _ => {
            // Default / unknown events fall back to Claude shape for safety
            emit_claude_decision(true, None, &prefixed_context)
        }
    };

    out.emit(&response)?;
    Ok(desired_exit_code(host, &result.event, blocking))
}

/// Build a short deny reason Claude Code surfaces to the user.  Prefers the
/// first `Block`-severity rule (or predicate-derived fallback) and quotes its
/// source so the decision is auditable at a glance.
fn deny_reason(matched: &[(Guardrail, u8)]) -> String {
    for (g, _) in matched {
        let sev = g
            .intent
            .as_ref()
            .map(|i| i.severity)
            .unwrap_or_else(|| Severity::from_predicate(&g.predicate));
        if sev == Severity::Block {
            let src = if g.file_path.is_empty() {
                &*g.source_file
            } else {
                &*g.file_path
            };
            // Append `:N` when we know the line — saves the user a manual
            // search to the rule that just blocked their action.
            let line_suffix = g.line_start.map(|l| format!(":{l}")).unwrap_or_default();
            return format!(
                "Arai: \"{subj} {pred} {obj}\" [from {src}{line_suffix}]",
                subj = g.subject,
                pred = g.predicate,
                obj = g.object,
            );
        }
    }
    // Shouldn't reach here if highest_severity returned Block, but guard for
    // robustness.
    DENY_FALLBACK.to_string()
}

/// Emit a Grok Build compatible decision response.
fn emit_grok_decision(
    allow: bool,
    reason: Option<&str>,
    additional_context: &str,
) -> serde_json::Value {
    if allow {
        serde_json::json!({
            "decision": "allow",
            "additionalContext": additional_context
        })
    } else {
        serde_json::json!({
            "decision": "deny",
            "reason": reason.unwrap_or(DENY_FALLBACK),
            "additionalContext": additional_context
        })
    }
}

/// Emit a Claude Code compatible decision response (preserves original shape exactly).
fn emit_claude_decision(
    allow: bool,
    reason: Option<&str>,
    additional_context: &str,
) -> serde_json::Value {
    if allow {
        serde_json::json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "allow",
                "additionalContext": additional_context
            }
        })
    } else {
        serde_json::json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": reason.unwrap_or(DENY_FALLBACK),
                "additionalContext": additional_context
            }
        })
    }
}

/// True when a Bash `tool_input` invokes the `arai` CLI itself.  Matches the
/// first token of the command (path-stripped) against the literal `arai` — so
/// `arai why "git push"`, `./arai status`, `/usr/local/bin/arai add ...`, and
/// `arai severity foo block` are recognised. Shell syntax or expansion
/// disqualifies the entire invocation; only standalone literal commands
/// receive this diagnostic exemption.
fn is_arai_self_command(tool_input: &Value) -> bool {
    let cmd = match tool_input.get("command").and_then(|v| v.as_str()) {
        Some(c) => c,
        None => return false,
    };
    // Deliberately conservative across POSIX shells and PowerShell: even
    // quoted shell syntax is not exempt. A diagnostic invocation containing
    // it can pass through ordinary matching; a second command must never
    // inherit an exemption from the first. This also excludes command
    // substitution, background execution, redirection and escaped newlines.
    if cmd.contains([
        '|', ';', '&', '\n', '\r', '$', '`', '<', '>', '(', ')', '{', '}', '%', '!',
    ]) {
        return false;
    }
    let first_token = cmd.split_whitespace().next().unwrap_or("");
    let basename = first_token
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(first_token);
    // Strip an optional Windows `.exe` so cross-platform invocations match.
    let stripped = basename.strip_suffix(".exe").unwrap_or(basename);
    stripped.eq_ignore_ascii_case("arai")
}

/// Return a minimal RFC-3339-style UTC timestamp string (YYYY-MM-DDTHH:MM:SSZ)
/// for use as the `timestamp_iso` argument to `prompt_collector::collect_prompt_matches`.
/// Matches the format written by `audit::record_event` so prompt-match receipts
/// are comparable to other audit entries.
fn prompt_event_timestamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Manual UTC decomposition — no chrono dependency required.
    let s = secs % 60;
    let m = (secs / 60) % 60;
    let h = (secs / 3600) % 24;
    let days = secs / 86400;
    // Rata Die → Gregorian (civil-calendar decomposition, valid for Unix epoch)
    let z = days + 719468;
    let era = z / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

/// Produce a short human-readable preview of tool input for the audit log.
/// Prefers the most-informative field per tool; truncates + strips newlines.
fn summarize_tool_input(tool_name: &str, input: &Value) -> String {
    let raw = match tool_name {
        "Bash" => input
            .get("command")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        "Edit" | "Write" | "MultiEdit" => {
            if let Some(path) = input.get("file_path").and_then(Value::as_str) {
                format!("{tool_name} {path}")
            } else if let Ok(actions) = crate::codex::file_actions(input) {
                actions
                    .iter()
                    .map(|a| format!("{} {}", a.tool, a.input["file_path"].as_str().unwrap_or("")))
                    .collect::<Vec<_>>()
                    .join("; ")
            } else {
                format!("{tool_name} (unrecognised file input)")
            }
        }
        _ => input.to_string(),
    };
    let oneline = raw.replace(['\n', '\r'], " ");
    let trimmed = oneline.trim();
    if trimmed.chars().count() <= 200 {
        trimmed.to_string()
    } else {
        let head: String = trimmed.chars().take(200).collect();
        format!("{head}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::intent::RuleIntent;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    // ── Grok Build camelCase payload compatibility ────────────────────────────

    /// Grok Build native hooks deliver camelCase field names (hookEventName,
    /// toolName, toolInput, sessionId — per docs.x.ai/build/features/hooks);
    /// Claude Code and Grok's Claude-compat layer deliver snake_case.  Both
    /// casings must resolve identically, and snake_case must win when a
    /// hostile payload carries both.
    #[test]
    fn hook_fields_accept_both_casings_snake_wins() {
        let camel = serde_json::json!({
            "hookEventName": "PreToolUse",
            "toolName": "run_terminal_command",
            "toolInput": {"command": "git push --force"},
            "sessionId": "sess-1",
        });
        assert_eq!(
            hook_field_str(&camel, "hook_event_name", "hookEventName"),
            Some("PreToolUse")
        );
        assert_eq!(
            hook_field_str(&camel, "tool_name", "toolName"),
            Some("run_terminal_command")
        );
        assert_eq!(
            hook_field_str(&camel, "session_id", "sessionId"),
            Some("sess-1")
        );
        assert!(hook_field(&camel, "tool_input", "toolInput").is_some());

        // Both present: snake_case (the Claude protocol) wins, so a payload
        // that smuggles a different camelCase value can't override it.
        let both = serde_json::json!({
            "tool_name": "Bash",
            "toolName": "Read",
        });
        assert_eq!(hook_field_str(&both, "tool_name", "toolName"), Some("Bash"));

        // Absent on both spellings → None (caller defaults apply).
        let neither = serde_json::json!({});
        assert_eq!(hook_field_str(&neither, "tool_name", "toolName"), None);
    }

    fn test_cfg() -> Config {
        let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let base =
            std::env::temp_dir().join(format!("arai_hooks_cfg_{}_{}", std::process::id(), id));
        std::fs::create_dir_all(&base).ok();
        Config {
            project_root: base.clone(),
            home_dir: base.clone(),
            arai_base_dir: base,
            extra_sources: Vec::new(),
            guardrails_mode: "advise".to_string(),
            llm_command: None,
            api_url: None,
            api_key_env: None,
            api_model: None,
        }
    }

    #[test]
    fn codex_relative_short_file_uses_scanned_sibling_domain() {
        let (db, dir) = temp_db();
        let mut cfg = test_cfg();
        cfg.project_root = dir.clone();
        let cwd = dir.join("subpackage");
        std::fs::create_dir_all(&cwd).unwrap();
        db.upsert_code_graph(&[crate::code_scanner::ImportInfo {
            tool_name: "alembic".to_string(),
            source_file: cwd.join("existing.py").to_string_lossy().into_owned(),
            directory: cwd.to_string_lossy().into_owned(),
        }])
        .unwrap();
        let payload = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "apply_patch",
            "cwd": cwd,
            "tool_input": {"command": "*** Begin Patch\n*** Add File: x.py\n+pass\n*** End Patch"}
        });
        let result = match_hook(&payload, &cfg, &db).unwrap();
        assert!(result.terms.iter().any(|term| term == "alembic"));
        assert_eq!(
            payload["tool_input"]["command"],
            "*** Begin Patch\n*** Add File: x.py\n+pass\n*** End Patch"
        );
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn graph_lookup_uses_project_fallback_and_native_absolute_paths() {
        let (db, dir) = temp_db();
        let mut cfg = test_cfg();
        cfg.project_root = dir.clone();
        db.upsert_code_graph(&[crate::code_scanner::ImportInfo {
            tool_name: "alembic".to_string(),
            source_file: dir.join("existing.py").to_string_lossy().into_owned(),
            directory: dir.to_string_lossy().into_owned(),
        }])
        .unwrap();
        let absolute = dir.join("x.py").to_string_lossy().replace('\\', "/");
        for cwd in [
            serde_json::Value::Null,
            serde_json::json!("relative"),
            serde_json::json!("bad\npath"),
        ] {
            for path in ["./unused/../x.py", &absolute] {
                let input = serde_json::json!({"file_path": path});
                let mut terms = Vec::new();
                enrich_hook_terms_from_graph(
                    &mut terms,
                    "Write",
                    &input,
                    &serde_json::json!({"cwd": cwd}),
                    &cfg,
                    &db,
                );
                assert_eq!(terms, ["alembic"], "cwd={cwd}, path={path}");
                assert_eq!(input["file_path"], path);
            }
        }
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// End-to-end through the pure pipeline: a camelCase Grok Build payload
    /// must produce the same match result as its snake_case twin.
    #[test]
    fn match_hook_camelcase_equals_snakecase() {
        let (db, path) = temp_db();
        let cfg = test_cfg();
        // Live Grok Build name is `run_terminal_command` (docs.x.ai + issue #161).
        let snake = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "run_terminal_command",
            "tool_input": {"command": "git push --force origin main"},
            "session_id": "sess-camel-eq",
        });
        let camel = serde_json::json!({
            "hookEventName": "PreToolUse",
            "toolName": "run_terminal_command",
            "toolInput": {"command": "git push --force origin main"},
            "sessionId": "sess-camel-eq",
        });
        let a = match_hook(&snake, &cfg, &db).unwrap();
        let b = match_hook(&camel, &cfg, &db).unwrap();
        assert_eq!(a.event, b.event);
        assert_eq!(a.tool_name, b.tool_name);
        assert_eq!(a.session_id, b.session_id);
        assert_eq!(a.tool_name, "Bash", "grok terminal tool must normalize");
        assert_eq!(a.terms, b.terms);
        std::fs::remove_file(&path).ok();
    }

    /// Live Grok 1.0.0: camelCase fields *and* snake_case event value
    /// (`pre_tool_use`).  Without event canonicalisation every rule fails
    /// the timing gate and the hook fails open (empty stdout, exit 0).
    #[test]
    fn match_hook_live_grok_snake_case_event_canonicalises() {
        use crate::parser::Triple;
        let (db, dir) = temp_db();
        let cfg = test_cfg();
        let triples = vec![Triple {
            subject: "Cargo".to_string(),
            predicate: "never".to_string(),
            object: "run cargo clean".to_string(),
            confidence: 0.95,
            domain: "manual".to_string(),
            source_file: "manual://test".to_string(),
            line_start: Some(1),
            line_end: Some(1),
            layer: Some(1),
            expires_at: None,
            noenrich: false,
            tier: None,
            source_label: None,
        }];
        db.upsert_file("manual://test", "Never run cargo clean", &triples, "manual")
            .unwrap();
        db.classify_all_guardrails().unwrap();

        // Exact shapes from the 2026-08-10 diagnostic wrapper log.
        let live = serde_json::json!({
            "hookEventName": "pre_tool_use",
            "sessionId": "019fe8d8-f14c-7b61-8679-3e01ff203dda",
            "toolName": "run_terminal_command",
            "toolInput": {"command": "cargo clean"},
        });
        let result = match_hook(&live, &cfg, &db).expect("match_hook");
        assert_eq!(result.event, "PreToolUse", "snake_case must canonicalise");
        assert_eq!(result.tool_name, "Bash");
        assert!(
            !result.matched.is_empty(),
            "cargo clean block rule must fire on live Grok payload; matched={}",
            result.matched.len()
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The live Grok Build terminal tool name and the older short alias both
    /// normalize to Bash (issue #161 — missing alias made PreToolUse fail-open).
    #[test]
    fn grok_terminal_tool_aliases_normalize_to_bash() {
        assert_eq!(
            guardrails::normalize_tool_name("run_terminal_command"),
            "Bash"
        );
        assert_eq!(guardrails::normalize_tool_name("run_terminal_cmd"), "Bash");
        assert_eq!(guardrails::normalize_tool_name("bash"), "Bash");
        assert_eq!(guardrails::normalize_tool_name("Bash"), "Bash");
    }

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_db() -> (Store, PathBuf) {
        let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("arai_hooks_test_{}_{}", std::process::id(), id));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("test.db");
        let store = Store::open(&db_path).unwrap();
        (store, dir)
    }

    fn mk_guardrail(id: i64, subject: &str, predicate: &str, object: &str) -> Guardrail {
        Guardrail {
            triple_id: id,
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
    fn test_deny_mode_env_toggle() {
        // Default on (env unset) — guard value may leak from the running test
        // harness, so assert the positive and negative values explicitly.
        for (val, expected) in [
            ("on", true),
            ("", true),
            ("off", false),
            ("0", false),
            ("false", false),
            ("no", false),
            ("yes", true),
        ] {
            std::env::set_var(DENY_MODE_ENV, val);
            assert_eq!(
                deny_mode_enabled(),
                expected,
                "ARAI_DENY_MODE={val:?} expected {expected}"
            );
        }
        std::env::remove_var(DENY_MODE_ENV);
        assert!(
            deny_mode_enabled(),
            "unset ARAI_DENY_MODE should enable deny mode"
        );
    }

    #[test]
    fn known_hook_event_accepts_canonical_three() {
        assert_eq!(known_hook_event("PreToolUse"), Some("PreToolUse"));
        assert_eq!(known_hook_event("PostToolUse"), Some("PostToolUse"));
        assert_eq!(
            known_hook_event("UserPromptSubmit"),
            Some("UserPromptSubmit")
        );
    }

    /// Grok Build 1.0+ delivers snake_case event names in the live hook
    /// payload.  These must canonicalise to PascalCase or every rule's
    /// timing gate fails closed-as-open (empty match, exit 0).  #173 E2E.
    #[test]
    fn known_hook_event_accepts_grok_snake_case() {
        assert_eq!(known_hook_event("pre_tool_use"), Some("PreToolUse"));
        assert_eq!(known_hook_event("post_tool_use"), Some("PostToolUse"));
        assert_eq!(
            known_hook_event("user_prompt_submit"),
            Some("UserPromptSubmit")
        );
        assert_eq!(canonical_hook_event("pre_tool_use"), "PreToolUse");
        assert_eq!(canonical_hook_event("totally_unknown"), "PreToolUse");
    }

    #[test]
    fn known_hook_event_rejects_spoofed_and_typos() {
        // Suffix that defeats string equality — this is the actual M1 bug.
        assert_eq!(known_hook_event("PreToolUseFOO"), None);
        // Substring / prefix variants — none should slip through.
        assert_eq!(known_hook_event("PreToolUse "), None);
        assert_eq!(known_hook_event(" PreToolUse"), None);
        assert_eq!(
            known_hook_event("pretooluse"),
            None,
            "collapsed case is not a recognised spelling"
        );
        assert_eq!(known_hook_event(""), None);
        assert_eq!(known_hook_event("PreToolUse\nPostToolUse"), None);
        assert_eq!(known_hook_event("../../../etc/passwd"), None);
    }

    proptest::proptest! {
        /// `known_hook_event` accepts only the documented PascalCase and
        /// Grok snake_case spellings.  Any other input — typo, prefix,
        /// suffix, collapsed case, control char, arbitrary Unicode — must
        /// return `None`.  Closes the M1 fail-closed-bypass regression
        /// while admitting the live Grok 1.0 spelling.
        #[test]
        fn prop_known_hook_event_only_accepts_canonical(s in ".{0,80}") {
            let accepted = matches!(
                s.as_str(),
                "PreToolUse"
                    | "PostToolUse"
                    | "UserPromptSubmit"
                    | "FileChanged"
                    | "InstructionsLoaded"
                    | "CwdChanged"
                    | "PostToolBatch"
                    | "PermissionDenied"
                    | "SessionStart"
                    | "SessionEnd"
                    | "PostToolUseFailure"
                    | "Stop"
                    | "StopFailure"
                    | "Notification"
                    | "SubagentStart"
                    | "SubagentStop"
                    | "PreCompact"
                    | "PostCompact"
                    | "pre_tool_use"
                    | "post_tool_use"
                    | "user_prompt_submit"
                    | "file_changed"
                    | "instructions_loaded"
                    | "cwd_changed"
                    | "post_tool_batch"
                    | "permission_denied"
                    | "session_start"
                    | "session_end"
                    | "post_tool_use_failure"
                    | "stop"
                    | "stop_failure"
                    | "notification"
                    | "subagent_start"
                    | "subagent_stop"
                    | "pre_compact"
                    | "post_compact"
            );
            if accepted {
                proptest::prop_assert!(known_hook_event(&s).is_some());
            } else {
                proptest::prop_assert_eq!(known_hook_event(&s), None,
                    "non-canonical {:?} must be rejected", s);
            }
        }
    }

    #[test]
    fn test_highest_severity_picks_block() {
        let (_store, dir) = temp_db();
        let matched = vec![
            (mk_guardrail(1, "alembic", "prefers", "autogenerate"), 90u8),
            (mk_guardrail(2, "git", "never", "force-push to main"), 100u8),
            (
                mk_guardrail(3, "cargo", "always", "test before commit"),
                80u8,
            ),
        ];
        // No rule_intent rows → falls back to predicate-derived severity.
        assert_eq!(highest_severity(&matched), Severity::Block);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_highest_severity_respects_store_override() {
        let (store, dir) = temp_db();
        // Seed a rule via the public API, then override its intent with Inform
        // severity even though the predicate ("never") would normally derive Block.
        let triple = crate::parser::Triple {
            subject: "noisy".to_string(),
            predicate: "never".to_string(),
            object: "something minor".to_string(),
            confidence: 0.9,
            domain: "test".to_string(),
            source_file: "CLAUDE.md".to_string(),
            line_start: Some(1),
            line_end: Some(1),
            layer: Some(1),
            expires_at: None,
            noenrich: false,

            tier: None,

            source_label: None,
        };
        store
            .upsert_file("CLAUDE.md", "x", &[triple], "test")
            .unwrap();
        let tid = store.load_guardrails().unwrap()[0].triple_id;

        let intent = RuleIntent {
            action: crate::intent::Action::General,
            timing: crate::intent::Timing::ToolCall,
            tools: vec!["*".to_string()],
            allow_inverse: false,
            enriched_by: "manual".to_string(),
            severity: Severity::Inform,
        };
        store.upsert_rule_intent(tid, &intent).unwrap();

        // Re-load via the LEFT JOIN so `g.intent` carries the just-written row;
        // before the JOIN refactor this test pulled intent via a separate
        // `get_rule_intent` call that's no longer on the hot path.
        let g = store
            .load_guardrails()
            .unwrap()
            .into_iter()
            .find(|g| g.triple_id == tid)
            .expect("rule we just inserted should reload");
        let matched = vec![(g, 100u8)];
        // Store override demotes the Block to Inform.
        assert_eq!(highest_severity(&matched), Severity::Inform);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_deny_reason_mentions_source_and_rule() {
        let (_store, dir) = temp_db();
        let matched = vec![(mk_guardrail(1, "git", "never", "force-push to main"), 100u8)];
        let reason = deny_reason(&matched);
        assert!(
            reason.contains("never"),
            "reason should quote the predicate: {reason:?}"
        );
        assert!(
            reason.contains("force-push"),
            "reason should quote the object: {reason:?}"
        );
        assert!(
            reason.contains("CLAUDE.md"),
            "reason should cite source: {reason:?}"
        );
        // Line number is included when present — `mk_guardrail` sets line 42.
        assert!(
            reason.contains(":42"),
            "reason should include :line_number: {reason:?}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_deny_reason_omits_line_when_unknown() {
        let mut g = mk_guardrail(1, "git", "never", "force-push");
        g.line_start = None;
        let matched = vec![(g, 100u8)];
        let reason = deny_reason(&matched);
        assert!(
            reason.contains("CLAUDE.md"),
            "still cites source: {reason:?}"
        );
        // No line:N suffix.  Look specifically for a colon followed by a
        // digit inside the source citation rather than rejecting any colon
        // (the `Arai:` prefix is fine).
        assert!(
            !reason.contains("CLAUDE.md:"),
            "no colon-suffix when line is unknown: {reason:?}"
        );
    }

    #[test]
    fn test_deny_reason_skips_non_blocking() {
        let (_store, dir) = temp_db();
        let matched = vec![
            (mk_guardrail(1, "cargo", "prefers", "small commits"), 70u8),
            (mk_guardrail(2, "git", "never", "force-push to main"), 100u8),
        ];
        let reason = deny_reason(&matched);
        // Should pick the `never` rule, not the `prefers` rule.
        assert!(
            reason.contains("force-push"),
            "picked wrong rule: {reason:?}"
        );
        assert!(
            !reason.contains("small commits"),
            "non-block rule leaked: {reason:?}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_load_guardrails_attaches_intent_in_one_query() {
        // After `upsert_rule_intent`, a subsequent `load_guardrails` should
        // populate `Guardrail.intent` directly via the LEFT JOIN — no extra
        // round trip needed.  This is the mechanism the hot path relies on.
        let (store, dir) = temp_db();
        let triple = crate::parser::Triple {
            subject: "git".to_string(),
            predicate: "never".to_string(),
            object: "force-push to main".to_string(),
            confidence: 0.92,
            domain: "test".to_string(),
            source_file: "CLAUDE.md".to_string(),
            line_start: Some(1),
            line_end: Some(1),
            layer: Some(1),
            expires_at: None,
            noenrich: false,

            tier: None,

            source_label: None,
        };
        store
            .upsert_file("CLAUDE.md", "x", &[triple], "test")
            .unwrap();

        // Pre-classification: intent should be None on every guardrail.
        let pre = store.load_guardrails().unwrap();
        assert_eq!(pre.len(), 1);
        assert!(pre[0].intent.is_none(), "no rule_intent yet → None");

        // Classify, re-load, intent should be Some.
        let tid = pre[0].triple_id;
        let intent = RuleIntent {
            action: crate::intent::Action::General,
            timing: crate::intent::Timing::ToolCall,
            tools: vec!["Bash".to_string()],
            allow_inverse: false,
            enriched_by: "test".to_string(),
            severity: Severity::Block,
        };
        store.upsert_rule_intent(tid, &intent).unwrap();
        let post = store.load_guardrails().unwrap();
        let attached = post[0].intent.as_ref().expect("intent should be attached");
        assert_eq!(attached.severity, Severity::Block);
        assert_eq!(attached.tools, vec!["Bash".to_string()]);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Issue #86: `arai why "git push --force origin main"` was denied by the
    /// very rule it was being asked to explain.  `arai severity "git push"
    /// block` (rule management) was denied the same way.  Both should now
    /// be exempted at the hook gate — they are diagnostic / configuration
    /// commands operating on the rule set, not actions the rule set governs.
    #[test]
    fn arai_self_command_recognised_by_first_token() {
        // Bare invocations
        assert!(is_arai_self_command(
            &serde_json::json!({ "command": "arai why \"git push\"" })
        ));
        assert!(is_arai_self_command(
            &serde_json::json!({ "command": "arai severity \"git push\" block" })
        ));
        assert!(is_arai_self_command(
            &serde_json::json!({ "command": "arai status" })
        ));
        assert!(is_arai_self_command(
            &serde_json::json!({ "command": "arai" })
        ));

        // Path-prefixed invocations
        assert!(is_arai_self_command(
            &serde_json::json!({ "command": "/usr/local/bin/arai why x" })
        ));
        assert!(is_arai_self_command(
            &serde_json::json!({ "command": "./arai add 'Never X'" })
        ));
        // Windows-style separator + .exe suffix
        assert!(is_arai_self_command(
            &serde_json::json!({ "command": "C:\\bin\\arai.exe status" })
        ));

        // Negatives
        assert!(!is_arai_self_command(
            &serde_json::json!({ "command": "git push --force origin main" })
        ));
        assert!(!is_arai_self_command(
            &serde_json::json!({ "command": "echo arai" })
        ));
        // Compound commands must all pass through the matcher.
        assert!(!is_arai_self_command(
            &serde_json::json!({ "command": "git status && arai why x" })
        ));
        assert!(!is_arai_self_command(&serde_json::json!({ "command": "" })));
        assert!(!is_arai_self_command(&serde_json::json!({})));
        for command in [
            "arai status && cargo clean",
            "arai status; cargo clean",
            "arai status\ncargo clean",
            "arai status | cargo clean",
            "arai why $(cargo clean)",
            "arai why `cargo clean`",
            "arai status > protected-file",
            "arai status & cargo clean",
            "arai why %COMMAND%",
            "arai why !COMMAND!",
        ] {
            assert!(
                !is_arai_self_command(&serde_json::json!({"command": command})),
                "{command}"
            );
        }
    }

    /// End-to-end regression for issue #86: a rule with single-token subject
    /// `Git` extracted from "Git never: git push to main without a PR" must
    /// NOT fire on read-only `git` subcommands.  The fix has two layers:
    /// token-boundary subject matching closes the substring leak, and
    /// dropping verb-mismatched rules closes the "git push rule blocks git
    /// status" failure.
    #[test]
    fn issue_86_git_push_rule_does_not_fire_on_read_only_subcommands() {
        let (store, dir) = temp_db();
        let triple = crate::parser::Triple {
            subject: "Git".to_string(),
            predicate: "never".to_string(),
            object: "git push to main without a PR".to_string(),
            confidence: 0.95,
            domain: "test".to_string(),
            source_file: "manual".to_string(),
            line_start: Some(1),
            line_end: Some(1),
            layer: Some(1),
            expires_at: None,
            noenrich: false,

            tier: None,

            source_label: None,
        };
        store
            .upsert_file("manual", "x", &[triple], "manual")
            .unwrap();
        store.classify_all_guardrails().unwrap();
        let rules = store.load_guardrails().unwrap();

        // The push rule SHOULD still fire on `git push --force origin main`.
        let push_terms = vec![
            "git".to_string(),
            "push".to_string(),
            "force".to_string(),
            "origin".to_string(),
            "main".to_string(),
        ];
        let push_phrases = vec!["git push".to_string()];
        let matched =
            guardrails::match_guardrails(&rules, &push_terms, &push_phrases, "Bash", "PreToolUse");
        assert_eq!(matched.len(), 1, "push rule must fire on the push command");

        // Read-only subcommands MUST NOT fire it.
        for (read_only, phrase) in [
            (vec!["git".to_string(), "status".to_string()], "git status"),
            (vec!["git".to_string(), "diff".to_string()], "git diff"),
            (vec!["git".to_string(), "log".to_string()], "git log"),
        ] {
            let phrases = vec![phrase.to_string()];
            let matched =
                guardrails::match_guardrails(&rules, &read_only, &phrases, "Bash", "PreToolUse");
            assert!(
                matched.is_empty(),
                "git push rule must not fire on read-only `{read_only:?}` (issue #86)"
            );
        }

        // `gh issue create --title "...git-level..."` extracts `git-level` as
        // a single token.  Subject "Git" must not match it via substring.
        let gh_terms = vec![
            "gh".to_string(),
            "issue".to_string(),
            "create".to_string(),
            "title".to_string(),
            "git-level".to_string(),
            "scope".to_string(),
        ];
        let gh_phrases = vec!["gh issue".to_string()];
        let matched =
            guardrails::match_guardrails(&rules, &gh_terms, &gh_phrases, "Bash", "PreToolUse");
        assert!(
            matched.is_empty(),
            "git push rule must not fire on a `gh issue create` whose title contains `git-level` (issue #86)"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_is_instruction_file_known_basenames() {
        // The canonical filenames Arai's discovery layer picks up across
        // Claude Code, Cursor, Windsurf, and Copilot.  These must trigger
        // a rescan no matter where in the tree they live.
        for path in [
            "/home/dev/project/CLAUDE.md",
            "C:\\Users\\dev\\project\\CLAUDE.md",
            "/repo/.cursorrules",
            "/repo/.windsurfrules",
            "/repo/.github/copilot-instructions.md",
        ] {
            assert!(
                is_instruction_file(path),
                "{path} should be classed as an instruction file"
            );
        }
    }

    #[test]
    fn test_is_instruction_file_rule_dirs() {
        // Per-project rules dirs under .claude/rules and .cursor/rules
        // are matched on path substring so nested layouts (workspace +
        // package) still rescan.
        for path in [
            "/repo/.claude/rules/security.md",
            "/repo/packages/api/.claude/rules/auth.md",
            "/repo/.cursor/rules/style.md",
            "C:\\repo\\.cursor\\rules\\style.md",
        ] {
            assert!(
                is_instruction_file(path),
                "{path} should be classed as a rules-dir instruction file"
            );
        }
    }

    #[test]
    fn test_is_instruction_file_memory_files() {
        // Per-project Claude Code memory files (the auto-memory the
        // assistant maintains).
        let path = "/home/tim/.claude/projects/some-slug/memory/feedback_xyz.md";
        assert!(is_instruction_file(path));
    }

    #[test]
    fn test_is_instruction_file_negative_cases() {
        // Files Arai must NOT spend a scan on — the common build / source
        // / test files that show up in FileChanged firings.  A false
        // positive here means we spawn `arai scan` on every unrelated
        // edit, which we explicitly avoid.
        for path in [
            "",
            "/repo/src/main.rs",
            "/repo/Cargo.toml",
            "/repo/README.md", // README is not an instruction file
            "/repo/.git/HEAD",
            "/repo/target/debug/build.log",
            "/repo/.claude/settings.json", // settings, not rules
            "/repo/notes/CLAUDE.txt",      // wrong extension
        ] {
            assert!(
                !is_instruction_file(path),
                "{path} should NOT be classed as an instruction file"
            );
        }
    }

    #[test]
    fn test_is_scan_dir_guards_command_current_dir() {
        // `new_cwd` from the CwdChanged payload flows into
        // `Command::current_dir`; only a real directory may pass.
        let real_dir = env!("CARGO_MANIFEST_DIR");
        let a_file = format!("{real_dir}/Cargo.toml");

        assert!(is_scan_dir(real_dir), "an existing directory is scannable");
        assert!(!is_scan_dir(""), "empty path is never scannable");
        assert!(
            !is_scan_dir("/nonexistent/arai-cwdchanged-guard-xyz"),
            "a non-existent path must not reach Command::current_dir"
        );
        assert!(
            !is_scan_dir(&a_file),
            "a regular file is not a directory and must not be scanned"
        );
    }

    #[test]
    fn test_known_hook_event_covers_new_observability_events() {
        // Regression guard: the fail-closed wrapper uses this allow-list
        // to decide whether to propagate the event name to `event_hint`.
        // Dropping any of these would cause their stdouts to be treated
        // as PreToolUse-default in the panic path, which is the wrong
        // fail mode for observability events.
        assert_eq!(known_hook_event("FileChanged"), Some("FileChanged"));
        assert_eq!(
            known_hook_event("InstructionsLoaded"),
            Some("InstructionsLoaded")
        );
        assert_eq!(known_hook_event("CwdChanged"), Some("CwdChanged"));
        assert_eq!(known_hook_event("PostToolBatch"), Some("PostToolBatch"));
        assert_eq!(
            known_hook_event("PermissionDenied"),
            Some("PermissionDenied")
        );
        assert_eq!(known_hook_event("BogusEvent"), None);
    }

    // ---------------------------------------------------------------------------
    // Grok exit-code tests (AC1–AC6)
    // ---------------------------------------------------------------------------

    /// AC1: Grok + PreToolUse + deny → exit 2.
    /// AC2: Grok + PreToolUse + allow → exit 0.
    /// AC3: Claude + PreToolUse + deny → exit 0 (regression guard: never non-zero
    ///      for Claude).
    /// AC6: Grok + PostToolUse/UserPromptSubmit → exit 0.
    /// These are all pure table-driven tests against `desired_exit_code`.
    #[test]
    fn desired_exit_code_truth_table() {
        // AC1: Grok PreToolUse deny → 2
        assert_eq!(
            desired_exit_code(Host::Grok, "PreToolUse", true),
            2,
            "AC1: Grok PreToolUse deny must be exit 2"
        );
        // AC2: Grok PreToolUse allow → 0
        assert_eq!(
            desired_exit_code(Host::Grok, "PreToolUse", false),
            0,
            "AC2: Grok PreToolUse allow must be exit 0"
        );
        // AC3: Claude PreToolUse deny → 0 (hard regression guard)
        assert_eq!(
            desired_exit_code(Host::Claude, "PreToolUse", true),
            0,
            "AC3: Claude PreToolUse deny must be exit 0"
        );
        assert_eq!(
            desired_exit_code(Host::Unknown, "PreToolUse", true),
            0,
            "AC3-variant: Unknown host PreToolUse deny must be exit 0"
        );
        // AC4/AC5: error-path host detection feeds into desired_exit_code with
        // deny_outcome=true, event="PreToolUse".  Grok error → 2, Claude → 0.
        assert_eq!(
            desired_exit_code(Host::Grok, "PreToolUse", true),
            2,
            "AC4: Grok error path PreToolUse → exit 2"
        );
        assert_eq!(
            desired_exit_code(Host::Claude, "PreToolUse", true),
            0,
            "AC5: Claude error path PreToolUse → exit 0"
        );
        // AC6: Grok PostToolUse/UserPromptSubmit → 0 regardless of deny
        assert_eq!(
            desired_exit_code(Host::Grok, "PostToolUse", true),
            0,
            "AC6: Grok PostToolUse deny must be exit 0"
        );
        assert_eq!(
            desired_exit_code(Host::Grok, "PostToolUse", false),
            0,
            "AC6: Grok PostToolUse allow must be exit 0"
        );
        assert_eq!(
            desired_exit_code(Host::Grok, "UserPromptSubmit", true),
            0,
            "AC6: Grok UserPromptSubmit deny must be exit 0"
        );
        assert_eq!(
            desired_exit_code(Host::Grok, "UserPromptSubmit", false),
            0,
            "AC6: Grok UserPromptSubmit allow must be exit 0"
        );
        // Exhaustive: allow is always 0 for every host/event except Grok+Pre+deny
        assert_eq!(
            desired_exit_code(Host::Copilot, "PreToolUse", true),
            0,
            "Copilot successful deny stays exit 0; exit 2 is the error path only"
        );
        for host in [Host::Grok, Host::Claude, Host::Unknown, Host::Copilot] {
            for event in ["PreToolUse", "PostToolUse", "UserPromptSubmit"] {
                for deny in [false, true] {
                    let code = desired_exit_code(host, event, deny);
                    let expect_2 = host == Host::Grok && event == "PreToolUse" && deny;
                    assert_eq!(
                        code,
                        if expect_2 { 2 } else { 0 },
                        "desired_exit_code({host:?}, {event}, {deny}) wrong"
                    );
                }
            }
        }
    }

    /// Grok host detection via `GROK_HOOK_EVENT` and `GROK_SESSION_ID`.
    /// Serialised via a static mutex to avoid races with other env-var tests.
    /// Uses only std — no new crate dependency introduced.
    #[test]
    fn detect_host_grok_env_vars() {
        // Serialise all env-var-dependent tests in this module.
        static ENV_MUTEX: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        let mutex = ENV_MUTEX.get_or_init(|| std::sync::Mutex::new(()));
        let _guard = mutex.lock().unwrap_or_else(|p| p.into_inner());

        // Ensure clean state first.
        std::env::remove_var("GROK_HOOK_EVENT");
        std::env::remove_var("GROK_SESSION_ID");
        std::env::remove_var("CLAUDE_PROJECT_DIR");
        std::env::remove_var("CLAUDE_PLUGIN_ROOT");

        // Neither Grok nor Claude env vars set → Unknown (no hook_event_name in Null).
        assert_eq!(detect_host(&Value::Null), Host::Unknown);

        // GROK_HOOK_EVENT set → Grok (AC1, AC4 precondition).
        std::env::set_var("GROK_HOOK_EVENT", "PreToolUse");
        assert_eq!(detect_host(&Value::Null), Host::Grok);
        std::env::remove_var("GROK_HOOK_EVENT");

        // GROK_SESSION_ID set → Grok.
        std::env::set_var("GROK_SESSION_ID", "abc123");
        assert_eq!(detect_host(&Value::Null), Host::Grok);
        std::env::remove_var("GROK_SESSION_ID");

        // Neither set → not Grok; Claude detection via hook_event_name field
        // (AC3, AC5 precondition: no GROK_* vars → Claude or Unknown host).
        let with_hook_field = serde_json::json!({ "hook_event_name": "PreToolUse" });
        assert_eq!(detect_host(&with_hook_field), Host::Claude);

        // Neither GROK nor CLAUDE vars; no hook_event_name → Unknown.
        assert_eq!(detect_host(&Value::Null), Host::Unknown);

        // Copilot's CLI can inherit CLAUDE_PROJECT_DIR. The camelCase shape
        // still selects Copilot, including after the marker is stamped.
        std::env::set_var("CLAUDE_PROJECT_DIR", "/tmp/project");
        let copilot = serde_json::json!({
            "sessionId": "s",
            "toolName": "bash",
            "toolArgs": {"command": "ls"}
        });
        assert_eq!(detect_host(&copilot), Host::Copilot);
        let mut stamped = copilot.clone();
        crate::copilot::canonicalize(&mut stamped);
        assert_eq!(detect_host(&stamped), Host::Copilot);
        let cursor = serde_json::json!({
            "cursor_version": "1",
            "hook_event_name": "preToolUse",
            "tool_name": "Shell",
            "tool_input": {"command": "ls"}
        });
        assert_eq!(detect_host(&cursor), Host::Cursor);
        std::env::remove_var("CLAUDE_PROJECT_DIR");
    }

    #[test]
    fn unparsed_tool_args_is_copilot_only_without_other_host_markers() {
        assert_eq!(
            host_from_raw(r#"{"toolName":"bash","toolArgs":{"command":"ls"}"#),
            Some(Host::Copilot)
        );
        assert_eq!(
            host_from_raw(
                r#"{"hook_event_name":"PreToolUse","tool_input":{"command":"x","toolArgs":{"command":"ls"}"#
            ),
            None
        );
        assert_eq!(
            host_from_raw(
                r#"{"hookEventName":"pre_tool_use","toolInput":{"toolArgs":{"command":"ls"}"#
            ),
            None
        );
        assert_eq!(
            host_from_raw(r#"{"cursor_version":"1","toolArgs":{}"#),
            Some(Host::Cursor)
        );
    }
}
