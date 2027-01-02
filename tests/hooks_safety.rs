//! End-to-end safety tests for the hook entry point.
//!
//! Spawns the arai binary as Claude Code would (`arai guardrails
//! --match-stdin`) with hand-crafted hook payloads, then asserts the
//! response on stdout matches the safety contract:
//!
//!   - PreToolUse with malformed input → fail-closed deny
//!   - PreToolUse with spoofed event_name → fail-closed deny
//!   - ARAI_DISABLED=1 → empty stdout (model proceeds), bypass entry written
//!
//! These complement the in-module unit tests, which exercise the matcher
//! and severity logic directly but don't see the wrapper-level stdout
//! contract.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

fn temp_arai_home() -> PathBuf {
    // Parallel tests can read the same clock tick, so the clock alone is not unique.
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "arai_hooks_safety_{}_{}_{}",
        std::process::id(),
        nanos,
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_hook(payload: &str, env: &[(&str, &str)]) -> (String, String, i32) {
    let bin = env!("CARGO_BIN_EXE_arai");
    let arai_home = temp_arai_home();
    let mut cmd = Command::new(bin);
    cmd.arg("guardrails")
        .arg("--match-stdin")
        .env("ARAI_BASE_DIR", &arai_home)
        .env_remove("GROK_HOOK_EVENT")
        .env_remove("GROK_SESSION_ID")
        .env_remove("CLAUDE_PROJECT_DIR")
        .env_remove("CLAUDE_PLUGIN_ROOT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("spawn arai");
    if let Some(stdin) = child.stdin.as_mut() {
        stdin.write_all(payload.as_bytes()).expect("write payload");
    }
    let out = child.wait_with_output().expect("wait arai");
    let _ = std::fs::remove_dir_all(&arai_home);
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

/// A PreToolUse payload with malformed inner JSON (missing closing brace)
/// must produce a deny response on stdout, not empty.  Empty stdout would
/// be read by Claude Code as "no objection" and the tool would proceed —
/// the bypass we explicitly closed in commit 15dcb96.
#[test]
fn pretooluse_malformed_json_produces_deny() {
    let payload =
        r#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"x"#; // truncated
    let (stdout, _stderr, code) = run_hook(payload, &[]);
    assert_eq!(
        code, 0,
        "hook must exit 0 even on error so Claude Code reads stdout"
    );
    assert!(
        stdout.contains("\"permissionDecision\":\"deny\""),
        "expected deny in stdout, got: {stdout:?}"
    );
    assert!(
        stdout.contains("\"hookEventName\":\"PreToolUse\""),
        "expected PreToolUse in stdout, got: {stdout:?}"
    );
}

/// A Claude body can contain a structural `toolArgs` key inside the tool
/// input. That substring must not relabel the parse failure as Copilot:
/// Copilot's error path exits 2, and Claude Code ignores a non-zero exit.
#[test]
fn claude_parse_failure_with_tool_args_stays_exit_zero() {
    let payload = r#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"x","toolArgs":{"command":"cargo clean"}"#;
    let (stdout, _stderr, code) = run_hook(payload, &[]);
    assert_eq!(code, 0, "{stdout}");
    assert!(
        stdout.contains("\"hookEventName\":\"PreToolUse\""),
        "expected Claude deny shape, got: {stdout:?}"
    );
    assert!(
        stdout.contains("\"permissionDecision\":\"deny\""),
        "expected deny in stdout, got: {stdout:?}"
    );
}

/// A spoofed `hook_event_name` like `"PreToolUseFOO"` used to defeat the
/// fail-closed wrapper because `event_hint` was overwritten with whatever
/// string the JSON contained.  The fix pins `event_hint` to PreToolUse for
/// any unknown event, so the deny still fires when the hook errors.  Here
/// we induce an error via an oversize input.
#[test]
fn spoofed_event_name_does_not_defeat_fail_closed() {
    // 1 MiB + 1 byte = oversize per MAX_HOOK_INPUT_BYTES; the hook errors
    // before it ever decides what to do.  The "event" claim in the JSON
    // is bogus on purpose.
    let mut payload = String::from(
        r#"{"hook_event_name":"PreToolUseFOO","tool_name":"Bash","tool_input":{"command":""#,
    );
    payload.push_str(&"A".repeat(1024 * 1024));
    payload.push_str(r#""}}"#);
    let (stdout, _stderr, code) = run_hook(&payload, &[]);
    assert_eq!(code, 0);
    assert!(
        stdout.contains("\"permissionDecision\":\"deny\""),
        "spoofed event must not defeat fail-closed; got stdout: {stdout:?}"
    );
}

/// `ARAI_DISABLED=1` short-circuits the hook before any matching.  Stdout
/// is empty (model proceeds as if no hook were installed); the bypass
/// audit entry is written so post-hoc inspection can tell "Arai was off"
/// from "no rules fired".  Here we just assert the stdout contract
/// because the audit dir lives under ARAI_BASE_DIR which we delete.
#[test]
fn arai_disabled_short_circuits_with_empty_stdout() {
    let payload = r#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"git push --force"},"session_id":"s1"}"#;
    let (stdout, _stderr, code) = run_hook(payload, &[("ARAI_DISABLED", "1")]);
    assert_eq!(code, 0);
    assert!(
        stdout.trim().is_empty(),
        "ARAI_DISABLED should produce empty stdout, got: {stdout:?}"
    );
}

/// `ARAI_DISABLED` accepts the same set of truthy values our other env
/// flags do (1/true/on/yes).  An obviously-falsey value should NOT
/// short-circuit — confirms we haven't broken the regular path.
#[test]
fn arai_disabled_falsey_does_not_short_circuit() {
    // tool=Read hits the skip-tool fast exit, so stdout is empty even
    // without the disable.  Use a tool that DOES go through matching;
    // with no DB seeded, load_guardrails returns nothing, but the path
    // still runs to completion without error.
    let payload = r#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"ls"},"session_id":"s1"}"#;
    let (stdout, _stderr, code) = run_hook(payload, &[("ARAI_DISABLED", "0")]);
    assert_eq!(code, 0);
    // No DB, no rules → empty stdout is correct here too.  The point of
    // this test is to confirm exit 0 and no panic, not the bypass path.
    assert!(stdout.trim().is_empty() || stdout.contains("permissionDecision"));
}

/// Smoke test for Grok Build shaped payloads + environment.
/// Ensures we don't crash on Grok tool names and correctly take the Grok path.
#[test]
fn grok_tui_payload_does_not_crash() {
    // Live Grok Build uses "run_terminal_command" (legacy short form still accepted).
    let payload = r#"{"hook_event_name":"PreToolUse","tool_name":"run_terminal_command","tool_input":{"command":"echo hello"},"session_id":"grok-s1"}"#;
    let (stdout, stderr, code) = run_hook(payload, &[("GROK_HOOK_EVENT", "pre_tool_use")]);

    assert_eq!(code, 0, "Grok-shaped hook must exit 0, stderr: {stderr:?}");
    // Either empty (no rules / skipped) or a valid Grok decision shape.
    // We don't assert the exact decision here because there's no seeded DB,
    // but we do require that we didn't panic or produce Claude-only shapes
    // in a way that would break Grok.
    assert!(
        stdout.trim().is_empty()
            || stdout.contains(r#""decision""#)
            || stdout.contains("permissionDecision"),
        "unexpected Grok payload output: {stdout:?}"
    );
}

#[test]
fn advisory_mode_does_not_turn_invalid_envelopes_into_policy_allow() {
    // Protocol failure is separate from the shared effective-policy disposition.
    let (stdout, _, code) = run_hook(
        r#"{"hook_event_name":"PreToolUse","tool_name":"Write","tool_input":{}}"#,
        &[("ARAI_DENY_MODE", "off")],
    );
    assert_eq!(code, 0);
    let response: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(response["hookSpecificOutput"]["permissionDecision"], "deny");
}
