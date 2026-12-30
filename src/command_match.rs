//! Does a shell command actually do what a prohibition names?
//!
//! `guardrails::relevance_score` pairs a rule with a command by its
//! `<tool> <subcommand>` phrase.  On its own that makes "never run
//! `git push --force`" deny every `git push`.  This module is the second
//! gate: when a prohibition is about particular flags, or a nested subcommand
//! such as `docker system prune`, the command has to use one of them.
//!
//! The gate only ever lets a command through, so both halves are built to be
//! wrong in one direction:
//!
//! * **Rules.** A flag narrows a prohibition only when it is attached to the
//!   command: `git push --force`, `git push with --force`, `--force with git
//!   push`.  In "never run git push, even with --dry-run" it is not, and the
//!   rule keeps covering every push.
//! * **Commands.** Flags that come out of a variable, text that cannot be
//!   split reliably, and short flags of unknown meaning all count against the
//!   command.
//!
//! It is not a shell.  It reads common POSIX and PowerShell syntax.

use std::collections::HashSet;

use crate::guardrails::{shell_tokenize, PHRASE_STOPWORDS};
use crate::parser::KNOWN_TOOLS;

/// Stands in for the output of `$(...)` or backticks inside a token.
const SUBSTITUTED: char = '\u{1}';

/// How deeply quoted command strings (`bash -c '...'`) are followed.
const MAX_DEPTH: usize = 4;

/// How far past a tool name its subcommand is looked for.
const MAX_GLOBAL_ARGS: usize = 64;

/// Tools whose long flags take one dash, so `-race` is not `-r -a -c -e`.
const SINGLE_DASH_TOOLS: &[&str] = &["go", "java", "terraform"];

/// What short flags mean: `(tool, subcommand, "long:short ...")`, where the
/// subcommand may include a nested one and `*` covers the rest of the tool.
///
/// A name without a letter is known to have no short form, which stops `-a`
/// (`--all`) being mistaken for `--amend`.  Names sharing a letter or symbol
/// are the same flag.  Anything not listed is treated as a possible match, so
/// a missing entry over-blocks, but a **wrong entry lets commands through**:
/// under `*`, list only letters that mean the same in every subcommand.
const FLAGS: &[(&str, &str, &str)] = &[
    (
        "git",
        "add",
        "all:A no-ignore-removal:A force:f patch:p interactive:i update:u intent-to-add:N edit:e \
         dry-run:n verbose:v",
    ),
    (
        "git",
        "branch",
        "delete:d force:f move:m copy:c all:a remotes:r set-upstream-to:u track:t verbose:v \
         quiet:q list:l show-current merged no-merged unset-upstream",
    ),
    (
        "git",
        "checkout",
        "force:f patch:p track:t quiet:q merge:m detach:d ours:2 theirs:3 orphan",
    ),
    (
        "git",
        "clean",
        "force:f dry-run:n interactive:i exclude:e quiet:q",
    ),
    (
        "git",
        "commit",
        "no-verify:n all:a message:m signoff:s gpg-sign:S file:F patch:p include:i only:o \
         verbose:v quiet:q reuse-message:C reedit-message:c template:t untracked-files:u edit:e \
         amend no-gpg-sign no-edit allow-empty allow-empty-message fixup squash author date \
         dry-run reset-author no-signoff",
    ),
    ("git", "diff", "cached:= staged:= patch:p unified:U"),
    (
        "git",
        "fetch",
        "force:f prune:p tags:t no-tags:n prune-tags:P jobs:j append:a all depth unshallow",
    ),
    (
        "git",
        "merge",
        "message:m strategy:s strategy-option:X edit:e gpg-sign:S file:F no-stat:n no-verify \
         no-ff ff-only squash abort no-commit allow-unrelated-histories no-gpg-sign",
    ),
    (
        "git",
        "pull",
        "rebase:r force:f strategy:s strategy-option:X no-rebase ff-only no-ff all autostash",
    ),
    (
        "git",
        "push",
        "force:f delete:d set-upstream:u dry-run:n quiet:q verbose:v push-option:o no-verify all \
         tags mirror prune atomic force-with-lease force-if-includes follow-tags signed",
    ),
    (
        "git",
        "rebase",
        "interactive:i exec:x force-rebase:f no-ff:f merge:m strategy:s strategy-option:X \
         rebase-merges:r gpg-sign:S no-verify onto root abort skip continue autosquash autostash \
         update-refs",
    ),
    (
        "git",
        "reset",
        "patch:p quiet:q intent-to-add:N hard soft mixed merge keep",
    ),
    (
        "git",
        "restore",
        "staged:S worktree:W source:s patch:p quiet:q merge:m ours:2 theirs:3",
    ),
    ("git", "rm", "force:f dry-run:n quiet:q cached"),
    (
        "git",
        "stash",
        "include-untracked:u all:a patch:p keep-index:k staged:S message:m quiet:q",
    ),
    (
        "git",
        "switch",
        "create:c force-create:C force:f discard-changes:f detach:d track:t merge:m quiet:q orphan",
    ),
    (
        "git",
        "tag",
        "delete:d force:f annotate:a sign:s message:m list:l file:F local-user:u verify:v",
    ),
    ("git", "worktree", "force:f"),
    (
        "docker",
        "build",
        "tag:t file:f quiet:q memory:m no-cache pull push build-arg platform",
    ),
    (
        "docker",
        "compose",
        "volumes:v detach:d force-recreate remove-orphans no-cache no-deps rmi build",
    ),
    (
        "docker",
        "exec",
        "detach:d env:e interactive:i tty:t user:u workdir:w privileged",
    ),
    (
        "docker",
        "logs",
        "follow:f tail:n timestamps:t since until details",
    ),
    (
        "docker",
        "ps",
        "all:a filter:f last:n latest:l quiet:q size:s no-trunc",
    ),
    ("docker", "rm", "force:f volumes:v link:l"),
    ("docker", "rmi", "force:f no-prune"),
    (
        "docker",
        "run",
        "volume:v detach:d env:e interactive:i tty:t publish:p publish-all:P user:u workdir:w \
         hostname:h memory:m label:l attach:a network:= net:= privileged rm pid ipc cap-add \
         cap-drop mount gpus platform entrypoint security-opt device init read-only restart name",
    ),
    ("docker", "system", "all:a force:f verbose:v volumes filter"),
    ("docker", "volume rm", "force:f"),
    (
        "kubectl",
        "apply",
        "filename:f selector:l prune force server-side dry-run force-conflicts all",
    ),
    (
        "kubectl",
        "delete",
        "filename:f selector:l force all now grace-period dry-run cascade wait ignore-not-found",
    ),
    ("kubectl", "exec", "stdin:i tty:t quiet:q"),
    (
        "kubectl",
        "logs",
        "follow:f previous:p selector:l tail since timestamps all-containers",
    ),
    (
        "kubectl",
        "*",
        "namespace:n all-namespaces:A output:o recursive:R container:c context kubeconfig",
    ),
    ("npm", "*", NPM_FLAGS),
    (
        "pnpm",
        "*",
        "global:g save-dev:D save-prod:P save-optional:O save-exact:E recursive:r filter:F \
         workspace-root:w ignore-scripts frozen-lockfile no-frozen-lockfile",
    ),
    (
        "yarn",
        "*",
        "dev:D exact:E peer:P optional:O ignore-scripts frozen-lockfile immutable",
    ),
    (
        "pip",
        "*",
        "upgrade:U editable:e requirement:r constraint:c target:t index-url:i find-links:f \
         ignore-installed:I yes:y quiet:q verbose:v user pre no-deps break-system-packages \
         force-reinstall no-cache-dir extra-index-url trusted-host",
    ),
    ("cargo", "install", "force:f"),
    (
        "cargo",
        "*",
        "release:r package:p features:F jobs:j dry-run:n quiet:q verbose:v workspace:= all:= \
         allow-dirty no-verify all-features no-default-features all-targets locked offline frozen \
         no-fail-fast no-run fix",
    ),
    (
        "gh",
        "pr merge",
        "squash:s merge:m rebase:r delete-branch:d body:b subject:t author-email:A body-file:F \
         admin auto disable-auto match-head-commit",
    ),
    (
        "gh",
        "pr create",
        "draft:d body:b title:t body-file:F base:B head:H fill:f reviewer:r assignee:a label:l \
         milestone:m project:p web:w",
    ),
    ("gh", "auth status", "show-token:t active:a hostname:h"),
    ("gh", "repo delete", "yes"),
    (
        "helm",
        "install",
        "values:f generate-name:g force no-hooks wait atomic set dry-run",
    ),
    (
        "helm",
        "upgrade",
        "values:f install:i force no-hooks wait atomic set dry-run reuse-values",
    ),
    ("helm", "*", "namespace:n"),
    (
        "curl",
        "*",
        "insecure:k location:L silent:s show-error:S fail:f output:o remote-name:O header:H \
         data:d request:X user:u include:i head:I verbose:v form:F cookie:b cookie-jar:c \
         user-agent:A proxy:x max-time:m upload-file:T range:r get:G referer:e cert:E config:K \
         write-out:w compressed retry connect-timeout data-raw data-binary data-urlencode \
         proxy-insecure cacert location-trusted",
    ),
    (
        "apt",
        "*",
        "yes:y assume-yes:y quiet:q fix-broken:f no-install-recommends",
    ),
    (
        "dnf",
        "*",
        "assumeyes:y quiet:q verbose:v assumeno setopt nogpgcheck",
    ),
    (
        "yum",
        "*",
        "assumeyes:y quiet:q verbose:v assumeno setopt nogpgcheck",
    ),
    (
        "pytest",
        "*",
        "exitfirst:x verbose:v quiet:q maxfail pdb tb cov lf ff durations",
    ),
    (
        "deno",
        "*",
        "allow-all:A allow-read:R allow-write:W allow-net:N allow-env:E allow-sys:S allow-run \
         allow-ffi quiet:q config:c reload:r no-check no-prompt",
    ),
    (
        "node",
        "*",
        "eval:e print:p require:r check:c interactive:i",
    ),
];

/// npm expands these for every command.
const NPM_FLAGS: &str = "force:f global:g save:S save-dev:D save-exact:E save-optional:O \
     save-prod:P save-bundle:B yes:y workspace:w long:l legacy-peer-deps ignore-scripts no-save \
     access omit no-audit no-fund unsafe-perm include registry tag otp dry-run";

/// Subcommands that have subcommands of their own.  Only these words are
/// treated as nested subcommands; in "never use git stash carelessly" the
/// last word is prose and must not narrow the rule.
const NESTED: &[(&str, &str, &str)] = &[
    ("docker", "system", "prune df info events"),
    ("docker", "compose", "up down run exec build pull push stop start restart rm kill logs ps config create cp images"),
    ("docker", "container", "prune rm stop kill start restart ls list run exec create inspect logs"),
    ("docker", "image", "prune rm push pull build ls list tag load save import inspect"),
    ("docker", "volume", "prune rm remove create ls list inspect"),
    ("docker", "network", "prune rm create ls list connect disconnect inspect"),
    ("docker", "builder", "prune build"),
    ("docker", "buildx", "prune build bake rm create use ls inspect"),
    ("gh", "auth", "login logout refresh status token switch setup-git"),
    ("gh", "issue", "create close delete edit list view comment reopen transfer lock unlock"),
    ("gh", "pr", "create merge close reopen review edit view list checkout diff checks status comment ready lock unlock"),
    ("gh", "release", "create delete edit upload download list view"),
    ("gh", "repo", "create delete archive unarchive rename edit view list clone fork sync"),
    ("gh", "run", "rerun cancel delete download list view watch"),
    ("gh", "secret", "set delete remove list"),
    ("gh", "workflow", "run enable disable list view"),
    ("git", "reflog", "expire delete show exists"),
    ("git", "remote", "add remove rm rename set-url set-head show prune update get-url"),
    ("git", "stash", "push pop apply drop clear list show branch save create store"),
    ("git", "submodule", "add init update deinit status sync foreach set-url"),
    ("git", "worktree", "add remove list prune move lock unlock repair"),
    ("go", "mod", "tidy vendor download edit init verify why graph"),
    ("helm", "repo", "add remove update list index"),
    ("kubectl", "config", "use-context set-context delete-context get-contexts current-context view set unset delete-cluster"),
    ("kubectl", "rollout", "restart undo status history pause resume"),
    ("npm", "audit", "fix signatures"),
    ("npm", "cache", "clean clear add verify ls"),
    ("terraform", "state", "rm mv push pull list show replace-provider"),
    ("terraform", "workspace", "delete new select list show"),
    ("uv", "pip", "install uninstall sync compile freeze list show tree check"),
];

fn nested_subcommands(tool: &str, sub: &str) -> &'static str {
    NESTED
        .iter()
        .find(|(t, s, _)| *t == tool && *s == sub)
        .map_or("", |(_, _, words)| words)
}

fn listed(words: &str, word: &str) -> bool {
    words.split_whitespace().any(|w| w == word)
}

/// A word in plain lower case, without punctuation around it.
fn bare(word: &str) -> String {
    word.to_lowercase()
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Flag {
    double_dash: bool,
    /// Name without dashes, in its original case.
    name: String,
    /// `client` in `--dry-run=client`.
    value: Option<String>,
    /// The name is built at run time (`--$MODE`), so it could be anything.
    unknown: bool,
}

impl Flag {
    fn long(name: &str) -> Self {
        Flag {
            double_dash: true,
            name: name.to_string(),
            value: None,
            unknown: false,
        }
    }

    /// The flag that `text` starts with.
    fn parse(text: &str) -> Option<Self> {
        let double_dash = text.starts_with("--");
        let rest = text.strip_prefix(if double_dash { "--" } else { "-" })?;
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))
            .unwrap_or(rest.len());
        let (name, after) = rest.split_at(end);
        let computed = after.starts_with(['$', '{', '`', SUBSTITUTED]);
        if name.starts_with('-') || (name.is_empty() && !computed) {
            return None;
        }
        Some(Flag {
            double_dash,
            name: name.to_string(),
            value: after.strip_prefix('=').map(str::to_lowercase),
            unknown: computed && (double_dash || name.is_empty()),
        })
    }

    /// Single-letter options in this token: `-am` gives `a` and `m`.
    fn letters<'a>(&'a self, terms: &Terms) -> impl Iterator<Item = char> + 'a {
        // `git commit -mnotes`: the rest of the token is the message.
        let takes_value = if terms.tool == "git" && terms.sub == "commit" {
            "mFCctuS"
        } else {
            ""
        };
        let mut done = self.double_dash;
        self.name.chars().take_while(move |c| {
            let keep = !done && c.is_ascii_alphanumeric();
            done |= takes_value.contains(*c);
            keep
        })
    }

    /// `--dry-run=false` and friends.
    fn switched_off(&self) -> bool {
        matches!(
            self.value.as_deref(),
            Some("" | "false" | "none" | "no" | "off" | "0")
        )
    }
}

/// Every flag in `text`, including ones inside `{a,--b}`, `${X:---flag}` and
/// `NAME=--flag`.
fn flags_in(text: &str) -> Vec<Flag> {
    let is_name = |c: char| c.is_alphanumeric() || c == '_';
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find('-') {
        let start = text.len() - rest.len() + at;
        let dashes = rest[at..].bytes().take_while(|b| *b == b'-').count();
        let before = &text[..start];
        let previous = before.chars().next_back();
        // `$E--force`: the variable may be empty.
        let after_variable =
            before.contains('$') && before.trim_end_matches(is_name).ends_with(['$', '{', ':']);
        if dashes > 2 || after_variable || !previous.is_some_and(|c| is_name(c) || c == '.') {
            let flag_at = start + dashes.saturating_sub(2);
            found.extend(Flag::parse(&text[flag_at..]));
            // In `${X:--f}` one of the dashes is the operator.
            if dashes == 2 && previous == Some(':') {
                found.extend(Flag::parse(&text[start + 1..]));
            }
        }
        let name = rest[at + dashes..]
            .find(|c: char| !(is_name(c) || c == '-'))
            .unwrap_or(rest.len() - at - dashes);
        rest = &rest[at + dashes + name..];
    }
    found
}

fn unique(flags: impl IntoIterator<Item = Flag>) -> Vec<Flag> {
    let mut seen = HashSet::new();
    flags
        .into_iter()
        .map(|flag| Flag {
            value: None,
            ..flag
        })
        .filter(|flag| seen.insert(flag.clone()))
        .collect()
}

/// What the flags of one command mean.
struct Terms<'a> {
    tool: &'a str,
    sub: &'a str,
    /// Long names with their short form, most specific table first.
    known: Vec<(&'static str, Option<char>)>,
}

impl<'a> Terms<'a> {
    fn new(tool: &'a str, sub: &'a str, nested: &str) -> Self {
        let mut known: Vec<(&str, Option<char>)> = Vec::new();
        for key in [format!("{sub} {nested}"), sub.to_string(), "*".to_string()] {
            let specific = known.len();
            let table = FLAGS.iter().find(|(t, s, _)| *t == tool && *s == key);
            for entry in table.map_or("", |(_, _, flags)| flags).split_whitespace() {
                let (name, short) = entry.split_once(':').unwrap_or((entry, ""));
                let short = short.chars().next();
                let overridden = known[..specific]
                    .iter()
                    .any(|(n, s)| *n == name || (short.is_some() && *s == short));
                if !overridden {
                    known.push((name, short));
                }
            }
        }
        Terms { tool, sub, known }
    }

    /// `None` when the long flag is not in the tables.
    fn short_form(&self, long: &str) -> Option<Option<char>> {
        let long = long.to_ascii_lowercase();
        self.known.iter().find(|(n, _)| *n == long).map(|(_, s)| *s)
    }

    fn long_is_letter(&self, long: &str, letter: char, strict: bool) -> bool {
        match self.short_form(long) {
            Some(short) => short == Some(letter),
            None => !strict && !self.known.iter().any(|(_, s)| *s == Some(letter)),
        }
    }

    /// Whether `have` (from a command) is `want` (from a rule).  Strict
    /// comparison accepts only names and short forms that are certain.
    fn same(&self, want: &Flag, have: &Flag, strict: bool) -> bool {
        if have.unknown {
            return !strict;
        }
        if want.name == have.name && (want.double_dash == have.double_dash || want.name.len() > 1) {
            return true;
        }
        if SINGLE_DASH_TOOLS.contains(&self.tool) {
            return false;
        }
        // Tools accept shortened long flags (`--no-verif`), and longer ones are
        // usually variants of the same thing (`--force-with-lease`).
        let related = |a: &str, b: &str| {
            let (a, b) = (a.to_ascii_lowercase(), b.to_ascii_lowercase());
            let alias = matches!((self.short_form(&a), self.short_form(&b)),
                (Some(Some(x)), Some(Some(y))) if x == y);
            a == b || alias || (!strict && (a.starts_with(&b) || b.starts_with(&format!("{a}-"))))
        };
        // `-auto-approve` and `-delete` are whole words, `-fdx` is a cluster.
        let word = |f: &Flag| f.double_dash || f.name.contains('-') || f.name.len() > 4;
        match (word(want), word(have)) {
            (true, true) => {
                related(&want.name, &have.name)
                    || (!have.double_dash
                        && have
                            .letters(self)
                            .any(|c| self.long_is_letter(&want.name, c, strict)))
            }
            (true, false) => have
                .letters(self)
                .any(|c| self.long_is_letter(&want.name, c, strict)),
            (false, true) if have.double_dash => want.letters(self).any(|c| {
                self.long_is_letter(&have.name, c, strict)
                    || self
                        .known
                        .iter()
                        .any(|(name, short)| *short == Some(c) && related(name, &have.name))
            }),
            (false, _) => want
                .letters(self)
                .any(|c| have.letters(self).any(|h| h == c)),
        }
    }
}

/// One run of separators-free shell text.
#[derive(Debug)]
struct Segment {
    tokens: Vec<String>,
    /// Positions of known tools in `tokens`.
    tools: Vec<(usize, &'static str)>,
    /// False when the text around it could not be split reliably.
    readable: bool,
    /// Comes from inside a quoted string or heredoc.
    quoted: bool,
}

/// A shell command, split into segments.
#[derive(Debug, Default)]
pub(crate) struct ShellCommand {
    segments: Vec<Segment>,
    /// Flags that a variable, a loop or a pipe can hand to another segment.
    carried: Vec<Flag>,
    /// Every flag in the text.
    everywhere: Vec<Flag>,
    /// Flags that configuration or the environment switches on for a tool.
    ambient: Vec<(&'static str, Flag)>,
    defines_function: bool,
    /// Runs text as a command (`| sh`, `eval`), which may be put together from
    /// several strings.
    evaluates: bool,
}

/// One use of a tool in a [`Segment`].
struct Use<'a> {
    tool: &'a str,
    /// Everything after the tool name.
    args: &'a [String],
    /// Where in `args` the subcommand's own arguments start.
    own: usize,
    after_xargs: bool,
    readable: bool,
    quoted: bool,
}

impl ShellCommand {
    /// The command behind a canonical `Bash` tool call.
    pub(crate) fn from_tool_input(tool_name: &str, input: &serde_json::Value) -> Option<Self> {
        if tool_name != "Bash" {
            return None;
        }
        input.get("command")?.as_str().map(Self::parse)
    }

    pub(crate) fn parse(input: &str) -> Self {
        let mut command = ShellCommand {
            everywhere: unique(flags_in(input)),
            defines_function: input.contains("()")
                || input
                    .split_whitespace()
                    .any(|w| w.eq_ignore_ascii_case("function")),
            ..ShellCommand::default()
        };
        let mut seen = HashSet::new();
        let mut pending = vec![(input.to_string(), 0)];
        while let Some((text, depth)) = pending.pop() {
            if !seen.insert(text.clone()) {
                continue;
            }
            // `\` and the backtick mean different things to POSIX shells and
            // PowerShell, and nothing says which one will run this.
            let posix = split(&text, false);
            let powershell = text
                .contains(['\\', '`'])
                .then(|| split(&text, true))
                .filter(|split| split.readable);
            for split in [Some(posix), powershell].into_iter().flatten() {
                let mut nested = split.documents;
                for (text, is_list) in &split.segments {
                    let tokens = shell_tokenize(text);
                    if *is_list {
                        command
                            .carried
                            .extend(tokens.iter().flat_map(|t| flags_in(t)));
                    }
                    collect_carried(&tokens, &mut command.carried);
                    collect_ambient(&tokens, &mut command.ambient);
                    // `bash -c '...'`, `eval "..."`.  Which strings get
                    // executed is not knowable, so all of them are read.
                    nested.extend(
                        tokens
                            .iter()
                            .filter(|t| t.contains(char::is_whitespace))
                            .cloned(),
                    );
                    command.evaluates |= tokens.iter().any(|t| runs_text(t));
                    command
                        .segments
                        .push(Segment::new(tokens, split.readable, depth > 0));
                }
                if depth < MAX_DEPTH {
                    pending.extend(nested.into_iter().map(|text| (text, depth + 1)));
                }
            }
        }
        command.carried = unique(command.carried);
        command
    }

    /// The uses of `tool`, or of its subcommand `sub`.  Within one segment the
    /// first use sees every later argument, so it stands for the rest.
    fn uses<'a>(&'a self, tool: &'a str, sub: Option<&'a str>) -> impl Iterator<Item = Use<'a>> {
        self.segments.iter().filter_map(move |segment| {
            segment
                .tools
                .iter()
                .filter(|(_, name)| *name == tool)
                .find_map(|(i, _)| {
                    let args = &segment.tokens[i + 1..];
                    Some(Use {
                        tool,
                        args,
                        own: match sub {
                            Some(sub) => subcommands(args).find(|(_, word)| word == sub)?.0 + 1,
                            None => 0,
                        },
                        after_xargs: segment.tokens[..*i].iter().any(|t| t == "xargs"),
                        readable: segment.readable,
                        quoted: segment.quoted,
                    })
                })
        })
    }

    /// Whether this use may carry a flag that satisfies `test`.
    fn may_use(&self, used: &Use, terms: &Terms, test: &dyn Fn(&Flag) -> bool) -> bool {
        // A variable, substitution or splat could turn into a flag.  A redirect
        // target (`> $LOG`) cannot.
        let computed = used.args.iter().enumerate().any(|(n, token)| {
            (n == 0 || !used.args[n - 1].ends_with(['>', '<']))
                && !token.contains(char::is_whitespace)
                && (token.contains(['$', SUBSTITUTED]) || token.starts_with('@'))
        });
        let anything = !used.readable
            || (computed && self.defines_function)
            || (used.quoted && self.evaluates)
            || used.args.iter().any(|token| passes_on_arguments(token));
        used.flags().iter().any(test)
            || used.implied(terms).iter().any(test)
            || self
                .ambient
                .iter()
                .any(|(tool, flag)| *tool == used.tool && test(flag))
            || ((computed || used.after_xargs) && self.carried.iter().any(test))
            || (anything && self.everywhere.iter().any(test))
    }
}

impl Segment {
    fn new(tokens: Vec<String>, readable: bool, quoted: bool) -> Self {
        let tools = tokens
            .iter()
            .enumerate()
            .filter_map(|(i, token)| {
                let name = token.trim_start_matches(['{', '(', '&', '!']);
                let name = name.rsplit(['/', '\\']).next()?.to_lowercase();
                let tool = KNOWN_TOOLS.iter().find(|tool| **tool == name)?;
                Some((i, *tool))
            })
            .collect();
        Segment {
            tokens,
            tools,
            readable,
            quoted,
        }
    }
}

impl Use<'_> {
    /// Flags written on the command itself.
    fn flags(&self) -> Vec<Flag> {
        self.args
            .iter()
            .flat_map(|token| match Flag::parse(token) {
                Some(flag) => vec![flag],
                None if token.contains(char::is_whitespace) => Vec::new(),
                None if token.contains(['$', '{', SUBSTITUTED]) => flags_in(token),
                None => Vec::new(),
            })
            .collect()
    }

    fn words(&self) -> impl Iterator<Item = &String> {
        self.args[self.own..].iter().filter(|t| !t.starts_with('-'))
    }

    /// Other ways of asking for the same thing, as the flags they stand for.
    fn implied(&self, terms: &Terms) -> Vec<Flag> {
        let flags = self.flags();
        let has = |name: &str| flags.iter().any(|f| terms.same(&Flag::long(name), f, true));
        let letter = |c: char| flags.iter().any(|f| f.letters(terms).any(|l| l == c));
        let word = |test: &dyn Fn(&str) -> bool| self.words().any(|w| test(w));
        let names: &[&str] = match (terms.tool, terms.sub) {
            // A `+` refspec and `--mirror` both overwrite the remote.
            ("git", "push") if word(&|w| w.starts_with('+')) || has("mirror") => &["force"],
            ("git", "push") if word(&|w| w.starts_with(':') && w.len() > 1) => &["delete"],
            ("git", "add") => {
                let everything = word(&|w| {
                    matches!(
                        w.trim_end_matches('/'),
                        "." | ".." | "" | "*" | "./*" | ":" | "$PWD" | "${PWD}" | "\u{1}"
                    ) || w.starts_with(":(top")
                });
                if everything {
                    &["all"]
                } else {
                    &[]
                }
            }
            // -D is --delete --force; -M and -C force a move or copy.
            ("git", "branch") if letter('D') => &["delete", "force"],
            ("git", "branch") if letter('M') || letter('C') => &["force"],
            ("git", "branch") if has("delete") && has("force") => &["D"],
            ("npm", _) => {
                let location = self.args.iter().position(|t| t.starts_with("--location"));
                let global = location.is_some_and(|at| {
                    self.args[at..]
                        .iter()
                        .take(2)
                        .any(|t| t.ends_with("global"))
                });
                if global {
                    &["global"]
                } else {
                    &[]
                }
            }
            _ => &[],
        };
        names
            .iter()
            .map(|name| Flag {
                double_dash: name.len() > 1,
                ..Flag::long(name)
            })
            .collect()
    }
}

/// Words that may be the subcommand, with their positions.  After a flag it is
/// unknown whether a word is that flag's value, so the search goes on.
fn subcommands(args: &[String]) -> impl Iterator<Item = (usize, String)> + '_ {
    let mut after_flag = false;
    let mut done = false;
    args.iter()
        .enumerate()
        .take(MAX_GLOBAL_ARGS)
        .filter_map(move |(i, token)| {
            // `cargo +nightly test`
            if done || token.starts_with('+') {
                return None;
            }
            if token.starts_with('-') {
                after_flag = !token.contains('=');
                return None;
            }
            done = !after_flag;
            after_flag = false;
            Some((i, bare(token)))
        })
}

/// `"$@"`, `$*`, `$1`, `@args`: arguments given somewhere else in the script.
fn passes_on_arguments(token: &str) -> bool {
    let lower = token.to_lowercase();
    lower.starts_with("@args")
        || lower.starts_with("@psboundparameters")
        || lower.match_indices('$').any(|(i, _)| {
            let name = lower[i + 1..].trim_start_matches('{');
            name.starts_with("args")
                || name.starts_with(|c: char| "@*".contains(c) || c.is_ascii_digit())
        })
}

/// A program or builtin that runs the text it is given.
fn runs_text(token: &str) -> bool {
    let name = token.rsplit('/').next().unwrap_or(token).to_lowercase();
    matches!(
        name.as_str(),
        "sh" | "bash"
            | "zsh"
            | "dash"
            | "eval"
            | "iex"
            | "invoke-expression"
            | "pwsh"
            | "powershell"
    )
}

/// Flags in a segment that sets a variable, loops over a list or prints text.
fn collect_carried(tokens: &[String], out: &mut Vec<Flag>) {
    let all =
        |tokens: &[String]| -> Vec<Flag> { tokens.iter().flat_map(|t| flags_in(t)).collect() };
    if tokens.first().is_some_and(|t| t.starts_with('-'))
        || tokens
            .iter()
            .take(2)
            .any(|t| matches!(t.to_lowercase().as_str(), "for" | "foreach" | "select"))
    {
        out.extend(all(tokens));
        return;
    }
    for (i, token) in tokens.iter().enumerate() {
        let rest = &tokens[i + 1..];
        match token.to_lowercase().as_str() {
            "echo" | "printf" | "write-output" | "set-variable" | "new-variable" => {
                let own = rest
                    .iter()
                    .take_while(|t| t.starts_with('-') && t[1..].chars().all(|c| "neE".contains(c)))
                    .count();
                out.extend(all(&rest[own..]));
            }
            "set" => {
                if let Some(end) = rest.iter().position(|t| t == "--") {
                    out.extend(all(&rest[end + 1..]));
                }
            }
            _ if token.contains("<<<") => out.extend(all(rest)),
            // PowerShell: `if ($x) { '--force' }`
            _ if token.ends_with('{') && rest.first().is_some_and(|t| t.starts_with('-')) => {
                out.extend(all(rest));
            }
            // PowerShell: `$f = '--force'`
            _ if token.starts_with('$') || token.contains("]$") => {
                if token.contains('=') || rest.first().is_some_and(|t| t.starts_with(['=', '+'])) {
                    out.extend(all(&tokens[i..]));
                }
            }
            _ => {
                if let Some((name, value)) = token.split_once('=') {
                    let is_name =
                        |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '{');
                    if !name.is_empty() && name.chars().all(is_name) {
                        out.extend(flags_in(value));
                        // `ref=+main; git push origin $ref`
                        if value.starts_with('+') {
                            out.push(Flag::long("force"));
                        }
                    }
                }
            }
        }
    }
}

/// Settings that do what a flag does: `HUSKY=0`, `git config core.hooksPath`.
fn collect_ambient(tokens: &[String], out: &mut Vec<(&'static str, Flag)>) {
    if tokens.iter().take(2).any(|t| t == "yes") {
        out.push(("terraform", Flag::long("auto-approve")));
    }
    for (i, token) in tokens.iter().enumerate() {
        let token = token.to_lowercase();
        let off = token.ends_with("=false") || tokens.get(i + 1).is_some_and(|t| t == "false");
        if token.contains("core.hookspath") {
            out.push(("git", Flag::long("no-verify")));
        }
        if token.contains("gpgsign") && off {
            out.push(("git", Flag::long("no-gpg-sign")));
        }
        if token.contains("clean.requireforce") && off {
            out.push(("git", Flag::long("force")));
        }
        let powershell = token.strip_prefix("$env:");
        let assigned = powershell.unwrap_or(&token).split_once('=');
        let Some((name, value)) = assigned.or(powershell.map(|name| (name, ""))) else {
            continue;
        };
        if matches!(name, "husky" | "husky_skip_hooks" | "lefthook" | "skip") {
            out.push(("git", Flag::long("no-verify")));
        } else if name.starts_with("tf_cli_args") {
            out.extend(flags_in(value).into_iter().map(|flag| ("terraform", flag)));
        } else if let Some(setting) = name.strip_prefix("npm_config_") {
            let flag = Flag::long(&setting.replace('_', "-"));
            out.extend(["npm", "pnpm", "yarn"].map(|tool| (tool, flag.clone())));
        } else if let Some(setting) = name.strip_prefix("pip_") {
            out.push(("pip", Flag::long(&setting.replace('_', "-"))));
        }
    }
}

struct Split {
    /// Text between separators, with substitutions pulled out into their own
    /// entries and replaced by [`SUBSTITUTED`].  The flag marks the contents
    /// of an array: `args=(...)`, `@(...)`.
    segments: Vec<(String, bool)>,
    /// Bodies of heredocs and PowerShell here-strings.
    documents: Vec<String>,
    /// False when a quote or substitution was left open.
    readable: bool,
}

/// Split a command line at unquoted separators.
fn split(input: &str, powershell: bool) -> Split {
    struct Level {
        text: String,
        closer: char,
        is_list: bool,
        outer_quote: Option<char>,
    }
    let chars: Vec<char> = input.chars().collect();
    let at = |i: usize| chars.get(i).copied();
    let mut segments: Vec<(String, bool)> = Vec::new();
    let mut documents = Vec::new();
    let mut heredocs: Vec<String> = Vec::new();
    // Quotes for which no later here-string terminator exists.
    let mut unterminated = String::new();
    let mut stack = vec![Level {
        text: String::new(),
        closer: '\0',
        is_list: false,
        outer_quote: None,
    }];
    let mut quote: Option<char> = None;
    let mut i = 0;

    while let Some(ch) = at(i) {
        let depth = stack.len();
        let top = &mut stack[depth - 1];
        i += 1;

        if quote == Some('\'') {
            top.text.push(ch);
            if ch == '\'' {
                quote = None;
            }
            continue;
        }

        // A backslash (POSIX) or backtick (PowerShell) before a newline joins
        // the two lines.
        let newline = match (at(i), at(i + 1)) {
            (Some('\n'), _) => 1,
            (Some('\r'), Some('\n')) => 2,
            _ => 0,
        };
        if newline > 0 && ((ch == '\\' && !powershell) || (ch == '`' && top.closer != '`')) {
            i += newline;
            if ch == '`' {
                top.text.push(' ');
            }
            continue;
        }
        // Text handed on is always escaped the POSIX way.
        if ch == '\\' || (ch == '`' && powershell) {
            top.text.push('\\');
            if ch == '\\' && powershell {
                top.text.push('\\');
            } else if let Some(next) = at(i) {
                top.text.push(next);
                i += 1;
            }
            continue;
        }

        // Substitutions run even inside double quotes.
        let opens = match ch {
            '`' if quote.is_none() && top.closer == '`' => {
                close(&mut stack, &mut segments, &mut quote);
                continue;
            }
            '`' => Some('`'),
            '$' if at(i) == Some('(') => {
                i += 1;
                Some(')')
            }
            '(' if quote.is_none() => Some(')'),
            _ => None,
        };
        if let Some(closer) = opens {
            let is_list = ch == '(' && top.text.ends_with(['=', '@']);
            top.text.push(SUBSTITUTED);
            stack.push(Level {
                text: String::new(),
                closer,
                is_list,
                outer_quote: quote.take(),
            });
            continue;
        }

        if ch == '"' {
            quote = if quote.is_some() { None } else { Some('"') };
            top.text.push(ch);
            continue;
        }
        if quote.is_some() {
            top.text.push(ch);
            continue;
        }

        match ch {
            // `$'\x2d\x2dforce'`
            '$' if at(i) == Some('\'') && !powershell => {
                let (text, end) = ansi_c_string(&chars, i + 1);
                top.text.push('\'');
                top.text.push_str(&text);
                top.text.push('\'');
                i = end;
            }
            '\'' => {
                quote = Some('\'');
                top.text.push(ch);
            }
            // PowerShell here-string: @' ... '@
            '@' if at(i).is_some_and(|q| matches!(q, '\'' | '"') && !unterminated.contains(q)) => {
                match here_string(&chars, i) {
                    HereString::Body(body, end) => {
                        documents.push(body);
                        top.text.push_str("document");
                        i = end;
                    }
                    HereString::Unterminated => {
                        unterminated.extend(at(i));
                        top.text.push(ch);
                    }
                    HereString::None => top.text.push(ch),
                }
            }
            '<' if at(i) == Some('<') && at(i + 1) == Some('<') => {
                top.text.push_str(" <<< ");
                i += 2;
            }
            '<' if at(i) == Some('<') => {
                let (delimiter, end) = heredoc_delimiter(&chars, i + 1);
                top.text.push(' ');
                if !delimiter.is_empty() {
                    heredocs.push(delimiter);
                    i = end;
                }
            }
            ')' if top.closer == ')' => close(&mut stack, &mut segments, &mut quote),
            // `2>&1`, `&>log` and `>|log` are redirects, not separators.
            '&' if top.text.ends_with(['>', '<']) || at(i) == Some('>') => top.text.push(ch),
            '|' if top.text.ends_with('>') => top.text.push(ch),
            '|' | ';' | '&' | ')' | '\n' | '\r' => {
                segments.push((std::mem::take(&mut top.text), top.is_list));
                if ch == '\n' {
                    for delimiter in heredocs.drain(..) {
                        let (body, end) = heredoc_body(&chars, i, &delimiter);
                        documents.push(body);
                        i = end;
                    }
                }
            }
            _ => top.text.push(ch),
        }
    }

    let readable = stack.len() == 1 && quote.is_none();
    segments.extend(stack.into_iter().map(|level| (level.text, level.is_list)));
    segments.retain(|(text, _)| !text.trim().is_empty());
    return Split {
        segments,
        documents,
        readable,
    };

    fn close(stack: &mut Vec<Level>, segments: &mut Vec<(String, bool)>, quote: &mut Option<char>) {
        if let Some(level) = stack.pop() {
            segments.push((level.text, level.is_list));
            *quote = level.outer_quote;
        }
    }
}

/// Contents of `$'...'` and the position after it.  Only what matters for
/// finding flags is decoded: dashes, line breaks and quotes.
fn ansi_c_string(chars: &[char], start: usize) -> (String, usize) {
    let mut text = String::new();
    let mut i = start;
    while let Some(&ch) = chars.get(i) {
        i += 1;
        match ch {
            '\'' => return (text, i),
            '\\' => {
                let escape: String = chars[i..].iter().take(5).collect::<String>().to_lowercase();
                let dash = ["u002d", "u2d", "x2d", "055", "55"]
                    .into_iter()
                    .find(|code| escape.starts_with(code));
                let (decoded, length) = match (dash, escape.chars().next()) {
                    (Some(code), _) => ('-', code.len()),
                    (None, Some('n' | 'r' | 't')) => (' ', 1),
                    (None, Some('\'')) => ('"', 1),
                    (None, Some(other)) => (other, 1),
                    (None, None) => break,
                };
                text.push(decoded);
                i += length;
            }
            _ => text.push(ch),
        }
    }
    (text, i)
}

enum HereString {
    /// The body, and the position after the terminator.
    Body(String, usize),
    Unterminated,
    None,
}

/// Read a here-string whose opening quote is at `start`.
fn here_string(chars: &[char], start: usize) -> HereString {
    let quote = chars[start];
    let mut line = start + 1;
    while matches!(chars.get(line), Some(' ' | '\t' | '\r')) {
        line += 1;
    }
    if chars.get(line) != Some(&'\n') {
        return HereString::None;
    }
    let body = line + 1;
    let end = (line..chars.len().saturating_sub(2))
        .find(|&i| chars[i] == '\n' && chars[i + 1] == quote && chars[i + 2] == '@');
    match end {
        Some(end) => HereString::Body(chars[body.min(end)..end].iter().collect(), end + 3),
        None => HereString::Unterminated,
    }
}

/// The delimiter word after `<<`, and the position after it.
fn heredoc_delimiter(chars: &[char], start: usize) -> (String, usize) {
    let mut i = start;
    while matches!(chars.get(i), Some('-' | ' ' | '\t' | '\'' | '"' | '\\')) {
        i += 1;
    }
    let word: String = chars[i.min(chars.len())..]
        .iter()
        .take_while(|c| c.is_alphanumeric() || **c == '_')
        .collect();
    i += word.chars().count();
    if !word.is_empty() && matches!(chars.get(i), Some('\'' | '"')) {
        i += 1;
    }
    (word, i)
}

/// Lines from `start` up to the delimiter, and the position of the line after.
fn heredoc_body(chars: &[char], start: usize, delimiter: &str) -> (String, usize) {
    let mut body = String::new();
    let mut i = start;
    while i < chars.len() {
        let line: String = chars[i..].iter().take_while(|c| **c != '\n').collect();
        i = (i + line.chars().count() + 1).min(chars.len());
        if line.trim() == delimiter {
            break;
        }
        body.push_str(&line);
        body.push('\n');
    }
    (body, i)
}

/// A command that a rule names, with what narrows it.
#[derive(Debug, Default)]
struct Clause {
    tool: String,
    /// Empty for a rule about the tool as a whole: "never run curl -k".
    sub: String,
    /// Nested subcommands; the command must use one when there are any.
    nested: Vec<String>,
    /// Flags; the command must use one when there are any.
    flags: Vec<Flag>,
    /// Flags after "without": the command must be missing one of them.
    unless: Vec<Flag>,
    /// False for a command the rule recommends instead.
    forbidden: bool,
    /// Follows the previous clause in a list: "git commit or git push".
    joined: bool,
    /// Takes the flags named before it: "--force with git push".
    led: bool,
}

/// What a prohibition's text says about commands and flags.
#[derive(Debug, Default)]
struct Prohibition {
    clauses: Vec<Clause>,
    /// Flags the rule opens with: "never use --no-verify".
    leading: Vec<Flag>,
    /// Flags mentioned without being attached to a command.
    loose: Vec<Flag>,
    /// Flags the rule offers as the alternative.
    recommended: Vec<Flag>,
    /// "... or without --rm": a missing flag is forbidden as well, which the
    /// flags attached to the commands do not express.
    or_without: bool,
}

/// Rule text as words, each with the punctuation in front of it.  Words are
/// the same as in `guardrails::extract_rule_phrases`.
struct RuleText<'a> {
    words: Vec<(&'a str, String, &'a str)>,
    tail: &'a str,
}

const LINKS: &[&str] = &[
    "with", "on", "for", "to", "in", "when", "while", "running", "using", "any", "the", "a",
];
const OPENERS: &[&str] = &[
    "use", "run", "pass", "add", "using", "set", "include", "supply", "specify", "call", "append",
    "ever", "either", "any", "the", "a", "an",
];

impl<'a> RuleText<'a> {
    fn new(text: &'a str) -> Self {
        let mut words = Vec::new();
        let mut rest = text;
        let is_word = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_');
        while let Some(start) = rest.find(is_word) {
            let (gap, from) = rest.split_at(start);
            let end = from.find(|c| !is_word(c)).unwrap_or(from.len());
            words.push((&from[..end], from[..end].to_lowercase(), gap));
            rest = &from[end..];
        }
        RuleText { words, tail: rest }
    }

    fn word(&self, i: usize) -> &str {
        self.words.get(i).map_or("", |(_, lower, _)| lower)
    }

    fn flag(&self, i: usize) -> Option<Flag> {
        self.words.get(i).and_then(|(word, _, _)| Flag::parse(word))
    }

    /// Text in front of word `i`.
    fn gap(&self, i: usize) -> &str {
        self.words.get(i).map_or(self.tail, |(_, _, gap)| gap)
    }

    /// Word `i` follows without punctuation.
    fn plain(&self, i: usize) -> bool {
        i < self.words.len() && self.gap(i).trim().is_empty()
    }

    /// Word `i` follows directly or as the next item of a list.
    fn in_list(&self, i: usize) -> bool {
        i < self.words.len() && self.gap(i).trim_matches([' ', ',', '/']).is_empty()
    }

    fn ends_sentence(&self, i: usize) -> bool {
        self.gap(i).contains(['.', ';', ')', ':', '!'])
    }

    /// `git add .`: a dot standing on its own in front of word `i`.
    fn dot(&self, i: usize) -> bool {
        let gap = self.gap(i);
        gap.starts_with(char::is_whitespace)
            && gap
                .split_whitespace()
                .next()
                .is_some_and(|part| part.trim_end_matches([',', ')', ';']) == ".")
    }

    /// Which words say what to do instead.
    fn advice(&self) -> Vec<bool> {
        let count = self.words.len();
        let negative = |i: usize| {
            matches!(
                self.word(i),
                "or" | "nor" | "and" | "never" | "not" | "no" | "don" | "dont" | "avoid" | "also"
            )
        };
        let mut advised = vec![false; count];
        for i in 1..count {
            let next = self.word(i + 1);
            let after_dash = self.word(i - 1) == "-";
            let start = match self.word(i) {
                "instead" if next == "of" => i + 2,
                "rather" if next == "than" => i + 2,
                "prefer" => i + 1,
                "always" if matches!(next, "use" | "run" | "pass") => i + 2,
                "use" | "run" | "pass" if next != "of" => {
                    // "use X or Y instead": everything up to "instead".
                    let end = (i + 1..count)
                        .take_while(|&j| {
                            !self.ends_sentence(j)
                                && !matches!(self.word(j), "never" | "not" | "nor")
                        })
                        .find(|&j| self.word(j) == "instead" && self.word(j + 1) != "of");
                    if let Some(end) = end {
                        advised[i + 1..end].fill(true);
                        continue;
                    }
                    let gap = self.gap(i);
                    let new_sentence = after_dash || gap.contains(['.', ';', '(', '—', '–']);
                    // After a comma it may be one more forbidden thing, so it
                    // only counts when nothing else follows.
                    let last_item = gap.contains(',')
                        && (i + 1..=count).all(|j| {
                            !(negative(j) || j < count && self.gap(j).contains([',', ';', '.']))
                        });
                    if self.word(i) != "use" || !(new_sentence || last_item) {
                        continue;
                    }
                    i + 1
                }
                _ => continue,
            };
            for (j, advised) in advised.iter_mut().enumerate().skip(start) {
                if negative(j)
                    || (j > start && (self.ends_sentence(j) || self.gap(j).contains(',')))
                {
                    break;
                }
                *advised = true;
            }
        }
        advised
    }

    /// Flags listed from word `i` on, and the position after them.
    fn flag_list(&self, i: usize, link: &str, dot_is_all: bool) -> (Vec<Flag>, usize) {
        let mut flags = Vec::new();
        if dot_is_all && self.dot(i) {
            return (vec![Flag::long("all")], i);
        }
        let mut at = i;
        while let Some(mut flag) = self.flag(at) {
            at += 1;
            if self.gap(at).starts_with('=') && at < self.words.len() {
                flag.value = Some(self.word(at).to_string());
                at += 1;
            }
            flags.push(flag);
            if self.plain(at) && matches!(self.word(at), "flag" | "flags" | "option" | "options") {
                at += 1;
            }
            let mut next = at;
            while self.in_list(next)
                && (matches!(self.word(next), "or" | "and" | "nor" | "the")
                    // "without --a or with --b" changes direction.
                    || (self.word(next) == "with" && link != "without"))
            {
                next += 1;
            }
            if dot_is_all && (at..=next).any(|k| self.dot(k)) {
                flags.push(Flag::long("all"));
            }
            if !self.in_list(next) || self.flag(next).is_none() {
                break;
            }
            at = next;
        }
        (flags, at)
    }

    /// Read what directly follows a command into `clause`.  Returns the next
    /// position, and whether the flags came after "with".
    fn attached(&self, clause: &mut Clause, start: usize) -> (usize, bool) {
        let mut i = start;
        while self.plain(i)
            && matches!(
                self.word(i),
                "origin" | "main" | "master" | "upstream" | "head"
            )
        {
            i += 1;
        }
        let link = if self.plain(i) { self.word(i) } else { "" };
        if matches!(link, "with" | "using" | "via" | "without") {
            i += 1;
            while self.plain(i) && matches!(self.word(i), "the" | "a" | "an" | "any" | "either") {
                i += 1;
            }
        }
        let is_add = clause.tool == "git" && clause.sub == "add";
        if !(self.plain(i) || (is_add && self.dot(i))) {
            return (start, false);
        }
        let (flags, end) = self.flag_list(i, link, is_add);
        // "npm install with --ignore-scripts missing" wants the flag.
        let mut after = end;
        while self.plain(after) && matches!(self.word(after), "is" | "are" | "being") {
            after += 1;
        }
        let wanted = matches!(
            self.word(after),
            "missing" | "omitted" | "absent" | "disabled" | "unset" | "off"
        );
        if flags.is_empty() || wanted {
            return (start, false);
        }
        if link == "without" {
            clause.unless = flags;
            return (end, false);
        }
        clause.flags = flags;
        (end, matches!(link, "with" | "using"))
    }

    /// The tool and subcommand named at word `i`.
    fn command(&self, i: usize) -> Option<Clause> {
        let tool = self.word(i);
        if !KNOWN_TOOLS.contains(&tool) {
            return None;
        }
        let mut clause = Clause {
            tool: tool.to_string(),
            ..Clause::default()
        };
        let next = self.word(i + 1);
        if next.len() >= 2 && !next.starts_with('-') && !PHRASE_STOPWORDS.contains(&next) {
            clause.sub = bare(next);
            return Some(clause);
        }
        // "curl -k", "pytest with -x"
        self.attached(&mut clause, i + 1);
        (!clause.flags.is_empty() || !clause.unless.is_empty()).then_some(clause)
    }
}

impl Prohibition {
    fn parse(object: &str) -> Self {
        let text = RuleText::new(object);
        let advised = text.advice();
        let mut rule = Prohibition::default();

        let mut i = 0;
        while OPENERS.contains(&text.word(i)) {
            i += 1;
        }
        let (leading, after) = text.flag_list(i, "", false);
        let mut led = after;
        while text.plain(led) && LINKS.contains(&text.word(led)) {
            led += 1;
        }
        if leading.is_empty() {
            i = 0;
        } else {
            i = after;
            rule.leading = leading;
        }

        let mut previous_end = usize::MAX;
        while i < text.words.len() {
            let Some(mut clause) = text.command(i) else {
                rule.or_without |= text.word(i) == "without" && text.flag(i + 1).is_some();
                if let Some(flag) = text.flag(i) {
                    if advised[i] {
                        rule.recommended.push(flag);
                    } else {
                        rule.loose.push(flag);
                    }
                }
                i += 1;
                continue;
            };
            clause.forbidden = !advised[i];
            clause.joined = previous_end <= i
                && text.in_list(i)
                && (previous_end..i)
                    .all(|k| text.in_list(k) && matches!(text.word(k), "or" | "and" | "nor"));
            clause.led = !rule.leading.is_empty()
                && ((i == led && text.plain(i))
                    || (clause.joined && rule.clauses.last().is_some_and(|c| c.led)));

            let follows = text.plain(i + 1);
            i += if clause.sub.is_empty() { 1 } else { 2 };
            let mut with = false;
            if follows {
                // `docker system prune`, `git stash drop or clear`.
                let known = nested_subcommands(&clause.tool, &clause.sub);
                if text.plain(i) {
                    while listed(known, text.word(i)) && text.in_list(i) {
                        clause.nested.push(text.word(i).to_string());
                        i += 1;
                        if matches!(text.word(i), "or" | "and") && listed(known, text.word(i + 1)) {
                            i += 1;
                        }
                    }
                }
                (i, with) = text.attached(&mut clause, i);
            }
            if clause.led {
                clause.flags.extend(rule.leading.iter().cloned());
            }
            if !clause.forbidden {
                rule.recommended.extend(clause.flags.iter().cloned());
            }
            previous_end = i;
            rule.clauses.push(clause);
            if with {
                rule.share_flags_backwards();
            }
        }
        // Leading flags that turned out not to belong to a command.
        if !rule.clauses.is_empty() && !rule.clauses.iter().any(|c| c.led) {
            rule.loose.append(&mut rule.leading);
        }
        rule
    }

    /// "git commit or git push with --no-verify" is about both commands.
    fn share_flags_backwards(&mut self) {
        for i in (1..self.clauses.len()).rev() {
            let (before, rest) = self.clauses.split_at_mut(i);
            let previous = &mut before[i - 1];
            if !rest[0].joined || !previous.flags.is_empty() || !previous.unless.is_empty() {
                break;
            }
            previous.flags = rest[0].flags.clone();
        }
    }

    /// Whether one of `wanted` is in use, other than as recommended.
    fn uses_any(&self, command: &ShellCommand, used: &Use, terms: &Terms, wanted: &[Flag]) -> bool {
        command.may_use(used, terms, &|have| {
            let advised = self
                .recommended
                .iter()
                .any(|r| r.name == have.name && r.double_dash == have.double_dash);
            wanted.iter().any(|want| terms.same(want, have, advised))
        })
    }

    fn covers(&self, clause: &Clause, command: &ShellCommand, used: &Use) -> bool {
        if !clause.nested.is_empty() && !clause.uses_nested(used) {
            return false;
        }
        if self.or_without {
            return true;
        }
        let nested = match clause.nested.as_slice() {
            [one] => one,
            _ => "",
        };
        let terms = Terms::new(&clause.tool, &clause.sub, nested);
        if !clause.unless.is_empty() {
            // Only a flag that is certainly there and switched on counts.
            let flags = used.flags();
            let satisfied = clause.unless.iter().all(|want| {
                let mut present = flags
                    .iter()
                    .filter(|f| terms.same(want, f, true))
                    .peekable();
                present.peek().is_some()
                    && present.all(|f| {
                        f.value == want.value || (want.value.is_none() && !f.switched_off())
                    })
                    && !flags.iter().any(|f| f.name == format!("no-{}", want.name))
            });
            return !satisfied || self.uses_any(command, used, &terms, &self.loose);
        }
        clause.flags.is_empty()
            || self.uses_any(command, used, &terms, &clause.flags)
            || self.uses_any(command, used, &terms, &self.loose)
    }

    /// Rules that name flags but no command: "## Git / never use --no-verify".
    fn covers_tool(&self, tool: &str, command: &ShellCommand) -> bool {
        command.uses(tool, None).any(|used| {
            let subs: Vec<String> = subcommands(used.args).map(|(_, word)| word).collect();
            let known = |sub: &&String| FLAGS.iter().any(|(t, s, _)| *t == tool && s == sub);
            let sub = subs.iter().find(known).or(subs.first());
            let terms = Terms::new(tool, sub.map_or("", String::as_str), "");
            self.uses_any(command, &used, &terms, &self.leading)
                || self.uses_any(command, &used, &terms, &self.loose)
        })
    }
}

impl Clause {
    fn sub(&self) -> Option<&str> {
        (!self.sub.is_empty()).then_some(self.sub.as_str())
    }

    fn uses_nested(&self, used: &Use) -> bool {
        let known = nested_subcommands(&self.tool, &self.sub);
        let same = |a: &str, b: &str| {
            let either = |x: &str, y: &str| [a, b] == [x, y] || [a, b] == [y, x];
            a == b || either("rm", "remove") || either("clean", "clear")
        };
        let names: Vec<String> = used
            .words()
            .map(|w| bare(w))
            .filter(|w| listed(known, w))
            .collect();
        if names.is_empty() {
            // A bare `git stash` pushes; `docker system $ACTION` could be any.
            return (self.sub == "stash" && self.nested.iter().any(|n| n == "push"))
                || used.words().any(|w| w.contains(['$', SUBSTITUTED]));
        }
        names.iter().any(|w| self.nested.iter().any(|n| same(n, w)))
    }
}

/// Whether `command` may do what the prohibition names.  `phrases` are the
/// command's `<tool> <subcommand>` pairs from
/// `guardrails::extract_command_phrases`.
pub(crate) fn may_violate(
    subject: &str,
    object: &str,
    command: &ShellCommand,
    phrases: &[String],
) -> bool {
    let rule = Prohibition::parse(object);
    if rule.clauses.is_empty() {
        let tools = named_tools(subject, object);
        return rule.leading.is_empty()
            || tools.iter().all(|t| command.uses(t, None).next().is_none())
            || tools.iter().any(|t| rule.covers_tool(t, command));
    }
    if rule.clauses.iter().all(|c| !c.forbidden) {
        return true;
    }
    rule.clauses.iter().filter(|c| c.forbidden).any(|clause| {
        let mut uses = command.uses(&clause.tool, clause.sub()).peekable();
        if uses.peek().is_none() {
            // The simpler phrase reader saw it, so do not overrule that.
            let phrase = format!("{} {}", clause.tool, clause.sub);
            return phrases.iter().any(|p| match clause.sub() {
                Some(_) => *p == phrase,
                None => p.starts_with(&phrase),
            });
        }
        uses.any(|used| rule.covers(clause, command, &used))
    })
}

/// Whether `command` runs what the prohibition names in a form it allows, such
/// as `git push` when the rule is about `git push --force`.
pub(crate) fn uses_allowed_form(
    subject: &str,
    object: &str,
    command: &ShellCommand,
    phrases: &[String],
) -> bool {
    let rule = Prohibition::parse(object);
    let named = if rule.clauses.is_empty() {
        named_tools(subject, object)
            .iter()
            .any(|t| command.uses(t, None).next().is_some())
    } else {
        rule.clauses
            .iter()
            .any(|c| c.forbidden && command.uses(&c.tool, c.sub()).next().is_some())
    };
    named && !may_violate(subject, object, command, phrases)
}

fn named_tools(subject: &str, object: &str) -> Vec<String> {
    let text = format!("{subject} {object}").to_lowercase();
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| KNOWN_TOOLS.contains(word))
        .map(str::to_string)
        .collect()
}
