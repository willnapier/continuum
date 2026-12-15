// Exercise the same library used by the four wrapper binaries. The separate
// routes.py smoke test also checks all five probes and their exit statuses.
#![cfg(target_os = "linux")]

#[test]
fn fixed_launch() -> Result<(), String> {
    let exe = std::env::current_exe().unwrap();
    if exe == std::path::Path::new("/probe") {
        let mut command = continuum_core::masked_launch::harness_command("claude")?;
        assert!(command.status().unwrap().success());
    } else {
        let status = std::process::Command::new("/usr/bin/python3")
            .current_dir("tests/fixed")
            .args(["-B", "-c",
                "import cases, sys; sys.exit(bool(cases.check('core', sys.argv[1], ['--exact', 'fixed_launch', '--nocapture'], 'claude')))"])
            .arg(exe)
            .status()
            .unwrap();
        assert!(status.success());
    }
    Ok(())
}
