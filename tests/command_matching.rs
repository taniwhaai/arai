//! Every rule here is paired with commands it must deny AND close neighbours
//! it must allow, run through the same `match_hook` pipeline as the live hook.
//!
//! The "allow" half matters as much as the "deny" half: a rule about
//! `git push --force` once blocked every `git push`, and only the deny side
//! was tested. When adding a rule, add both.
use arai::{config::Config, hooks, intent::Severity, parser, store::Store};
use serde_json::json;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

struct Case {
    rule: &'static str,
    deny: &'static [&'static str],
    allow: &'static [&'static str],
}

struct Project(PathBuf);

impl Project {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "arai_command_matching_{}_{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(root.join("project/.git")).unwrap();
        Self(root)
    }

    fn config(&self) -> Config {
        Config {
            project_root: self.0.join("project"),
            home_dir: self.0.join("home"),
            arai_base_dir: self.0.join("state"),
            extra_sources: Vec::new(),
            guardrails_mode: "advise".into(),
            llm_command: None,
            api_url: None,
            api_key_env: None,
            api_model: None,
        }
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Run every case and report all mismatches at once.
fn check(cases: &[Case]) {
    let mut wrong = Vec::new();
    for case in cases {
        let project = Project::new();
        let cfg = project.config();
        let db = Store::open(&cfg.db_path()).unwrap();
        let text = format!("# Rules\n\n{}\n", case.rule);
        let triples = parser::extract_rules(&text, "CLAUDE.md", 0.92);
        assert!(
            !triples.is_empty(),
            "no rule extracted from {:?}",
            case.rule
        );
        db.upsert_file("CLAUDE.md", &text, &triples, "CLAUDE.md")
            .unwrap();
        db.classify_all_guardrails().unwrap();

        let commands = case.deny.iter().map(|c| (c, true));
        for (command, want_deny) in commands.chain(case.allow.iter().map(|c| (c, false))) {
            let hook = json!({
                "hook_event_name": "PreToolUse",
                "tool_name": "Bash",
                "tool_input": {"command": command}
            });
            let matched = hooks::match_hook(&hook, &cfg, &db).unwrap().matched;
            let denied =
                !matched.is_empty() && hooks::highest_severity(&matched) == Severity::Block;
            if denied != want_deny {
                wrong.push(format!(
                    "  {:?}\n      should be {}: {command:?}",
                    case.rule,
                    if want_deny { "DENIED" } else { "ALLOWED" }
                ));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong decision(s):\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn a_named_flag_must_be_used() {
    check(&[
        Case {
            rule: "- Never run git push --force",
            deny: &[
                "git push --force",
                "git push -f",
                "git push origin main --force",
                "git push -uf origin x",
                "git push --force=true",
                "git -C sub push --force",
                "/usr/bin/git push --force",
                // Rewrites the remote just the same.
                "git push --force-with-lease",
                "git push --force-with-lease=main:abc123",
                "git push origin +main",
                "git push --mirror",
            ],
            allow: &[
                "git push",
                "git push origin feature-x",
                "git push -u origin feature-x",
                "git push --tags",
                "git push --set-upstream origin fix/force-reload",
                "git push --no-force-with-lease",
                "git status",
                "git commit -m x",
            ],
        },
        Case {
            rule: "- Never run `git commit --no-verify`",
            deny: &[
                "git commit --no-verify -m x",
                "git commit -n -m x",
                "git commit -anm x",
                "git commit --no-verif -m x",
                "git -c core.hooksPath=/dev/null commit -m x",
            ],
            allow: &[
                "git commit -m x",
                "git commit -am 'not now'",
                "git commit -mnotes",
                "git commit --amend --no-edit",
                "git commit -m 'explain why --no-verify is banned'",
            ],
        },
        Case {
            rule: "- Never run git reset --hard",
            deny: &[
                "git reset --hard",
                "git reset --hard HEAD~1",
                "git reset HEAD~1 --hard",
            ],
            allow: &[
                "git reset HEAD~1",
                "git reset --soft HEAD~1",
                "git reset -q",
            ],
        },
        Case {
            rule: "- Never use git commit --amend",
            deny: &["git commit --amend", "git commit --amend --no-edit"],
            // `-a` is --all, not --amend.
            allow: &["git commit -a -m x", "git commit -am x"],
        },
        Case {
            rule: "- Never run git branch -D",
            deny: &[
                "git branch -D old",
                "git branch --delete --force old",
                "git branch -df old",
            ],
            allow: &[
                "git branch -d old",
                "git branch",
                "git branch --show-current",
            ],
        },
        Case {
            rule: "- Never run terraform apply -auto-approve",
            deny: &[
                "terraform apply -auto-approve",
                "terraform apply --auto-approve",
            ],
            allow: &[
                "terraform apply",
                "terraform apply plan.out",
                "terraform apply -var a=b",
            ],
        },
        Case {
            rule: "- Never run npm install -g",
            deny: &[
                "npm install -g x",
                "npm install --global x",
                "npm install x -g",
            ],
            allow: &[
                "npm install",
                "npm install x",
                "npm install --save-dev x",
                "npm install -D x",
            ],
        },
        Case {
            rule: "- Never run git add -A",
            deny: &["git add -A", "git add --all", "git add ."],
            allow: &["git add src/main.rs", "git add -p", "git add ./src/lib.rs"],
        },
        Case {
            rule: "- Never run `git add .`",
            deny: &["git add .", "git add -A", "git add ./"],
            allow: &["git add src/main.rs", "git add .gitignore"],
        },
    ]);
}

#[test]
fn any_flag_the_rule_names_is_enough() {
    check(&[
        Case {
            rule: "- Never run git clean -fdx",
            deny: &[
                "git clean -fdx",
                "git clean -xdf",
                "git clean -f -d -x",
                "git clean -fd",
            ],
            allow: &["git clean -n", "git clean --dry-run"],
        },
        Case {
            rule: "- Never run `git commit --no-verify` or `--no-gpg-sign`",
            deny: &["git commit --no-verify", "git commit --no-gpg-sign -m x"],
            allow: &["git commit -m x"],
        },
        Case {
            rule: "- Do not run `git push --force`/`git push -f`",
            deny: &["git push --force", "git push -f"],
            allow: &["git push origin x"],
        },
        Case {
            rule: "- Never run git push --force or git reset --hard",
            deny: &["git push --force", "git reset --hard"],
            allow: &["git push", "git reset HEAD~1"],
        },
    ]);
}

#[test]
fn flags_may_be_named_before_or_without_the_command() {
    check(&[
        Case {
            rule: "- Never use --force with git push",
            deny: &["git push --force", "git push -f"],
            allow: &["git push", "git push origin x"],
        },
        Case {
            rule: "- Never use --no-verify with git commit or git push",
            deny: &["git commit --no-verify", "git push --no-verify"],
            // `git push -n` is --dry-run.
            allow: &["git commit -m x", "git push", "git push -n"],
        },
        Case {
            rule: "## Git\n\n- Never use --no-verify",
            deny: &["git commit --no-verify -m x", "git push --no-verify"],
            allow: &["git status", "git commit -m x", "git push"],
        },
    ]);
}

#[test]
fn nested_subcommands_are_told_apart() {
    check(&[
        Case {
            rule: "- Never run docker system prune",
            deny: &[
                "docker system prune",
                "docker system prune -af",
                "docker --debug system prune",
            ],
            allow: &["docker system df", "docker system info", "docker ps"],
        },
        Case {
            rule: "- Never run docker volume rm -f",
            deny: &["docker volume rm -f x", "docker volume remove --force x"],
            allow: &["docker volume rm x", "docker volume ls"],
        },
        Case {
            rule: "- Never run git stash drop or clear",
            deny: &["git stash drop", "git stash clear"],
            allow: &["git stash", "git stash pop", "git stash list"],
        },
        Case {
            rule: "- Never run git stash push",
            deny: &["git stash push", "git stash", "git stash -u"],
            allow: &["git stash pop", "git stash list"],
        },
        Case {
            rule: "- Never run terraform state rm",
            deny: &["terraform state rm aws_x.y"],
            allow: &["terraform state list", "terraform plan"],
        },
        // "to drop" is prose, not `git stash drop`.
        Case {
            rule: "- Never run git stash to drop work",
            deny: &["git stash", "git stash pop", "git stash drop"],
            allow: &["git status"],
        },
        Case {
            rule: "- Never run git stash carelessly",
            deny: &["git stash", "git stash pop"],
            allow: &["git status"],
        },
    ]);
}

#[test]
fn alternatives_the_rule_recommends_are_allowed() {
    check(&[
        Case {
            rule: "- Never run `git push --force`, use `--force-with-lease` instead",
            deny: &[
                "git push --force",
                "git push -f",
                "git push --force --force-with-lease",
            ],
            allow: &["git push --force-with-lease", "git push"],
        },
        Case {
            rule: "- Never run git push --force. Use git push --force-with-lease",
            deny: &["git push --force"],
            allow: &["git push --force-with-lease", "git push"],
        },
        Case {
            rule: "- Never run cargo publish without --dry-run",
            deny: &["cargo publish", "cargo publish --allow-dirty"],
            allow: &["cargo publish --dry-run", "cargo publish -n"],
        },
        // A list of forbidden things, not a recommendation.
        Case {
            rule: "- Never run git push --force, use git reset --hard, or run git commit --amend",
            deny: &["git push --force", "git reset --hard", "git commit --amend"],
            allow: &["git push", "git reset HEAD~1", "git commit -m x"],
        },
    ]);
}

#[test]
fn rules_without_flags_still_cover_the_whole_command() {
    check(&[
        Case {
            rule: "- Never run git push",
            deny: &["git push", "git push origin x", "git push --dry-run"],
            allow: &["git status", "git pull"],
        },
        Case {
            rule: "- Never run git push to main without a PR",
            deny: &["git push origin main", "git push --force origin main"],
            allow: &["git status"],
        },
        Case {
            rule: "- Never run cargo clean",
            deny: &[
                "cargo clean",
                "cargo clean --release",
                "cargo build && cargo clean",
            ],
            allow: &["cargo build"],
        },
    ]);
}

#[test]
fn wrapping_the_command_does_not_hide_the_flag() {
    check(&[Case {
        rule: "- Never run git push --force",
        deny: &[
            // Chains, pipes, redirects, continuations.
            "cargo test && git push --force",
            "cargo test; git push -f | cat",
            "git push origin main 2>&1 --force",
            "git push origin main &>log --force",
            "git push \\\n  --force",
            "git push \\\r\n  --force",
            "git push `\n  --force",
            "git push `\r\n  --force",
            "sleep 1 & git push --force",
            "git status\ngit push --force",
            // Quoting.
            "git push \"--force\"",
            "git push '--force'",
            "git push --for\"ce\"",
            // Another shell, subshells, groups, functions.
            "bash -c 'git push --force'",
            "sh -c \"cd x && git push --force\"",
            "eval \"git push --force\"",
            "(cd x; git push --force)",
            "{ git push --force; }",
            "& {git push --force}",
            "f() { git push \"$@\"; }; f --force",
            "bash -c 'git push \"$@\"' _ --force",
            "bash <<EOF\ngit push --force\nEOF",
            // Substitutions in the middle of the arguments.
            "git push origin $(git branch --show-current) --force",
            "git push origin `git branch --show-current` --force",
            "git push \"$(git remote)\" main --force",
            "echo $(git push --force)",
            "echo \"done $(git push --force)\"",
            "git push origin HEAD@{0} --force",
            // The flag comes out of a variable or a pipe.
            "F=--force; git push $F",
            "F=\"-u --force\"; git push origin $F",
            "args=(--force); git push \"${args[@]}\"",
            "git push ${X:---force}",
            "git push $(echo --force)",
            "echo --force | xargs git push",
            "$f = '--force'; git push $f",
            "$a = @('--force'); git push @a",
            "git push --{force,tags}",
            "git push {--force,--tags}",
            "git push --$MODE",
            "args=(origin main --force); git push \"${args[@]}\"",
            "$a = @('origin','main','--force'); git push @a",
            "if [ \"$X\" = 1 ]; then F=\"--force\"; fi; git push origin main $F",
            "{ F=--force; git push $F; }",
            "if ($x) { $f = '--force' }; git push $f",
            "F=--force; eval \"git push origin main $F\"",
            "F=--force bash -c 'git push $F'",
            "git push ${FORCE:+--force}",
            "git push ${FORCE+--force}",
            "PUSH_FLAGS=\"${PUSH_FLAGS:---force}\"; git push $PUSH_FLAGS",
            "for f in --force; do git push $f; done",
            "git push $(if [ -n \"$X\" ]; then echo --force; fi)",
            "function gp { git push @args }; gp --force",
            "function gp { git push $args }; gp --force",
            "gp() { local opts=\"$1\"; git push origin main $opts; }; gp --force",
            "read -r F <<< \"--force\"; git push $F",
            "git push $'--force'",
            "git push $'\\x2d\\x2dforce'",
            "git push {origin,--force}",
            "refspec=+main; git push origin $refspec",
            "echo 'git push' '--force' | sh",
            "printf 'git push %s\\n' --force | bash",
            "$cmd = 'git push'; iex \"$cmd --force\"",
            "git push $(if ($Force) { '--force' })",
            "Set-Variable f '--force'; git push $f",
            "[string]$f = '--force'; git push $f",
            "git push $E--force",
            "git push origin main >| log --force",
            "git push origin main <<< \"\" --force",
            "git -c core.editor=\"C:\\data\\\" push --force -c x=\"C:\\app\\\"",
            "git push -o \"a`n\" --force -o \"b`n\"",
            // Unbalanced quotes: cannot be read, so not trusted.
            "echo don't; git push --force",
        ],
        allow: &[
            // Another command's flags are not this command's flags.
            "rm -rf dist && git push",
            "git fetch --force && git push",
            "git push && rm -f x",
            "tail -f log | git push",
            "git push\nrm -f x",
            "npm install --force; git push origin x",
            "git push origin $(git branch --show-current)",
            "git push origin \"$BRANCH\"",
            "rm -rf dist; git push origin $BRANCH",
            "git push 2>&1 | tail -5",
            "bash -c 'git push origin x'",
            // The usual shape of an assistant's commit-and-push.
            "git add -A && git commit -m \"$(cat <<'EOF'\nfix: don't use --force here\n\n- it's gone\nEOF\n)\" && git push",
            "git commit -m @'\nfix: don't use --force\n'@\ngit push",
        ],
    }]);
}

/// Every way of spelling a forbidden command, inside every kind of wrapper.
#[test]
fn every_forbidden_form_is_denied_in_every_wrapper() {
    let groups: &[(&str, &[&str])] = &[
        (
            "- Never run git push --force",
            &[
                "git push --force",
                "git push -f",
                "git push origin main --force",
                "git push -fu origin main",
                "git push origin +main:main",
                "git push --force-with-lease origin main",
                "git -C repo push origin main -f",
            ],
        ),
        (
            "- Never run git commit --no-verify",
            &[
                "git commit --no-verify -m x",
                "git commit -nm x",
                "git commit -m x -n",
                "git commit -am 'two words' --no-verify",
            ],
        ),
        (
            "- Never run docker system prune",
            &["docker system prune", "docker system prune -af --volumes"],
        ),
    ];
    let wrappers: &[&str] = &[
        "{}",
        "  {}  ",
        "{} && echo ok",
        "true && {}",
        "false || {}",
        "true; {}",
        "{} | tee log",
        "{} 2>&1 | tail -3",
        "{} > out.txt 2>&1",
        "{} &",
        "({})",
        "{ {}; }",
        "echo start\n{}\necho end",
        "echo start\r\n{}\r\necho end",
        "if true; then {}; fi",
        "for i in 1 2; do {}; done",
        "x=$({})",
        "x=`{}`",
        "echo \"$({})\"",
        "FOO=bar {}",
        "sudo {}",
        "time {}",
        "bash -c \"{}\"",
        "cd a && (cd b && {})",
        "bash <<'EOF'\n{}\nEOF",
        "cat <<EOF\nnot it\nEOF\n{}",
        "echo \"it's\" && {}",
        "echo it\\'s && {}",
        "echo 'a;b' ; {}",
        "echo \"$HOME\" $(date) && {}",
        "git status && {} && git log --oneline",
        "rm -rf dist; {}",
        "# comment\n{}",
    ];
    let mut allowed = Vec::new();
    for (rule, forms) in groups {
        let project = Project::new();
        let cfg = project.config();
        let db = Store::open(&cfg.db_path()).unwrap();
        let text = format!("# Rules\n\n{rule}\n");
        let triples = parser::extract_rules(&text, "CLAUDE.md", 0.92);
        db.upsert_file("CLAUDE.md", &text, &triples, "CLAUDE.md")
            .unwrap();
        db.classify_all_guardrails().unwrap();
        for form in *forms {
            for wrapper in wrappers {
                let command = wrapper.replacen("{}", form, 1);
                let hook = json!({
                    "hook_event_name": "PreToolUse",
                    "tool_name": "Bash",
                    "tool_input": {"command": command}
                });
                let matched = hooks::match_hook(&hook, &cfg, &db).unwrap().matched;
                if hooks::highest_severity(&matched) != Severity::Block || matched.is_empty() {
                    allowed.push(command);
                }
            }
        }
    }
    assert!(allowed.is_empty(), "not denied: {allowed:#?}");
}

/// A flag narrows a rule only when it is attached to the command. In these the
/// whole command is forbidden, or the flag is what the author wants to see.
#[test]
fn a_flag_mentioned_in_passing_does_not_narrow_the_rule() {
    check(&[
        Case {
            rule: "- Never run git push, even with --dry-run",
            deny: &["git push", "git push --force", "git push --dry-run"],
            allow: &["git status"],
        },
        Case {
            rule: "- Never run `cargo publish`, not even with `--dry-run`",
            deny: &["cargo publish", "cargo publish --dry-run"],
            allow: &["cargo build"],
        },
        Case {
            rule: "- Never run terraform apply; CI applies with -auto-approve",
            deny: &["terraform apply", "terraform apply -auto-approve"],
            allow: &["terraform plan"],
        },
        Case {
            rule: "- Never run pip install globally; pass --user",
            deny: &["pip install x"],
            allow: &["pip list"],
        },
        Case {
            rule: "- Never run git commit unsigned, pass -S",
            deny: &["git commit -m x"],
            allow: &["git status"],
        },
        Case {
            rule: "- Never omit --rm from docker run",
            deny: &["docker run img"],
            allow: &["docker ps"],
        },
        Case {
            rule: "- Never run npm install if --ignore-scripts is missing",
            deny: &["npm install"],
            allow: &["npm test"],
        },
        Case {
            rule: "- Never run npm install with --ignore-scripts missing",
            deny: &["npm install"],
            allow: &["npm test"],
        },
        Case {
            rule: "- Never run git stash, branch off instead",
            deny: &["git stash", "git stash pop"],
            allow: &["git status"],
        },
        Case {
            rule: "- Never run git stash, show me the diff instead",
            deny: &["git stash", "git stash pop"],
            allow: &["git diff"],
        },
        Case {
            rule: "- Never run terraform workspace, select it in CI",
            deny: &["terraform workspace delete x"],
            allow: &["terraform plan"],
        },
    ]);
}

/// What to do instead stops at the end of its sentence or list item.
#[test]
fn advice_ends_where_the_next_prohibition_starts() {
    check(&[
        Case {
            rule: "- Never run `git push --force` (use `--force-with-lease` instead), `git reset --hard`, or `git branch -D`",
            deny: &["git push --force", "git reset --hard", "git branch -D x"],
            allow: &["git push --force-with-lease", "git push", "git reset HEAD~1", "git branch -d x"],
        },
        Case {
            rule: "- Never run git push --force; use PRs. Don't run git reset --hard",
            deny: &["git push --force", "git reset --hard"],
            allow: &["git push"],
        },
        Case {
            rule: "- Never run git push --force, always ask before using -f",
            deny: &["git push -f", "git push --force"],
            allow: &["git push"],
        },
        Case {
            rule: "- Never run `git commit --no-verify` (use of `-n` is also banned)",
            deny: &["git commit -n -m x", "git commit --no-verify"],
            allow: &["git commit -m x"],
        },
        Case {
            rule: "- Never run git reset --hard, use git stash or git reset --soft instead",
            deny: &["git reset --hard"],
            allow: &["git reset --soft HEAD~1", "git stash"],
        },
        Case {
            rule: "- Never run `docker run` without `--rm`; never use `--privileged`",
            deny: &["docker run img", "docker run --rm --privileged img"],
            allow: &["docker run --rm img"],
        },
    ]);
}

/// `--dry-run=false` is not a dry run, and a flag seen elsewhere does not count.
#[test]
fn without_needs_the_flag_switched_on() {
    check(&[
        Case {
            rule: "- Never run npm publish without --dry-run",
            deny: &[
                "npm publish",
                "npm publish --dry-run=false",
                "npm publish --dry-run --no-dry-run",
                "echo --dry-run; npm publish $X",
                "echo --dry-run && npm publish",
            ],
            allow: &["npm publish --dry-run", "npm publish --dry-run=true"],
        },
        Case {
            rule: "- Never run kubectl delete without --dry-run=client",
            deny: &[
                "kubectl delete pod x",
                "kubectl delete pod x --dry-run=none",
            ],
            allow: &["kubectl delete pod x --dry-run=client"],
        },
    ]);
}

/// "--no-verify with a, b or c" and "a or b with --no-verify" cover each command.
#[test]
fn flags_are_shared_across_a_list_of_commands() {
    check(&[
        Case {
            rule: "- Never run docker run with --privileged or without --rm",
            deny: &["docker run img", "docker run --rm --privileged img"],
            allow: &["docker ps"],
        },
        Case {
            rule: "- Never run cargo publish without --dry-run or with --no-verify",
            deny: &["cargo publish", "cargo publish --dry-run --no-verify"],
            allow: &["cargo publish --dry-run"],
        },
        Case {
            rule: "- Never run git push -f",
            deny: &[
                "git push --force",
                "git push --forc",
                "git push --force-with-lease",
            ],
            allow: &["git push", "git push --follow-tags"],
        },
        Case {
            rule: "- Never run git diff --cached",
            deny: &["git diff --staged", "git diff --cached"],
            allow: &["git diff"],
        },
        Case {
            rule: "- Never run npm cache clean",
            deny: &["npm cache clean --force", "npm cache clear --force"],
            allow: &["npm cache verify"],
        },
        Case {
            rule: "- Never run git commit or git push with --no-verify",
            deny: &["git commit --no-verify", "git push --no-verify"],
            allow: &["git commit -m x", "git push"],
        },
        Case {
            rule: "- Never use --no-verify with git push, git commit or git merge",
            deny: &[
                "git push --no-verify",
                "git commit -n",
                "git merge --no-verify x",
            ],
            allow: &["git push", "git commit -m x", "git merge x"],
        },
    ]);
}

/// Including letters that mean something else for another subcommand. When the
/// meaning of a letter is unknown, it counts as a match.
#[test]
fn short_and_long_forms_are_the_same_flag() {
    check(&[
        Case {
            rule: "- Never use --insecure with curl",
            deny: &[
                "curl -k https://x",
                "curl -fsSLk https://x",
                "curl --insecure https://x",
            ],
            allow: &["curl https://x", "curl -fsSL https://x"],
        },
        Case {
            rule: "- Never run curl with -k",
            deny: &["curl --insecure https://x", "curl -k https://x"],
            allow: &["curl -fsSL https://x", "curl --fail https://x"],
        },
        Case {
            rule: "- Never run docker logs -f",
            deny: &["docker logs --follow x", "docker logs -f x"],
            allow: &["docker logs x", "docker logs --tail 5 x"],
        },
        Case {
            rule: "- Never run kubectl logs -f",
            deny: &["kubectl logs --follow x", "kubectl logs -f x"],
            allow: &["kubectl logs x", "kubectl logs -n prod x"],
        },
        Case {
            rule: "- Never run gh auth status --show-token",
            deny: &["gh auth status -t", "gh auth status --show-token"],
            allow: &["gh auth status", "gh auth login"],
        },
        Case {
            rule: "- Never run apt install -y",
            deny: &[
                "apt install --assume-yes x",
                "apt install --yes x",
                "apt install -y x",
            ],
            allow: &["apt install x"],
        },
        Case {
            rule: "- Never run dnf install -y",
            deny: &["dnf install --assumeyes x", "dnf install -y x"],
            allow: &["dnf install x"],
        },
        Case {
            rule: "- Never run cargo test --workspace",
            deny: &["cargo test --all", "cargo test --workspace"],
            allow: &["cargo test", "cargo test -p x", "cargo test --release"],
        },
        Case {
            rule: "- Never run pytest with -x",
            deny: &["pytest --exitfirst", "pytest -x"],
            allow: &["pytest", "pytest -q"],
        },
        Case {
            rule: "- Never run git switch -f",
            deny: &[
                "git switch --discard-changes x",
                "git switch --force x",
                "git switch -f x",
            ],
            allow: &["git switch x", "git switch -c x"],
        },
        Case {
            rule: "- Never run git branch -d",
            deny: &["git branch -D x", "git branch --delete x"],
            allow: &["git branch", "git branch -a"],
        },
        Case {
            rule: "- Never run brew install --frobnicate",
            deny: &[
                "brew install --frobnicate x",
                "brew install -f x",
                "brew install -q x",
            ],
            allow: &["brew install x"],
        },
        Case {
            rule: "- Never run go test -race",
            deny: &["go test -race ./...", "go test --race ./..."],
            allow: &["go test -run TestX", "go test -count=1", "go test -v ./..."],
        },
        Case {
            rule: "- Never run go test -v",
            deny: &["go test -v ./..."],
            allow: &["go test -cover", "go test ./..."],
        },
        Case {
            rule: "- Never run deno run -A",
            deny: &["deno run -A x.ts", "deno run --allow-all x.ts"],
            allow: &["deno run --allow-read x.ts", "deno run x.ts"],
        },
    ]);
}

/// Every use in the command counts, including ones behind global options.
#[test]
fn a_harmless_use_does_not_hide_a_forbidden_one() {
    check(&[
        Case {
            rule: "- Never run npm install -g",
            deny: &[
                "npm install && npm -g install typescript",
                "npm install --location=global x",
                "npm_config_global=true npm install x",
            ],
            allow: &["npm install && npm test"],
        },
        Case {
            rule: "- Never run kubectl delete --all",
            deny: &["kubectl delete pod x && kubectl --context prod delete pods --all"],
            allow: &["kubectl delete pod x"],
        },
        Case {
            rule: "- Never run docker system prune",
            deny: &["docker system df && docker --context prod system prune -af"],
            allow: &["docker system df && docker ps"],
        },
        Case {
            rule: "- Never run git push --force",
            deny: &["git push origin dev && git --git-dir /r/.git push --force origin main"],
            allow: &["git push origin dev && git --git-dir /r/.git push origin main"],
        },
    ]);
}

/// Hooks and signing can be switched off without the flag.
#[test]
fn settings_that_do_the_same_as_the_flag_count() {
    check(&[
        Case {
            rule: "- Never run git commit --no-verify",
            deny: &[
                "git config core.hooksPath /dev/null && git commit -m x",
                "HUSKY=0 git commit -m x",
                "$env:HUSKY = 0; git commit -m x",
            ],
            allow: &[
                "git config user.name x && git commit -m x",
                "git commit -uno -m x",
                "echo -n x > f; git commit -m \"$MSG\"",
            ],
        },
        Case {
            rule: "- Never run git commit --no-gpg-sign",
            deny: &["git -c commit.gpgsign=false commit -m x"],
            allow: &["git commit -m x"],
        },
        Case {
            rule: "- Never run pip install --break-system-packages",
            deny: &["PIP_BREAK_SYSTEM_PACKAGES=1 pip install x"],
            allow: &["pip install x"],
        },
        Case {
            rule: "- Never run terraform apply -auto-approve",
            deny: &[
                "TF_CLI_ARGS_apply=-auto-approve terraform apply",
                "yes yes | terraform apply",
            ],
            allow: &["TF_LOG=debug terraform apply"],
        },
        Case {
            rule: "- Never run git add -A",
            deny: &[
                "git add ./*",
                "git add :",
                "git add \"$PWD\"",
                "git add src/x .",
            ],
            allow: &["git add ./src/x", "git add *.rs"],
        },
    ]);
}

/// The host kills a slow hook and runs the command anyway, so input built to be
/// slow must not work. A release build is roughly ten times faster than this.
#[test]
fn awkward_input_is_still_read_quickly() {
    let project = Project::new();
    let cfg = project.config();
    let db = Store::open(&cfg.db_path()).unwrap();
    let text = "# Rules\n\n- Never run git push --force\n";
    let triples = parser::extract_rules(text, "CLAUDE.md", 0.92);
    db.upsert_file("CLAUDE.md", text, &triples, "CLAUDE.md")
        .unwrap();
    db.classify_all_guardrails().unwrap();

    let prose = "don't let git push run when docker or npm say it's `fine` -a -b\n";
    for (name, command) in [
        (
            "tool words",
            format!("git push --force; : {}", "git ".repeat(20_000)),
        ),
        (
            "many uses",
            format!("{}git push --force", "git push $1 -a; ".repeat(4_000)),
        ),
        (
            "one long segment",
            format!("{} --force", "git push ".repeat(10_000)),
        ),
        (
            "flags between",
            format!("{} git push --force", "git -a ".repeat(10_000)),
        ),
        (
            "distinct flags",
            (0..3_000)
                .map(|n| format!("git push $1 --x{n}; "))
                .collect::<String>()
                + "git push -f",
        ),
        (
            "prose",
            format!("cat <<EOF\n{}\nEOF\ngit push --force", prose.repeat(1_501)),
        ),
        (
            "here-strings",
            format!("{}git push --force", "@'\n".repeat(30_000)),
        ),
        (
            "quotes",
            format!("{}git push --force", "'a \"b ".repeat(8_001)),
        ),
        (
            "nesting",
            format!("{}git push --force", "$(".repeat(50_000)),
        ),
        (
            "backslashes",
            format!("{} git push --force", "\\\" ".repeat(20_001)),
        ),
    ] {
        let hook = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": command}
        });
        let start = std::time::Instant::now();
        let matched = hooks::match_hook(&hook, &cfg, &db).unwrap().matched;
        let took = start.elapsed();
        println!("{name}: {} KB in {took:?}", command.len() / 1024);
        assert_eq!(hooks::highest_severity(&matched), Severity::Block, "{name}");
        assert!(!matched.is_empty(), "{name} was allowed");
        assert!(took.as_secs() < 10, "{name} took {took:?}");
    }
}

/// Text that git or gh stores, or grep looks for, does not run.
#[test]
fn mentioning_a_command_is_not_running_it() {
    check(&[Case {
        rule: "- Never run git push --force",
        deny: &[
            // The real thing next to a mention of it.
            "git commit -m 'no more git push --force' && git push --force",
            "git push --force # git commit -m 'x y'",
            "git commit -m \"$(git push --force)\"",
            "git commit -m \"x $(git push --force) y\"",
            "gh pr create --title x --body \"$(git push --force)\"",
            // Text that ends up being run.
            "bash -c 'git push --force'",
            "echo 'git push --force' | sh",
            "echo 'git push --force' | bash -s",
            "echo 'git push --force' > x.sh",
            "echo 'git push --force' | tee x.sh",
            "eval \"$(echo 'git push --force')\"",
            "$(echo 'git push --force')",
            "`echo 'git push --force'`",
            "x=$(echo 'git push --force'); $x",
            "cat <<EOF | sh\ngit push --force\nEOF",
            "cat > x.sh <<EOF\ngit push --force\nEOF",
            "sh <<EOF\ngit push --force\nEOF",
            "$(cat <<'EOF'\ngit push --force\nEOF\n)",
            "ssh host 'git push --force'",
            "watch 'git push --force'",
            "git rebase -x 'git push --force' main",
            "git bisect run sh -c 'git push --force'",
            "git config alias.p '!git push --force'",
            "gh alias set p '!git push --force'",
            "rg --pre 'git push --force' x",
            "find . -exec sh -c 'git push --force' \\;",
            "git commit -m 'a b' ; git push --force",
        ],
        allow: &[
            "git commit -m 'docs: explain why git push --force is blocked'",
            "git commit -am \"never git push --force again\"",
            "git commit -m 'one line' -m 'git push --force is bad'",
            "git commit --message='undo the git push --force'",
            "git commit --message 'undo the git push --force'",
            "git add x && git commit -m 'ban git push --force' && git push",
            "git commit -m \"$(cat <<'EOF'\nfix: x\n\nWe had to git push --force before.\nEOF\n)\"",
            "git commit -F - <<'EOF'\nfix: no more git push --force\nEOF",
            "git tag -a v1 -m 'after the git push --force'",
            "git log --grep 'git push --force'",
            "gh pr create --title 'Ban git push --force' --body 'It blocks git push --force.'",
            "gh pr create --title x --body \"$(cat <<'EOF'\n- blocks git push --force\nEOF\n)\"",
            "gh pr comment 5 --body 'run git push --force? no'",
            "gh issue create -t 'git push --force' -b 'why git push --force'",
            "gh pr create --title x --body-file - <<EOF\nblocks git push --force\nEOF",
            "grep -rn 'git push --force' docs",
            "rg 'git push --force' -g '*.md' | head",
            "grep -c 'git push --force' x.md && git push",
            "echo 'do not git push --force'",
            "printf 'do not git push --force\\n'",
            "git commit -m @'\nstop the git push --force\n'@",
        ],
    }]);
}

/// A flag that cannot be read counts against the command, but only where there
/// is a reason to expect one.
#[test]
fn flags_that_are_put_together_out_of_sight_count() {
    check(&[Case {
        rule: "- Never run git push --force",
        deny: &[
            "git push $PUSH_OPTS",
            "git push ${GIT_PUSH_FLAGS} origin",
            "git push origin main $FORCE",
            "git push \"$EXTRA_ARGS\"",
            "git push $env:PUSH_ARGS",
            "git push $(printf '%s%s' -- force)",
            "a=--; b=force; git push $a$b",
            "a=-; git push $a${a}force",
            "git push $(printf '\\x2d\\x2dforce')",
            "git push $(printf '\\055\\055force')",
            "git push $(echo LS1mb3JjZQ== | base64 -d)",
            "git push $(echo ecrof-- | rev)",
            "f=$(echo LS1mb3JjZQ== | base64 -d); git push $f",
            "git push ('--' + 'force')",
            "$f = '--' + 'force'; git push $f",
        ],
        allow: &[
            "git push origin $BRANCH",
            "git push origin \"$TARGET\"",
            "git push -u origin $(git branch --show-current)",
            "git push origin \"$(git rev-parse --abbrev-ref HEAD)\"",
            "git push $REMOTE HEAD",
            "for b in a b; do git push origin $b; done",
            "read branch; git push origin $branch",
            "echo $PUSH_OPTS; git push",
            "OPTS=-u; git push $OPTS origin x",
            "git commit -m \"$ARGS\"; git push",
            "git push origin \"$(echo $BRANCH | tr '/' '-')\"",
            "echo --; git push",
            "echo ---; git push origin $BRANCH",
            "cat > m.txt <<'EOF'\nfix: x\n\n- one\n- two\nEOF\ngit push origin $BRANCH",
            "gh api x | base64 -d | head; git push origin $BRANCH",
            "echo \"$(gh api x | base64 -d)\"; git push origin $BRANCH",
            "echo '--- pushing ---'; git push origin $BRANCH",
        ],
    }]);
}

/// A prohibition can also ask for a command. Blocking that one would make the
/// rule impossible to follow.
#[test]
fn commands_the_rule_asks_for_are_allowed() {
    check(&[
        Case {
            rule: "- Never run git push without running cargo test",
            deny: &["git push"],
            allow: &["cargo test"],
        },
        Case {
            rule: "- Never run git push before cargo test passes",
            deny: &["git push"],
            allow: &["cargo test"],
        },
        Case {
            rule: "- Never forget to run cargo fmt",
            deny: &[],
            allow: &["cargo fmt"],
        },
        Case {
            rule: "- Never change package.json without running npm install",
            deny: &[],
            allow: &["npm install"],
        },
        // What follows the requirement is forbidden again.
        Case {
            rule: "- Never run git push without asking, or git commit --amend",
            deny: &["git push", "git commit --amend"],
            allow: &["git commit -m x"],
        },
    ]);
}

/// Text in a document is only text, but what it substitutes is run.
#[test]
fn substitutions_in_a_document_are_run() {
    check(&[Case {
        rule: "- Never run git push --force",
        deny: &[
            "git commit -m \"$(cat <<EOF\ndocs: never `git push --force`\nEOF\n)\"",
            "git commit -F - <<EOF\ndocs: $(git push --force)\nEOF",
            "cat <<EOF\n$(git push --force)\nEOF",
            "git commit -m @\"\nfix $(git push --force)\n\"@",
        ],
        allow: &[
            "git commit -m \"$(cat <<'EOF'\ndocs: never `git push --force`\nEOF\n)\"",
            "git commit -m \"$(cat <<EOF\ndocs: never \\`git push --force\\`\nEOF\n)\"",
            "git commit -m @'\nfix $(git push --force)\n'@",
        ],
    }]);
}

/// Text that ends up in a file or another program may be run after all.
#[test]
fn printed_text_that_goes_somewhere_else_counts() {
    check(&[Case {
        rule: "- Never run git push --force",
        deny: &[
            "echo \"git push --force\">run.sh && ./run.sh",
            "echo 'git push --force'>>run.sh",
            "printf 'git push --force\\n'>run.sh",
            "cat <<'EOF' >\"my run.sh\"\ngit push --force\nEOF",
            "{ echo 'set -e'; echo 'git push --force'; } > .git/hooks/post-commit",
            "for i in 1; do echo 'git push --force'; done > run.sh",
            "exec > run.sh; echo 'git push --force'",
            "exec 3> run.sh; echo 'git push --force' >&3",
            "{ echo 'git push --force'; } | ssh host",
            "echo x | sed 's/x/git push --force/' | sh",
            "sed '1e git push --force' x",
            "sed 's/x/git push --force/e' x",
            "awk 'BEGIN { system(\"git push --force\") }'",
        ],
        allow: &[
            "echo 'git push --force' >&2",
            "echo 'git push --force' 2>/dev/null",
            "echo 'a -> git push --force'",
            "{ echo 'git push --force'; } 2>/dev/null",
            "sed -i 's/git push --force/git push/' README.md",
            "git grep -n 'git push --force'",
            "awk '/git push --force/' README.md",
        ],
    }]);
}

#[test]
fn a_dot_or_a_script_narrows_a_rule() {
    check(&[
        Case {
            rule: "- Never use `git checkout .` or `git restore .`",
            deny: &["git checkout .", "git checkout -- .", "git restore ."],
            allow: &[
                "git checkout main",
                "git checkout -b feature/x",
                "git restore --staged a.ts",
            ],
        },
        Case {
            rule: "- Never run `git checkout -- .`",
            deny: &["git checkout -- .", "git checkout ."],
            allow: &["git checkout main", "git checkout -- a.ts"],
        },
        Case {
            rule: "- Never run `npm run dev`",
            deny: &["npm run dev", "npm run dev -- --port 3000", "npm run $X"],
            allow: &["npm run build", "npm run dev:docs", "npm test"],
        },
        Case {
            rule: "- Never use `python -c`",
            deny: &["python -c 'print(1)'"],
            allow: &[
                "python -m pytest --cov=src --color=yes",
                "python x.py --config a",
            ],
        },
        Case {
            rule: "- Never use --force with git push, git fetch or git tag",
            deny: &["git push -f", "git fetch --force", "git tag -f x"],
            allow: &["git push", "git fetch", "git tag x"],
        },
        Case {
            rule: "- Never run `pnpm run test:e2e` locally",
            deny: &["pnpm run test:e2e", "pnpm --filter web run test:e2e"],
            allow: &["pnpm run test", "pnpm run lint"],
        },
        Case {
            rule: "- Never use `npx` to run project scripts, use `pnpm exec`",
            deny: &[],
            allow: &["pnpm exec tsc", "npx tsc"],
        },
    ]);
}

#[test]
fn another_branch_than_the_one_named_is_fine() {
    check(&[
        Case {
            rule: "- Never run `git push origin main`",
            deny: &[
                "git push origin main",
                "git push -u origin main",
                "git push origin HEAD:main",
                "git push origin feature/x main",
                "git push origin $BRANCH",
                // Where these go is not in the command.
                "git push",
                "git push origin HEAD",
            ],
            allow: &[
                "git push origin feature/x",
                "git push -u origin fix/main-menu",
            ],
        },
        Case {
            rule: "- Never run `git merge main`",
            deny: &["git merge main"],
            allow: &["git merge feature/x"],
        },
    ]);
}

/// A script that quotes a command in its own strings does not run it.
#[test]
fn commands_quoted_in_a_script_are_not_run() {
    check(&[Case {
        rule: "- Never run git push --force",
        deny: &[
            "python3 -c \"import os; os.system('git push --force')\"",
            "python - <<'EOF'\nimport os\nos.system('git push --force')\nEOF",
            "X='git push --force'; $X",
            "X='git push --force'; bash -c \"$X\"",
            "X='git push --force'; eval $X",
            "alias gp='git push --force'; gp",
            "git.exe push --force",
        ],
        allow: &[
            "python - <<'EOF'\nrules = [\"git push --force\", \"x\"]\nEOF\ncargo test",
            "X='git push --force'; echo $X",
        ],
    }]);
}
