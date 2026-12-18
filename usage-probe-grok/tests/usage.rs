//! End-to-end checks with an isolated HOME, network namespace and fake CLI.
#![cfg(target_os = "linux")]

#[path = "../../continuum-core/tests/support/masked_fixture.rs"]
mod masked_fixture;

use chrono::{Duration, Timelike, Utc};
use masked_fixture::{said, Scratch};
use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::Instant;

const PROBE: &str = env!("CARGO_BIN_EXE_usage-probe-grok");

fn fixture(name: &str) -> Scratch {
    let s = Scratch::new(env!("CARGO_TARGET_TMPDIR"), &format!("grok-usage-{name}"));
    s.stand_in_launcher();
    s
}

fn run(s: &Scratch, script: &str, ok: bool) -> Value {
    let fake = s.harness("fake-grok", script);
    let output = s
        .command(PROBE)
        .env("CONTINUUM_GROK_BIN", &fake)
        .env("TZ", "Asia/Tokyo")
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(if ok { 0 } else { 1 }),
        "{}",
        said(&output)
    );
    assert_eq!(
        s.log(),
        Scratch::masked_log(&fake, "fake-grok", &["usage"], "unset", "unset")
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn weekly_limit_is_used_and_the_sample_starts_seven_days_before_reset() {
    let s = fixture("weekly");
    let end = (Utc::now() + Duration::days(3)).with_second(0).unwrap();
    let start = end.timestamp() - 604800;
    let dir = s.home.join(".grok/sessions/demo");
    fs::create_dir_all(&dir).unwrap();
    let turn = |ts| {
        serde_json::json!({"timestamp":ts,"params":{"update":{
            "sessionUpdate":"turn_completed","usage":{"inputTokens":42,"outputTokens":9}
        }}})
        .to_string()
    };
    fs::write(
        dir.join("updates.jsonl"),
        format!("{}\n{}\n", turn(start - 1), turn(start)),
    )
    .unwrap();
    let script = format!(
        "test \"$TZ\" = UTC || exit 2\necho 'Plan: Example\nWeekly limit: 37%\nNext reset: {}'",
        end.format("%B %-d, %H:%M")
    );
    let v = run(&s, &script, true);
    assert_eq!(v["scope"], "account");
    assert_eq!(v["account"], "unified");
    assert_eq!(v["side_effect"], "request-consuming");
    let rows = v["resources"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["id"], "grok-week");
    assert_eq!(rows[0]["facets"]["utilization"], 0.37);
    assert_eq!(rows[0]["facets"]["resets_at"], end.timestamp());
    assert_eq!(rows[0]["facets"]["window_secs"], 604800);
    assert_eq!(rows[0]["facets"]["expires_unused"], true);
    assert_eq!(rows[1]["id"], "grok-host-mix");
    assert!(rows[1]["vendor_status"]
        .as_str()
        .unwrap()
        .contains("sample"));
    assert_eq!(v["raw"]["plan"], "Example");
    assert_eq!(v["raw"]["window_start_unix"], start);
    assert_eq!(v["raw"]["turns"], 1);
    assert_eq!(v["raw"]["input_tokens"], 42);
    assert!(v["raw"]["note"]
        .as_str()
        .unwrap()
        .contains("wallet and auto top-up not read"));
    assert!(v["raw"].get("billing").is_none());
    assert!(v["raw"].get("auto_topup_rule").is_none());
}

const TEAM: &str = "echo 'Usage limits are managed by your team.'";

#[test]
fn the_probe_never_opens_the_sign_in_file() {
    let s = fixture("never-open");
    let path = s.home.join(".grok/auth.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, r#"{"cursor::demo":{"oidc_issuer":"https://cursor.com","key":"invented"},"https://auth.x.ai::demo":{"oidc_issuer":"https://auth.x.ai","key":"unused"}}"#).unwrap();

    let sessions = s.home.join(".grok/sessions");
    fs::create_dir(&sessions).unwrap();
    std::os::unix::fs::symlink(&path, sessions.join("updates.jsonl")).unwrap();

    // inotify-tools: wait for the actual watch, then use a metadata change as
    // an ordered end marker. Even a read followed by discarding the result fails.
    let mut watch = Command::new("inotifywait")
        .env("LC_ALL", "C")
        .args(["-t", "15", "-e", "open,attrib", "--format", "%e"])
        .arg(&path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let ready = BufReader::new(watch.stderr.take().unwrap())
        .lines()
        .any(|line| line.unwrap().contains("Watches established"));
    assert!(ready, "could not watch the invented file");
    s.harness("grok", TEAM);
    let output = s.command(PROBE).output().unwrap();
    fs::set_permissions(&path, fs::metadata(&path).unwrap().permissions()).unwrap();
    let event = watch.wait_with_output().unwrap();
    assert_eq!(
        String::from_utf8(event.stdout).unwrap().trim(),
        "ATTRIB",
        "opened the sign-in file"
    );
    assert!(output.status.success(), "{}", said(&output));
}

#[test]
fn team_managed_is_a_reading_without_a_ceiling() {
    let v = run(&fixture("team"), TEAM, true);
    assert_eq!(v["outcome"], "ok");
    assert_eq!(v["raw"]["window"], "iso-week-proxy");
    let rows = v["resources"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0]["vendor_status"],
        "Usage limits are managed by your team."
    );
    assert!(rows[0]["facets"].get("utilization").is_none());
    assert!(rows[0]["facets"].get("limit").is_none());
}

#[test]
fn only_signed_out_prompts_for_login() {
    let v = run(
        &fixture("login"),
        "echo 'Error: You are not signed in.' >&2; exit 1",
        false,
    );
    assert_eq!(v["kind"], "invalid-credentials");
    assert!(v["message"].as_str().unwrap().contains("run `grok login`"));
}

fn unavailable(v: &Value, why: &str) {
    assert_eq!(v["kind"], "network-failure");
    let msg = v["message"].as_str().unwrap();
    assert!(
        msg.starts_with("grok usage unavailable:") && msg.contains(why),
        "{msg}"
    );
    assert!(!msg.contains("expired") && !msg.contains("login"));
}

#[test]
fn shell_route_and_old_service_are_unavailable() {
    for (name, error, reason) in [
        ("shell", "Error: `grok usage` can't show your plan's usage here yet. Run /usage inside grok instead.", "shell route"),
        ("old", "Error: Grok's background service can't report usage yet.", "background service"),
    ] {
        let script = format!("echo \"{}\" >&2; exit 1",error.replace('`',"\\`"));
        unavailable(&run(&fixture(name),&script,false),reason);
    }
}

#[test]
fn unknown_output_is_quoted_without_guessing() {
    let v = run(
        &fixture("unknown"),
        "echo 'Changed format\nWeekly limit: 203%'",
        false,
    );
    assert_eq!(v["kind"], "malformed-response");
    assert!(v["message"].as_str().unwrap().contains("Changed format"));
}

#[test]
fn success_text_on_a_failed_exit_is_not_a_reading() {
    let v = run(&fixture("failed"), &format!("{TEAM}; exit 1"), false);
    assert_eq!(v["kind"], "malformed-response");
}

#[test]
fn missing_launcher_never_starts_grok() {
    let s = Scratch::new(env!("CARGO_TARGET_TMPDIR"), "grok-usage-no-mask");
    s.harness("grok", TEAM);
    let output = s.command(PROBE).output().unwrap();
    assert!(!output.status.success());
    assert!(s.log().is_empty());
    unavailable(
        &serde_json::from_slice(&output.stdout).unwrap(),
        "ai-masked",
    );
}

#[test]
fn hang_is_killed_at_the_deadline() {
    let s = fixture("hang");
    let start = Instant::now();
    let v = run(&s, "echo $$ > child.pid; exec /usr/bin/sleep 50", false);
    unavailable(&v, "30s");
    assert!((29..45).contains(&start.elapsed().as_secs()));
    let pid = fs::read_to_string(s.root.join("child.pid")).unwrap();
    assert!(!std::path::Path::new(&format!("/proc/{}", pid.trim())).exists());
}
