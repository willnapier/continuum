#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};

struct Scratch {
    root: PathBuf,
    bin: PathBuf,
    markers: PathBuf,
    store: PathBuf,
}

impl Scratch {
    fn new(test_name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "usagewatch-refresh-probe-{}-{test_name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let bin = root.join("bin");
        let markers = root.join("markers");
        let store = root.join("store");
        fs::create_dir_all(&bin).expect("create scratch bin dir");
        fs::create_dir_all(&markers).expect("create scratch markers dir");
        Self {
            root,
            bin,
            markers,
            store,
        }
    }

    fn add_probe(&self, name: &str) -> PathBuf {
        let marker = self.markers.join(name);
        let marker_str = marker
            .to_str()
            .expect("scratch marker path must be valid UTF-8")
            .replace('\'', "'\\''");
        let script = format!("#!/bin/sh\n: > '{marker_str}'\n");
        let probe_path = self.bin.join(format!("usage-probe-{name}"));
        fs::write(&probe_path, script).expect("write stand-in probe");
        fs::set_permissions(&probe_path, fs::Permissions::from_mode(0o755))
            .expect("chmod stand-in probe");
        marker
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_usagewatch"))
            .args(args)
            .env("PATH", &self.bin)
            .env("USAGEWATCH_STORE", &self.store)
            .env("CONTINUUM_MACHINE_ID", "test-machine")
            .output()
            .expect("execute usagewatch")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn unknown_probe_with_two_known_probes() {
    let scratch = Scratch::new("unknown_probe_with_two_known_probes");
    let alpha = scratch.add_probe("alpha");
    let beta = scratch.add_probe("beta");

    let output = scratch.run(&["refresh", "--probe", "bogus"]);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        !output.status.success(),
        "expected non-zero exit, got {:?}; stdout={}, stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        stderr
    );
    assert!(stderr.contains("bogus"), "stderr missing unknown name: {stderr}");
    assert!(stderr.contains("alpha"), "stderr missing known probe alpha: {stderr}");
    assert!(stderr.contains("beta"), "stderr missing known probe beta: {stderr}");
    assert!(!alpha.exists(), "alpha probe must not have run");
    assert!(!beta.exists(), "beta probe must not have run");
    assert!(!scratch.store.exists(), "store folder must not be created");
}

#[test]
fn unknown_probe_with_scheduled() {
    let scratch = Scratch::new("unknown_probe_with_scheduled");
    let alpha = scratch.add_probe("alpha");
    let beta = scratch.add_probe("beta");

    let output = scratch.run(&["refresh", "--probe", "bogus", "--scheduled"]);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        !output.status.success(),
        "expected non-zero exit, got {:?}; stdout={}, stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        stderr
    );
    assert!(stderr.contains("bogus"), "stderr missing unknown name: {stderr}");
    assert!(stderr.contains("alpha"), "stderr missing known probe alpha: {stderr}");
    assert!(stderr.contains("beta"), "stderr missing known probe beta: {stderr}");
    assert!(!alpha.exists(), "alpha probe must not have run");
    assert!(!beta.exists(), "beta probe must not have run");
    assert!(!scratch.store.exists(), "store folder must not be created");
}

#[test]
fn unknown_probe_with_no_probes_on_path() {
    let scratch = Scratch::new("unknown_probe_with_no_probes_on_path");

    let output = scratch.run(&["refresh", "--probe", "bogus"]);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        !output.status.success(),
        "expected non-zero exit, got {:?}; stdout={}, stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        stderr
    );
    assert!(stderr.contains("bogus"), "stderr missing unknown name: {stderr}");
    assert!(
        stderr.to_lowercase().contains("no probes"),
        "stderr should report that no probes were found on PATH: {stderr}"
    );
    assert!(!scratch.store.exists(), "store folder must not be created");
}

#[test]
fn known_probe_runs_only_that_probe() {
    let scratch = Scratch::new("known_probe_runs_only_that_probe");
    let alpha = scratch.add_probe("alpha");
    let beta = scratch.add_probe("beta");

    let output = scratch.run(&["refresh", "--probe", "alpha"]);

    assert!(
        output.status.success(),
        "expected exit 0, got {:?}; stdout={}, stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(alpha.exists(), "alpha probe should have run");
    assert!(!beta.exists(), "beta probe must not have run");
}

#[test]
fn no_probe_flag_with_no_probes_on_path() {
    let scratch = Scratch::new("no_probe_flag_with_no_probes_on_path");

    for args in [&["refresh"][..], &["refresh", "--scheduled"][..]] {
        let output = scratch.run(args);
        let stdout = String::from_utf8_lossy(&output.stdout);

        assert!(
            output.status.success(),
            "expected exit 0 for {:?}, got {:?}; stderr={}",
            args,
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(stdout, "No matching probes on PATH.\n");
    }
}

#[test]
fn no_probe_flag_with_two_probes() {
    let scratch = Scratch::new("no_probe_flag_with_two_probes");
    let alpha = scratch.add_probe("alpha");
    let beta = scratch.add_probe("beta");

    let output = scratch.run(&["refresh"]);

    assert!(
        output.status.success(),
        "expected exit 0, got {:?}; stdout={}, stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(alpha.exists(), "alpha probe should have run");
    assert!(beta.exists(), "beta probe should have run");
}
