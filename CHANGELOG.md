# Changelog

All notable changes to this project will be documented in this file.

## [Unreleased]

## [1.2.3] - 2027-01-01

### Fixed

- *(release)* Build Linux and Mac binaries that start, and check upgrades ([#213](https://github.com/taniwhaai/arai/pull/213))


## [1.2.2] - 2026-12-30

### Fixed

- *(enrich)* Drop the built-in LLM model and refresh dependencies ([#209](https://github.com/taniwhaai/arai/pull/209))
- *(hooks)* Stop rules about one flag blocking the whole command ([#210](https://github.com/taniwhaai/arai/pull/210))
- *(hooks)* Enforce rules that name a command, program or file ([#212](https://github.com/taniwhaai/arai/pull/212))


## [1.2.1] - 2026-11-27

### Fixed

- Report effective policy and assert replay decisions ([#206](https://github.com/taniwhaai/arai/pull/206))


## [1.2.0] - 2026-11-22

### Added

- *(hooks)* Register native GitHub Copilot preToolUse hooks ([#204](https://github.com/taniwhaai/arai/pull/204))

### Fixed

- *(hooks)* Harden Windows launch and Cursor response delivery ([#201](https://github.com/taniwhaai/arai/pull/201))

### Miscellaneous

- *(deps)* Bump rustls ([#199](https://github.com/taniwhaai/arai/pull/199))


## [1.1.4] - 2026-10-05

### Fixed

- *(matching)* Canonicalise PowerShell and Monitor's command form as Bash ([#195](https://github.com/taniwhaai/arai/pull/195))
- *(windows)* Share project state across path spellings ([#197](https://github.com/taniwhaai/arai/pull/197))


## [1.1.3] - 2026-09-17

### CI

- *(npm)* Publish via trusted publishing (OIDC) instead of NPM_TOKEN ([#184](https://github.com/taniwhaai/arai/pull/184))

### Documentation

- *(site)* Reflect Codex hooks, check-diff and scoped discovery on arai.taniwha.ai ([#186](https://github.com/taniwhaai/arai/pull/186))
- Align contributor and MCP docs with the 1.1.2 surface ([#192](https://github.com/taniwhaai/arai/pull/192))

### Fixed

- Repair Windows installers and verify self-upgrades ([#182](https://github.com/taniwhaai/arai/pull/182))


### Added

- Native Cursor Agent hooks in `.cursor/hooks.json`: `preToolUse` (registered
  with `failClosed`), `postToolUse`, `afterFileEdit` and `sessionStart`.
  Cursor payloads are translated inside `match_hook` (`Shell` → Bash,
  `Delete` → Edit, `conversation_id` → session, `afterFileEdit` → Edit) so
  `arai test` replays them like the live hook, and answered in Cursor's
  `{"permission": ...}` shape; every PreToolUse gets an explicit allow because
  Cursor treats empty stdout as a failure under `failClosed`. Host identity is
  read from the payload only: `CURSOR_VERSION` is inherited by any CLI started
  from Cursor's terminal and must not flip Claude Code into Cursor's shape
  ([#189](https://github.com/taniwhaai/arai/issues/189))
- `SessionStart` registered on Codex (`startup|resume`), Grok Build and Cursor:
  a background `arai scan` when an instruction file was added, removed or
  modified since the last scan (no network, no scan when nothing changed),
  plus a one-line active-rules summary on Cursor, whose prompt event has no
  model-visible slot. Closes the "run `arai scan` yourself" gap on hosts
  without instruction-change events
  ([#188](https://github.com/taniwhaai/arai/issues/188))
- `arai init` registers every host from one table (`init::HOSTS`); Cursor's
  flat handler layout and Windows command are properties of that entry rather
  than a parallel code path
- Claude Code workspace-trust note in `arai init`, `arai status` and the README,
  matching the existing Grok Build and Codex trust guidance
  ([#188](https://github.com/taniwhaai/arai/issues/188))

### Documentation

- Align contributor, agent, and MCP docs with the shipped 1.1.2 surface:
  Claude Code + Grok Build + Codex hooks, four MCP tools including
  `arai_check_action`, `canonicalize`/`sync`/`disable`/`deinit`, and
  retire Grok-TUI-planning copy that treated those hosts as unmerged
- Refresh `docs/arai-compliance-features.{docx,pdf}` from v0.2.18 / May 2026
  (`~/.arai` paths) to v1.1.2: Codex and Grok hosts, `check-diff`,
  `audit --ship`/`--purge`, cosign/SLSA, disable/enable, canonicalize/sync

### Fixed

- `PostToolBatch` read a `tool_results[]` array Claude Code never sends; it now
  content-sniffs each entry's own `tool_response` as documented, so batched
  writes seed compliance terms ([#187](https://github.com/taniwhaai/arai/issues/187))
- `PermissionDenied` read `denial_reason`; the documented field is `reason`, so
  every audit entry recorded an empty classifier verdict
  ([#187](https://github.com/taniwhaai/arai/issues/187))
- Passive lifecycle events (Stop, Notification, SessionEnd, compaction, ...)
  exit before touching config or the store instead of running the matcher
  with nothing to match

- npm keeps a portable Node launcher separate from the downloaded binary, so
  Windows command shims launch Arai correctly and preserve arguments and exit status.
- Windows installers and upgrades use `.exe` filenames; unshipped Windows ARM64
  builds are rejected before downloading.
- Upgrades verify release checksums and HTTP success before replacing the running
  binary, with temporary downloads isolated and cleaned on failure.

## [1.1.2] - 2026-09-16

### Added

- Recursive instruction discovery with directory scope, Claude `paths`, Cursor
  `globs`/`alwaysApply`, explicit legacy-source adoption, and external policy custody.
- Offline embedding regressions based on Kete's actual composition, plus an
  Atlas-aligned stack integration guide and lean-library CI coverage.
- Native Codex hooks in `.codex/hooks.json`: PreToolUse, PostToolUse and
  UserPromptSubmit, with explicit `/hooks` trust guidance and Windows commands.
- Per-file Codex `apply_patch` matching: additions and move destinations use
  Write rules; updates and deletion paths use Edit rules. Malformed patches
  fail closed. Structured `tool_response` content feeds post-tool observation.

- *(lib)* Export `hooks::highest_severity` so embedders (kete-agent) derive
  deny/inject from the same calculus as the CLI
  ([#170](https://github.com/taniwhaai/arai/issues/170))
- *(lib)* `Config::load_from(project_dir)` — path-parameterised constructor
  so an embedding process can target a project without mutating CWD
  ([#171](https://github.com/taniwhaai/arai/issues/171))
- *(lib)* `audit::list_buckets` + `AuditBucket::jsonl_bytes` — read-only
  enumeration of day-buckets and chain-head sidecars. Embedders ship the
  canonical bytes themselves; the HTTP POST stays a CLI concern
- *(check-diff)* `arai check-diff` runs the live matcher on a git diff
  (stdin, `--cached`, or `--from-rev`/`--to-rev`). Added files synthesise
  Write; modified/renamed files synthesise Edit. Block-severity matches
  exit 1. `arai init --pre-commit` installs a local git hook; the repo
  ships `.pre-commit-hooks.yaml` for the pre-commit framework
  ([#82](https://github.com/taniwhaai/arai/issues/82))
- *(add/mcp)* `arai_add_guard` refuses inert rules (same as `arai add`).
  `arai scan` / `arai lint` warn on instruction-file rules that will never
  fire. `arai status` reports last firing so "hooks registered but never
  invoked" is visible without reading JSONL

### Fixed

- Local refresh removes deleted sources atomically, preserves severity pins and
  upstream tier/source provenance, and leaves externally supplied policy intact.
- Automatic enrichment and manual additions no longer reclassify unrelated
  embedding policy. Malformed scopes abort refresh instead of widening rules.
- Copy/rename diff paths cannot evade creation or source-edit rules; diff checks
  no longer inherit prerequisite history through a shared synthetic session.
- Malformed pre-tool envelopes fail closed. NotebookEdit and MultiEdit match
  their native fields; file paths and Git diff configuration are normalized safely.
- Concurrent audit writers serialize appends across processes, recover from the
  canonical tail rather than a stale head, and refuse incomplete or invalid tails.
- Audit retention honors writer locks across day changes and reports removal
  failures instead of counting files that remain on disk as removed.
- Library builds with default features disabled compile without code-graph types.
- Compound shell commands starting with `arai` no longer bypass matching.
- Applicable Block rules survive relevance ranking alongside advisory rules.
- Diff parsing validates hunk lengths and quoted paths; added content cannot
  masquerade as a file header, and malformed input fails explicitly.
- Hook refresh/removal preserves unrelated handlers, recognises legacy
  registrations, and supports pre-commit hooks in worktrees and `core.hooksPath`.
- Release authentication fails clearly on invalid dedicated tokens. Full
  binaries cannot silently reuse lean output; Homebrew waits for uploaded assets.
- Installation examples no longer pin pre-commit to a tag without its manifest,
  and pass `ARAI_FULL` to the installer process. Status distinguishes config-file
  presence from host trust or proof of hook activation.

- *(grok)* Canonicalise Grok Build 1.0+ snake_case hook events (`pre_tool_use`
  → `PreToolUse`). Live host payloads used camelCase field names with a
  snake_case *value*; Arai only recognised PascalCase, so every rule failed the
  timing gate and the hook returned empty stdout / exit 0 (fail-open) while
  host-only bash deny hooks still worked
  ([#173](https://github.com/taniwhaai/arai/issues/173))
- *(init)* Always register Claude Code and Grok Build hooks even when no
  instruction files are found. Empty projects previously printed
  `No instruction files found` and returned before writing
  `.claude/settings.json` / `.grok/hooks/arai.json`, so `arai add` rules never
  reached a live host path ([#173](https://github.com/taniwhaai/arai/issues/173))
- *(init)* Register hook commands with the absolute path of the running binary
  (`current_exe`) so a stale `arai` earlier on `PATH` cannot fail-open
- *(add)* Refuse rules that cannot map to an enforceable tool domain
  (timing would be non-tool / inert). Pass `--allow-inert` for documentary
  rules; `arai guardrails` marks inert rules in the list
- *(grok)* Map live Grok Build tool name `run_terminal_command` → `Bash` (the
  older `run_terminal_cmd` alias is kept). Without this, PreToolUse rules that
  scope to Bash silently fail-open on native Grok Build hooks ([#161](https://github.com/taniwhaai/arai/issues/161))

### Documentation

- Site + README: qualify Grok blocking (folder trust), demote MCP hosts from
  "strong advisory enforcement" to agent-facing tools (no native block), fix
  audit "no data egress" wording, and scope live re-scan / monorepo `cd` to
  hosts that emit those events (Claude Code today)
  ([#175](https://github.com/taniwhaai/arai/pull/175))
- MCP docs: rename Grok TUI → Grok Build; state clearly that MCP does not
  auto-deny tool calls
  ([#175](https://github.com/taniwhaai/arai/pull/175))
- Homebrew: `brew install taniwhaai/tap/arai` is live via
  [taniwhaai/homebrew-tap](https://github.com/taniwhaai/homebrew-tap); release
  workflow bumps the formula when `HOMEBREW_TAP_TOKEN` is set
  ([#175](https://github.com/taniwhaai/arai/pull/175))
- *(grok)* Re-verified host PreToolUse deny on Grok Build **1.0.0** headless
  and **ACP stdio** (`grok agent stdio`); close-out 2026-08-13. Evidence in
  `docs/upstream/grok-hooks-reverification-1.0.0.md`
  ([#173](https://github.com/taniwhaai/arai/issues/173))
- *(grok)* User-facing copy says **Grok Build** (not "Grok TUI" / supergrok);
  README documents that under Grok Build, block is load-bearing and warn/inform
  `additionalContext` is best-effort ([#161](https://github.com/taniwhaai/arai/issues/161))

### Atlas

- Correct taniwha.yaml (arai/kete dep direction; codeworld lineage) ([#169](https://github.com/taniwhaai/arai/pull/169))


## [1.1.1] - 2026-07-06

### Miscellaneous

- *(legal)* Complete the dual-license apparatus ([#164](https://github.com/taniwhaai/arai/pull/164))


## [1.1.0] - 2026-07-05

### Added

- Restructure as library + thin CLI binary ([#153](https://github.com/taniwhaai/arai/pull/153))
- *(extends)* Authenticated arai:extends for private rule sources ([#154](https://github.com/taniwhaai/arai/pull/154))
- *(telemetry)* Configurable endpoint for self-hosted collectors ([#155](https://github.com/taniwhaai/arai/pull/155))
- *(audit)* Arai audit --ship — send the audit trail to your own collector ([#156](https://github.com/taniwhaai/arai/pull/156))

### Documentation

- *(site)* Surface v1.1 features and sharpen the value proposition ([#158](https://github.com/taniwhaai/arai/pull/158))

### Fixed

- *(grok)* Realign integration with current Grok Build hooks contract ([#159](https://github.com/taniwhaai/arai/pull/159))

### Refactored

- *(lib)* Item-level library API surface audit ([#162](https://github.com/taniwhaai/arai/pull/162)) ([#163](https://github.com/taniwhaai/arai/pull/163))

### Breaking changes (library API only)

The CLI surface, hook protocol, and on-disk formats are unchanged and
remain semver-stable. If you embed the `arai` *library* crate (new in
this release's lib/bin split), note that the pre-audit surface —
documented as unstable in 1.0.x — changed in the audit ([#163](https://github.com/taniwhaai/arai/pull/163)):

- `intent::Severity::from_str`, `intent::Timing::from_str`, and
  `intent::Action::from_str` are renamed to `from_str_lossy` (they are
  infallible fallback parsers, not `std::str::FromStr` impls);
  `Timing::as_str` / `Action::as_str` now return `&'static str`
- Internal helpers left the public API (now `pub(crate)`):
  `parser::extract_expiry` / `extract_noenrich` / `extract_annotations`,
  `discovery::parse_frontmatter`, `config::resolve_base_dir` +
  `ResolvedBaseDir` / `DeprecationNotice`, `Config` hook-path helpers
  (`claude_memory_*`, `claude_settings_path`, `grok_*_hooks_dir`),
  `Store::count_mcp_rules` / `query_tools_for_directory`, and
  `guardrails::sniff_content_for_tools_pub` (wrapper removed)

From this release the `pub` items of the documented library modules are
item-level audited, documented, and covered by semver.


### Fixed

- *(grok)* Realign the Grok Build (formerly Grok TUI / supergrok)
  integration with current docs.x.ai behavior: hook payload fields are
  now read in both snake_case (Claude protocol + Grok's Claude-compat
  layer) and camelCase (`hookEventName`/`toolName`/`toolInput`/
  `sessionId`, Grok Build native); `.grok/hooks/arai.json` registers
  only events Grok Build supports; `arai init` now tells users to run
  `/hooks-trust` (project hooks are trust-gated); tool aliases added
  for `write_file`/`create_file`/`edit_file`/`apply_patch` so
  Write/Edit-scoped rules can't silently no-fire on those names


### Added

- Ārai now builds as a library crate (`src/lib.rs`) alongside the CLI
  binary, making the core — parser layers, rule store, guardrail
  matching, audit chain, hook decision logic — embeddable as a
  dependency. The CLI surface, hook contract, and DB schema are
  unchanged; `src/main.rs` is now a thin CLI over the library
  ([#148](https://github.com/taniwhaai/arai/issues/148))
- *(extends)* Authenticated `arai:extends` for private rule sources:
  `arai trust --add <url> --bearer-env <ENV_VAR>` attaches
  `Authorization: Bearer <token>` to fetches of that exact trusted URL
  (and its `.sig` sidecar). Only the variable name is stored; the token
  never reaches disk, logs, audit, telemetry, or error messages, and
  redirects stay disabled so the header cannot leak cross-host
  ([#150](https://github.com/taniwhaai/arai/issues/150))
- *(telemetry)* Configurable telemetry endpoint: `[telemetry] endpoint`
  (+ optional `bearer_env`) in config.toml points the existing queue at
  a self-hosted collector — same events, no PostHog api_key, 5 s
  timeout, queue retained on failure. Default sink unchanged when
  unset; `ARAI_TELEMETRY=off` / `DO_NOT_TRACK=1` / `enabled = false`
  win regardless of endpoint (the config-level `enabled = false`
  opt-out is now actually enforced at the egress point — it was
  documented but unimplemented). Payload schema documented in
  docs/telemetry-payload.md
  ([#151](https://github.com/taniwhaai/arai/issues/151))
- *(audit)* `arai audit --ship <url>`: send audit day-buckets — plus
  their `.head.YYYYMMDD` chain sidecars — to your own HTTPS collector,
  so the hash chain can be verified server-side (tamper evidence
  survives transport). Resume cursor, idempotent re-ship (dedupe on
  per-entry chain hash), `[ship]` config section with optional
  `bearer_env` auth, non-zero exit on rejection, and never on the hook
  hot path. Collector reference: docs/audit-ship.md
  ([#149](https://github.com/taniwhaai/arai/issues/149))

## [1.0.2] - 2026-06-09

### Fixed

- *(hooks)* Validate CwdChanged new_cwd before rooting a background scan ([#146](https://github.com/taniwhaai/arai/pull/146))


## [1.0.1] - 2026-06-02

### Fixed

- *(ci)* Scope the release artifact download to the binary artifacts, so
  the container job's build-record artifact no longer breaks GitHub-release
  asset attachment and the npm publishes downstream of it

## [1.0.0] - 2026-06-02

First stable release. The CLI surface, hook protocol, and on-disk
formats (audit log, `arai.toml`, severity overrides) are now stable and
follow semantic versioning.

### Added

- *(dist)* Publish the npm wrapper to GitHub Packages alongside npmjs
- *(dist)* Publish a container image to ghcr.io on release

## [0.2.28] - 2026-06-01

### Added

- *(extends)* Add @sha256 pinning, ed25519 sidecar signing, and tier provenance ([#29](https://github.com/taniwhaai/arai/pull/29))
- *(style)* Add pounamu/ochre semantic colour palette for CLI output ([#83](https://github.com/taniwhaai/arai/pull/83))
- *(style)* Add gateway outcome glyphs for blocked/allowed/warned ([#84](https://github.com/taniwhaai/arai/pull/84))
- *(copy-tone)* Retune user-facing strings to restrained-declarative register ([#85](https://github.com/taniwhaai/arai/pull/85))


## [0.2.27] - 2026-05-29

### Added

- Grok TUI native deny via exit code 2 ([#122](https://github.com/taniwhaai/arai/pull/122))


## [0.2.26] - 2026-05-27

### Documentation

- Scope repo-layer (pre-commit) enforcement ([#82](https://github.com/taniwhaai/arai/pull/82))


## [0.2.25] - 2026-05-27

### Added

- Add Arai guardrails hooks to Grok and Claude settings
- Arai canonicalize — extract rules from instruction files to arai.toml ([#78](https://github.com/taniwhaai/arai/pull/78))
- Arai sync — write per-tool instruction files from arai.toml ([#77](https://github.com/taniwhaai/arai/pull/77))

### Documentation

- Make marketing copy and README assistant-agnostic ([#125](https://github.com/taniwhaai/arai/pull/125))


## [0.2.24] - 2026-05-26

### Added

- First-class Grok TUI (supergrok) support (core)

### Documentation

- Improve Grok TUI visibility in README, CLAUDE.md, and status output
- Add AGENTS.md with high-value guardrails for AI agents
- Strengthen AGENTS.md with Arai dogfooding section + update PR description
- Polish PR description with dogfooding status and next steps
- Add guardrail-change rule to AGENTS.md + PR description update
- Add Grok TUI Integration section to AGENTS.md
- Add rule against casually disabling Arai in AGENTS.md + PR desc update
- Add preference for native Grok hooks registration in AGENTS.md
- Add rule about using arai why/audit output as authoritative in AGENTS.md
- Add dogfooding rule for the new Grok TUI integration in AGENTS.md
- Improve testing instructions in PR description for Grok TUI users
- Tighten dogfooding rule in AGENTS.md after plan approval
- Add self-enforcement rule in AGENTS.md
- Add continuous dogfooding improvement rule in AGENTS.md
- Update PR description to reflect latest AGENTS.md strengthening
- Add anti-regression rule for Grok TUI integration in AGENTS.md
- Add current branch state summary to PR description
- Add rule for regularly verifying the Grok TUI integration health in AGENTS.md
- Add high-context-pressure rule in AGENTS.md
- Add rule about treating Arai firings as feedback in AGENTS.md
- Add rule about using the integration for real-time self-correction in AGENTS.md
- Add rule about using the integration for real-time self-correction during high-pressure sessions in AGENTS.md
- Add cross-path quality rule in AGENTS.md

### Miscellaneous

- Minor CLI about text update for multi-assistant reality

### Style

- Apply cargo fmt to Grok TUI integration changes


## [0.2.23] - 2026-05-25

### Added

- *(prompt-collector)* Log-only UserPromptSubmit observation ([#113](https://github.com/taniwhaai/arai/pull/113))

### Style

- Rustfmt prompt-collector files ([#113](https://github.com/taniwhaai/arai/pull/113))


## [0.2.22] - 2026-05-22

### Miscellaneous

- Update Cargo.lock dependencies


## [0.2.21] - 2026-05-21

### Miscellaneous

- Clean out four open issues — migrate cmd, compliance/severity integration tests, rules-file spec ([#114](https://github.com/taniwhaai/arai/pull/114))


## [0.2.20] - 2026-05-15

### Added

- *(audit)* Arai audit --purge for retention / deletion controls ([#108](https://github.com/taniwhaai/arai/pull/108))
- *(hooks)* Tier 1+2 event coverage (FileChanged, InstructionsLoaded, CwdChanged, PostToolBatch, PermissionDenied) + Tier-3 Kete-HTTP design doc ([#111](https://github.com/taniwhaai/arai/pull/111))


### Added

- *(hooks)* **Tier-1 hook event coverage — rule set stays live,
  monorepo navigation works, parallel-tool compliance reconciled.**
  Four new hook events wired in alongside `PreToolUse`/`PostToolUse`/
  `UserPromptSubmit`. Part of [#110](https://github.com/taniwhaai/arai/issues/110).
  - **`FileChanged` + `InstructionsLoaded`** — when `CLAUDE.md`,
    `.cursorrules`, `.windsurfrules`, `copilot-instructions.md`, any
    `.claude/rules/*.md` or `.cursor/rules/*.md` file, or a per-project
    Claude Code memory file changes on disk or is loaded into context,
    Arai spawns an `arai scan` in the background. The next tool-call
    hook sees the refreshed guardrails — no manual rescan, no stale
    rules enforcing a previous wording.
  - **`CwdChanged`** — monorepo fix. When Claude `cd`s into a
    subpackage, Arai spawns a scan rooted at the *new* working
    directory so the destination's per-project DB is populated. The
    next tool-call hook in that dir matches against the correct rule
    set. `arai audit --event=CwdChanged` shows the navigation history.
  - **`PostToolBatch`** — parallel-tool compliance correlation. The
    existing per-call PostToolUse correlator under-counts verdicts when
    Claude does parallel tool calls (multi-Edit, parallel Bash). The
    new handler iterates the batch's `tool_calls[]` / `tool_results[]`
    pairs and feeds each through `compliance::record_post_compliance`,
    so every tool in the batch gets its own
    Obeyed/Ignored/Unclear verdict. Closes the per-rule-ratio gap
    advertised on the marketing site.
  - All four are observability-only — no `permissionDecision` surface,
    no agentic-loop blocking. Gating still happens at PreToolUse.
- *(hooks)* **`PermissionDenied` — unified audit + Warn-level retry
  override.** When Claude Code's auto-mode classifier denies a tool
  call, Arai now (a) writes a `PermissionDenied` audit entry capturing
  both classifiers' opinions so the unified record shows the
  disagreement, and (b) returns `{retry: true}` to override the
  auto-deny *iff* Arai's own matching for that tool call produces a
  Warn-level severity. Block-level matches (Arai agrees with the deny)
  and no-match cases (Arai has no opinion) both leave the auto-deny
  in place. Honours `ARAI_DENY_MODE=off` — advise-only mode never
  overrides another classifier. Part of [#110](https://github.com/taniwhaai/arai/issues/110).
- *(audit)* **`arai audit --purge` for retention / deletion controls.**
  Drops day-bucket files (and their `.head.` sidecars) under
  `~/.taniwha/arai/audit/<project>/`. Two scoping forms:
  `--older=N` (age-based retention; `--older=0` keeps only today) and
  `--project=<slug>` (full project wipe — offboarding / decommission).
  Today's day-bucket is always preserved so the live hook chain isn't
  disturbed, and whole files are deleted (never individual lines) so the
  hash chain on retained days stays valid. `--dry-run` + `--json` for a
  pre-purge review. Refuses to run without an explicit scope so a bare
  `arai audit --purge` can't accidentally nuke history. Closes the
  deletion-on-demand gap flagged in #95 (item 5).
- *(docs)* **HTTP hooks / Kete integration design doc**
  ([`docs/design-http-hooks-kete-integration.md`](docs/design-http-hooks-kete-integration.md)).
  Tier-3 deliverable from [#110](https://github.com/taniwhaai/arai/issues/110): the contract for how a developer-side Arai
  install talks to an org-hosted Kete policy server via Claude Code's
  new `type: "http"` hook handler. Captures the request/response
  contract, auth, failure modes, and migration path. Design only —
  no code changes; implementation gated on sign-off.

## [0.2.19] - 2026-05-14

### Documentation

- Surface hash-chain / MCP auth / cache sig + SOC 2 TSC mapping ([#106](https://github.com/taniwhaai/arai/pull/106))


### Documentation

- *(compliance)* Surface the hash chain + `arai audit --verify`, MCP auth
  via `ARAI_MCP_AUTH_TOKEN`, `arai:extends` cache-at-rest signature,
  Windows ACL pin, and telemetry queue cap in the README, marketing site,
  and the procurement deliverable. Add an explicit SOC 2 Trust Service
  Criteria mapping (CC6.1 / CC6.6 / CC7.2 / CC7.3 / CC8.1 / CC9.2) to
  `docs/arai-compliance-features.docx` + PDF so a reviewer doesn't have
  to do the mapping themselves.

## [0.2.18] - 2026-05-13

### Security

- *(audit)* **Tamper-evident hash chain.** Every audit-log line carries
  `prev_hash` + `hash` (SHA-256 over canonical bytes); a per-day
  `.head.YYYYMMDD` sidecar anchors the chain tip. New `arai audit --verify`
  walks every day-bucket and exits non-zero on any tamper / reorder /
  deletion. Backs the previously-overclaimed "tamper-evident" with an
  actual mechanism. Day-buckets are retained indefinitely — bucketing is
  the segmentation, no auto-prune.
  ([#104](https://github.com/taniwhaai/arai/pull/104))
- *(audit)* **Windows audit ACLs pinned.** First audit write on Windows
  shells once to `icacls /inheritance:r /grant:r USER:(OI)(CI)F` and drops
  a `.arai_acl_set` marker so subsequent writes skip the call. Matches the
  Unix 0700/0600 lock-down.
- *(mcp)* **Shared-secret authentication** via `ARAI_MCP_AUTH_TOKEN`. When
  set, `initialize.params.auth_token` must match (constant-time compare);
  subsequent calls on the same stdio connection inherit auth. Open behaviour
  preserved when the env var is unset. Notification handling hoisted above
  the auth gate to stay JSON-RPC 2.0 compliant.
- *(extends)* **Cache-at-rest signature** for `arai:extends`. Cached
  upstream-policy files now carry a `<hash>.md.sha256` sidecar. Mismatched
  or missing sidecars are treated as a cache miss in both the fresh-read
  and stale-while-error paths. Closes the cache-tampering surface beneath
  the trust list.
- *(telemetry)* **2 MiB hard cap** on `telemetry_queue.jsonl`. One
  `metadata()` syscall in `track()` drops events above the cap so installs
  that only ever invoke hooks (and never the non-hook CLI commands that
  flush) can't grow the queue unbounded.


## [0.2.17] - 2026-05-11

### Performance

- *(release)* Panic=abort + codegen-units=1 — 4.3% smaller binary ([#101](https://github.com/taniwhaai/arai/pull/101))

### Style+ci

- Cargo fmt sweep + CI gate ([#102](https://github.com/taniwhaai/arai/pull/102))


## [0.2.16] - 2026-05-11

### Added

- *(enrich)* Per-rule (noenrich) opt-out + pre-send destination notice ([#94](https://github.com/taniwhaai/arai/pull/94)) ([#96](https://github.com/taniwhaai/arai/pull/96))

### Fixed

- *(matching)* Close substring-leak + self-block bugs ([#86](https://github.com/taniwhaai/arai/pull/86)) ([#91](https://github.com/taniwhaai/arai/pull/91))


## [0.2.15] - 2026-05-10

### Added

- *(demos)* Add example showcasing command blocking with Arai guardrails
- *(demos)* Update blocking demo to enhance user interaction flow
- *(paths)* Move default state dir to .taniwha/arai, rename ARAI_DB_DIR ([#71](https://github.com/taniwhaai/arai/pull/71))
- *(paths)* Deprecation shim for ARAI_DB_DIR + ~/.arai ([#73](https://github.com/taniwhaai/arai/pull/73))

### Documentation

- *(paths)* Sweep README/llms-install/CHANGELOG for v0.2.15 rename ([#74](https://github.com/taniwhaai/arai/pull/74))

### Fixed

- *(demos)* Trim leading typing frames so README poster shows prompt

### Miscellaneous

- *(deps)* Bump openssl in the cargo group across 1 directory ([#59](https://github.com/taniwhaai/arai/pull/59))
- Track Taniwha + Claude tooling state in repo
- Add Taniwha agents + skills, ignore WSL Zone.Identifier noise

### Performance

- *(parser)* Hoist regex compilations into OnceLock statics ([#92](https://github.com/taniwhaai/arai/pull/92)) ([#93](https://github.com/taniwhaai/arai/pull/93))


### Changed

- **Default state path**: moved from `~/.arai/` to `~/.taniwha/arai/`
  ([#87](https://github.com/taniwhaai/arai/pull/87)). Audit logs, config,
  and the local SQLite store now live under
  `~/.taniwha/arai/{audit,config.toml,db}` by default. The old `~/.arai/`
  path is still honoured by the deprecation shim
  ([#89](https://github.com/taniwhaai/arai/pull/89)) — when detected, Arai
  reads from the legacy location and emits a one-time stderr warning so
  existing installs keep working until users migrate.
- **Env var rename**: `ARAI_DB_DIR` → `ARAI_BASE_DIR`
  ([#87](https://github.com/taniwhaai/arai/pull/87)). The new name reflects
  that the variable now overrides the entire state directory (audit + config
  + db), not just the database. The old `ARAI_DB_DIR` is still honoured by
  the deprecation shim ([#89](https://github.com/taniwhaai/arai/pull/89))
  with a stderr warning prompting users to switch.

## [0.2.14] - 2026-05-02

### Documentation

- Surface compliance + audit pitch on site and README ([#54](https://github.com/taniwhaai/arai/pull/54))
- Ship compliance inventory as PDF (renders inline in browsers) ([#57](https://github.com/taniwhaai/arai/pull/57))


## [0.2.13] - 2026-05-02

### Testing

- Proptest property tests for input validators + WAL upgrade note


### Upgrade notes

- **WAL mode is now enabled on the local store** (set in 0.2.12 by the
  versioned migration framework).  SQLite in WAL mode writes to
  `<db>-wal` and `<db>-shm` sidecar files alongside the main `.db` file.
  If you have any backup or sync tooling that copies only the `.db` file,
  recently-written rules and audit data may be missed.  Either include the
  sidecar files in your backup, or run `arai status` once before the
  copy (it triggers a checkpoint that flushes the WAL into the main
  file).  Most users will never notice — the local store lives at
  `~/.arai/db/<project>.db` by default.

### Hooks

- Validate `hook_event_name` against an allow-list before propagating to
  the fail-closed gate; spoofed values like `"PreToolUseFOO"` no longer
  defeat the C10 deny-on-error contract
- Surface `Config::load()` failures from the `ARAI_DISABLED` short-circuit
  to stderr instead of swallowing them silently

### Parser

- `<!-- arai:skip -->` markers now track heading depth correctly:
  sub-headings under a marked section stay inside the skip; only same-
  or-shallower headings clear it

### Store

- Defensive identifier validation in `add_column_if_missing` (closes a
  future SQLi window if a refactor wires it to a runtime string)

### Telemetry

- Removed dead `track_rule_followed` function that still queued raw
  subject text — the rule_hash anonymisation from 0.2.12 was only
  applied to the live `track_rule_fired` path

### Tests

- Property and integration tests for `known_hook_event`,
  `valid_session_id`, parser nested-heading scope, ARAI_DISABLED
  short-circuit, fail-closed PreToolUse, and the `arai_check_action`
  MCP probe's no-audit-write contract

## [0.2.12] - 2026-05-02

### Documentation

- Replace <5ms latency claims with measured numbers

### Bench

- Subprocess timing harness for the hook hot path

### Discovery

- Walk .cursor/rules as a directory of rule files

### Guardrails

- Replace O(N×L) sniff with Aho-Corasick automaton

### Hooks

- Validate session_id + ARAI_DISABLED kill switch with bypass audit
- Deny reason includes line number; PreToolUse errors fail-closed

### Mcp

- Add arai_check_action probe tool

### Parser

- Respect <!-- arai:skip --> markers, scoped to next heading

### Store

- Gate schema init behind versioned migration framework + WAL PRAGMAs
- LEFT JOIN rule_intent into load_guardrails / rules_for_file

### Store+cli

- Arai disable/enable + disabled_rules table (migration v2)

### Telemetry

- Hash rule subject/predicate before queueing for upload


## [0.2.11] - 2026-04-30

### Added

- *(parser)* Broaden imperative coverage with 12 patterns + corpus regression test ([#51](https://github.com/taniwhaai/arai/pull/51))

### Miscellaneous

- Add glama.json for MCP server claim ([#49](https://github.com/taniwhaai/arai/pull/49))


### Added

- *(parser)* Twelve new imperative-extraction patterns, measured against
  a 93-file public CLAUDE.md corpus and shipped together so users who
  write rules in any of these styles get them honoured rather than
  silently dropped:
  - **Layer 1**: `^should\s+not` / `^shouldn't` → `must_not` (Block);
    `^should` → `prefers` (Inform — softer than `must`/`always`);
    `^cannot` → `must_not`; `^refuse to` → `forbids`;
    `^enforce` → `enforces`; `^make sure` / `^be sure` → `enforces`;
    `^consider` / `^recommend(ed)?` → `prefers`.
  - **Layer 1b**: bare `^no\s+(.+)` → `must_not` (Block), gated against
    bold-label feature-absence form (`**No build process** - this is a
    zero-build extension.` does NOT extract).
  - **Layer 5**: `^use\s+` now also fires when the section header
    matches `Conventions / Rules / Style / Guidelines / Best Practices /
    Coding Standards / Policies` — covers the very common style-guide
    pattern where the section framing makes the imperative explicit
    even without a known tool name in the line.
  - **Layer 6 verb additions**: `create`, `implement`, `document`,
    `define`, `store` — measured ~80 real rules across the public
    corpus.
  - **Layer 7 (new)**: conditional imperatives —
    `^(Before|After|When|Whenever|If|For)\s+<condition>(,|:|→|—)\s+<verb>\s+<rest>`
    where `<verb>` is in the recognised imperative whitelist.  Catches
    the trigger-paired-with-imperative form ("When working in parallel,
    run tests in isolation") that previously slipped past every layer.
- *(audit)* Layer 7 label in the derivation trace.
- *(tests)* `tests/parser_coverage/corpus.md` + `tests/parser_coverage.rs`
  — synthetic CLAUDE.md exercising every pattern (positive + negative
  cases) plus an integration test driven through the live `arai lint
  --json` binary.  17 spot-check assertions including the
  `**No build process**` regression guard.

## [0.2.10] - 2026-04-30

### Documentation

- Clarify enforcement scope across non-Claude assistants ([#44](https://github.com/taniwhaai/arai/pull/44))
- Prep for Cline MCP marketplace submission ([#46](https://github.com/taniwhaai/arai/pull/46))

### Build

- Add Dockerfile + .dockerignore ([#48](https://github.com/taniwhaai/arai/pull/48))


## [0.2.9] - 2026-04-29

### Added

- Per-session repeat-injection suppression + token-economics estimates ([#41](https://github.com/taniwhaai/arai/pull/41))

### Documentation

- Post-merge polish for token-economics work ([#43](https://github.com/taniwhaai/arai/pull/43))


### Added

- *(hooks)* Per-session repeat-injection suppression.  When a rule
  fires a second time in the same session, the hook emits a compact
  "still: subject predicate object" line instead of re-injecting
  the full source / layer / severity payload — the model already
  has that context from the first firing.  Saves roughly 50 tokens
  per re-fire on long sessions and reduces attention dilution from
  reading the same rule N times.
- *(audit)* New `seen_before` flag per rule on every firing entry.
  `arai stats` rolls this up into a suppression count.  Additive
  field; older audit lines are treated as `seen_before: false`.
- *(stats)* Token-economics section in `arai stats` — calibrated
  estimates of saved tokens from three streams: repeat-injection
  suppressions (50 each), denied-and-honored mistakes (2000 each),
  advised-and-honored events (500 each).  Labelled as estimates,
  not measurements; constants documented in `src/stats.rs`.  JSON
  output exposes a `token_economics` object with the per-stream
  counts.

## [0.2.8] - 2026-04-29

This release closes attack surfaces flagged in an internal audit. No known
exploits in the wild; report any future findings via GitHub Security
Advisories at <https://github.com/taniwhaai/arai/security/advisories/new>.

### Security

- **`arai:extends` SSRF.** The upstream-policy fetcher now resolves
  hostnames and refuses loopback, RFC1918, link-local (including cloud
  metadata at `169.254.169.254`), CGNAT, multicast, and IPv6 ULA /
  link-local addresses. Redirects are disabled (`max_redirects(0)`) so a
  302 cannot bypass the trust list, and `Accept-Encoding: identity` is
  forced so a small gzip body cannot decompress past the 512 KB cap.
  Cache writes refuse to follow symlinks on both the fresh-write and
  stale-while-error paths.
- **MCP server unbounded input.** `arai_add_guard` now caps rule bodies
  at 1 KiB, reasons at 4 KiB, and refuses new adds once a project has
  accumulated 1000 MCP-source rules. Prevents a malfunctioning or
  malicious agent from filling the local SQLite store and triggering
  expensive re-classification on each call.
- **Hook stdin OOM.** The hook handler caps stdin at 1 MiB so a runaway
  pipe cannot exhaust memory before JSON parsing.
- **Audit log file mode.** Audit JSONL files are now created with mode
  `0600` and the audit directory with `0700` on Unix. Previously the
  umask-derived defaults (typically `0644` / `0755`) left session ids,
  prompt previews, and rule subjects readable by other users on
  multi-user systems.
- **AST recursion bound.** `code_scanner` now caps tree-sitter walk depth
  at 500, preventing a stack overflow on adversarially nested source
  files during a `--code` scan.
- **Installer signature verification.** `install.sh` and
  `npm/install.js` now download `checksums.txt` from the matching
  release and verify the binary's SHA-256 before writing it to disk.
  `ARAI_SKIP_CHECKSUM=1` is supported as an escape hatch for local dev
  against unsigned builds. Closes the supply-chain gap where a
  compromised GitHub release or DNS hijack could ship arbitrary code to
  every `curl | sh` or `npm install` user.

### Dependencies

- Bumped `rustls-webpki` 0.103.12 → 0.103.13
  ([RUSTSEC-2026-0104](https://rustsec.org/advisories/RUSTSEC-2026-0104):
  denial of service via panic on malformed CRL `BIT STRING`).

### Fixed

- *(security)* Harden hot path, MCP server, and arai:extends fetcher
- *(release)* Verify SHA-256 in install.sh and npm before installing


## [0.2.7] - 2026-04-28

### Fixed

- *(stats)* Dedupe compliance verdicts per Pre firing (closes #37) ([#38](https://github.com/taniwhaai/arai/pull/38))


### Fixed

- *(stats)* Per-Pre dedupe in compliance roll-up.  A single Pre
  firing now produces at most one rolled-up verdict regardless of
  how many Posts correlated against it inside the 5-minute window.
  First-definitive-wins: the first `obeyed` or `ignored` verdict
  for a Pre is the one counted; later Posts against the same Pre
  are evidence about later state, not about the original warning.
  Audit log behaviour is unchanged — `arai audit` still surfaces
  every correlated firing for investigation.  Closes
  [#37](https://github.com/taniwhaai/arai/issues/37).

## [0.2.6] - 2026-04-27

### Added

- Per-rule compliance, severity override, recent_decisions, audit --rule, diff ([#35](https://github.com/taniwhaai/arai/pull/35))


### Added

- *(stats)* Per-rule compliance roll-up — `fires / obeyed / ignored /
  unclear / ratio` joined across Pre firings and Compliance verdicts
  via `triple_id`.  `arai stats` shows it inline; `arai stats
  --by-rule` shows only that section.  ⚠ flag highlights low-ratio
  rules with enough volume to mean it.
- *(severity)* `arai severity` subcommand — pin a rule's severity
  for incremental deny-mode rollout.  Stored in a new
  `rule_intent.severity_override` column that survives `arai scan`
  re-classification.  `arai severity --reset` drops the override.
- *(mcp)* `arai_recent_decisions` tool — surfaces recent deny /
  inject / review decisions back to the agent, so the model can
  self-check after a refusal instead of repeating the same action.
  Filters by `session_id`, `limit`, and `since`; skips `Compliance`
  events.
- *(audit)* `--rule` filter — case-insensitive substring match
  against rule subject/predicate/object across both top-level
  firings and Compliance `payload.rules[]`.  Pairs with `--outcome`.
- *(diff)* `arai diff <file>` — preview rule-set delta vs. the live
  store before saving an instruction-file edit.  Reports added,
  removed, and moved (same SPO, different line); JSON output for
  pre-commit hooks.


## [0.2.5] - 2026-04-27

### Miscellaneous

- Update Cargo.lock dependencies


## [0.2.4] - 2026-04-26

### Documentation

- Align v0.3 references with actual v0.2.3 release

## [0.2.3] - 2026-04-24

### Added

- Deny mode, compliance tracking, derivation trace, rule expiry, arai why

### Documentation

- Describe v0.2.3 features (deny mode, compliance, derivation trace) across README, CLAUDE.md, and site


## [0.2.2] - 2026-04-20

### Added

- Arai lint, arai record, rule-health check in arai status, alembic example

### Miscellaneous

- Add .gitattributes to enforce LF line endings


## [0.2.1] - 2026-04-20

### Added

- Add stats, test harness, and shared-policy extends

### Documentation

- Cover stats, test, trust, and extends in README/CLAUDE/site


## [0.2.0] - 2026-04-20

### Added

- *(audit)* Local JSONL log of rule firings + `arai audit` CLI
- *(mcp)* Stdio MCP server exposing `arai_add_guard` + `arai_list_guards`

### Documentation

- Cover `arai audit` + `arai mcp` in README, CLAUDE.md, and site

### Fixed

- *(audit)* Promote `era` to i64 in civil_to_epoch

### Testing

- *(audit)* Fix bad expected value in test_epoch_roundtrip

### Style

- Silence clippy lints on new audit + CLI code


## [0.1.11] - 2026-04-16

### Added

- *(npm)* Add npm package with binary installer and setup script


## [0.1.10] - 2026-04-16

### Added

- *(enrich)* Add API-based enrichment and support for OpenAI-compatible endpoints


## [0.1.9] - 2026-04-15

### Added

- *(enrich)* Add advanced error handling and file-based enrichment support


## [0.1.8] - 2026-04-14

### Miscellaneous

- *(README)* Remove deprecated npm installation instructions


## [0.1.7] - 2026-04-14

### Added

- *(guardrails)* Improve rule matching by adding relevance scoring and ranking


## [0.1.6] - 2026-04-14

### Miscellaneous

- *(dependencies)* Remove `walkdir`, update exclusions in Cargo.toml


## [0.1.5] - 2026-04-14

### Miscellaneous

- *(workflows)* Switch release step to use `gh release upload` for better token support


## [0.1.4] - 2026-04-14

### Refactored

- *(upgrade)* Replace manual JSON parsing with serde_json for reliability


## [0.1.3] - 2026-04-14

### Added

- *(site)* Add static landing page and install script
- *(site)* Integrate PostHog analytics script for usage tracking


## [0.1.2] - 2026-04-14

### Miscellaneous

- *(workflows)* Consolidate CI and release workflows into a single workflow, remove redundant files

### Refactored

- *(core)* Simplify string handling and improve code clarity


## [0.1.1] - 2026-04-14

### Added

- *(parser)* Improve tool detection with contextual validation

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
