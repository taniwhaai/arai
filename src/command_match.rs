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
//!   command.  Only arguments that are certainly prose, such as a commit
//!   message, are not read as commands.
//!
//! It is not a shell.  It reads common POSIX and PowerShell syntax.

use std::collections::HashSet;

use crate::guardrails::{shell_tokenize, PHRASE_STOPWORDS};
use crate::parser::KNOWN_TOOLS;

/// Stands in for the output of `$(...)` or backticks inside a token.
const SUBSTITUTED: char = '\u{1}';

/// Private-use characters that tie a substitution or heredoc to the token it
/// feeds.  They never leave [`ShellCommand::parse`].
const MARKS: std::ops::RangeInclusive<char> = '\u{E000}'..='\u{F8FF}';

/// Stands in for a `>` that is quoted, and so is not a redirect.
const QUOTED_GREATER: char = '\u{2}';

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
        "all force:f patch:p track:t quiet:q merge:m detach:d ours:2 theirs:3 orphan",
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
        "all staged:S worktree:W source:s patch:p quiet:q merge:m ours:2 theirs:3",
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
        "python",
        "*",
        "command:c module:m interactive:i unbuffered:u optimize:O isolated:I ignore-environment:E \
         verbose:v quiet:q bytes-warning:b warnings:W version:V",
    ),
    (
        "sed",
        "*",
        "in-place:i quiet:n silent:n expression:e file:f regexp-extended:E regexp-extended:r \
         line-length:l separate:s unbuffered:u null-data:z",
    ),
    (
        "chmod",
        "*",
        "recursive:R verbose:v changes:c silent:f quiet:f reference",
    ),
    (
        "chown",
        "*",
        "recursive:R verbose:v changes:c silent:f quiet:f no-dereference:h reference",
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

/// Programs that hand the rest of their arguments to another program.
const WRAPPERS: &[&str] = &[
    "sudo",
    "doas",
    "env",
    "nohup",
    "nice",
    "ionice",
    "time",
    "timeout",
    "command",
    "exec",
    "builtin",
    "xargs",
    "stdbuf",
    "setsid",
    "watch",
    "busybox",
    "chronic",
    "caffeinate",
    "start-process",
    "winpty",
    "wsl",
];

/// Programs that fetch or find another program and run it: `npx prisma`.
const RUNNERS: &[&str] = &["npx", "bunx", "pnpx", "uvx"];

/// The same as a subcommand: `pnpm exec prisma`, `uv run pytest`.
const RUNNER_SUBCOMMANDS: &[(&str, &[&str])] = &[
    ("npm", &["exec", "x"]),
    ("pnpm", &["exec", "dlx"]),
    ("yarn", &["exec", "dlx"]),
    ("bun", &["x"]),
    ("bundle", &["exec"]),
    ("uv", &["run"]),
    ("poetry", &["run"]),
    ("pipenv", &["run"]),
    ("pdm", &["run"]),
    ("rye", &["run"]),
    ("hatch", &["run"]),
];

/// Programs that treat what follows `--` as names or patterns.
const OPERANDS_AFTER_DASHES: &[&str] = &[
    "git", "grep", "egrep", "fgrep", "rg", "ag", "ack", "cat", "ls", "rm", "cp", "mv", "mkdir",
    "touch", "echo", "printf", "sed", "awk", "diff", "cargo", "pytest", "go", "node", "python",
    "python3", "head", "tail", "less", "wc",
];

/// What is commonly run inside a container or over ssh.  After one of these
/// the rest are its arguments.
const REMOTE_COMMANDS: &[&str] = &[
    "awk", "cat", "cp", "curl", "du", "echo", "find", "grep", "head", "ls", "mkdir", "mv", "ps",
    "printf", "sed", "tail", "tar", "tee", "test", "touch", "which",
];

/// How many words after `ssh` or `docker exec` may be the program.
const MAX_REMOTE_WORDS: usize = 8;

/// Programs besides shells that run a string they are given.
const STRING_RUNNERS: &[&str] = &[
    "ssh",
    "su",
    "runuser",
    "watch",
    "concurrently",
    "nodemon",
    "tmux",
    "screen",
    "cmd",
    "parallel",
    "entr",
    "script",
    "flock",
    "runas",
    "start-process",
    "wsl",
];

/// Programs that turn a file or an argument into shell commands with these
/// words: `python -c "os.system('...')"`.
const INTERPRETERS: &[&str] = &[
    "awk", "gawk", "mawk", "python", "python3", "node", "perl", "ruby", "php", "deno", "bun",
];

/// Shell words that come before a program.
const KEYWORDS: &[&str] = &["if", "then", "elif", "else", "while", "until", "do"];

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

/// Other subcommands a rule may name.  Only used to tell a command ("never use
/// git stash") from prose ("never use npm packages").
const SUBCOMMANDS: &[(&str, &str)] = &[
    ("alembic", "downgrade upgrade stamp revision merge"),
    ("ansible", "all"),
    ("apt", "install remove purge upgrade autoremove"),
    ("brew", "install uninstall upgrade update"),
    ("bun", "install i add remove update publish run test link x"),
    ("bundle", "install update exec"),
    ("cargo", "add bench build check clean clippy doc fix fmt install publish remove run test update yank"),
    ("composer", "install require update"),
    ("conda", "install create update remove"),
    ("dnf", "install remove upgrade"),
    ("docker", "build builder buildx compose container cp exec image kill login network prune ps pull push restart rm rmi run start stop swarm system tag volume"),
    ("dotnet", "build publish run test ef"),
    ("gh", "api auth gist issue pr release repo run secret workflow"),
    ("git", "add am apply bisect branch checkout cherry-pick clean clone commit config fetch filter-branch filter-repo gc init merge mv notes pull push rebase reflog remote reset restore revert rm stash submodule subtree switch tag update-index update-ref worktree"),
    ("go", "build fmt generate get install mod run test vet"),
    ("helm", "delete install repo rollback uninstall upgrade"),
    ("kubectl", "apply config cordon create delete drain edit exec patch port-forward replace rollout run scale"),
    ("npm", "add audit ci dedupe exec i init install link prune publish rebuild remove run start test uninstall unpublish update upgrade version"),
    ("pip", "download freeze install uninstall"),
    ("pnpm", "add audit dlx exec i import install link patch prune publish remove run test unlink update up"),
    ("poetry", "add install lock publish remove run update"),
    ("snap", "install remove"),
    ("terraform", "apply destroy import init plan refresh state taint untaint workspace"),
    ("uv", "add lock pip publish remove run sync tool venv"),
    ("yarn", "add dlx install link publish remove run test upgrade"),
    ("yum", "install remove update"),
];

/// Whether `<tool> <word>` is a real command.
pub(crate) fn is_subcommand(tool: &str, word: &str) -> bool {
    SUBCOMMANDS
        .iter()
        .any(|(t, words)| *t == tool && listed(words, word))
}

fn nested_subcommands(tool: &str, sub: &str) -> &'static str {
    NESTED
        .iter()
        .find(|(t, s, _)| *t == tool && *s == sub)
        .map_or("", |(_, _, words)| words)
}

/// `down` in `docker compose down`.
pub(crate) fn is_nested_subcommand(tool: &str, sub: &str, word: &str) -> bool {
    listed(nested_subcommands(tool, sub), word)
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
pub(crate) struct Flag {
    pub(crate) double_dash: bool,
    /// Name without dashes, in its original case.
    pub(crate) name: String,
    /// `client` in `--dry-run=client`.
    value: Option<String>,
    /// The name is built at run time (`--$MODE`), so it could be anything.
    pub(crate) unknown: bool,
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

    /// A flag that is put together where it cannot be read.
    fn hidden() -> Self {
        Flag {
            unknown: true,
            ..Flag::long("")
        }
    }

    /// The flag that `text` starts with.
    pub(crate) fn parse(text: &str) -> Option<Self> {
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
pub(crate) struct Terms<'a> {
    tool: &'a str,
    sub: &'a str,
    /// Long names with their short form, most specific table first.
    known: Vec<(&'static str, Option<char>)>,
}

impl<'a> Terms<'a> {
    pub(crate) fn new(tool: &'a str, sub: &'a str, nested: &str) -> Self {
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
    pub(crate) fn same(&self, want: &Flag, have: &Flag, strict: bool) -> bool {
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
    /// Words that stand where a program name goes.
    programs: Vec<Named>,
    /// Files that output is redirected to.
    redirects: Vec<String>,
    /// False when the text around it could not be split reliably.
    readable: bool,
    /// Comes from inside a quoted string or heredoc.
    quoted: bool,
    role: Role,
}

/// Whether a piece of text in a command is run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Role {
    /// The command itself, or a string given to something like `bash -c`.
    Runs,
    /// Written to a file or given to a program that is not known to run it.
    Perhaps,
    /// A message, a search pattern, output on the screen.
    Never,
}

/// How a program is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Via {
    Directly,
    /// `python -m pytest`
    Module,
    /// `npx prisma`, `uv run python`
    Runner,
}

/// A word that stands where a program name goes.
#[derive(Debug)]
struct Named {
    at: usize,
    /// Lower case, without a path or version.
    name: String,
    via: Via,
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
    /// Variables that get their value in this command, lower case.
    assigned: HashSet<String>,
    defines_function: bool,
    /// Runs text as a command (`| sh`, `eval`), which may be put together from
    /// several strings.
    evaluates: bool,
    /// The same, going only by what is run: a shell, or a file written here.
    starts_scripts: bool,
    /// `<tool> <subcommand>` pairs outside prose, when some of the command is
    /// prose: `git commit -m "undo the git push"` only does the first.
    spoken: Option<Vec<String>>,
}

/// One use of a tool in a [`Segment`].
pub(crate) struct Use<'a> {
    tool: &'a str,
    /// Everything after the tool name.
    pub(crate) args: &'a [String],
    /// Where in `args` the subcommand's own arguments start.
    own: usize,
    after_xargs: bool,
    readable: bool,
    quoted: bool,
    pub(crate) via: Via,
    /// It is run, and not only written about.
    runs: bool,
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
        let mut pending = vec![(input.to_string(), 0, Role::Runs)];
        // Arguments that are prose, unless something here runs text.
        let mut prose: Vec<(String, usize, Role)> = Vec::new();
        loop {
            while let Some((text, depth, role)) = pending.pop() {
                if !seen.insert((text.clone(), role)) {
                    continue;
                }
                // `\` and the backtick mean different things to POSIX shells
                // and PowerShell, and nothing says which one will run this.
                let posix = split(&text, false);
                let powershell = text
                    .contains(['\\', '`'])
                    .then(|| split(&text, true))
                    .filter(|split| split.readable);
                for split in [Some(posix), powershell].into_iter().flatten() {
                    for (text, found) in command.read(split, depth > 0, role) {
                        if depth < MAX_DEPTH {
                            let list = match found {
                                Role::Never => &mut prose,
                                _ => &mut pending,
                            };
                            list.push((text, depth + 1, found));
                        }
                    }
                }
            }
            if !command.evaluates || prose.is_empty() {
                break;
            }
            // Those that are still prose do not count as run.
            pending.append(&mut prose);
        }
        if !prose.is_empty() {
            let mut phrases = Vec::new();
            for segment in &command.segments {
                crate::guardrails::phrases_in_words(&segment.tokens, &mut phrases);
            }
            command.spoken = Some(phrases);
        }
        command.carried = unique(command.carried);
        command.starts_scripts = command.finds_scripts();
        command
    }

    /// Whether what is run starts a shell, or a file that it writes first.
    fn finds_scripts(&self) -> bool {
        let running = || self.segments.iter().filter(|s| s.role == Role::Runs);
        let file = |path: &str| path.rsplit(['/', '\\']).next().map(str::to_lowercase);
        let written: HashSet<String> = running()
            .flat_map(|segment| &segment.redirects)
            .filter_map(|path| file(path))
            .collect();
        running().any(|segment| {
            segment.programs.iter().any(|program| {
                // `$CMD`, set in this command
                let held = variables(&program.name).any(|name| self.assigned.contains(&name));
                if program.name.starts_with('$') && held {
                    return true;
                }
                let sources = matches!(program.name.as_str(), "source" | ".");
                let path = segment.tokens.get(program.at + usize::from(sources));
                runs_text(&program.name)
                    || path
                        .and_then(|path| file(path))
                        .is_some_and(|name| written.contains(&name))
            })
        })
    }

    /// Add what `split` found.  Returns the strings inside it, with what
    /// becomes of them.
    fn read(&mut self, split: Split, quoted: bool, role: Role) -> Vec<(String, Role)> {
        // `bash -c '...'`, `eval "..."`.  Which strings get executed is not
        // knowable, so all of them are read, except the ones a program is
        // known to treat as text.
        let mut nested: Vec<(String, Role)> = Vec::new();
        // What the output of a substitution or the body of a document is for.
        let mut text_marks: HashSet<char> = HashSet::new();
        // `$(echo LS1mb3JjZQ== | base64 -d)`: substitutions that decode text.
        let decoded: HashSet<char> = split
            .segments
            .iter()
            .filter(|piece| {
                let program = piece.text.split_whitespace().next().map(program_name);
                program.is_some_and(|name| matches!(name.as_str(), "base64" | "xxd" | "rev"))
            })
            .filter_map(|piece| piece.mark)
            .collect();
        // `{ echo ...; } > run.sh`, `for ...; done | sh`, `exec > run.sh`
        let regrouped = split.segments.iter().any(|piece| {
            let first = piece.text.split_whitespace().next().unwrap_or("");
            matches!(first, "}" | "done" | "fi" | "esac" | "exec")
                && (piece.piped || !redirect_targets(&shell_tokenize(&piece.text)).is_empty())
        });
        // Substitutions come before the text around them, so go backwards.
        for piece in split.segments.into_iter().rev() {
            let mut tokens = shell_tokenize(&piece.text);
            let redirects = redirect_targets(&tokens);
            let output_is_text = piece.mark.is_none_or(|mark| text_marks.contains(&mark));
            let printed = output_is_text && !regrouped && !piece.piped && redirects.is_empty();
            let programs = programs(&tokens);
            // The programs before the token, the last of which it belongs to.
            let mut before = 0;
            let mut manner: Option<Manner> = None;
            for (i, token) in tokens.iter().enumerate() {
                while programs.get(before).is_some_and(|program| program.at < i) {
                    before += 1;
                    // Enough for any real command, and the work stays bounded.
                    manner = (before <= MAX_GLOBAL_ARGS).then(|| {
                        let program = &programs[before - 1];
                        Manner::new(&program.name, &tokens[program.at + 1..], printed)
                    });
                }
                let owner = before.checked_sub(1).map(|i| &programs[i]);
                let is_text = split.readable
                    && owner.zip(manner.as_ref()).is_some_and(|(program, manner)| {
                        let args = &tokens[program.at + 1..];
                        manner.is_prose(&program.name, args, i - program.at - 1)
                    });
                if is_text {
                    text_marks.extend(token.chars().filter(|c| MARKS.contains(c)));
                }
                if token.contains(char::is_whitespace) {
                    let mut text = plain_text(token);
                    // `CMD='git push'`: the value is what may be run, later.
                    let value = text
                        .split_once('=')
                        .filter(|(name, _)| {
                            !name.is_empty()
                                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                        })
                        .map(|(_, value)| value.to_string());
                    let found = match owner {
                        _ if is_text || role == Role::Never => Role::Never,
                        _ if role == Role::Perhaps => Role::Perhaps,
                        // Standing on its own it is as good as the text around
                        // it: the string in `os.system('...')`.
                        None if value.is_some() => Role::Perhaps,
                        None => role,
                        Some(owner) if owner.name == "alias" => Role::Runs,
                        Some(owner) => {
                            let runs = programs[..before]
                                .iter()
                                .take(MAX_GLOBAL_ARGS)
                                .any(|program| runs_string(&program.name, &text))
                                || (owner.name == "git"
                                    && matches!(
                                        tokens[i - 1].as_str(),
                                        "--exec" | "-x" | "foreach"
                                    ));
                            if runs {
                                Role::Runs
                            } else {
                                Role::Perhaps
                            }
                        }
                    };
                    if let Some(value) = value.filter(|_| found != Role::Never) {
                        text = value;
                    }
                    nested.push((text, found));
                }
            }
            let prints = programs
                .first()
                .is_some_and(|program| matches!(program.name.as_str(), "echo" | "printf"));
            for token in &mut tokens {
                // An argument or value that is decoded could be any flag.
                let start = token.split_once(SUBSTITUTED).and_then(|(before, after)| {
                    let hides = !prints
                        && after.chars().next().is_some_and(|c| decoded.contains(&c))
                        && (before.is_empty() || before.ends_with('='));
                    hides.then_some(before.len())
                });
                if let Some(start) = start {
                    token.insert(start, '-');
                }
                *token = plain_text(token);
            }
            tokens.retain(|token| !token.is_empty());

            if piece.is_list {
                self.carried.extend(tokens.iter().flat_map(|t| flags_in(t)));
            }
            collect_carried(&tokens, &mut self.carried);
            collect_ambient(&tokens, &mut self.ambient);
            collect_assigned(&tokens, &mut self.assigned);
            self.evaluates |= tokens.iter().any(|t| runs_text(t));
            let mut segment = Segment::new(tokens, split.readable, quoted);
            (segment.redirects, segment.role) = (redirects, role);
            self.segments.push(segment);
        }
        for document in split.documents {
            let is_text = document.mark.is_some_and(|mark| text_marks.contains(&mark));
            let found = match role {
                Role::Runs if !is_text => Role::Perhaps,
                Role::Runs => Role::Never,
                other => other,
            };
            nested.push((document.body, found));
            nested.extend(document.runs.into_iter().map(|text| (text, role)));
        }
        nested
    }

    fn is_run(&self, segment: &Segment) -> bool {
        match segment.role {
            Role::Runs => true,
            Role::Perhaps => self.starts_scripts,
            Role::Never => false,
        }
    }

    /// Segments that are run, as far as can be told.
    fn running(&self) -> impl Iterator<Item = &Segment> {
        self.segments.iter().filter(|segment| self.is_run(segment))
    }

    /// The uses of a program by name, wherever a program name can stand.
    pub(crate) fn runs<'a>(&'a self, names: &'a [&str]) -> impl Iterator<Item = Use<'a>> {
        self.running().flat_map(move |segment| {
            segment
                .programs
                .iter()
                .filter(|program| names.contains(&program.name.as_str()))
                .map(|program| Use {
                    tool: &program.name,
                    args: &segment.tokens[program.at + 1..],
                    own: 0,
                    after_xargs: segment.tokens[..program.at].iter().any(|t| t == "xargs"),
                    readable: segment.readable,
                    quoted: segment.quoted,
                    via: program.via,
                    runs: true,
                })
        })
    }

    /// Whether a known tool is used anywhere in the command.
    pub(crate) fn uses_tool(&self, tool: &str) -> bool {
        self.uses(tool, None).next().is_some()
    }

    /// Files that output is redirected to: `> log`, `2>log`.
    pub(crate) fn redirects(&self) -> impl Iterator<Item = &str> {
        self.running()
            .flat_map(|segment| segment.redirects.iter().map(String::as_str))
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
                        via: Via::Directly,
                        runs: self.is_run(segment),
                    })
                })
        })
    }

    /// `git push $PUSH_OPTS`, where the variable is set some other time.
    fn flags_from_outside(&self, used: &Use) -> bool {
        used.args.iter().enumerate().any(|(n, token)| {
            (n == 0 || !takes_prose(used.tool, &used.args[n - 1]))
                && variables(token).any(|name| !self.assigned.contains(&name) && holds_flags(&name))
        })
    }

    /// [`Self::may_use`] for programs such as `rm`, whose single-letter flags
    /// turn up all over a script.  Only the arguments themselves count, and
    /// variables that could be one: `$F`, not `$DIR/file`.
    pub(crate) fn is_given(&self, used: &Use, test: &dyn Fn(&Flag) -> bool) -> bool {
        let variable = used.args.iter().any(|token| {
            token.starts_with(['$', SUBSTITUTED]) && !token.contains(['/', '\\', '.', ' '])
        });
        used.flags().iter().any(test)
            || (self.flags_from_outside(used) && test(&Flag::hidden()))
            || ((variable || used.after_xargs) && self.carried.iter().any(test))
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
            || (self.flags_from_outside(used) && test(&Flag::hidden()))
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
                let name = name.strip_suffix(".exe").unwrap_or(&name);
                let tool = KNOWN_TOOLS.iter().find(|tool| **tool == name)?;
                // `uv pip install` is uv.
                let part_of_uv = *tool == "pip" && i > 0 && tokens[i - 1] == "uv";
                (!part_of_uv).then_some((i, *tool))
            })
            .collect();
        let programs = programs(&tokens);
        Segment {
            tokens,
            tools,
            programs,
            redirects: Vec::new(),
            readable,
            quoted,
            role: Role::Runs,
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
            ("git", "add" | "checkout" | "restore") => {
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

/// Names of the variables in a token, lower case: `$A`, `${B:-x}`, `$env:C`.
fn variables(token: &str) -> impl Iterator<Item = String> + '_ {
    token.match_indices('$').filter_map(|(at, _)| {
        let rest = token[at + 1..].trim_start_matches('{');
        let rest = rest.strip_prefix("env:").unwrap_or(rest);
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        (!name.is_empty()).then(|| name.to_lowercase())
    })
}

/// Whether a variable is named after flags: `PUSH_OPTS`, `extraArgs`.
fn holds_flags(name: &str) -> bool {
    ["opts", "options", "flags", "args", "params"]
        .iter()
        .any(|end| name.ends_with(end))
        || name
            .split('_')
            .any(|part| matches!(part, "opt" | "option" | "flag" | "arg" | "param" | "force"))
}

/// Variables that a segment sets.
fn collect_assigned(tokens: &[String], out: &mut HashSet<String>) {
    for (i, token) in tokens.iter().enumerate() {
        let next = tokens.get(i + 1);
        if matches!(token.as_str(), "for" | "foreach" | "read" | "select") {
            out.extend(next.map(|t| t.trim_start_matches(['$', '(']).to_lowercase()));
        }
        let powershell = token.starts_with('$') && next.is_some_and(|t| t.starts_with(['=', '+']));
        if let Some((name, _)) = token.split_once('=').or(powershell.then_some((token, ""))) {
            let name = name.trim_start_matches('$').trim_end_matches('+');
            let name = name.strip_prefix("env:").unwrap_or(name);
            out.insert(name.to_lowercase());
        }
    }
}

/// A dash on its own, or one written as an escape: the start of a flag that is
/// put together from pieces.
fn starts_hidden_flag(token: &str) -> bool {
    let lower = token.to_lowercase();
    // Not `echo ---`, which draws a line.
    matches!(token, "-" | "--")
        || ["x2d", "\\055", "u002d", "char]45"]
            .iter()
            .any(|dash| lower.contains(dash))
}

/// The last part of a path, lower case and without `.exe` or a version.
fn program_name(token: &str) -> String {
    let name = token.rsplit(['/', '\\']).next().unwrap_or(token);
    let name = name.to_lowercase();
    let name = match name.split_once('@') {
        // `npx prisma@5`
        Some((name, _)) if !name.is_empty() => name,
        _ => name.as_str(),
    };
    [".exe", ".cmd", ".bat"]
        .iter()
        .find_map(|end| name.strip_suffix(end))
        .unwrap_or(name)
        .to_string()
}

/// A token without the characters that only mean something in this module.
fn plain_text(token: &str) -> String {
    token
        .chars()
        .filter(|c| !MARKS.contains(c))
        .map(|c| if c == QUOTED_GREATER { '>' } else { c })
        .collect()
}

/// Where the output of a segment goes: `> log`, `2>log`, `>>log`.
fn redirect_targets(tokens: &[String]) -> Vec<String> {
    let mut found = Vec::new();
    for (i, token) in tokens.iter().enumerate() {
        let Some((_, target)) = token.rsplit_once('>') else {
            continue;
        };
        let target = match target.trim_start_matches('|') {
            "" => tokens.get(i + 1).map_or("", String::as_str),
            target => target,
        };
        // `2>&1`
        let nowhere = matches!(
            target.to_lowercase().as_str(),
            "" | "/dev/null" | "$null" | "nul"
        );
        if !nowhere && !matches!(target, "&1" | "&2" | "&-") {
            found.push(plain_text(target));
        }
    }
    found
}

/// Words that stand where a program name goes, with their positions.  Behind a
/// wrapper with flags (`sudo -u root rm`) it is unknown which word is a value,
/// so there can be more than one.
fn programs(tokens: &[String]) -> Vec<Named> {
    let mut found: Vec<Named> = Vec::new();
    let mut expected = true;
    let mut wrapped = false;
    let mut maybe_value = false;
    let mut via = Via::Directly;
    // Tokens before this one belong to the wrapper: `exec` in `pnpm exec`.
    let mut resume = 0;
    // Words after `ssh host` and `docker exec` that may be the program there.
    let mut remote = 0;
    for (i, token) in tokens.iter().enumerate() {
        if i < resume {
            continue;
        }
        let word = token.trim_start_matches(['{', '(', '&', '!']);
        let name = program_name(word);
        if word.is_empty() && !token.is_empty() || token.ends_with('{') {
            (expected, wrapped, via) = (true, false, Via::Directly);
            continue;
        }
        let dashes = token == "--"
            && found
                .first()
                .is_some_and(|first| !OPERANDS_AFTER_DASHES.contains(&first.name.as_str()));
        if dashes || matches!(token.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
            (expected, wrapped) = (true, false);
            continue;
        }
        if !expected {
            let container = found.last().is_some_and(|last| {
                matches!(
                    last.name.as_str(),
                    "docker" | "podman" | "kubectl" | "docker-compose"
                )
            });
            if container && matches!(token.as_str(), "exec" | "run") {
                remote = MAX_REMOTE_WORDS;
                continue;
            }
            if remote == 0 || token.starts_with('-') {
                continue;
            }
            // The first word is the host or container.
            let settled = remote < MAX_REMOTE_WORDS
                && (runs_text(&name)
                    || WRAPPERS.contains(&name.as_str())
                    || REMOTE_COMMANDS.contains(&name.as_str()));
            remote = if settled { 0 } else { remote - 1 };
        } else {
            let assignment = word.split_once('=').is_some_and(|(name, _)| {
                !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            });
            if assignment || KEYWORDS.contains(&word) {
                continue;
            }
            if wrapped {
                if token.starts_with('-') {
                    maybe_value = !token.contains('=');
                    continue;
                }
                // `timeout 5m`
                if token.starts_with(|c: char| c.is_ascii_digit()) {
                    continue;
                }
            }
        }
        let rest = &tokens[i + 1..];
        // `command -v npm` only looks for it.
        let looks = name == "command"
            && rest
                .first()
                .is_some_and(|t| t.starts_with("-v") || t.starts_with("-V"));
        let was_value = wrapped && maybe_value;
        let next = if looks {
            None
        } else if WRAPPERS.contains(&name.as_str()) {
            Some((i + 1, via))
        } else {
            hands_over(&name, rest).map(|(skip, how)| {
                let how = if via == Via::Runner { via } else { how };
                (i + 1 + skip, how)
            })
        };
        if name == "ssh" {
            remote = MAX_REMOTE_WORDS;
        }
        found.push(Named { at: i, name, via });
        if let Some((at, how)) = next {
            (expected, wrapped, maybe_value) = (true, true, false);
            (resume, via) = (at, how);
        } else if was_value && expected {
            maybe_value = false;
        } else {
            expected = false;
        }
    }
    found
}

/// How many arguments of `program` come before another program that it runs.
fn hands_over(program: &str, args: &[String]) -> Option<(usize, Via)> {
    if RUNNERS.contains(&program) {
        return Some((0, Via::Runner));
    }
    if matches!(program, "python" | "python3" | "py") {
        let flags = args.iter().take_while(|arg| arg.starts_with('-'));
        let module = flags.take(MAX_GLOBAL_ARGS).position(|arg| arg == "-m")?;
        return Some((module + 1, Via::Module));
    }
    let (_, subs) = RUNNER_SUBCOMMANDS
        .iter()
        .find(|(name, _)| *name == program)?;
    let mut words = subcommands(args);
    if let Some((at, _)) = words.find(|(_, word)| subs.contains(&word.as_str())) {
        return Some((at + 1, Via::Runner));
    }
    // `pnpm prisma migrate`, `yarn prisma migrate`
    let direct = matches!(program, "pnpm" | "yarn" | "bun")
        && args.first().is_some_and(|arg| {
            crate::rule_target::PROGRAMS_WITH_COMMANDS.contains(&program_name(arg).as_str())
        });
    direct.then_some((0, Via::Runner))
}

/// Whether the argument after `option` is a message or a title.
fn takes_prose(program: &str, option: &str) -> bool {
    let cluster = |letter: char| {
        option.len() <= 4
            && option.starts_with('-')
            && !option.starts_with("--")
            && option.ends_with(letter)
    };
    match program {
        "git" => {
            matches!(option, "--message" | "--grep" | "-S" | "-G" | "--author") || cluster('m')
        }
        "gh" => matches!(
            option,
            "--search"
                | "-S"
                | "--field"
                | "--raw-field"
                | "-f"
                | "--title"
                | "-t"
                | "--body"
                | "-b"
                | "--notes"
                | "-n"
                | "--subject"
                | "--description"
                | "--comment"
        ),
        _ => false,
    }
}

/// What a program does with its arguments, apart from their position.
struct Manner {
    /// What it prints goes nowhere but the screen, or into prose.
    printed: bool,
    /// Its arguments are patterns and file names.
    searches: bool,
    /// Takes its message from standard input: `git commit -F -`.
    reads_message: bool,
}

impl Manner {
    fn new(program: &str, args: &[String], printed: bool) -> Self {
        Manner {
            printed,
            searches: match program {
                "git" => subcommands(args).next().is_some_and(|(_, w)| w == "grep"),
                "grep" | "egrep" | "fgrep" | "rg" | "ag" | "ack" | "findstr" | "select-string"
                | "sls" => !args.iter().any(|a| a.starts_with("--pre")),
                _ => false,
            },
            reads_message: matches!(program, "git" | "gh")
                && args.windows(2).any(|pair| {
                    matches!(
                        pair[0].as_str(),
                        "-F" | "--file" | "--body-file" | "--notes-file"
                    ) && pair[1] == "-"
                }),
        }
    }

    /// Whether `args[at]` is text for `program`, which it stores, prints or
    /// searches for but does not run.
    fn is_prose(&self, program: &str, args: &[String], at: usize) -> bool {
        let arg = args[at].as_str();
        let is_document = arg.chars().all(|c| MARKS.contains(&c));
        let previous = at.checked_sub(1).map_or("", |i| args[i].as_str());
        match program {
            "git" | "gh" if is_document => self.reads_message,
            _ if self.searches => !is_document,
            "git" | "gh" => {
                takes_prose(program, previous)
                    || [
                        "--message=",
                        "--title=",
                        "--body=",
                        "--notes=",
                        "--subject=",
                        "--grep=",
                        "--search=",
                    ]
                    .iter()
                    .any(|option| arg.starts_with(option))
                    || (program == "git" && arg.starts_with("-m"))
            }
            "echo" | "printf" | "write-output" | "write-host" => self.printed,
            "cat" => is_document && self.printed,
            "sed" | "gsed" => self.printed && only_substitutes(arg),
            // Perl can run code in the replacement: `@{[ system('ls') ]}`.
            "perl" => self.printed && only_substitutes(arg) && !arg.contains(['`', '@', '$']),
            "awk" | "gawk" | "mawk" => {
                self.printed
                    && !is_document
                    && !["system", "|", "getline"].iter().any(|w| arg.contains(w))
            }
            "jq" => self.printed && !is_document,
            _ => false,
        }
    }
}

/// `s/a/b/g`: a script that replaces text and nothing else.  GNU sed can also
/// run text, as in `s/a/b/e` and `1e ls`.
fn only_substitutes(script: &str) -> bool {
    let mut chars = script.chars();
    if chars.next() != Some('s') {
        return false;
    }
    let Some(delimiter) = chars.next().filter(char::is_ascii_punctuation) else {
        return false;
    };
    let parts: Vec<&str> = chars.as_str().split(delimiter).collect();
    delimiter != '\\'
        && parts.len() == 3
        && !script.contains('\n')
        && parts[2]
            .chars()
            .all(|c| c.is_ascii_digit() || "gpiImM".contains(c))
}

/// Whether `program` runs `text`, one of its arguments.
fn runs_string(program: &str, text: &str) -> bool {
    runs_text(program)
        || STRING_RUNNERS.contains(&program)
        || (INTERPRETERS.contains(&program)
            && ["system", "exec", "spawn", "popen", "subprocess"]
                .iter()
                .any(|word| text.to_lowercase().contains(word)))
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
    let all = |tokens: &[String]| -> Vec<Flag> {
        let hidden = tokens.iter().any(|t| starts_hidden_flag(t));
        let mut flags: Vec<Flag> = tokens.iter().flat_map(|t| flags_in(t)).collect();
        flags.extend(hidden.then(Flag::hidden));
        flags
    };
    if tokens.first().is_some_and(|t| t.starts_with('-')) {
        // `('--' + 'force')`, but not the bullets of a commit message.
        let joined = tokens.get(1).is_some_and(|t| t.starts_with('+'));
        out.extend(all(tokens).into_iter().filter(|f| joined || !f.unknown));
        return;
    }
    if tokens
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
                        out.extend(starts_hidden_flag(value).then(Flag::hidden));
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

/// Text between two separators.
struct Piece {
    text: String,
    /// The contents of an array: `args=(...)`, `@(...)`.
    is_list: bool,
    /// Its output goes into another program.
    piped: bool,
    /// For text inside a substitution, the mark on the token it feeds.
    mark: Option<char>,
}

/// The body of a heredoc or PowerShell here-string.
struct Document {
    body: String,
    /// The mark on the token that stands for it.
    mark: Option<char>,
    /// Substitutions in it.  They run whatever becomes of the text.
    runs: Vec<String>,
}

fn quoted_char(ch: char) -> char {
    if ch == '>' {
        QUOTED_GREATER
    } else {
        ch
    }
}

struct Split {
    /// Text between separators, with substitutions pulled out into their own
    /// entries, before the text around them, and replaced by [`SUBSTITUTED`].
    segments: Vec<Piece>,
    documents: Vec<Document>,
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
        mark: Option<char>,
    }
    let chars: Vec<char> = input.chars().collect();
    let at = |i: usize| chars.get(i).copied();
    // Without marks nothing is taken for prose, which is the safe direction
    // for text that already contains these characters.
    let mut marks = (!chars.iter().any(|c| MARKS.contains(c)))
        .then_some(MARKS)
        .into_iter()
        .flatten();
    let mut segments: Vec<Piece> = Vec::new();
    let mut documents = Vec::new();
    let mut heredocs: Vec<(Delimiter, Option<char>)> = Vec::new();
    // Quotes for which no later here-string terminator exists.
    let mut unterminated = String::new();
    let mut stack = vec![Level {
        text: String::new(),
        closer: '\0',
        is_list: false,
        outer_quote: None,
        mark: None,
    }];
    let mut quote: Option<char> = None;
    let mut i = 0;

    while let Some(ch) = at(i) {
        let depth = stack.len();
        let top = &mut stack[depth - 1];
        i += 1;

        if quote == Some('\'') {
            top.text.push(quoted_char(ch));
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
                top.text.push(quoted_char(next));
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
            let mark = marks.next();
            top.text.push(SUBSTITUTED);
            top.text.extend(mark);
            stack.push(Level {
                text: String::new(),
                closer,
                is_list,
                outer_quote: quote.take(),
                // Without a mark of its own its output could go anywhere.
                mark: mark.or(Some(SUBSTITUTED)),
            });
            continue;
        }

        if ch == '"' {
            quote = if quote.is_some() { None } else { Some('"') };
            top.text.push(ch);
            continue;
        }
        if quote.is_some() {
            top.text.push(quoted_char(ch));
            continue;
        }

        match ch {
            // `$'\x2d\x2dforce'`
            '$' if at(i) == Some('\'') && !powershell => {
                let (text, end) = ansi_c_string(&chars, i + 1);
                top.text.push('\'');
                top.text.extend(text.chars().map(quoted_char));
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
                        let mark = marks.next();
                        let expands = at(i) == Some('"');
                        documents.push(Document {
                            runs: if expands {
                                substitutions(&body, true)
                            } else {
                                Vec::new()
                            },
                            body,
                            mark,
                        });
                        top.text.push_str("document");
                        top.text.extend(mark);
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
                if !delimiter.word.is_empty() {
                    let mark = marks.next();
                    top.text.extend(mark);
                    top.text.push(' ');
                    heredocs.push((delimiter, mark));
                    i = end;
                }
            }
            ')' if top.closer == ')' => close(&mut stack, &mut segments, &mut quote),
            // `2>&1`, `&>log` and `>|log` are redirects, not separators.
            '&' if top.text.ends_with(['>', '<']) || at(i) == Some('>') => top.text.push(ch),
            '|' if top.text.ends_with('>') => top.text.push(ch),
            '|' | ';' | '&' | ')' | '\n' | '\r' => {
                segments.push(Piece {
                    text: std::mem::take(&mut top.text),
                    is_list: top.is_list,
                    piped: ch == '|' && at(i) != Some('|'),
                    mark: top.mark,
                });
                if ch == '\n' {
                    for (delimiter, mark) in heredocs.drain(..) {
                        let (body, end) = heredoc_body(&chars, i, &delimiter.word);
                        documents.push(Document {
                            runs: if delimiter.quoted {
                                Vec::new()
                            } else {
                                substitutions(&body, false)
                            },
                            body,
                            mark,
                        });
                        i = end;
                    }
                }
            }
            _ => top.text.push(ch),
        }
    }

    let readable = stack.len() == 1 && quote.is_none();
    segments.extend(stack.into_iter().map(|level| Piece {
        text: level.text,
        is_list: level.is_list,
        piped: false,
        mark: level.mark,
    }));
    segments.retain(|piece| !piece.text.trim().is_empty());
    return Split {
        segments,
        documents,
        readable,
    };

    fn close(stack: &mut Vec<Level>, segments: &mut Vec<Piece>, quote: &mut Option<char>) {
        if let Some(level) = stack.pop() {
            segments.push(Piece {
                text: level.text,
                is_list: level.is_list,
                piped: false,
                mark: level.mark,
            });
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

/// The commands in `$(...)` and backticks in a document whose delimiter is not
/// quoted.  In PowerShell the backtick escapes instead.
fn substitutions(body: &str, powershell: bool) -> Vec<String> {
    let chars: Vec<char> = body.chars().collect();
    let escape = if powershell { '`' } else { '\\' };
    let mut found = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        i += 1;
        if ch == escape {
            i += 1;
        } else if ch == '`' {
            let Some(length) = chars[i..].iter().position(|c| *c == '`') else {
                break;
            };
            found.push(chars[i..i + length].iter().collect());
            i += length + 1;
        } else if ch == '$' && chars.get(i) == Some(&'(') {
            let start = i + 1;
            let mut depth = 0;
            while let Some(c) = chars.get(i) {
                depth += i32::from(*c == '(') - i32::from(*c == ')');
                i += 1;
                if depth == 0 {
                    break;
                }
            }
            let end = i - usize::from(depth == 0);
            found.push(chars[start.min(end)..end].iter().collect());
        }
    }
    found
}

struct Delimiter {
    word: String,
    /// Nothing in the document is expanded.
    quoted: bool,
}

/// The delimiter word after `<<`, and the position after it.
fn heredoc_delimiter(chars: &[char], start: usize) -> (Delimiter, usize) {
    let mut i = start;
    let mut quoted = false;
    while let Some(ch @ ('-' | ' ' | '\t' | '\'' | '"' | '\\')) = chars.get(i) {
        quoted |= matches!(ch, '\'' | '"' | '\\');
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
    (Delimiter { word, quoted }, i)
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
    /// `dev` in `npm run dev`; the command must run it when there is one.
    script: String,
    /// `main` in `git push origin main`, when no flag follows.
    branch: String,
    /// Flags; the command must use one when there are any.
    flags: Vec<Flag>,
    /// Flags after "without": the command must be missing one of them.
    unless: Vec<Flag>,
    /// False for a command the rule recommends instead.
    forbidden: bool,
    /// The rule asks for this command: "never push without running npm test".
    required: bool,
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
                // "never git push --force, only --force-with-lease"
                "only" if after_dash || self.gap(i).contains([',', ';', '(', '—', '–']) => {
                    i + 1
                }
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

    /// Which words say what must happen first: "without running npm test",
    /// "never forget to run cargo fmt".
    fn required(&self) -> Vec<bool> {
        let count = self.words.len();
        let mut required = vec![false; count];
        for i in 0..count {
            let starts = match self.word(i) {
                // "without --dry-run" is about the command in front of it.
                "without" => self.flag(i + 1).is_none(),
                "before" | "until" | "forget" => true,
                _ => false,
            };
            if !starts {
                continue;
            }
            for (j, required) in required.iter_mut().enumerate().skip(i + 1) {
                if self.gap(j).contains([',', ';', '.', ':', '('])
                    || matches!(self.word(j), "or" | "nor" | "never" | "not")
                {
                    break;
                }
                *required = true;
            }
        }
        required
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
            clause.branch = self.word(i).to_string();
            i += 1;
        }
        let link = if self.plain(i) { self.word(i) } else { "" };
        if matches!(link, "with" | "using" | "via" | "without") {
            i += 1;
            while self.plain(i) && matches!(self.word(i), "the" | "a" | "an" | "any" | "either") {
                i += 1;
            }
        }
        let takes_dot =
            clause.tool == "git" && matches!(&*clause.sub, "add" | "checkout" | "restore");
        // `git checkout -- .`
        if takes_dot && self.plain(i) && self.word(i) == "--" && self.dot(i + 1) {
            i += 1;
        }
        if !(self.plain(i) || (takes_dot && self.dot(i))) {
            return (start, false);
        }
        let (flags, end) = self.flag_list(i, link, takes_dot);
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

    /// The script at word `i`, after `npm run`, and the position after it.
    fn script(&self, i: usize) -> Option<(String, usize)> {
        if !self.plain(i) || self.flag(i).is_some() || is_no_script(self.word(i)) {
            return None;
        }
        let mut name = self.word(i).to_string();
        let mut at = i + 1;
        while self.gap(at) == ":" && at < self.words.len() {
            name = format!("{name}:{}", self.word(at));
            at += 1;
        }
        Some((name, at))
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

/// Whether `<tool> <sub>` takes the name of a script in `package.json`.
pub(crate) fn runs_scripts(tool: &str, sub: &str) -> bool {
    matches!(tool, "npm" | "pnpm" | "yarn" | "bun") && matches!(sub, "run" | "run-script")
}

/// Words after `npm run` that are not the name of a script.
pub(crate) fn is_no_script(word: &str) -> bool {
    LINKS.contains(&word)
        || PHRASE_STOPWORDS.contains(&word)
        || matches!(
            word,
            "or" | "and"
                | "nor"
                | "without"
                | "unless"
                | "before"
                | "after"
                | "until"
                | "if"
                | "directly"
                | "manually"
                | "command"
                | "commands"
                | "script"
                | "scripts"
                | "instead"
                | "yourself"
                | "again"
                | "ever"
                | "as"
                | "because"
                | "outside"
                | "by"
                | "from"
                | "at"
        )
}

impl Prohibition {
    fn parse(object: &str) -> Self {
        let text = RuleText::new(object);
        let advised = text.advice();
        let required = text.required();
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
                    if advised[i] || required[i] {
                        rule.recommended.push(flag);
                    } else {
                        rule.loose.push(flag);
                    }
                }
                i += 1;
                continue;
            };
            clause.forbidden = !advised[i] && !required[i];
            clause.required = required[i];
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
                if runs_scripts(&clause.tool, &clause.sub) {
                    if let Some((script, after)) = text.script(i) {
                        (clause.script, i) = (script, after);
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
        let other_script = |word: &String| {
            !word.eq_ignore_ascii_case(&clause.script) && !word.contains(['$', SUBSTITUTED])
        };
        if !clause.script.is_empty() && used.words().next().is_none_or(other_script) {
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
        if clause.flags.is_empty() {
            return !self.recommends(clause, used, &terms) && !clause.is_for_other_branch(used);
        }
        self.uses_any(command, used, &terms, &clause.flags)
            || self.uses_any(command, used, &terms, &self.loose)
    }

    /// "Never use git pull, use git pull --rebase": whether this is the second.
    fn recommends(&self, clause: &Clause, used: &Use, terms: &Terms) -> bool {
        let flags = used.flags();
        self.clauses.iter().any(|other| {
            !other.forbidden
                && !other.required
                && (&other.tool, &other.sub) == (&clause.tool, &clause.sub)
                && !other.flags.is_empty()
                && other
                    .flags
                    .iter()
                    .all(|want| flags.iter().any(|have| terms.same(want, have, true)))
        })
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

    /// The rule names a branch, and the command another one.
    fn is_for_other_branch(&self, used: &Use) -> bool {
        if self.tool != "git" || matches!(&*self.branch, "" | "origin" | "upstream" | "head") {
            return false;
        }
        // `git push <remote> <branch>`
        let mut names = used
            .words()
            .skip(usize::from(self.sub == "push"))
            .peekable();
        names.peek().is_some()
            && names.all(|name| {
                let target = name
                    .rsplit(':')
                    .next()
                    .unwrap_or(name)
                    .trim_start_matches('+');
                let target = target.strip_prefix("refs/heads/").unwrap_or(target);
                !target.contains(['$', SUBSTITUTED, '*'])
                    && !target.is_empty()
                    && !matches!(target.to_lowercase().as_str(), "head" | "@")
                    && !target.eq_ignore_ascii_case(&self.branch)
            })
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
    // Commands the rule only asks for or recommends are not forbidden by it.
    if rule.clauses.iter().all(|c| !c.forbidden) {
        return false;
    }
    rule.clauses.iter().filter(|c| c.forbidden).any(|clause| {
        let phrase = format!("{} {}", clause.tool, clause.sub);
        let said = |phrases: &[String]| {
            phrases.iter().any(|p| match clause.sub() {
                Some(_) => *p == phrase,
                None => p.starts_with(&phrase),
            })
        };
        let mut uses = command.uses(&clause.tool, clause.sub()).peekable();
        if uses.peek().is_none() {
            // "never pip install, use uv pip install" reads as both.
            let advised = rule.clauses.iter().any(|c| {
                !c.forbidden
                    && !c.required
                    && c.sub == clause.tool
                    && command.uses(&c.tool, c.sub()).next().is_some()
            });
            // The simpler phrase reader saw it, so do not overrule that,
            // unless it was in prose.
            return !advised && said(command.spoken.as_deref().unwrap_or(phrases));
        }
        // Text that is not run counts when it reads like part of the command.
        let mentioned = said(phrases);
        uses.any(|used| (used.runs || mentioned) && rule.covers(clause, command, &used))
    })
}

/// Whether every command in a prohibition is one it asks for, which leaves it
/// nothing to forbid.
pub(crate) fn only_requires(object: &str) -> bool {
    let clauses = Prohibition::parse(object).clauses;
    !clauses.is_empty() && clauses.iter().all(|c| c.required)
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
