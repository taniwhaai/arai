//! Prohibitions that name their target outright: a command, a program, a file.
//!
//! `intent` classifies a rule by its verb and by whether it mentions a known
//! tool, and `guardrails` then pairs it with tool calls by shared words.  That
//! leaves "never use git stash", "do not run rm -rf" and "never edit
//! package-lock.json" listed but never enforced.  This module reads what such
//! a rule names and compares it with the tool call directly.
//!
//! Reading is strict on purpose.  A rule that is only partly understood
//! ("never edit CHANGELOG.md without updating the version") gives `None` and
//! stays documentary.  `arai scan` reports a silent rule, whereas a wrong
//! guess blocks work that nobody meant to stop.

use crate::command_match::{
    is_nested_subcommand, is_no_script, is_subcommand, may_violate, runs_scripts, Flag,
    ShellCommand, Terms, Use, Via,
};
use crate::intent::{is_prohibition, Action};
use crate::parser::KNOWN_TOOLS;
use crate::source_scope::{compile_glob, resolve_path, within_directory};
use serde_json::Value;
use std::path::Path;

/// What a prohibition is about.
#[derive(Debug)]
pub(crate) enum Target {
    Run(RunRule),
    Files(FileRule),
}

/// Commands not to run: "never use git stash, sudo or rm -rf".
#[derive(Debug)]
pub(crate) struct RunRule {
    programs: Vec<Program>,
    commands: Option<Commands>,
    /// Only with `sudo` in front of it.
    sudo: bool,
}

/// Commands of known tools, in words `command_match` can read.
#[derive(Debug)]
struct Commands {
    tools: Vec<String>,
    text: String,
}

/// A whole program, or one with particular flags or arguments.
#[derive(Debug)]
struct Program {
    name: String,
    flags: Vec<Flag>,
    /// Arguments that must all be there: `/` in `rm -rf /`.
    args: Vec<String>,
    /// The rule recommends `python -m <name>`.
    fine_as_module: bool,
}

#[derive(Debug)]
pub(crate) struct FileRule {
    verbs: Vec<Verb>,
    paths: Vec<PathPattern>,
    /// "never edit migrations/, create a new one": new files are fine.
    allows_new: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verb {
    Edit,
    /// Make a file that is not there yet.
    Create,
    /// Create or overwrite.
    Write,
    Delete,
    Commit,
}

/// Programs outside `KNOWN_TOOLS` that rules are written about.  They only
/// count where a program name can stand, because most are also plain words.
const PROGRAMS: &[&str] = &[
    "rm",
    "rmdir",
    "sudo",
    "su",
    "chmod",
    "chown",
    "dd",
    "kill",
    "killall",
    "pkill",
    "shutdown",
    "reboot",
    "mkfs",
    "ssh",
    "scp",
    "rsync",
    "nc",
    "crontab",
    "psql",
    "mysql",
    "sqlite3",
    "mongosh",
    "redis-cli",
    "npx",
    "pnpx",
    "bunx",
    "pip3",
    "python3",
    "pipx",
    "rg",
    "egrep",
    "perl",
];

/// Programs whose first arguments are a command of their own: `aws s3 rm`.
pub(crate) const PROGRAMS_WITH_COMMANDS: &[&str] = &[
    "aws",
    "az",
    "bunx",
    "firebase",
    "fly",
    "flyctl",
    "gcloud",
    "heroku",
    "netlify",
    "npx",
    "pnpx",
    "prisma",
    "pulumi",
    "rails",
    "serverless",
    "supabase",
    "systemctl",
    "vercel",
    "wrangler",
];

/// Flags that only git has, with the commands that take them.  A rule can name
/// one without saying which command it is about.
const GIT_FLAGS: &[(&str, &[&str])] = &[
    ("no-verify", &["commit", "push", "merge", "rebase", "pull"]),
    ("no-gpg-sign", &["commit", "merge", "rebase", "pull", "tag"]),
    ("amend", &["commit"]),
    ("force-with-lease", &["push"]),
];

/// Programs that delete what they are given.
const DELETERS: &[&str] = &[
    "rm",
    "unlink",
    "rmdir",
    "remove-item",
    "ri",
    "del",
    "erase",
    "rd",
];

const RUN_VERBS: &[&str] = &["run", "execute", "invoke", "call", "launch"];
const ARTICLES: &[&str] = &["the", "a", "an", "any", "our", "your"];

/// Words that make a prohibition depend on something a tool call does not
/// show.
const CONDITIONS: &[&str] = &[
    "without",
    "unless",
    "except",
    "excluding",
    "if",
    "when",
    "whenever",
    "while",
    "until",
    "till",
    "before",
    "after",
    "once",
    "outside",
    "besides",
    "but",
    "other",
];

/// Those that still do when a new sentence starts with them.
const EXCEPTIONS: &[&str] = &["without", "unless", "except", "excluding", "besides", "but"];

/// Words after a command or path that explain the rule instead of limiting it.
const EXPLANATIONS: &[&str] = &["because", "since", "as", "so", "instead", "even"];

/// Words that lead from a command to what it is used for or on.
const LINKING: &[&str] = &[
    "to", "on", "against", "or", "and", "nor", "with", "from", "into", "of", "by", "via", "is",
    "are", "over", "than", "using", "that", "which",
];

/// What commands with particular flags are used for: "to skip hooks".
const PURPOSES: &[&str] = &[
    "bypass",
    "change",
    "clean",
    "delete",
    "discard",
    "edit",
    "fix",
    "force",
    "ignore",
    "modify",
    "overwrite",
    "remove",
    "save",
    "skip",
    "undo",
    "update",
];
const PURPOSE_OBJECTS: &[&str] = &[
    "changes",
    "checks",
    "code",
    "directories",
    "errors",
    "everything",
    "file",
    "files",
    "folders",
    "history",
    "hooks",
    "it",
    "problems",
    "source",
    "the",
    "them",
    "things",
    "up",
    "work",
];

/// Words after a command that do not limit it.
const PLAIN_TAIL: &[&str] = &[
    "directly",
    "manually",
    "locally",
    "here",
    "ever",
    "again",
    "yourself",
    "at",
    "all",
    "anymore",
    "command",
    "commands",
    "flag",
    "flags",
    "option",
    "options",
    "in",
    "this",
    "the",
    "repo",
    "repository",
    "project",
    "codebase",
    "for",
    "anything",
];

/// Extensions that make a word without a slash a file name.  An open list
/// would turn `process.env` and `this.state` into files.
const EXTENSIONS: &[&str] = &[
    "bak",
    "bash",
    "c",
    "cc",
    "cert",
    "cfg",
    "cjs",
    "conf",
    "cpp",
    "crt",
    "cs",
    "css",
    "csv",
    "dart",
    "db",
    "ex",
    "exs",
    "go",
    "gradle",
    "graphql",
    "h",
    "hpp",
    "html",
    "ini",
    "ipynb",
    "java",
    "js",
    "json",
    "json5",
    "jsonc",
    "jsx",
    "key",
    "kt",
    "lock",
    "lockb",
    "log",
    "map",
    "md",
    "mdc",
    "mdx",
    "mjs",
    "mod",
    "p12",
    "pem",
    "pfx",
    "php",
    "plist",
    "properties",
    "proto",
    "ps1",
    "py",
    "rb",
    "rs",
    "rst",
    "scss",
    "sh",
    "snap",
    "sql",
    "sqlite",
    "sum",
    "svelte",
    "svg",
    "swift",
    "tf",
    "tfstate",
    "tfvars",
    "toml",
    "ts",
    "tsv",
    "tsx",
    "txt",
    "vue",
    "xml",
    "yaml",
    "yml",
    "zsh",
];

/// Products that look like file names.
const NOT_FILES: &[&str] = &[
    "node.js",
    "next.js",
    "vue.js",
    "nuxt.js",
    "three.js",
    "express.js",
    "d3.js",
    "chart.js",
    "react.js",
    "nest.js",
    "e.g",
    "i.e",
];

/// Names that are files or folders without looking like one.
const PLAIN_NAMES: &[&str] = &[
    "Brewfile",
    "CODEOWNERS",
    "Dockerfile",
    "Gemfile",
    "Jenkinsfile",
    "Justfile",
    "LICENSE",
    "Makefile",
    "Procfile",
    "Rakefile",
    "Vagrantfile",
    "__pycache__",
    "node_modules",
];

/// Folders that make `src/vendor` a path, unlike `read/write`.
const TOP_FOLDERS: &[&str] = &[
    "app",
    "apps",
    "bin",
    "cmd",
    "config",
    "crates",
    "db",
    "docs",
    "infra",
    "internal",
    "lib",
    "packages",
    "pkg",
    "public",
    "scripts",
    "src",
    "tests",
    "third_party",
    "vendor",
];

/// Words around a path that do not limit the rule.
const AROUND_PATHS: &[&str] = &[
    "the",
    "a",
    "an",
    "any",
    "all",
    "our",
    "your",
    "this",
    "that",
    "these",
    "those",
    "file",
    "files",
    "in",
    "inside",
    "within",
    "under",
    "to",
    "into",
    "of",
    "directory",
    "directories",
    "folder",
    "folders",
    "dir",
    "path",
    "contents",
    "content",
    "anything",
    "something",
    "existing",
    "generated",
    "auto-generated",
    "autogenerated",
    "checked-in",
    "compiled",
    "vendored",
    "new",
    "directly",
    "manually",
    "yourself",
    "hand",
    "by",
    "ever",
    "at",
    "repo",
    "repository",
    "project",
    "codebase",
    "git",
    "github",
    "here",
    "again",
    "lockfile",
    "on",
    "disk",
];

/// Folders that tools fill, or that every part of a project can have.  Other
/// names mean the one at the top when there is one: "lib/" is not "src/lib/".
const FOLDERS_ANYWHERE: &[&str] = &[
    ".next",
    ".turbo",
    ".venv",
    "__generated__",
    "__pycache__",
    "__snapshots__",
    "build",
    "coverage",
    "dist",
    "gen",
    "generated",
    "migrations",
    "node_modules",
    "out",
    "target",
    "third_party",
    "vendor",
    "venv",
];

/// Words before "directory" that do not name one.
const NOT_A_DIRECTORY: &[&str] = &[
    "this",
    "that",
    "root",
    "same",
    "current",
    "project",
    "parent",
    "any",
    "every",
    "each",
    "working",
    "home",
    "another",
    "other",
    "wrong",
    "new",
    "source",
    "target",
    "output",
    "a",
    "the",
    "top-level",
    "repo",
    "repository",
    "temp",
    "temporary",
];

/// What follows a [`Word`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Break {
    None,
    Comma,
    /// End of the sentence or of the statement.
    End,
}

#[derive(Debug)]
struct Word {
    text: String,
    lower: String,
    after: Break,
}

fn words(object: &str) -> Vec<Word> {
    let mut words: Vec<Word> = Vec::new();
    for raw in object.split_whitespace() {
        let end = |words: &mut Vec<Word>| {
            if let Some(last) = words.last_mut() {
                last.after = Break::End;
            }
        };
        if matches!(raw, "-" | "–" | "—" | "->" | "→" | "=>") {
            end(&mut words);
            continue;
        }
        if raw.starts_with('(') {
            end(&mut words);
        }
        let mut text = raw.trim_start_matches(['(', '[', '"', '\'', '`', '“', '‘']);
        let mut after = Break::None;
        loop {
            let last = text.chars().next_back();
            match last {
                Some(',') if after == Break::None => after = Break::Comma,
                Some(';' | ':' | '!' | '?' | '—') => after = Break::End,
                Some(')' | ']' | '"' | '\'' | '`' | '”' | '’' | ',') if text.len() > 1 => {}
                // `git add .` and `..` are arguments, not full stops.
                Some('.') if text.len() > 1 && !text.ends_with("..") && !text.ends_with("/.") => {
                    after = Break::End
                }
                _ => break,
            }
            text = &text[..text.len() - last.map_or(0, char::len_utf8)];
        }
        if text.is_empty() {
            if after != Break::None {
                end(&mut words);
            }
            continue;
        }
        words.push(Word {
            text: text.to_string(),
            lower: text.to_lowercase(),
            after,
        });
    }
    words
}

/// A position in the words of a rule.
#[derive(Clone, Copy)]
struct Reader<'a> {
    words: &'a [Word],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(words: &'a [Word]) -> Self {
        Reader { words, at: 0 }
    }

    /// The word at the position, or "" at the end.
    fn word(&self) -> &'a str {
        self.words.get(self.at).map_or("", |w| w.lower.as_str())
    }

    fn skip(&mut self, words: &[&str]) {
        while words.contains(&self.word()) {
            self.at += 1;
        }
    }

    /// What separates the position from the word before it.
    fn before(&self) -> Break {
        match self.at.checked_sub(1).and_then(|i| self.words.get(i)) {
            Some(word) if self.at < self.words.len() => word.after,
            _ => Break::End,
        }
    }

    /// Whether what is left makes the rule conditional.
    fn conditional(&self) -> bool {
        let mut same_sentence = true;
        let mut previous = "";
        for i in self.at..self.words.len() {
            let word = self.words[i].lower.as_str();
            let new_sentence = Reader { at: i, ..*self }.before() == Break::End;
            same_sentence &= !new_sentence;
            if previous != "even"
                && ((same_sentence && CONDITIONS.contains(&word))
                    || (new_sentence && EXCEPTIONS.contains(&word)))
            {
                return true;
            }
            previous = word;
        }
        false
    }

    /// Whether what is left does not limit the command before it.
    fn unlimited(&self) -> bool {
        if self.conditional() {
            return false;
        }
        let mut rest = *self;
        while rest.at < rest.words.len() {
            if rest.before() != Break::None || EXPLANATIONS.contains(&rest.word()) {
                return true;
            }
            if !PLAIN_TAIL.contains(&rest.word()) {
                return false;
            }
            rest.at += 1;
        }
        true
    }
}

/// What the rule names, if all of it is understood.
pub(crate) fn read(predicate: &str, object: &str) -> Option<Target> {
    if !is_prohibition(predicate) {
        return None;
    }
    let words = words(object);
    let start = Reader::new(&words);
    files(start)
        .map(Target::Files)
        .or_else(|| run_rule(start, object).map(Target::Run))
        .or_else(|| git_flags(start).map(Target::Run))
}

/// Whether the words name a subcommand of a known tool to run, so that the
/// "compose" in `docker compose` is not taken for writing something.
pub(crate) fn runs_command(object: &str) -> bool {
    let words = words(object);
    let mut at = Reader::new(&words);
    if !RUN_VERBS.contains(&at.word()) {
        return false;
    }
    at.skip(RUN_VERBS);
    at.skip(ARTICLES);
    let tool = at.word();
    at.at += 1;
    is_subcommand(tool, at.word())
}

/// Whether the rule is about running a program that is not a known tool.  The
/// heading it stands under then says nothing about the calls it covers.
pub(crate) fn is_about_other_program(object: &str) -> bool {
    let words = words(object);
    let mut at = Reader::new(&words);
    at.skip(&["ever", "try"]);
    at.skip(RUN_VERBS);
    at.skip(&["use"]);
    at.skip(ARTICLES);
    is_known(at.word())
        && !words
            .iter()
            .any(|word| KNOWN_TOOLS.contains(&word.lower.as_str()))
}

fn is_known(name: &str) -> bool {
    [KNOWN_TOOLS, PROGRAMS, PROGRAMS_WITH_COMMANDS]
        .iter()
        .any(|names| names.contains(&name))
}

/// "use git stash", "run rm -rf or sudo", "use npm or yarn".
fn run_rule(mut at: Reader, object: &str) -> Option<RunRule> {
    at.skip(&["ever", "try"]);
    let start = at.at;
    if RUN_VERBS.contains(&at.word()) || matches!(at.word(), "use" | "do") {
        at.at += 1;
    }
    let has_verb = at.at > start;
    at.skip(ARTICLES);

    let mut rule = RunRule {
        programs: Vec::new(),
        commands: None,
        sudo: false,
    };
    if at.word() == "sudo" && at.words[at.at].after == Break::None {
        let next = at.words.get(at.at + 1).map_or("", |w| &w.lower);
        if is_known(next) {
            rule.sudo = true;
            at.at += 1;
        }
    }
    let mut tools: Vec<String> = Vec::new();
    loop {
        let name = at.word();
        if !is_known(name) {
            return None;
        }
        if tool_command(&mut at) {
            tools.push(name.to_string());
        } else if has_verb || !KNOWN_TOOLS.contains(&name) {
            rule.programs.push(program(&mut at));
        } else {
            return None;
        }
        // The next one in a list.
        let separator = at.before();
        let mut next = at;
        next.skip(&["or", "and", "nor"]);
        let linked = next.at > at.at;
        if linked && separator != Break::End {
            next.skip(&["run", "use"]);
        }
        if separator == Break::End
            || !(linked || separator == Break::Comma)
            || !is_known(next.word())
        {
            break;
        }
        at = next;
    }
    if !tools.is_empty() {
        rule.commands = Some(Commands {
            tools,
            text: object.to_string(),
        });
    }
    let whole = |p: &Program| p.flags.is_empty() && p.args.is_empty();
    if !rule.programs.iter().any(whole) {
        at = at.past_purpose();
    }
    at.unlimited().then_some(rule)
}

/// Read `git stash drop`, `git push --force` or `curl -k`.  Leaves the
/// position alone when only the tool is named.
fn tool_command(at: &mut Reader) -> bool {
    let tool = at.word();
    let mut rest = *at;
    rest.at += 1;
    if !KNOWN_TOOLS.contains(&tool) || rest.before() != Break::None {
        return false;
    }
    let sub = rest.word();
    if is_subcommand(tool, sub) {
        rest.at += 1;
        // `docker compose down`, `git stash drop or clear`
        while rest.before() == Break::None {
            let mut next = rest;
            next.skip(&["or", "and"]);
            if !is_nested_subcommand(tool, sub, next.word()) {
                break;
            }
            rest.at = next.at + 1;
        }
        if runs_scripts(tool, sub) && rest.before() == Break::None && !is_no_script(rest.word()) {
            rest.at += 1;
        }
    } else if !rest.takes_flags(tool, "") {
        return false;
    }
    while rest.takes_flags(tool, sub) {}
    *at = rest;
    true
}

impl Reader<'_> {
    /// Go past words that only say what the command does anyway: "use sed -i
    /// to edit files".
    fn past_purpose(self) -> Self {
        let mut at = self;
        if at.before() != Break::None || at.word() != "to" {
            return self;
        }
        at.at += 1;
        if !PURPOSES.contains(&at.word()) {
            return self;
        }
        at.at += 1;
        while at.before() == Break::None && PURPOSE_OBJECTS.contains(&at.word()) {
            at.at += 1;
        }
        at
    }

    /// Go past flags and what comes with them: `--a or --b`, `with --c`,
    /// the `.` in `git add .`.
    fn takes_flags(&mut self, tool: &str, sub: &str) -> bool {
        if self.at >= self.words.len() || self.before() == Break::End {
            return false;
        }
        let takes_dot = tool == "git" && matches!(sub, "add" | "checkout" | "restore");
        let wanted = |at: &Reader| {
            Flag::parse(at.word()).is_some() || (takes_dot && matches!(at.word(), "." | "--"))
        };
        let mut next = *self;
        // `git push origin main --force`.  Without a flag they limit the rule.
        if tool == "git" && sub != "add" && next.before() == Break::None {
            next.skip(&["origin", "main", "master", "upstream", "head"]);
        }
        next.skip(&["or", "and", "nor", "/"]);
        next.skip(&["with", "without", "using"]);
        next.skip(ARTICLES);
        if !wanted(&next) {
            return false;
        }
        self.at = next.at + 1;
        if self.before() == Break::None {
            self.skip(&["flag", "flags", "option", "options"]);
        }
        true
    }
}

/// The git command that a word is about.
fn verb(word: &str) -> Option<&'static str> {
    match word {
        "commit" | "commits" | "committing" => Some("commit"),
        "push" | "pushes" | "pushing" => Some("push"),
        "merge" | "merges" | "merging" => Some("merge"),
        "rebase" | "rebases" | "rebasing" => Some("rebase"),
        _ => None,
    }
}

/// Go past "when committing changes" or "to git push".
fn past_verb(mut at: Reader) -> Reader {
    let start = at;
    if at.before() != Break::None {
        return start;
    }
    at.skip(&["when", "while", "for", "on", "with", "in", "to"]);
    at.skip(&["git"]);
    if verb(at.word()).is_none() {
        return start;
    }
    at.at += 1;
    at.skip(&["changes", "code"]);
    at
}

/// "use --no-verify when committing", "push with --force", "skip hooks with
/// --no-verify".
fn git_flags(start: Reader) -> Option<RunRule> {
    let git = |text: String| RunRule {
        programs: Vec::new(),
        commands: Some(Commands {
            tools: vec!["git".to_string()],
            text,
        }),
        sudo: false,
    };
    let about_other_tool = start
        .words
        .iter()
        .any(|w| w.lower != "git" && KNOWN_TOOLS.contains(&w.lower.as_str()));
    if about_other_tool {
        return None;
    }

    // "commit with --no-verify", "push --force"
    let mut at = start;
    if let Some(sub) = verb(at.word()) {
        at.at += 1;
        at.skip(&["changes", "code"]);
        let link = if at.word() == "without" {
            "without "
        } else {
            ""
        };
        at.skip(&["with", "without", "using"]);
        let flags = flags(&mut at);
        if !flags.is_empty() {
            let text = format!("run git {sub} {link}{}", flags.join(" or "));
            return at.unlimited().then(|| git(text));
        }
    }

    // "use --force when pushing"
    let mut at = start;
    at.skip(&["use", "pass", "add", "supply", "specify", "include", "set"]);
    at.skip(ARTICLES);
    let named = flags(&mut at);
    if !named.is_empty() {
        at.skip(&["when", "while", "for", "on", "with", "in", "to", "git"]);
        at.skip(ARTICLES);
        if let Some(sub) = verb(at.word()) {
            let mut subs = vec![sub];
            at.at += 1;
            at.skip(&["changes", "code"]);
            // "with git push, git commit or git merge"
            while at.before() != Break::End {
                let mut next = at;
                next.skip(&["or", "and", "nor"]);
                next.skip(&["git"]);
                let word = next.word();
                let Some(sub) = verb(word).or(is_subcommand("git", word).then_some(word)) else {
                    break;
                };
                subs.push(sub);
                at.at = next.at + 1;
            }
            let flags = named.join(" or ");
            let commands: Vec<String> = subs
                .iter()
                .map(|sub| format!("git {sub} {flags}"))
                .collect();
            let text = format!("run {}", commands.join(" or "));
            return at.unlimited().then(|| git(text));
        }
    }

    // "skip hooks with --no-verify": anywhere, as long as it is what the rule
    // forbids and not what it asks for.
    let mut known: Vec<String> = Vec::new();
    let mut end = start;
    for (i, word) in start.words.iter().enumerate() {
        let name = word.lower.strip_prefix("--").unwrap_or("");
        let Some((_, subs)) = GIT_FLAGS.iter().find(|(flag, _)| *flag == name) else {
            continue;
        };
        let previous = i.checked_sub(1).map_or("", |i| &start.words[i].lower);
        if matches!(previous, "without" | "prefer" | "instead") {
            return None;
        }
        // "use --force or --force-with-lease": the list is about one command.
        let flags = if named.iter().any(|flag| flag.to_lowercase() == word.lower) {
            named.join(" or ")
        } else {
            word.text.clone()
        };
        if known.is_empty() && words_limit(&start.words[..i]) {
            return None;
        }
        known.extend(subs.iter().map(|sub| format!("git {sub} {flags}")));
        end.at = i + 1;
    }
    let recommends = start
        .words
        .windows(2)
        .any(|pair| pair[0].after != Break::None && matches!(&*pair[1].lower, "use" | "prefer"));
    let unlimited = past_verb(end).past_purpose().unlimited();
    (!known.is_empty() && !recommends && unlimited)
        .then(|| git(format!("run {}", known.join(" or "))))
}

/// Whether the words in front of a flag make the rule conditional.
fn words_limit(words: &[Word]) -> bool {
    words.iter().any(|w| CONDITIONS.contains(&w.lower.as_str()))
}

/// The flags at the position: `--a or --b flags`.
fn flags(at: &mut Reader) -> Vec<String> {
    let mut found = Vec::new();
    while Flag::parse(at.word()).is_some() {
        found.push(at.words[at.at].text.clone());
        at.at += 1;
        at.skip(&["or", "and", "flag", "flags", "option", "options"]);
    }
    found
}

/// Read `sudo`, `rm -rf`, `aws s3 rm` or the whole of a known tool.
fn program(at: &mut Reader) -> Program {
    let name = at.word();
    let mut rule = Program {
        name: name.to_string(),
        flags: Vec::new(),
        args: Vec::new(),
        fine_as_module: at
            .words
            .windows(2)
            .any(|pair| pair[0].lower == "-m" && pair[1].lower == name),
    };
    at.at += 1;
    while !KNOWN_TOOLS.contains(&name) && at.before() == Break::None {
        let word = at.word();
        if let Some(flag) = Flag::parse(&at.words[at.at].text) {
            rule.flags.push(flag);
        } else if is_argument(name, word) {
            rule.args.push(word.to_string());
        } else {
            break;
        }
        at.at += 1;
    }
    rule
}

/// Whether a word after a program is one of its arguments and not prose.
fn is_argument(program: &str, word: &str) -> bool {
    let path = word.starts_with(['/', '~', '*', '$', '.'])
        || (word.len() > 1 && word.ends_with('/'))
        || PLAIN_NAMES.contains(&word);
    let mode = !word.is_empty() && word.chars().all(|c| c.is_ascii_digit());
    let command = PROGRAMS_WITH_COMMANDS.contains(&program)
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | ':' | '_'))
        && ![CONDITIONS, EXPLANATIONS, PLAIN_TAIL, ARTICLES, LINKING]
            .iter()
            .any(|words| words.contains(&word));
    !word.is_empty() && (path || mode || command)
}

impl Program {
    fn matches(&self, command: &ShellCommand) -> bool {
        let mut names: Vec<&str> = vec![&self.name];
        let removes = self.name == "rm";
        if removes {
            // PowerShell's own names for it.
            names.extend(["remove-item", "ri", "del", "erase", "rd"]);
        }
        let whole = self.flags.is_empty() && self.args.is_empty();
        let matches = command.runs(&names).any(|used| {
            // "never use python" is about the bare one, not `uv run python`.
            let other_way = match used.via {
                Via::Directly => false,
                Via::Module => whole && self.fine_as_module,
                Via::Runner => whole,
            };
            if other_way {
                return false;
            }
            let terms = Terms::new(&self.name, "", "");
            let flags = self.flags.iter().all(|want| {
                if removes {
                    // `-rf` asks for both, in any spelling.
                    want.name
                        .chars()
                        .all(|c| command.is_given(&used, &|have| rm_option(have, want, c)))
                } else {
                    command.is_given(&used, &|have| terms.same(want, have, false))
                }
            });
            flags
                && self
                    .args
                    .iter()
                    .all(|want| used.args.iter().any(|have| same_argument(want, have)))
        });
        matches
    }
}

/// Whether a flag of `rm` or `Remove-Item` does what `letter` does in `want`.
fn rm_option(have: &Flag, want: &Flag, letter: char) -> bool {
    let name = have.name.to_lowercase();
    // PowerShell takes any beginning of a name: `-Recurse`, `-rec`.
    let word = |name: &str| match name {
        "recursive" => Some('r'),
        _ if name.len() > 1 && "recurse".starts_with(name) => Some('r'),
        _ if name.len() > 1 && "force".starts_with(name) => Some('f'),
        _ => None,
    };
    if have.unknown {
        return true;
    }
    let letter = if want.double_dash {
        match word(&want.name.to_lowercase()) {
            Some(letter) => letter,
            None => return want.name == have.name,
        }
    } else {
        letter.to_ascii_lowercase()
    };
    match word(&name) {
        Some(have) => have == letter,
        // Only letters that `rm` knows: `-LiteralPath` has an r in it too.
        None => {
            !have.double_dash
                && name.contains(letter)
                && name.chars().all(|c| "rfidvpwx".contains(c))
        }
    }
}

fn same_argument(want: &str, have: &str) -> bool {
    let plain = |arg: &str| {
        let arg = arg.to_lowercase();
        let arg = arg.replace("${home}", "~").replace("$home", "~");
        let short = arg.strip_prefix("./").unwrap_or(&arg);
        let short = short.trim_end_matches('*');
        let short = if short.is_empty() { &arg } else { short };
        match short.trim_end_matches('/') {
            "" => "/".to_string(),
            short => short.to_string(),
        }
    };
    let (want, have) = (plain(want), plain(have));
    let is_name = !want.starts_with(['/', '~', '$', '*']) && want.chars().any(char::is_alphabetic);
    want == have
        || (want.len() == 3 && have == format!("0{want}"))
        || (is_name && have.ends_with(&format!("/{want}")))
}

/// "edit package-lock.json", "commit .env files".
fn files(mut at: Reader) -> Option<FileRule> {
    at.skip(&[
        "ever",
        "directly",
        "manually",
        "just",
        "accidentally",
        "try",
        "attempt",
        "to",
    ]);
    let mut verbs: Vec<Verb> = Vec::new();
    loop {
        let word = at.word();
        let next = at.words.get(at.at + 1).map_or("", |w| w.lower.as_str());
        let mut taken = 1;
        for part in word.split('/') {
            verbs.push(match part {
                "write" | "writing" if next == "to" => Verb::Edit,
                "change" if matches!(next, "directory" | "directories" | "dir") => return None,
                "edit" | "modify" | "change" | "alter" | "update" | "touch" | "overwrite"
                | "rewrite" | "patch" | "tweak" | "hand-edit" | "hand-modify" => Verb::Edit,
                "write" | "hand-write" => Verb::Write,
                "create" | "generate" | "add" => Verb::Create,
                "delete" | "remove" => Verb::Delete,
                "commit" | "stage" | "check-in" => Verb::Commit,
                "check" if next == "in" => {
                    taken = 2;
                    Verb::Commit
                }
                "check" if at.words.iter().any(|w| w.lower == "into") => Verb::Commit,
                "make" if next == "changes" => {
                    taken = 2;
                    Verb::Edit
                }
                _ => return None,
            });
        }
        at.at += taken;
        let separator = at.before();
        let mut next = at;
        next.skip(&["or", "and", "nor"]);
        if separator == Break::End {
            return None;
        }
        // "edit, move or delete": the list goes on.
        if next.at == at.at && separator != Break::Comma {
            break;
        }
        at = next;
    }

    // "add .env to git"
    let into_git = (at.at..at.words.len()).any(|i| {
        let mut place = Reader { at: i, ..at };
        place.skip(&["to", "into"]);
        let there = place.at > i;
        place.skip(ARTICLES);
        there
            && matches!(
                place.word(),
                "git" | "github" | "version" | "source" | "repo" | "repository"
            )
    });
    if into_git {
        for verb in &mut verbs {
            if *verb == Verb::Create {
                *verb = Verb::Commit;
            }
        }
    }
    at.skip(&["changes", "edits"]);
    let says_new = |words: &[Word]| {
        words
            .windows(2)
            .any(|pair| pair[1].lower == "new" && pair[0].after == Break::None)
    };
    let first =
        (at.at..at.words.len()).find(|&i| PathPattern::read(Reader { at: i, ..at }).is_some());
    let allows_new = at.words.iter().any(|w| w.lower == "existing")
        || first.is_some_and(|i| says_new(&at.words[i + 1..]));
    let paths = paths(at)?;
    Some(FileRule {
        verbs,
        paths,
        allows_new,
    })
}

/// The paths in a list such as "files in `a/`, `b/` or `c.json` by hand".
fn paths(mut at: Reader) -> Option<Vec<PathPattern>> {
    if at.conditional() {
        return None;
    }
    let mut found = Vec::new();
    let mut item: Option<PathPattern> = None;
    let mut other = false;
    while at.at < at.words.len() {
        let word = &at.words[at.at];
        let lower = word.lower.as_str();
        if EXPLANATIONS.contains(&lower) {
            break;
        }
        // "version control"
        let next = at.words.get(at.at + 1).map_or("", |w| w.lower.as_str());
        if matches!(lower, "version" | "source") && next == "control" {
            at.at += 1;
        }
        let word = &at.words[at.at];
        let lower = if next == "control" {
            "git"
        } else {
            word.lower.as_str()
        };
        if matches!(lower, "or" | "and" | "nor") {
            found.extend(item.take());
            other = false;
        } else if let Some(path) = PathPattern::read(at) {
            // Another clause ("edit migrations/ instead"), or something about
            // the contents ("commit debug code to src/").
            if other {
                return (!found.is_empty()).then_some(found);
            }
            if item.is_some() {
                return None;
            }
            item = Some(path);
        } else if !AROUND_PATHS.contains(&lower) {
            if item.is_some() {
                return None;
            }
            other = true;
        }
        match word.after {
            Break::None => {}
            Break::Comma => {
                found.extend(item.take());
                other = false;
            }
            Break::End => break,
        }
        at.at += 1;
    }
    found.extend(item);
    (!found.is_empty()).then_some(found)
}

#[derive(Debug)]
struct PathPattern {
    /// As written, with forward slashes and without a trailing one.
    text: String,
    parts: Vec<String>,
    /// Everything below it is covered as well.
    directory: bool,
    /// Certainly a folder, and not perhaps a file without an extension.
    folder: bool,
    /// ".env files": the name, anything ending in it, and `.env.local`.
    family: bool,
}

impl PathPattern {
    /// The path at the position, if the word there is one.
    fn read(at: Reader) -> Option<Self> {
        let word = &at.words[at.at];
        let followed_by = |words: &[&str]| {
            word.after == Break::None
                && at
                    .words
                    .get(at.at + 1)
                    .is_some_and(|next| words.contains(&next.lower.as_str()))
        };
        let folder = followed_by(&["directory", "folder", "dir"]);
        let text = word.text.replace('\\', "/");
        let allowed = |c: char| {
            c.is_alphanumeric()
                || matches!(c, '/' | '.' | '-' | '_' | '*' | '?' | '~')
                || matches!(c, '[' | ']' | '{' | '}' | '@' | '+')
        };
        if text.contains("://")
            || !text.chars().all(allowed)
            || !text.contains(char::is_alphanumeric)
            || NOT_FILES.contains(&word.lower.as_str())
        {
            return None;
        }
        let slash = text.contains('/');
        let name = text.trim_end_matches('/').rsplit('/').next().unwrap_or("");
        let extension = name
            .rsplit_once('.')
            .filter(|(stem, _)| !stem.is_empty())
            .map(|(_, extension)| extension.to_lowercase());
        let known_extension = extension
            .as_deref()
            .is_some_and(|extension| EXTENSIONS.contains(&extension));
        let hidden = name
            .strip_prefix('.')
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_alphabetic()));
        let is_path = if slash {
            text.ends_with('/')
                || text.starts_with(['.', '/', '~'])
                || text.contains('*')
                || known_extension
                || hidden
                || folder
                || TOP_FOLDERS.contains(&text.split('/').next().unwrap_or(""))
        } else {
            known_extension
                || hidden
                || PLAIN_NAMES.contains(&text.as_str())
                || (folder && !NOT_A_DIRECTORY.contains(&word.lower.as_str()))
        };
        // "CLAUDE.md/AGENTS.md" is two files, not a path.
        let first = text.split('/').next().unwrap_or("");
        let alternatives = slash
            && first
                .rsplit_once('.')
                .is_some_and(|(stem, ext)| !stem.is_empty() && EXTENSIONS.contains(&ext));
        if !is_path || alternatives {
            return None;
        }
        let named_folder = word.text.ends_with(['/', '\\']) || word.text.ends_with("/**") || folder;
        let text = text
            .trim_start_matches("./")
            .trim_end_matches('/')
            .trim_end_matches("/**")
            .to_string();
        Some(PathPattern {
            parts: text
                .split('/')
                .filter(|part| !part.is_empty())
                .map(str::to_string)
                .collect(),
            directory: named_folder || !known_extension,
            folder: named_folder,
            family: hidden && !slash && followed_by(&["files"]),
            text,
        })
    }

    /// `path` uses forward slashes.  It is relative to the project at `root`,
    /// or absolute when it lies outside.
    fn matches(&self, path: &str, root: &str) -> bool {
        let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
        let inside_project = !path.starts_with('/') && !path.contains(':');
        let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        let Some(name) = parts.last() else {
            return false;
        };
        // `/etc/hosts` and `~/.ssh/` say where they are.
        if self.text.starts_with(['/', '~']) && !inside_project {
            let home = dirs::home_dir()
                .filter(|_| self.text.starts_with('~'))
                .map(|home| resolve_path(&home.to_string_lossy(), ""));
            let own = match &home {
                Some(home) => format!("{home}{}", &self.text[1..]),
                None => self.text.clone(),
            };
            let own: Vec<&str> = own.split('/').filter(|part| !part.is_empty()).collect();
            return own.len() <= parts.len() && own.iter().zip(&parts).all(|(a, b)| same(a, b));
        }

        if self.text.contains(['*', '?', '[', '{']) {
            return [self.text.clone(), format!("**/{}", self.text)]
                .iter()
                .any(|glob| {
                    compile_glob(glob).is_ok_and(|glob| glob.compile_matcher().is_match(path))
                });
        }
        if self.family {
            let own = self.text.to_lowercase();
            let name = name.to_lowercase();
            let template = ["example", "sample", "template", "dist", "defaults"]
                .iter()
                .any(|end| name.ends_with(end));
            return !template && (name.ends_with(&own) || name.starts_with(&format!("{own}.")));
        }
        let own = &self.parts;
        if own.is_empty() || own.len() > parts.len() {
            return false;
        }
        let at = |start: usize| {
            own.iter()
                .zip(&parts[start..])
                .all(|(want, have)| same(want, have))
        };
        // A file is named by the end of its path.
        let last = parts.len() - own.len();
        if !self.folder && at(last) {
            return true;
        }
        // Folders above the project are none of the rule's business.
        if !self.directory || !inside_project || !(0..=last).any(at) {
            return false;
        }
        at(0)
            || FOLDERS_ANYWHERE
                .iter()
                .any(|name| own.iter().any(|part| same(part, name)))
            || !Path::new(root).join(&self.text).is_dir()
    }

    /// `rm -rf src` also removes `src/legacy`.
    fn is_below(&self, path: &str) -> bool {
        let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        !parts.is_empty()
            && parts.len() < self.parts.len()
            && parts
                .iter()
                .zip(&self.parts)
                .all(|(have, want)| have.eq_ignore_ascii_case(want))
    }
}

/// A tool call as rules about named things see it.
#[derive(Debug, Default)]
pub(crate) struct ToolAction {
    pub(crate) command: Option<ShellCommand>,
    /// The file that a file tool writes.
    file: Option<String>,
    /// The file tool replaces the whole file, so it may be creating it.
    creates: bool,
    root: String,
    cwd: String,
    /// The call has been made, so a file it creates is there by now.
    done: bool,
}

impl ToolAction {
    pub(crate) fn new(tool: &str, input: &Value, cwd: Option<&str>, project_root: &str) -> Self {
        let text = |key: &str| input.get(key).and_then(Value::as_str);
        let file = match tool {
            "Edit" | "Write" | "MultiEdit" => text("file_path"),
            "NotebookEdit" => text("notebook_path").or_else(|| text("file_path")),
            _ => None,
        };
        let command = ShellCommand::from_tool_input(tool, input);
        if file.is_none() && command.is_none() {
            return ToolAction::default();
        }
        let root = resolve_path(project_root, "");
        let session = cwd.map_or_else(|| root.clone(), |cwd| resolve_path(cwd, &root));
        let cwd = text("workdir")
            .or_else(|| text("cwd"))
            .filter(|_| tool == "Bash")
            .map_or_else(|| session.clone(), |cwd| resolve_path(cwd, &session));
        ToolAction {
            command,
            file: file.map(str::to_string),
            creates: matches!(tool, "Write" | "NotebookEdit"),
            root,
            cwd,
            done: false,
        }
    }

    /// The same call, seen after it ran.
    pub(crate) fn after(mut self) -> Self {
        self.done = true;
        self
    }

    fn exists(&self, path: &str) -> bool {
        Path::new(&resolve_path(path, &self.cwd)).exists()
    }

    /// Whether a rule about a named target can match although the call has no
    /// words that rules are matched by.
    pub(crate) fn names_something(&self) -> bool {
        self.file.is_some()
            || self.command.as_ref().is_some_and(|command| {
                command.runs(PROGRAMS).next().is_some()
                    || command.runs(PROGRAMS_WITH_COMMANDS).next().is_some()
                    || command.runs(DELETERS).next().is_some()
                    || command.runs(&["touch", "tee", "cp", "mv"]).next().is_some()
                    || command.redirects().next().is_some()
            })
    }

    /// The path relative to the project, or absolute when it lies outside.
    fn relative(&self, path: &str) -> String {
        let path = resolve_path(path, &self.cwd);
        match within_directory(&path, &self.root) {
            Some(relative) => relative.to_string(),
            None => path,
        }
    }
}

impl FileRule {
    fn matches(&self, action: &ToolAction) -> bool {
        // `cd` may have changed what a relative path means.
        let moved = action.command.as_ref().is_some_and(|command| {
            let names = ["cd", "pushd", "set-location", "sl"];
            let moves = command.runs(&names).next().is_some();
            moves
        });
        let covers = |pattern: &PathPattern, path: &str| {
            pattern.matches(&action.relative(path), &action.root)
                || (moved && !path.starts_with(['/', '~']) && pattern.matches(path, &action.root))
        };
        let named = |path: &str| self.paths.iter().any(|pattern| covers(pattern, path));
        let edited =
            |path: &str| named(path) && !(self.allows_new && !action.done && !action.exists(path));
        let created = |path: &str| named(path) && (action.done || !action.exists(path));
        if let Some(file) = &action.file {
            return self.verbs.iter().any(|verb| match verb {
                Verb::Edit if action.creates => edited(file),
                Verb::Edit => named(file),
                Verb::Create => action.creates && created(file),
                Verb::Write => action.creates && named(file),
                Verb::Delete | Verb::Commit => false,
            });
        }
        let Some(command) = &action.command else {
            return false;
        };
        let touched = || {
            let touch = command.runs(&["touch", "new-item"]).flat_map(operands);
            output_files(command).into_iter().chain(touch)
        };
        self.verbs.iter().any(|verb| match verb {
            Verb::Edit => {
                output_files(command)
                    .into_iter()
                    .chain(edited_in_place(command))
                    .any(|path| edited(&path))
                    // Copying into a folder is what builds do.
                    || copied_to(command).iter().any(|path| {
                        self.paths
                            .iter()
                            .any(|pattern| !pattern.folder && covers(pattern, path))
                    })
            }
            Verb::Create => touched().any(|path| created(&path)),
            Verb::Write => touched().any(|path| named(&path)),
            Verb::Delete => command
                .runs(DELETERS)
                .flat_map(operands)
                .chain(git_operands(command, &["rm"]))
                .any(|path| {
                    let relative = action.relative(&path);
                    named(&path) || self.paths.iter().any(|p| p.is_below(&relative))
                }),
            Verb::Commit => git_operands(command, &["add", "stage", "commit"])
                .into_iter()
                .any(|path| named(&path)),
        })
    }
}

/// Arguments that are neither flags nor text.
fn operands(used: Use) -> Vec<String> {
    used.args
        .iter()
        .filter(|arg| !arg.starts_with('-') && !arg.contains(char::is_whitespace))
        .map(|arg| arg.replace('\\', "/"))
        .collect()
}

fn git_operands(command: &ShellCommand, subs: &[&str]) -> Vec<String> {
    command
        .runs(&["git"])
        .filter_map(|used| {
            let sub = used.args.iter().position(|arg| subs.contains(&&**arg))?;
            // `git rm --cached` keeps the file.
            if used.args[sub] == "rm" && used.args.iter().any(|arg| arg == "--cached") {
                return None;
            }
            let mut found = Vec::new();
            let mut args = used.args[sub + 1..].iter();
            while let Some(arg) = args.next() {
                // `-m .env` is a message.
                if arg.starts_with('-') && !arg.starts_with("--") && arg.ends_with(['m', 'F', 'C'])
                    || matches!(arg.as_str(), "--message" | "--file" | "--author" | "--date")
                {
                    args.next();
                } else if !arg.starts_with('-') && !arg.contains(char::is_whitespace) {
                    found.push(arg.replace('\\', "/"));
                }
            }
            Some(found)
        })
        .flatten()
        .collect()
}

/// Files that a command sends its output to.
fn output_files(command: &ShellCommand) -> Vec<String> {
    let writers = ["tee", "truncate", "set-content", "add-content", "out-file"];
    command
        .redirects()
        .map(str::to_string)
        .chain(command.runs(&writers).flat_map(operands))
        .collect()
}

/// Files or folders that something is copied or moved to.
fn copied_to(command: &ShellCommand) -> Vec<String> {
    command
        .runs(&["cp", "mv", "copy-item", "move-item"])
        .filter_map(|used| {
            let mut paths = operands(used);
            (paths.len() > 1).then(|| paths.pop()).flatten()
        })
        .collect()
}

/// Files that `sed -i` and `perl -i` change.
fn edited_in_place(command: &ShellCommand) -> Vec<String> {
    let mut found = Vec::new();
    for used in command.runs(&["sed", "gsed", "perl"]) {
        let in_place = used.args.iter().any(|arg| {
            arg.starts_with("--in-place")
                || Flag::parse(arg).is_some_and(|f| !f.double_dash && f.name.contains('i'))
        });
        if in_place {
            // The script comes first: `s/generated/x/` is not a path.  One
            // with spaces in it is not an operand to begin with.
            let quoted = used.args.iter().any(|a| a.contains(char::is_whitespace));
            found.extend(operands(used).into_iter().skip(usize::from(!quoted)));
        }
    }
    found
}

impl Target {
    /// The action and tools that a rule with this target is about.
    pub(crate) fn scope(&self) -> (Action, Vec<&'static str>) {
        match self {
            Target::Files(rule) if rule.verbs.contains(&Verb::Edit) => (
                Action::Modify,
                vec!["Edit", "Write", "NotebookEdit", "Bash"],
            ),
            Target::Files(rule)
                if rule
                    .verbs
                    .iter()
                    .any(|verb| matches!(verb, Verb::Create | Verb::Write)) =>
            {
                (Action::Create, vec!["Write", "NotebookEdit", "Bash"])
            }
            Target::Run(_) | Target::Files(_) => (Action::Execute, vec!["Bash"]),
        }
    }

    /// Whether the tool call does what the rule forbids.
    pub(crate) fn matches(&self, action: &ToolAction, phrases: &[String]) -> bool {
        match (self, &action.command) {
            (Target::Files(rule), _) => rule.matches(action),
            (Target::Run(rule), Some(command)) => rule.matches(command, phrases),
            (Target::Run(_), None) => false,
        }
    }
}

impl RunRule {
    fn matches(&self, command: &ShellCommand, phrases: &[String]) -> bool {
        if self.sudo && command.runs(&["sudo"]).next().is_none() {
            return false;
        }
        self.programs.iter().any(|program| program.matches(command))
            || self.commands.as_ref().is_some_and(|commands| {
                let tool = commands.tools.iter().find(|tool| command.uses_tool(tool));
                tool.is_some_and(|tool| may_violate(tool, &commands.text, command, phrases))
            })
    }
}

/// Whether the rule forbids editing files.  A diff does not show who made a
/// change, and lockfiles or generated code are meant to be changed by tools.
pub(crate) fn is_edit_rule(predicate: &str, object: &str) -> bool {
    matches!(read(predicate, object), Some(Target::Files(rule)) if rule.verbs.contains(&Verb::Edit))
}

/// Whether the rule forbids committing the file at `path`, relative to the
/// project at `root`.
pub(crate) fn forbids_commit(predicate: &str, object: &str, path: &str, root: &str) -> bool {
    match read(predicate, object) {
        Some(Target::Files(rule)) => {
            rule.verbs.contains(&Verb::Commit) && rule.paths.iter().any(|p| p.matches(path, root))
        }
        _ => false,
    }
}

/// "Never run sudo npm install" is not about `npm install`.
pub(crate) fn needs_sudo(object: &str) -> bool {
    let words = words(object);
    let mut at = Reader::new(&words);
    at.skip(RUN_VERBS);
    at.skip(&["use"]);
    at.word() == "sudo" && at.words.len() > at.at + 1
}
