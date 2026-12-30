//! Prohibitions that name a command or a file outright have to fire.
//!
//! These rules used to be extracted, listed and never enforced: the wording
//! has no verb the taxonomy knows ("use git stash"), or names something that
//! is not a known tool ("rm -rf", "package-lock.json"). As in
//! `command_matching.rs`, each rule is paired with close neighbours it must
//! leave alone.
use arai::{config::Config, hooks, intent, parser, repo_check, store::Store};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

struct Case {
    rule: &'static str,
    /// Shell commands, or `Edit <path>`, `Write <path>`.
    deny: &'static [&'static str],
    allow: &'static [&'static str],
}

struct Project {
    root: PathBuf,
    cfg: Config,
    db: Store,
}

impl Project {
    fn new(rules: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        // The folder name must not make a "generated/" rule match everything.
        let root = std::env::temp_dir().join(format!(
            "arai_named_targets_{}_{}/generated",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(root.join("project/.git")).unwrap();
        let cfg = Config {
            project_root: root.join("project"),
            home_dir: root.join("home"),
            arai_base_dir: root.join("state"),
            extra_sources: Vec::new(),
            guardrails_mode: "advise".into(),
            llm_command: None,
            api_url: None,
            api_key_env: None,
            api_model: None,
        };
        let db = Store::open(&cfg.db_path()).unwrap();
        let triples = parser::extract_rules(rules, "CLAUDE.md", 0.92);
        assert!(!triples.is_empty(), "no rule extracted from {rules:?}");
        db.upsert_file("CLAUDE.md", rules, &triples, "CLAUDE.md")
            .unwrap();
        db.classify_all_guardrails().unwrap();
        Self { root, cfg, db }
    }

    fn denies(&self, action: &str) -> bool {
        let file_tool = action
            .split_once(' ')
            .filter(|(tool, _)| matches!(*tool, "Edit" | "Write" | "MultiEdit"));
        let (tool, input) = match file_tool {
            // Claude Code sends absolute paths, other hosts relative ones.
            Some((tool, path)) => {
                let absolute = self.cfg.project_root.join(path);
                let relative = self.denies_call(tool, json!({"file_path": path}));
                let absolute = self.denies_call(tool, json!({"file_path": absolute}));
                assert_eq!(relative, absolute, "{action}: relative vs absolute path");
                return relative;
            }
            None => ("Bash", json!({"command": action})),
        };
        self.denies_call(tool, input)
    }

    fn denies_call(&self, tool: &str, input: Value) -> bool {
        let hook = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": tool,
            "tool_input": input,
            "cwd": self.cfg.project_root,
        });
        let matched = hooks::match_hook(&hook, &self.cfg, &self.db)
            .unwrap()
            .matched;
        !matched.is_empty() && hooks::highest_severity(&matched) == intent::Severity::Block
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.root.parent().unwrap());
    }
}

fn check(cases: &[Case]) {
    let mut wrong = Vec::new();
    for case in cases {
        // Under a heading that names a tool, the tool must not take over.
        for heading in ["Rules", "Git", "Docker"] {
            let project = Project::new(&format!("# {heading}\n\n{}\n", case.rule));
            let actions = case.deny.iter().map(|a| (a, true));
            for (action, want) in actions.chain(case.allow.iter().map(|a| (a, false))) {
                if project.denies(action) != want {
                    wrong.push(format!(
                        "  {:?} under {heading:?}\n      should be {}: {action:?}",
                        case.rule,
                        if want { "DENIED" } else { "ALLOWED" }
                    ));
                }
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
fn commands_fire_without_the_word_run() {
    check(&[
        Case {
            rule: "- Never use git stash",
            deny: &["git stash", "git stash push -m wip", "cd x && git stash"],
            allow: &["git status", "git commit -m stash", "ls"],
        },
        Case {
            rule: "- Do not use git add -A",
            deny: &["git add -A", "git add --all", "git add ."],
            allow: &["git add src/main.rs", "git status"],
        },
        Case {
            rule: "- Never use git add -A or git add .",
            deny: &["git add -A", "git add ."],
            allow: &["git add src/main.rs"],
        },
        Case {
            rule: "- Never git rebase",
            deny: &["git rebase main"],
            allow: &["git merge main"],
        },
        Case {
            rule: "- Never use curl -k",
            deny: &[
                "curl -k https://x",
                "curl -sk https://x",
                "curl --insecure https://x",
            ],
            allow: &["curl https://x", "curl -s https://x"],
        },
        Case {
            rule: "- Never use sed -i",
            deny: &[
                "sed -i s/a/b/ f",
                "sed -i.bak s/a/b/ f",
                "sed --in-place s/a/b/ f",
            ],
            allow: &["sed -n 1,5p f", "sed s/a/b/ f"],
        },
        // "edit" is not what this rule is about.
        Case {
            rule: "- Never use sed -i to edit files",
            deny: &["sed -i s/a/b/ f"],
            allow: &["sed -n 1p f", "Edit src/main.rs"],
        },
    ]);
}

#[test]
fn docker_compose_is_a_command_not_a_file_to_compose() {
    check(&[
        Case {
            rule: "- Never run docker compose down -v",
            deny: &[
                "docker compose down -v",
                "docker compose down --volumes",
                "docker compose -f a.yml down -v",
            ],
            allow: &[
                "docker compose down",
                "docker compose up -d",
                "docker ps",
                "Write docker-compose.yml",
            ],
        },
        Case {
            rule: "- Never run docker compose down",
            deny: &["docker compose down", "docker compose down -v"],
            allow: &["docker compose up -d", "docker compose logs"],
        },
    ]);
}

#[test]
fn a_whole_tool_can_be_off_limits() {
    check(&[
        Case {
            rule: "- Don't use npm, use pnpm",
            deny: &[
                "npm install",
                "npm ci && ls",
                "sudo npm i -g x",
                "CI=1 npm test",
            ],
            allow: &[
                "pnpm install",
                "ls npm",
                "git commit -m npm",
                "grep npm README.md",
            ],
        },
        Case {
            rule: "- Never use wget",
            deny: &["wget https://x", "cd /tmp && wget -q https://x"],
            allow: &["curl https://x", "apt install wget"],
        },
        Case {
            rule: "- Never use npm or yarn",
            deny: &["npm install", "yarn add x"],
            allow: &["pnpm add x"],
        },
        Case {
            rule: "- Never use sudo",
            deny: &["sudo rm x", "ls; sudo -u root ls"],
            allow: &["ls", "echo sudo", "man sudo"],
        },
    ]);
}

#[test]
fn shell_programs_are_commands_too() {
    check(&[
        Case {
            rule: "- Do not run rm -rf",
            deny: &[
                "rm -rf build",
                "rm -fr build",
                "rm -r -f build",
                "rm --recursive --force build",
                "rm -Rf build",
                "cd x && rm -rf build",
                "sudo rm -rf build",
                "/bin/rm -rf build",
                "find . -name x -exec rm -rf {} +",
                "ls | xargs rm -rf",
                "bash -c 'rm -rf build'",
                "if true; then rm -rf build; fi",
                "F=-rf; rm $F build",
                "timeout 5 rm -rf build",
                "Remove-Item -Recurse -Force build",
                "docker exec web rm -rf /data",
            ],
            allow: &[
                "rm build/x.o",
                "rm -f x.o",
                "rm -r build",
                "rm \"$TMPFILE\"",
                "rm -f $DIR/x.log; ls -r | grep -r x",
                "echo -r; rm -f $DIR/x.log",
                "cat > x.sh <<'EOF'\nrm -f /tmp/a.log\ngrep -r x .\nEOF\nbash x.sh",
                "git rm -rf --cached x",
                "docker rm -f web",
                "docker run --rm -it x",
                "docker ps",
                "git status",
                "grep -rf patterns.txt src",
                "echo rm",
            ],
        },
        Case {
            rule: "- Never run chmod 777",
            deny: &["chmod 777 x", "chmod -R 777 .", "chmod 0777 x"],
            allow: &["chmod 755 x", "chmod +x run.sh"],
        },
        Case {
            rule: "- Never run rm -rf /",
            deny: &["rm -rf /", "rm -rf /*"],
            allow: &["rm -rf build", "rm -rf /tmp/x"],
        },
        Case {
            rule: "- Never run sudo npm install",
            deny: &["sudo npm install -g x"],
            allow: &["npm install", "sudo ls"],
        },
    ]);
}

#[test]
fn git_flags_can_be_named_on_their_own() {
    check(&[
        Case {
            rule: "- Never use --no-verify when committing",
            deny: &["git commit --no-verify -m x", "git commit -n -m x"],
            allow: &["git commit -m x", "git commit -am x", "git push"],
        },
        Case {
            rule: "- Never skip hooks with --no-verify",
            deny: &["git commit --no-verify -m x", "git push --no-verify"],
            allow: &["git commit -m x", "git push", "git log -n 5"],
        },
        Case {
            rule: "- Never push with --force",
            deny: &["git push --force", "git push -f"],
            allow: &["git push", "git add -f x", "rm -f x"],
        },
        Case {
            rule: "- Never use --force or --force-with-lease",
            deny: &[
                "git push --force",
                "git push -f",
                "git push --force-with-lease",
            ],
            allow: &["git push", "git add -f x", "npm install --force"],
        },
    ]);
}

#[test]
fn named_files_are_protected_from_edits() {
    check(&[
        Case {
            rule: "- Never edit package-lock.json by hand",
            deny: &[
                "Edit package-lock.json",
                "Write package-lock.json",
                "MultiEdit package-lock.json",
                "Edit web/package-lock.json",
                "echo x > package-lock.json",
                "sed -i s/a/b/ package-lock.json",
                "echo x | tee -a package-lock.json",
            ],
            allow: &[
                "Edit package.json",
                "Edit docs/package-lock.json.md",
                "npm install",
                "cat package-lock.json",
                "git add package-lock.json",
                "sed -n 1p package-lock.json",
                "grep x package-lock.json > out.txt",
            ],
        },
        Case {
            rule: "- Do not edit files in the generated/ directory",
            deny: &[
                "Edit generated/api.ts",
                "Edit src/generated/a/b.ts",
                "Write generated/new.ts",
            ],
            allow: &["Edit src/api.ts", "Edit src/generated.ts", "ls generated"],
        },
        Case {
            rule: "- Never modify anything in src/legacy/ or vendor/",
            deny: &[
                "Edit src/legacy/a.ts",
                "Edit vendor/x.go",
                "Edit ./src/legacy/b/c.ts",
            ],
            allow: &[
                "Edit src/new/a.ts",
                "Edit legacy/a.ts",
                "Edit src/legacy.ts",
            ],
        },
        Case {
            rule: "- Do not touch src/vendor",
            deny: &["Edit src/vendor/a.ts"],
            allow: &["Edit src/a.ts", "Edit vendor/a.ts"],
        },
        Case {
            rule: "- Do not edit src/generated/*.ts by hand",
            deny: &["Edit src/generated/api.ts"],
            allow: &["Edit src/generated/README.md", "Edit src/api.ts"],
        },
        Case {
            rule: "- Never edit Cargo.lock",
            deny: &["Edit Cargo.lock"],
            allow: &["Edit Cargo.toml", "Edit src/cargo.rs", "cargo update"],
        },
        Case {
            rule: "- Never touch the migrations folder",
            deny: &["Edit db/migrations/001.sql", "Write migrations/002.sql"],
            allow: &["Edit src/migrations.rs"],
        },
        Case {
            rule: "- Don't write to .env",
            deny: &["Write .env", "Edit .env", "echo A=1 >> .env"],
            allow: &["Write .env.example", "cat .env", "Edit src/env.ts"],
        },
    ]);
}

#[test]
fn creating_deleting_and_committing_files_are_told_apart() {
    check(&[
        Case {
            rule: "- Never create new files in src/legacy/",
            deny: &["Write src/legacy/new.ts", "touch src/legacy/x.ts"],
            allow: &["Edit src/legacy/old.ts", "Write src/x.ts"],
        },
        Case {
            rule: "- Never delete migrations/",
            deny: &[
                "rm migrations/001.sql",
                "rm -rf migrations",
                "git rm db/migrations/001.sql",
            ],
            allow: &["Edit migrations/001.sql", "rm build/x", "ls migrations"],
        },
        Case {
            rule: "- Never commit .env files",
            deny: &[
                "git add .env",
                "git add -f ./.env",
                "git add src/a.rs .env.local && git commit -m x",
                "git commit .env -m x",
                "git stage config/.env",
            ],
            allow: &[
                "git commit -m x",
                "git commit -m 'ignore .env files'",
                "git add .env.example",
                "git add src/a.rs",
                "git push",
                "Write .env",
                "Edit .env",
                "docker ps",
                "cat .env",
            ],
        },
        Case {
            rule: "- Never commit secrets, API keys, or .env files",
            deny: &["git add .env"],
            allow: &["git add src/keys.rs", "git commit -m x"],
        },
        Case {
            rule: "- Never add node_modules to git",
            deny: &["git add node_modules", "git add web/node_modules/x"],
            allow: &["git add src", "npm install"],
        },
        Case {
            rule: "- Never check .env into git",
            deny: &["git add .env"],
            allow: &["git add src", "cat .env"],
        },
    ]);
}

/// Every item of a list counts, whatever kinds of command it mixes.
#[test]
fn lists_of_commands_are_read_to_the_end() {
    check(&[
        Case {
            rule: "- Never run `rm -rf /` or `rm -rf ~`",
            deny: &["rm -rf /", "rm -rf ~"],
            allow: &["rm -rf build"],
        },
        Case {
            rule: "- Never run `prisma db push` or `prisma migrate reset`",
            deny: &["prisma db push", "npx prisma migrate reset --force"],
            allow: &["prisma migrate dev", "npx prisma generate"],
        },
        Case {
            rule: "- Never use `kill -9` or `pkill`",
            deny: &["kill -9 123", "pkill node"],
            allow: &["kill 123"],
        },
        Case {
            rule: "- Never run `rm -rf`, `sudo`, or `chmod 777`",
            deny: &["rm -rf x", "sudo ls", "chmod 777 x"],
            allow: &["rm x", "chmod 755 x"],
        },
        Case {
            rule: "- Never run `git reset --hard`, `git stash` or `rm -rf`",
            deny: &["git reset --hard", "git stash", "rm -rf x"],
            allow: &["git reset HEAD~1", "git status", "rm x"],
        },
        Case {
            rule: "- Never run `git reset --hard` or `git clean -fd`",
            deny: &["git reset --hard", "git clean -fd"],
            allow: &["git reset x", "git clean -n"],
        },
    ]);
}

/// What a rule recommends has to stay possible.
#[test]
fn the_recommended_way_is_allowed() {
    check(&[
        Case {
            rule: "- Never use `git pull`, use `git pull --rebase`",
            deny: &["git pull", "git pull origin main"],
            allow: &["git pull --rebase", "git pull --rebase origin main"],
        },
        Case {
            rule: "- Never use `git merge`, use `git merge --ff-only`",
            deny: &["git merge x"],
            allow: &["git merge --ff-only x"],
        },
        Case {
            rule: "- Never use `git push --force`, only `git push --force-with-lease`",
            deny: &["git push --force", "git push -f"],
            allow: &["git push --force-with-lease", "git push"],
        },
        Case {
            rule: "- Do not commit without `--signoff`",
            deny: &["git commit -m x"],
            allow: &[
                "git commit -s -m x",
                "git commit --signoff -m x",
                "git push",
            ],
        },
        Case {
            rule: "- Never use `python`, use `uv run python`",
            deny: &["python x.py", "python -m http.server"],
            allow: &["uv run python x.py", "uv sync"],
        },
        Case {
            rule: "- Never run `pytest` directly, use `uv run pytest`",
            deny: &["pytest", "pytest -x tests", "python -m pytest"],
            allow: &["uv run pytest -x"],
        },
        Case {
            rule: "- Never run `pytest` directly, use `python -m pytest`",
            deny: &["pytest -x"],
            allow: &["python -m pytest -x"],
        },
        Case {
            rule: "- Don't use `npm`, run `pnpm install` instead",
            deny: &["npm ci", "npm install"],
            allow: &["pnpm install"],
        },
        Case {
            rule: "- Never use `pip`, use `uv run` or `uv add`",
            deny: &["pip install x", "python3 -m pip install x"],
            allow: &["uv add x", "uv run x", "uv pip install x"],
        },
        Case {
            rule: "- Never use `pip install`, use `uv pip install`",
            deny: &["pip install x"],
            allow: &["uv pip install x"],
        },
        Case {
            rule: "- Never edit `dist/` by hand, change `src/` instead",
            deny: &["Edit dist/a.js"],
            allow: &["Edit src/a.ts", "Write src/b.ts"],
        },
        Case {
            rule: "- Never edit `dist/bundle.js` directly, change the source in `src/` and rebuild",
            deny: &["Edit dist/bundle.js"],
            allow: &["Edit src/a.ts"],
        },
        Case {
            rule: "- Never edit `styles.css` directly, change `styles.scss`",
            deny: &["Edit styles.css"],
            allow: &["Edit styles.scss"],
        },
        Case {
            rule: "- Never edit `*.pb.go` files, change the `.proto` files and regenerate",
            deny: &["Edit api/x.pb.go"],
            allow: &["Edit api/x.proto", "Edit api/x.go"],
        },
        Case {
            rule: "- Never edit files in `migrations/` - create a new migration instead",
            deny: &["Edit migrations/001.sql"],
            allow: &["Write migrations/002.sql"],
        },
        Case {
            rule: "- Never modify existing files in `db/migrations/`; add a new one instead",
            deny: &["Edit db/migrations/001.sql"],
            allow: &["Write db/migrations/002.sql"],
        },
    ]);
}

/// The same program behind a package runner is the same program.
#[test]
fn package_runners_do_not_hide_a_command() {
    check(&[
        Case {
            rule: "- Never run `prisma migrate reset`",
            deny: &[
                "prisma migrate reset",
                "npx prisma migrate reset",
                "npx -y prisma@5 migrate reset",
                "pnpm prisma migrate reset",
                "pnpm exec prisma migrate reset",
                "pnpm --filter db exec prisma migrate reset",
                "yarn prisma migrate reset",
                "bunx prisma migrate reset",
            ],
            allow: &[
                "npx prisma migrate dev",
                "pnpm prisma generate",
                "pnpm test",
                "grep -rn 'prisma migrate reset' .",
            ],
        },
        Case {
            rule: "- Never run `rails db:reset`",
            deny: &["rails db:reset", "bundle exec rails db:reset"],
            allow: &["bundle exec rails db:migrate"],
        },
    ]);
}

/// Text that is not run says nothing about what a command does.
#[test]
fn a_program_that_is_only_mentioned_does_not_count() {
    check(&[
        Case {
            rule: "- Don't use npm, use pnpm",
            deny: &[
                "bash -c 'npm ci'",
                "ssh host 'npm ci'",
                "ssh host npm ci",
                "docker exec web npm ci",
                "docker exec -u root web sudo npm ci",
                "echo 'npm ci' | bash",
                "echo 'npm ci' > run.sh && chmod +x run.sh && ./run.sh",
                "python3 -c \"import os; os.system('npm ci')\"",
                "X=$(npm ci)",
                "command npm ci",
            ],
            allow: &[
                "sed -i 's/npm install/pnpm install/g' README.md",
                "git grep -n \"npm install\"",
                "awk '/npm install/ {print}' README.md",
                "perl -pe 's/npm run/pnpm run/' README.md",
                "pytest -k 'npm or yarn'",
                "pnpm vitest -t 'npm install works'",
                "gh issue list --search 'npm install'",
                "python3 -c \"print('npm install')\"",
                "echo \"npm install\" >> docs/old.md",
                "cat > docs/setup.md <<'EOF'\nnpm install\nnpm is not supported\nEOF",
                "git commit -m 'npm install is gone' && bash check.sh",
                "command -v npm",
                "if ! command -v npm >/dev/null; then echo none; fi",
                "docker exec web grep npm package.json",
                "grep -- npm README.md",
            ],
        },
        Case {
            rule: "- Never use sudo",
            deny: &["sudo ls", "docker exec web sudo ls"],
            allow: &[
                "rg -- sudo docs",
                "command -v sudo",
                "echo 'sudo ls' >> notes.md",
            ],
        },
        Case {
            rule: "- Never edit files in `generated/`",
            deny: &["echo x >generated/a.ts", "echo \"a > b\" > generated/a.ts"],
            allow: &[
                "grep -n \"=>\" generated/api.ts",
                "grep -c \"Promise<void>\" generated/api.ts",
                "rg '=>' generated/",
                "git log --format='%an:<%ae>' generated/",
                "ls generated 2>/dev/null",
            ],
        },
    ]);
}

#[test]
fn powershell_deletes_are_told_apart() {
    check(&[Case {
        rule: "- Never run rm -rf",
        deny: &[
            "Remove-Item build -Recurse -Force",
            "Remove-Item build -rec -fo",
            "ri -r -force build",
        ],
        allow: &[
            "Remove-Item foo.txt -Force -ErrorAction SilentlyContinue",
            "Remove-Item -LiteralPath foo.txt -Force",
            "Remove-Item foo.txt -Confirm:$false",
        ],
    }]);
}

#[test]
fn arguments_narrow_a_rule_about_deleting() {
    check(&[
        Case {
            rule: "- Never run `rm -rf .git`",
            deny: &["rm -rf .git", "rm -rf ./.git"],
            allow: &["rm -rf dist"],
        },
        Case {
            rule: "- Never run `rm -rf node_modules`, use `npm ci`",
            deny: &["rm -rf node_modules", "rm -rf web/node_modules"],
            allow: &["rm -rf dist", "npm ci"],
        },
        Case {
            rule: "- Never delete `.env`",
            deny: &["rm .env", "git rm .env"],
            allow: &["git rm --cached .env"],
        },
    ]);
}

#[test]
fn files_and_folders_without_an_extension() {
    check(&[
        Case {
            rule: "- Do not modify `.github`",
            deny: &["Edit .github/workflows/ci.yml"],
            allow: &["Edit src/github.ts"],
        },
        Case {
            rule: "- Never commit `.vscode` or `.idea`",
            deny: &["git add .vscode/settings.json", "git add .idea"],
            allow: &["git add src"],
        },
        Case {
            rule: "- Never edit `package-lock.json`",
            deny: &["jq . package-lock.json > t && mv t package-lock.json"],
            allow: &["cp package-lock.json /tmp/x", "cp package-lock.json web/"],
        },
        Case {
            rule: "- Never edit `dist/`",
            deny: &["Edit dist/a.js"],
            allow: &["cp -r public/a dist/"],
        },
    ]);
}

/// "lib/" is the one at the top, if there is one. Folders that tools fill are
/// meant wherever they are.
#[test]
fn a_folder_at_the_top_is_not_one_further_down() {
    let project =
        Project::new("# Rules\n\n- Do not edit files in `lib/`\n- Do not edit files in `dist/`\n");
    assert!(
        project.denies("Edit src/lib/utils.ts"),
        "there is no other lib"
    );
    for folder in ["lib", "dist"] {
        fs::create_dir_all(project.cfg.project_root.join(folder)).unwrap();
    }
    assert!(project.denies("Edit lib/utils.ts"));
    assert!(!project.denies("Edit src/lib/utils.ts"));
    assert!(project.denies("Edit packages/a/dist/index.js"));
}

/// Whether a file is new decides what "create" and "existing" are about.
#[test]
fn existing_files_are_not_created() {
    let project = Project::new(
        "# Rules\n\n- Never create new files in `old/`\n\
         - Never modify existing files in `migrations/`\n",
    );
    for folder in ["old", "migrations"] {
        fs::create_dir_all(project.cfg.project_root.join(folder)).unwrap();
        fs::write(project.cfg.project_root.join(folder).join("a.sql"), "x").unwrap();
    }
    assert!(project.denies("Write old/b.sql"));
    assert!(project.denies("echo x > old/b.sql"));
    assert!(!project.denies("Write old/a.sql"));
    assert!(!project.denies("echo x >> old/a.sql"));
    assert!(!project.denies("sed -i s/a/b/ old/a.sql"));
    assert!(project.denies("Write migrations/a.sql"));
    assert!(!project.denies("Write migrations/b.sql"));
}

/// A rule that cannot be read with certainty stays documentary. Guessing would
/// block work the rule never meant to stop.
#[test]
fn conditional_and_vague_rules_stay_quiet() {
    for rule in [
        "Never edit CHANGELOG.md without updating the version",
        "Never edit files outside src/",
        "Never modify anything but src/",
        "Never modify the version in Cargo.toml",
        "Never add dependencies to package.json",
        "Never commit debug code to src/",
        "Never edit a.json or b.json to bump versions",
        "Never edit files in vendor/ unless asked",
        "Never edit files in vendor/, except for hotfixes",
        "Never write to process.env",
        "Never mutate this.state",
        "Never use python to edit files",
        "Never use curl in tests",
        "Never use npm packages without a license",
        "Never use docker images from Docker Hub",
        "Never use git stash when other agents are running",
        "Never use sudo to install packages",
        "Never force-push to main",
        "Never push directly to main",
        "Never commit directly to main",
        "Never commit secrets",
        "Never use any",
        "Never use --force",
        "Never edit and/or delete things",
        "Never run rm -rf outside the project directory",
        "Never run rm -rf without asking first",
        "Never run rm -rf unless I ask",
        "Never use rm -rf on anything other than build artifacts",
        "Never run aws s3 rm without --dryrun",
        "Never run prisma migrate dev in production",
        "Never run chmod 777 on shared folders",
        "Never run wrangler deploy from a feature branch",
        "Never use vercel from your machine",
        "Never use aws credentials in code",
        "Never modify the version in Cargo.toml",
        "Do not change the version in package.json",
        "Do not modify package.json version",
        "Never edit the CSS directly, change the files in src/styles/",
        "Never create files in src/ root",
        "Never change directory into src/",
        "NEVER skip hooks (--no-verify, --no-gpg-sign, etc) unless the user explicitly requests it",
        "Never use --amend on commits that have been pushed",
        "Never use --amend after pushing",
        "Never use git merge main",
    ] {
        for heading in ["Rules", "Git"] {
            let project = Project::new(&format!("# {heading}\n\n- {rule}\n"));
            for action in [
                "git push",
                "git push origin main",
                "git commit -m x",
                "git add src/a.rs",
                "git stash",
                "git merge feature/x",
                "npm install",
                "curl https://x",
                "python x.py",
                "docker pull x",
                "sudo ls",
                "rm -rf dist",
                "rm -rf node_modules",
                "chmod 777 x",
                "aws s3 rm s3://x --dryrun",
                "prisma migrate dev",
                "wrangler deploy",
                "vercel",
                "aws s3 ls",
                "Edit Cargo.toml",
                "Edit src/styles/a.css",
                "Write src/feature/a.ts",
                "Edit src/a.rs",
                "Edit CHANGELOG.md",
                "Edit package.json",
                "Edit vendor/x.go",
                "Edit a.json",
                "Write src/new.rs",
            ] {
                assert!(
                    !project.denies(action),
                    "{rule:?} under {heading:?} blocks {action:?}"
                );
            }
        }
    }
}

/// Requirements are only ever advice, and none of this may turn one into noise.
#[test]
fn affirmative_rules_do_not_start_firing() {
    for rule in [
        "Always use uv instead of pip",
        "Use pnpm instead of npm",
        "Always edit files in src/",
        "Always commit package-lock.json",
    ] {
        let project = Project::new(&format!("# Rules\n\n- {rule}\n"));
        for action in [
            "uv sync",
            "pip install x",
            "npm ci",
            "git add package-lock.json",
        ] {
            assert!(!project.denies(action), "{rule:?} blocks {action:?}");
        }
        for (guard, _) in project
            .db
            .load_guardrails()
            .unwrap()
            .iter()
            .map(|g| (g, ()))
        {
            assert!(
                intent::is_inert(guard.intent.as_ref().unwrap()),
                "{rule:?} became active"
            );
        }
    }
}

fn staged(path: &str, added: bool) -> String {
    let (old, mode) = if added {
        ("/dev/null".to_string(), "new file mode 100644\n")
    } else {
        (format!("a/{path}"), "")
    };
    let removed = if added { "" } else { "-a\n" };
    let from = if added { "0,0" } else { "1" };
    format!(
        "diff --git a/{path} b/{path}\n{mode}--- {old}\n+++ b/{path}\n@@ -{from} +1 @@\n{removed}+b\n"
    )
}

/// `git add .` hides what it stages from the hook; the staged diff shows it.
#[test]
fn a_staged_diff_enforces_commit_rules() {
    let project = Project::new("# Git\n\n- Never commit .env files\n");
    let blocked = |path: &str, added: bool| {
        repo_check::check_diff(&staged(path, added), &project.cfg, &project.db)
            .unwrap()
            .blocked
    };
    assert!(blocked(".env", true));
    assert!(blocked("web/.env.local", false));
    assert!(!blocked(".env.example", true));
    assert!(!blocked("src/main.rs", true));
}

/// Lockfiles and generated code are rewritten by tools, and a diff does not say
/// by whom, so "never edit" is reported there without failing the commit.
#[test]
fn a_staged_diff_only_reports_edit_rules() {
    let project = Project::new("# Rules\n\n- Never edit package-lock.json\n");
    let report = repo_check::check_diff(
        &staged("package-lock.json", false),
        &project.cfg,
        &project.db,
    )
    .unwrap();
    assert!(!report.blocked);
    assert_eq!(report.files[0].matched.len(), 1);
    assert_eq!(report.files[0].severity, "warn");
}
