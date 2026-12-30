# Enforcement in depth

Deny mode, per-rule severity rollout, dry-run explanations, compliance verdicts, and rule expiry.

## Deny mode — actually block bad actions

Rules derived from prohibitive predicates (`never`, `forbids`, `must_not`)
emit `permissionDecision: "deny"` (or the host equivalent: Grok Build
`decision: deny` + exit 2) so the assistant refuses the tool call. Advisory
rules (`always`, `requires`, `prefers`) inject context and allow the call.

Severity is inferred from the predicate at extract time:

| Predicate | Severity | Hook behaviour |
|-----------|----------|----------------|
| `never`, `forbids`, `must_not` | `block`  | `permissionDecision: "deny"` + reason |
| `always`, `requires`, `enforces` | `warn` | `permissionDecision: "allow"` + context |
| `prefers`, `learned_from` | `inform` | `permissionDecision: "allow"` + context |

Rolling Arai out incrementally? Flip deny mode off at the env level:

```bash
ARAI_DENY_MODE=off   # advisory-only — rules still fire in additionalContext
```

Useful pattern: ship Arai in advise mode for a week, watch `arai audit
--outcome=ignored`, tune the rules the model keeps flouting, then enable
deny mode when the rule set is trustworthy.

### Which commands a prohibition covers

A prohibition about a shell command covers what it names, and nothing next
to it:

| Rule | Denied | Allowed |
|------|--------|---------|
| Never run `git push --force` | `git push -f`, `git push origin +main`, `--force-with-lease` | `git push` |
| Never run `git clean -fdx` | any of `-f`, `-d` or `-x` | `git clean -n` |
| Never run `docker system prune` | `docker system prune -a` | `docker system df` |
| Never run `git push` | every `git push` | `git pull` |

- **The flag has to be attached to the command** to narrow the rule: `git push
  --force`, `git push with --force`, or `--force with git push`. "Never run
  git push, even with --dry-run" covers every push.
- **Naming several flags** forbids each of them, not just the combination.
- **Short and long forms** count as the same flag, for example `-n` and
  `--no-verify` on `git commit`. When Arai does not know what a short flag
  means, it counts as a match.
- **"Without" works the other way round.** "Never run npm publish without
  --dry-run" allows only `npm publish --dry-run`.
- **When Arai cannot tell, it denies.** That includes unbalanced quotes,
  flags held in a variable (`git push $OPTS` after `OPTS=--force`, or
  `git push $PUSH_OPTS` when nothing in the command sets it), and flags put
  together or decoded while the command runs.
- **Mentioning a command is not running it.** A commit message, pull request
  text, search pattern or `echo` that contains `git push --force` is allowed,
  unless the command also evaluates text, for example with `bash -c` or
  `| sh`.
- **Rules that require something** (`always`, `requires`) still fire on the
  whole command, because a missing flag is what they are about.

### Which rules can block

A prohibition (`never`, `do not`, `must not`) can block when it names one of
these outright:

| It names | Example | Denied | Allowed |
|----------|---------|--------|---------|
| A command | Never use `git stash` | `git stash pop` | `git status` |
| A program | Don't use npm, use pnpm | `npm ci` | `pnpm install` |
| A flag | Never use `--no-verify` when committing | `git commit -n` | `git commit` |
| A file or folder to leave alone | Never edit `package-lock.json` | editing it, or `sed -i`, `>`, `cp` and `mv` onto it | reading it, `npm install` |
| A file to keep out of git | Never commit `.env` files | `git add .env.local` | `git add .env.example` |

Everything else stays documentary: Arai reports it in `arai scan`, and it
never fires. That is deliberate, because a wrong guess blocks real work:

- **Conditions:** "Never edit CHANGELOG.md without asking". Arai cannot see
  whether you were asked.
- **Things a tool call does not show:** "Never commit secrets".
- **Vague targets:** "Never use python for scripts", "Never delete migration
  files", "Never force-push to main".

To make such a rule enforceable, name the command, program or file.

Some details worth knowing:

- **Lists work.** "Never run `rm -rf`, `sudo`, or `chmod 777`" covers all three.
- **Package runners do not hide a command.** A rule about `prisma migrate
  reset` also covers `npx prisma migrate reset`.
- **"Create a new one instead" is respected.** "Never edit files in
  `migrations/` - create a new migration instead" lets new files through.
- **Not checked:** `cp` and `mv` into a protected *folder*, files that a
  program changes by itself, and `git add .` picking up a file you keep out of
  git (`arai check-diff --cached` does catch that one).
- **Scripts in other languages are read as text.** A Python or Node script
  that contains `git push --force` in a string can be denied even if it never
  runs it, and one that builds the command from separate pieces, such as
  `["git", "push", "--force"]`, is not caught.

Rules that an older Arai stored as documentary are read again at the next
scan, so an upgrade can start enforcing rules you already have. `arai status`
shows which. To see it coming, run with `ARAI_DENY_MODE=off` first.

Check a rule from both sides with [`arai why`](#arai-why--explain-before-you-commit):
one command it must stop, and a similar one it must let through.


## Severity — per-rule deny-mode rollout

`arai severity` pins a rule's enforcement strength so re-running
`arai scan` won't reset it to the predicate-derived classification.
Use it for **incremental deny-mode rollout**: ship the rule set in
advise mode (`ARAI_DENY_MODE=off`), watch `arai stats --by-rule`,
and flip individual rules into `block` once the model is honouring
them in the wild — without forcing the whole rule set into a strict
mode it isn't ready for yet.

```bash
arai severity                          # List active overrides
arai severity alembic block            # Pin every rule whose subject/object
                                       # contains "alembic" to block
arai severity git warn                 # Demote git rules to advise-only
arai severity --reset alembic          # Drop the override; severity reverts
                                       # to the predicate-derived value
arai severity alembic block --json     # Machine-readable list of changes
```

Pattern matching is case-insensitive substring against the rule's
subject *or* object, so `arai severity migrate` covers both
`alembic must_not: hand-write migrations` and `migrations require:
backfill_plan`.

Overrides survive `arai scan` and `arai init` — they live in their
own column and are never touched by re-classification. Drop one with
`--reset` when you're ready to re-derive severity from the rule's
predicate.


## arai disable / enable — silence a rule without deleting it

`arai disable <triple-id>` stops a rule from firing on the hot path.
The disable is keyed by the rule's content (subject/predicate/object),
so it survives `arai scan` re-extraction. `arai enable <triple-id>`
turns it back on. No arguments to `disable` lists current disables.

```bash
arai disable                 # list
arai disable 42              # silence triple-id 42
arai enable 42
```


## arai check-diff — repo-layer enforcement

Host hooks are per-tool. `arai check-diff` sits at the git diff, so the
same rule engine blocks a violating change whether Claude Code, Grok Build,
Codex, Cursor, Copilot, or a human produced it.

```bash
arai check-diff --cached              # staged changes (pre-commit default)
git diff origin/main | arai check-diff
arai check-diff --from-rev origin/main --to-rev HEAD --json
arai init --pre-commit                # install .git/hooks/pre-commit
```

Added files synthesise a `Write`; modified and renamed files synthesise an
`Edit`. Any Block-severity match exits 1. Warn/inform matches print and
exit 0. No matches: silent, exit 0. Bypass the local hook with
`git commit --no-verify`.

Rules about editing a file ("Never edit package-lock.json") only warn here,
because a diff does not show whether you or your package manager changed it.
Rules about committing a file ("Never commit .env files") do block, so they
also cover `git add .`.

Deleted files are reported but not matched — the canonical schema has no
"this path went away" shape yet (see `docs/repo-layer-scope.md`).


## arai why — explain before you commit

`arai why <action>` replays a hypothetical tool call through the live
matching pipeline and prints the rules that would fire, with severity,
derivation (source + line + parser layer), and match percentage. No audit
write; read-only against the rule set.

```bash
arai why "git push --force origin main"
arai why --tool Write /src/migrations/001_init.py
arai why --tool Bash --event PostToolUse "rm -rf /data"
arai why "git push --force" --json   # machine-readable
```

Use it to: debug "why did that rule fire?", preview new rules before
committing them, or include the output in a PR description when you
change a CLAUDE.md.


## Compliance tracking

After every PostToolUse, Arai correlates the call against recent
PreToolUse firings in the same session and emits a `Compliance` event to
the audit log per rule:

- **obeyed** — forbidden phrase absent from the executed command (for
  prohibitive rules), or the required evidence present (for affirmative
  rules).
- **ignored** — forbidden phrase still in the executed command.
  The model ran the thing anyway (either deny was off or the assistant
  chose to proceed).
- **unclear** — not enough signal to decide (short object text, or
  affirmative rule without evidence in this call).

```bash
arai audit --event=Compliance     # all verdicts
arai audit --outcome=ignored      # shortcut for the painful ones
arai audit --outcome=obeyed       # show the rules doing their job
```

This closes the feedback loop the audit log was missing: not just *which*
rules fired, but *which ones the model actually honoured*.


## Rule expiry — self-pruning rules

Annotate rules with `(expires YYYY-MM-DD)` or `(until YYYY-MM-DD)` at the
end of the line. The annotation is stripped from the rule body at parse
time and stored separately; `load_guardrails` filters out expired rows so
the rule stops firing on its own, without you having to remember to
clean it up.

```markdown
- Never touch the old auth module (expires 2026-09-01)
- Always rebase against release-1.8 until 2026-12-31
- Prefer the new payment SDK over the legacy one (until 2027-06-30)
```

Perfect for `learned_from` incidents that have a shelf life, migration
windows, and "temporarily forbid X until we finish the refactor" rules.
