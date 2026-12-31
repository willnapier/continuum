#![cfg(unix)]

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq)]
enum EntryKind {
    Dir,
    File(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SnapshotEntry {
    rel_path: PathBuf,
    kind: EntryKind,
    modified: SystemTime,
}

struct RunOutput {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl RunOutput {
    fn diag(&self) -> String {
        format!(
            "exit code: {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            self.code, self.stdout, self.stderr
        )
    }
}

struct Scratch {
    root: PathBuf,
    bin: PathBuf,
    markers: PathBuf,
    home: PathBuf,
    store: PathBuf,
}

impl Scratch {
    fn new(test_name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "usagewatch-refresh-dry-run-{}-{test_name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create scratch root");
        let root = fs::canonicalize(&root).expect("canonicalize scratch root");
        let bin = root.join("bin");
        let markers = root.join("markers");
        let home = root.join("home");
        let store = root.join("store");
        fs::create_dir_all(&bin).expect("create bin dir");
        fs::create_dir_all(&markers).expect("create markers dir");
        fs::create_dir_all(&home).expect("create home dir");
        Self {
            root,
            bin,
            markers,
            home,
            store,
        }
    }

    fn add_probe(&self, name: &str) {
        let marker = self.markers.join(name);
        let script = format!(
            "#!/bin/sh\n: > \"{}\"\necho '{{\"schema_version\":2,\"probe\":{{\"name\":\"{name}\",\"version\":\"1\"}},\"provider\":\"test\",\"observed_at\":\"2026-01-01T00:00:00Z\",\"outcome\":\"ok\",\"side_effect\":\"quota-consuming\",\"resources\":[]}}'\n",
            marker.display()
        );
        let path = self.bin.join(format!("usage-probe-{name}"));
        fs::write(&path, script).expect("write stand-in probe");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
            .expect("chmod stand-in probe");
    }

    fn write_probe_meta(&self, entries: &[(&str, i64, Option<&str>)]) {
        let state_dir = self.store.join("state");
        fs::create_dir_all(&state_dir).expect("create store/state dir");
        let mut parts = Vec::with_capacity(entries.len());
        for (name, last_run_unix, side_effect) in entries {
            let se_json = match side_effect {
                Some(s) => format!("\"{s}\""),
                None => "null".to_string(),
            };
            parts.push(format!(
                "\"{name}\":{{\"last_run_unix\":{last_run_unix},\"last_side_effect\":{se_json}}}"
            ));
        }
        let json = format!("{{{}}}", parts.join(","));
        fs::write(state_dir.join("probe-meta-test-machine.json"), json)
            .expect("write probe-meta-test-machine.json");
    }

    fn run(&self, args: &[&str]) -> RunOutput {
        let output = Command::new(env!("CARGO_BIN_EXE_usagewatch"))
            .args(args)
            .env_clear()
            .env("PATH", &self.bin)
            .env("HOME", &self.home)
            .env("USAGEWATCH_STORE", &self.store)
            .env("CONTINUUM_MACHINE_ID", "test-machine")
            .output()
            .expect("failed to execute usagewatch");
        RunOutput {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    fn snapshot(&self) -> Vec<SnapshotEntry> {
        let mut entries = Vec::new();
        collect_snapshot(&self.root, &self.root, &mut entries);
        entries.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        entries
    }

    fn store_snapshot(&self) -> Vec<SnapshotEntry> {
        self.snapshot()
            .into_iter()
            .filter(|e| e.rel_path.starts_with("store"))
            .collect()
    }

    fn marker_names(&self) -> BTreeSet<String> {
        fs::read_dir(&self.markers)
            .expect("read markers dir")
            .map(|entry| {
                entry
                    .expect("marker dir entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn collect_snapshot(root: &Path, dir: &Path, out: &mut Vec<SnapshotEntry>) {
    for entry in fs::read_dir(dir).expect("read_dir for snapshot") {
        let entry = entry.expect("dir entry for snapshot");
        let path = entry.path();
        let rel_path = path
            .strip_prefix(root)
            .expect("strip scratch root")
            .to_path_buf();
        let meta = fs::symlink_metadata(&path).expect("metadata for snapshot");
        let modified = meta.modified().expect("modified time for snapshot");
        if meta.is_dir() {
            out.push(SnapshotEntry {
                rel_path,
                kind: EntryKind::Dir,
                modified,
            });
            collect_snapshot(root, &path, out);
        } else {
            let bytes = fs::read(&path).expect("read file for snapshot");
            out.push(SnapshotEntry {
                rel_path,
                kind: EntryKind::File(bytes),
                modified,
            });
        }
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time before unix epoch")
        .as_secs() as i64
}

fn assert_alpha_skip_line(line: &str, out: &RunOutput) {
    let prefix = "alpha      would be skipped for another ";
    let suffix = " s; last known cost: quota-consuming";
    let rest = line
        .strip_prefix(prefix)
        .and_then(|s| s.strip_suffix(suffix))
        .unwrap_or_else(|| {
            panic!(
                "alpha line did not match expected format: `{line}`\n{}",
                out.diag()
            )
        });
    assert!(
        !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()),
        "expected whole number of seconds in `{line}`, got `{rest}`\n{}",
        out.diag()
    );
    let wait: i64 = rest.parse().unwrap_or_else(|_| {
        panic!(
            "failed to parse wait seconds `{rest}` in `{line}`\n{}",
            out.diag()
        )
    });
    assert!(
        (3500..=3590).contains(&wait),
        "expected wait in 3500..=3590, got {wait} in `{line}`\n{}",
        out.diag()
    );
}

#[test]
fn dry_run_starts_nothing_and_makes_no_store() {
    let scratch = Scratch::new("dry_run_starts_nothing_and_makes_no_store");
    scratch.add_probe("alpha");
    scratch.add_probe("beta");

    let expected = "\
alpha      would run; last known cost: unknown\n\
beta       would run; last known cost: unknown\n\
Dry run: 2 would run, 0 would be skipped. No probe was started and nothing was stored.\n";

    for args in [
        &["refresh", "--dry-run"][..],
        &["refresh", "--dry-run", "--scheduled"][..],
    ] {
        let before = scratch.snapshot();
        let out = scratch.run(args);
        assert_eq!(out.code, Some(0), "expected exit 0 for {args:?}\n{}", out.diag());
        assert!(out.stderr.is_empty(), "expected empty stderr for {args:?}\n{}", out.diag());
        assert_eq!(out.stdout, expected, "unexpected stdout for {args:?}\n{}", out.diag());
        assert!(!scratch.store.exists(), "store must not exist after {args:?}\n{}", out.diag());
        assert_eq!(
            scratch.snapshot(),
            before,
            "scratch directory changed after {args:?}\n{}",
            out.diag()
        );
    }

    let before_help = scratch.snapshot();
    let help = scratch.run(&["refresh", "--help"]);
    assert_eq!(help.code, Some(0), "expected exit 0 for refresh --help\n{}", help.diag());
    let normalized = help.stdout.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        normalized.contains("--dry-run"),
        "help missing --dry-run\n{}",
        help.diag()
    );
    let pos_started = normalized.find("no probe is started").unwrap_or_else(|| {
        panic!("help missing `no probe is started`\n{}", help.diag())
    });
    let pos_stored = normalized.find("nothing is stored").unwrap_or_else(|| {
        panic!("help missing `nothing is stored`\n{}", help.diag())
    });
    assert!(
        pos_started < pos_stored,
        "expected `no probe is started` before `nothing is stored`\n{}",
        help.diag()
    );
    assert_eq!(
        scratch.snapshot(),
        before_help,
        "scratch directory changed after refresh --help\n{}",
        help.diag()
    );

    let ctrl = scratch.run(&["refresh"]);
    assert_eq!(ctrl.code, Some(0), "control refresh failed\n{}", ctrl.diag());
    assert_eq!(
        scratch.marker_names(),
        BTreeSet::from(["alpha".to_string(), "beta".to_string()]),
        "control refresh must leave both markers\n{}",
        ctrl.diag()
    );
    assert!(
        scratch.store.is_dir(),
        "control refresh must create store folder\n{}",
        ctrl.diag()
    );
}

#[test]
fn dry_run_names_each_cost() {
    let scratch = Scratch::new("dry_run_names_each_cost");
    for name in [
        "a-passive",
        "b-request",
        "c-quota",
        "d-charge",
        "longer-than-ten",
    ] {
        scratch.add_probe(name);
    }
    let last_run = now_unix() - 90;
    scratch.write_probe_meta(&[
        ("a-passive", last_run, Some("passive")),
        ("b-request", last_run, Some("request-consuming")),
        ("c-quota", last_run, Some("quota-consuming")),
        ("d-charge", last_run, Some("chargeable")),
        ("longer-than-ten", last_run, None),
    ]);

    let expected_unscheduled = "\
a-passive  would run; last known cost: passive\n\
b-request  would run; last known cost: request-consuming\n\
c-quota    would run; last known cost: quota-consuming\n\
d-charge   would run; last known cost: chargeable\n\
longer-than-ten would run; last known cost: unknown\n\
Dry run: 5 would run, 0 would be skipped. No probe was started and nothing was stored.\n";

    let before = scratch.snapshot();
    let out = scratch.run(&["refresh", "--dry-run"]);
    assert_eq!(out.code, Some(0), "expected exit 0\n{}", out.diag());
    assert!(out.stderr.is_empty(), "expected empty stderr\n{}", out.diag());
    assert_eq!(out.stdout, expected_unscheduled, "unexpected stdout\n{}", out.diag());
    assert_eq!(
        scratch.snapshot(),
        before,
        "scratch directory changed\n{}",
        out.diag()
    );

    let before_sched = scratch.snapshot();
    let sched = scratch.run(&["refresh", "--dry-run", "--scheduled"]);
    assert_eq!(sched.code, Some(0), "expected exit 0\n{}", sched.diag());
    assert!(sched.stderr.is_empty(), "expected empty stderr\n{}", sched.diag());
    assert_eq!(
        scratch.snapshot(),
        before_sched,
        "scratch directory changed\n{}",
        sched.diag()
    );

    let lines: Vec<&str> = sched.stdout.lines().collect();
    assert_eq!(
        lines.len(),
        6,
        "expected 5 probe lines and 1 summary line\n{}",
        sched.diag()
    );
    let mut predicted_run = BTreeSet::new();
    let mut predicted_skip = BTreeSet::new();
    for line in &lines[..5] {
        let name = line
            .split_whitespace()
            .next()
            .unwrap_or_else(|| panic!("empty line in output\n{}", sched.diag()));
        if line.contains("would run; last known cost:") {
            predicted_run.insert(name.to_string());
        } else if line.contains("would be skipped for another ") {
            predicted_skip.insert(name.to_string());
        } else {
            panic!("unexpected dry-run line `{line}`\n{}", sched.diag());
        }
    }
    assert!(
        !predicted_run.is_empty(),
        "expected at least one probe that would run\n{}",
        sched.diag()
    );
    assert!(
        !predicted_skip.is_empty(),
        "expected at least one probe that would be skipped\n{}",
        sched.diag()
    );
    assert_eq!(
        lines[5],
        format!(
            "Dry run: {} would run, {} would be skipped. No probe was started and nothing was stored.",
            predicted_run.len(),
            predicted_skip.len()
        ),
        "unexpected summary line\n{}",
        sched.diag()
    );

    let ctrl = scratch.run(&["refresh", "--scheduled"]);
    assert_eq!(ctrl.code, Some(0), "control scheduled refresh failed\n{}", ctrl.diag());
    assert_eq!(
        scratch.marker_names(),
        predicted_run,
        "control scheduled refresh markers must match dry-run predictions\n{}",
        ctrl.diag()
    );
}

#[test]
fn dry_run_scheduled_agrees_with_the_real_run() {
    let scratch = Scratch::new("dry_run_scheduled_agrees_with_the_real_run");
    scratch.add_probe("alpha");
    scratch.add_probe("beta");
    scratch.add_probe("gamma");

    let now = now_unix();
    scratch.write_probe_meta(&[
        ("alpha", now - 30, Some("quota-consuming")),
        ("beta", now - 7200, Some("quota-consuming")),
    ]);

    let before = scratch.snapshot();
    let out = scratch.run(&["refresh", "--dry-run", "--scheduled"]);
    assert_eq!(out.code, Some(0), "expected exit 0\n{}", out.diag());
    assert!(out.stderr.is_empty(), "expected empty stderr\n{}", out.diag());
    let lines: Vec<&str> = out.stdout.lines().collect();
    assert_eq!(lines.len(), 4, "expected 4 lines\n{}", out.diag());
    assert_alpha_skip_line(lines[0], &out);
    assert_eq!(
        lines[1],
        "beta       would run; last known cost: quota-consuming",
        "unexpected beta line\n{}",
        out.diag()
    );
    assert_eq!(
        lines[2],
        "gamma      would run; last known cost: unknown",
        "unexpected gamma line\n{}",
        out.diag()
    );
    assert_eq!(
        lines[3],
        "Dry run: 2 would run, 1 would be skipped. No probe was started and nothing was stored.",
        "unexpected summary line\n{}",
        out.diag()
    );
    assert_eq!(
        scratch.snapshot(),
        before,
        "scratch directory changed\n{}",
        out.diag()
    );

    let before_one = scratch.snapshot();
    let one = scratch.run(&["refresh", "--scheduled", "--probe", "alpha", "--dry-run"]);
    assert_eq!(one.code, Some(0), "expected exit 0\n{}", one.diag());
    assert!(one.stderr.is_empty(), "expected empty stderr\n{}", one.diag());
    let one_lines: Vec<&str> = one.stdout.lines().collect();
    assert_eq!(one_lines.len(), 2, "expected 2 lines\n{}", one.diag());
    assert_alpha_skip_line(one_lines[0], &one);
    assert_eq!(
        one_lines[1],
        "Dry run: 0 would run, 1 would be skipped. No probe was started and nothing was stored.",
        "unexpected summary line\n{}",
        one.diag()
    );
    assert_eq!(
        scratch.snapshot(),
        before_one,
        "scratch directory changed\n{}",
        one.diag()
    );

    let ctrl = scratch.run(&["refresh", "--scheduled"]);
    assert_eq!(ctrl.code, Some(0), "control scheduled refresh failed\n{}", ctrl.diag());
    assert_eq!(
        scratch.marker_names(),
        BTreeSet::from(["beta".to_string(), "gamma".to_string()]),
        "expected beta and gamma markers only\n{}",
        ctrl.diag()
    );
}

#[test]
fn dry_run_leaves_a_used_store_unchanged() {
    let scratch = Scratch::new("dry_run_leaves_a_used_store_unchanged");
    scratch.add_probe("alpha");

    let init = scratch.run(&["refresh"]);
    assert_eq!(init.code, Some(0), "initial refresh failed\n{}", init.diag());
    assert!(
        scratch.markers.join("alpha").is_file(),
        "initial refresh must leave alpha marker\n{}",
        init.diag()
    );
    assert!(
        scratch.store.is_dir(),
        "initial refresh must create store\n{}",
        init.diag()
    );

    fs::remove_file(scratch.markers.join("alpha")).expect("remove alpha marker");
    thread::sleep(Duration::from_millis(50));

    let before = scratch.snapshot();
    let dry = scratch.run(&["refresh", "--dry-run"]);
    assert_eq!(dry.code, Some(0), "expected exit 0\n{}", dry.diag());
    assert!(dry.stderr.is_empty(), "expected empty stderr\n{}", dry.diag());
    assert_eq!(
        dry.stdout,
        "alpha      would run; last known cost: quota-consuming\nDry run: 1 would run, 0 would be skipped. No probe was started and nothing was stored.\n",
        "unexpected stdout\n{}",
        dry.diag()
    );
    assert_eq!(
        scratch.snapshot(),
        before,
        "scratch directory changed after refresh --dry-run\n{}",
        dry.diag()
    );

    let before_sched = scratch.snapshot();
    let dry_sched = scratch.run(&["refresh", "--dry-run", "--scheduled"]);
    assert_eq!(dry_sched.code, Some(0), "expected exit 0\n{}", dry_sched.diag());
    assert!(dry_sched.stderr.is_empty(), "expected empty stderr\n{}", dry_sched.diag());
    let sched_lines: Vec<&str> = dry_sched.stdout.lines().collect();
    assert_eq!(sched_lines.len(), 2, "expected 2 lines\n{}", dry_sched.diag());
    assert!(
        sched_lines[0].starts_with("alpha      would be skipped for another ")
            && sched_lines[0].ends_with(" s; last known cost: quota-consuming"),
        "unexpected skip line `{}`\n{}",
        sched_lines[0],
        dry_sched.diag()
    );
    assert_eq!(
        sched_lines[1],
        "Dry run: 0 would run, 1 would be skipped. No probe was started and nothing was stored.",
        "unexpected summary line\n{}",
        dry_sched.diag()
    );
    assert_eq!(
        scratch.snapshot(),
        before_sched,
        "scratch directory changed after refresh --dry-run --scheduled\n{}",
        dry_sched.diag()
    );

    let store_before = scratch.store_snapshot();
    let ctrl = scratch.run(&["refresh"]);
    assert_eq!(ctrl.code, Some(0), "control refresh failed\n{}", ctrl.diag());
    assert!(
        scratch.markers.join("alpha").is_file(),
        "control refresh must restore alpha marker\n{}",
        ctrl.diag()
    );
    assert_ne!(
        scratch.store_snapshot(),
        store_before,
        "control refresh must modify the store\n{}",
        ctrl.diag()
    );
}

#[test]
fn dry_run_with_probe_names_only_that_one() {
    let scratch = Scratch::new("dry_run_with_probe_names_only_that_one");
    scratch.add_probe("alpha");
    scratch.add_probe("beta");

    let before = scratch.snapshot();
    let out = scratch.run(&["refresh", "--dry-run", "--probe", "beta"]);
    assert_eq!(out.code, Some(0), "expected exit 0\n{}", out.diag());
    assert!(out.stderr.is_empty(), "expected empty stderr\n{}", out.diag());
    assert_eq!(
        out.stdout,
        "beta       would run; last known cost: unknown\nDry run: 1 would run, 0 would be skipped. No probe was started and nothing was stored.\n",
        "unexpected stdout\n{}",
        out.diag()
    );
    assert!(
        !out.stdout.contains("alpha"),
        "stdout must not mention alpha\n{}",
        out.diag()
    );
    assert_eq!(
        scratch.snapshot(),
        before,
        "scratch directory changed\n{}",
        out.diag()
    );

    let ctrl = scratch.run(&["refresh", "--probe", "beta"]);
    assert_eq!(ctrl.code, Some(0), "control refresh failed\n{}", ctrl.diag());
    assert_eq!(
        scratch.marker_names(),
        BTreeSet::from(["beta".to_string()]),
        "control refresh must leave only beta marker\n{}",
        ctrl.diag()
    );
}

#[test]
fn dry_run_with_nothing_selected_ends_as_refresh_does() {
    let scratch = Scratch::new("dry_run_with_nothing_selected_ends_as_refresh_does");

    let before_empty = scratch.snapshot();
    let real_empty = scratch.run(&["refresh"]);
    assert!(
        !scratch.store.exists(),
        "store must not exist after refresh with no probes\n{}",
        real_empty.diag()
    );
    assert_eq!(
        scratch.snapshot(),
        before_empty,
        "scratch changed after refresh with no probes\n{}",
        real_empty.diag()
    );

    let dry_empty = scratch.run(&["refresh", "--dry-run"]);
    assert!(
        !scratch.store.exists(),
        "store must not exist after refresh --dry-run with no probes\n{}",
        dry_empty.diag()
    );
    assert_eq!(
        scratch.snapshot(),
        before_empty,
        "scratch changed after refresh --dry-run with no probes\n{}",
        dry_empty.diag()
    );
    assert_eq!(
        dry_empty.code,
        real_empty.code,
        "exit code mismatch (no probes)\n[real]\n{}\n[dry-run]\n{}",
        real_empty.diag(),
        dry_empty.diag()
    );
    assert_eq!(
        dry_empty.stdout,
        real_empty.stdout,
        "stdout mismatch (no probes)\n[real]\n{}\n[dry-run]\n{}",
        real_empty.diag(),
        dry_empty.diag()
    );
    assert_eq!(
        dry_empty.stderr,
        real_empty.stderr,
        "stderr mismatch (no probes)\n[real]\n{}\n[dry-run]\n{}",
        real_empty.diag(),
        dry_empty.diag()
    );

    scratch.add_probe("alpha");
    let before_unknown = scratch.snapshot();
    let real_unknown = scratch.run(&["refresh", "--probe", "nosuch"]);
    assert!(
        !scratch.store.exists(),
        "store must not exist after refresh --probe nosuch\n{}",
        real_unknown.diag()
    );
    assert_eq!(
        scratch.snapshot(),
        before_unknown,
        "scratch changed after refresh --probe nosuch\n{}",
        real_unknown.diag()
    );

    let dry_unknown = scratch.run(&["refresh", "--dry-run", "--probe", "nosuch"]);
    assert!(
        !scratch.store.exists(),
        "store must not exist after refresh --dry-run --probe nosuch\n{}",
        dry_unknown.diag()
    );
    assert_eq!(
        scratch.snapshot(),
        before_unknown,
        "scratch changed after refresh --dry-run --probe nosuch\n{}",
        dry_unknown.diag()
    );
    assert_eq!(
        dry_unknown.code,
        real_unknown.code,
        "exit code mismatch (unknown probe)\n[real]\n{}\n[dry-run]\n{}",
        real_unknown.diag(),
        dry_unknown.diag()
    );
    assert_eq!(
        dry_unknown.stdout,
        real_unknown.stdout,
        "stdout mismatch (unknown probe)\n[real]\n{}\n[dry-run]\n{}",
        real_unknown.diag(),
        dry_unknown.diag()
    );
    assert_eq!(
        dry_unknown.stderr,
        real_unknown.stderr,
        "stderr mismatch (unknown probe)\n[real]\n{}\n[dry-run]\n{}",
        real_unknown.diag(),
        dry_unknown.diag()
    );
}

#[test]
fn refresh_without_dry_run_still_runs_and_stores() {
    let scratch = Scratch::new("refresh_without_dry_run_still_runs_and_stores");
    scratch.add_probe("alpha");
    scratch.add_probe("beta");

    let out = scratch.run(&["refresh"]);
    assert_eq!(out.code, Some(0), "expected exit 0\n{}", out.diag());
    assert_eq!(
        scratch.marker_names(),
        BTreeSet::from(["alpha".to_string(), "beta".to_string()]),
        "expected both markers\n{}",
        out.diag()
    );
    let obs_path = scratch
        .store
        .join("observations")
        .join("test-machine.jsonl");
    let content = fs::read_to_string(&obs_path).unwrap_or_else(|e| {
        panic!("failed to read {}: {e}\n{}", obs_path.display(), out.diag())
    });
    assert_eq!(
        content.lines().count(),
        2,
        "expected 2 observation lines in {}\n{}",
        obs_path.display(),
        out.diag()
    );
    assert!(
        !out.stdout.contains("Dry run"),
        "refresh stdout must not contain `Dry run`\n{}",
        out.diag()
    );
}

#[test]
fn scheduled_refresh_without_dry_run_still_waits() {
    let scratch = Scratch::new("scheduled_refresh_without_dry_run_still_waits");
    scratch.add_probe("alpha");

    let now = now_unix();
    scratch.write_probe_meta(&[
        ("alpha", now - 30, Some("quota-consuming")),
        ("beta", now - 7200, Some("quota-consuming")),
    ]);

    let out = scratch.run(&["refresh", "--scheduled"]);
    assert_eq!(out.code, Some(0), "expected exit 0\n{}", out.diag());
    assert!(
        scratch.marker_names().is_empty(),
        "expected no markers when alpha is skipped by cadence\n{}",
        out.diag()
    );
    assert!(
        out.stdout.contains("SkippedByCadence"),
        "expected SkippedByCadence in stdout\n{}",
        out.diag()
    );
}
