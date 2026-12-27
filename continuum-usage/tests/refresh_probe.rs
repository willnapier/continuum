#![cfg(unix)]

use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{self, DirBuilder};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_CREATE_ATTEMPTS: usize = 16;
static NEXT_SCRATCH_ID: AtomicU64 = AtomicU64::new(0);

fn random_hex() -> String {
    let mut bytes = [0u8; 16];
    fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .expect("read random bytes from /dev/urandom");
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

struct Scratch {
    root: PathBuf,
    bin: PathBuf,
    path_env: OsString,
    markers: PathBuf,
    store: PathBuf,
}

impl Scratch {
    fn new(test_name: &str) -> Self {
        let base = std::env::temp_dir();
        for _ in 0..MAX_CREATE_ATTEMPTS {
            let seq = NEXT_SCRATCH_ID.fetch_add(1, Ordering::Relaxed);
            let root = base.join(format!(
                "usagewatch-refresh-probe-{test_name}-{}-{seq}-{}",
                std::process::id(),
                random_hex()
            ));
            let bin = root.join("bin");
            let path_env = std::env::join_paths([&bin]).unwrap_or_else(|err| {
                panic!(
                    "scratch bin path {} cannot be represented as a single PATH entry: {err}",
                    bin.display()
                )
            });
            match DirBuilder::new().mode(0o700).create(&root) {
                Ok(()) => {
                    let markers = root.join("markers");
                    let store = root.join("store");
                    let scratch = Self {
                        root,
                        bin,
                        path_env,
                        markers,
                        store,
                    };
                    DirBuilder::new()
                        .mode(0o700)
                        .create(&scratch.bin)
                        .expect("create scratch bin dir");
                    DirBuilder::new()
                        .mode(0o700)
                        .create(&scratch.markers)
                        .expect("create scratch markers dir");
                    return scratch;
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    panic!("create private scratch root {}: {err}", root.display())
                }
            }
        }
        panic!(
            "failed to create unique private scratch root for {test_name} after {MAX_CREATE_ATTEMPTS} attempts"
        );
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

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_usagewatch"));
        cmd.args(args)
            .env("PATH", &self.path_env)
            .env("CONTINUUM_MACHINE_ID", "test-machine");
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args)
            .env("USAGEWATCH_STORE", &self.store)
            .output()
            .expect("execute usagewatch")
    }

    fn run_without_store_env(&self, args: &[&str]) -> Output {
        self.command(args)
            .env_remove("HOME")
            .env_remove("CONTINUUM_HOME")
            .env_remove("USAGEWATCH_STORE")
            .output()
            .expect("execute usagewatch")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(err) = fs::remove_dir_all(&self.root) {
            if std::thread::panicking() {
                eprintln!(
                    "failed to remove scratch dir {}: {err}",
                    self.root.display()
                );
            } else {
                panic!(
                    "failed to remove scratch dir {}: {err}",
                    self.root.display()
                );
            }
        }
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
fn unknown_probe_with_no_probes_on_path_scheduled() {
    let scratch = Scratch::new("unknown_probe_with_no_probes_on_path_scheduled");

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
fn known_probe_with_scheduled_runs_only_that_probe() {
    let scratch = Scratch::new("known_probe_with_scheduled_runs_only_that_probe");
    let alpha = scratch.add_probe("alpha");
    let beta = scratch.add_probe("beta");

    let output = scratch.run(&["refresh", "--probe", "alpha", "--scheduled"]);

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

#[test]
fn no_probe_flag_with_two_probes_scheduled() {
    let scratch = Scratch::new("no_probe_flag_with_two_probes_scheduled");
    let alpha = scratch.add_probe("alpha");
    let beta = scratch.add_probe("beta");

    let output = scratch.run(&["refresh", "--scheduled"]);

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

#[test]
fn unknown_probe_without_home_or_store_env() {
    let scratch = Scratch::new("unknown_probe_without_home_or_store_env");
    let alpha = scratch.add_probe("alpha");
    let beta = scratch.add_probe("beta");

    for args in [
        &["refresh", "--probe", "bogus"][..],
        &["refresh", "--probe", "bogus", "--scheduled"][..],
    ] {
        let output = scratch.run_without_store_env(args);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert!(
            !output.status.success(),
            "expected non-zero exit for {:?}, got {:?}; stdout={}, stderr={}",
            args,
            output.status,
            String::from_utf8_lossy(&output.stdout),
            stderr
        );
        assert!(stderr.contains("bogus"), "stderr missing unknown name: {stderr}");
        assert!(stderr.contains("alpha"), "stderr missing known probe alpha: {stderr}");
        assert!(stderr.contains("beta"), "stderr missing known probe beta: {stderr}");
        assert!(!alpha.exists(), "alpha probe must not have run");
        assert!(!beta.exists(), "beta probe must not have run");
    }
}

#[test]
fn refresh_without_probe_still_requires_store_env() {
    let scratch = Scratch::new("refresh_without_probe_still_requires_store_env");

    let output = scratch.run_without_store_env(&["refresh"]);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        !output.status.success(),
        "expected non-zero exit without store env, got {:?}; stdout={}, stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        stderr
    );
    assert!(
        stderr.contains("HOME"),
        "expected missing HOME error, got: {stderr}"
    );
}

#[test]
fn known_probe_without_store_env_fails_before_running_probe() {
    let scratch = Scratch::new("known_probe_without_store_env_fails_before_running_probe");
    let alpha = scratch.add_probe("alpha");

    let output = scratch.run_without_store_env(&["refresh", "--probe", "alpha"]);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        !output.status.success(),
        "expected non-zero exit without store env, got {:?}; stdout={}, stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        stderr
    );
    assert!(
        stderr.contains("HOME"),
        "expected missing HOME error, got: {stderr}"
    );
    assert!(!alpha.exists(), "alpha probe must not run when store cannot open");
}
