"""Identical test inputs in dotfiles and Continuum. No host root bind.

Each execution gets a fresh filesystem. Files owned by the invoking user
appear as 0 (host case) or 65534 (masked case). ID maps, status and id are
fixtures. stat, the component walk, modes and symlink handling are real.
"""
from pathlib import Path
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
FIXED = "/usr/local/lib/ai-footing/ai-masked"
VECTORS = [line.split() for line in (HERE / "vectors.tsv").read_text().splitlines()
           if line and not line.startswith("#")]


def script(path, body, mode=0o755):
    path.write_text("#!/bin/sh\n" + body + "\n")
    path.chmod(mode)


def run(case, exe, args, home_only=False, setup=None):
    with tempfile.TemporaryDirectory(prefix="mask-route-") as temp:
        root = Path(temp)
        for name in ("bin", "home/.local/bin", "home/Books-text", "home/Papers-text"):
            (root / name).mkdir(parents=True)
        log = root / "log"
        log.touch()
        for harness in ("claude", "codex", "grok", "gemini", "goose", "agy",
                        "continuum-claude", "continuum-codex"):
            script(root / "bin" / harness, "echo direct >> /work/log; exit 98")
        for tool in ("sox", "curl", "ffmpeg", "jq"):
            script(root / "bin" / tool, "exit 99")
        if not home_only:
            script(root / "bin/ai-masked", "echo shadow >> /work/log; exit 113")
        script(root / "home/.local/bin/ai-masked", "echo home >> /work/log; exit 113")
        # Stop at the launcher. A direct harness is always a test failure.
        script(root / "stub", """case "$0" in
  /usr/local/lib/ai-footing/ai-masked) source=fixed ;;
  *) source=local ;;
esac
echo "$source ${1##*/}" >> /work/log
if [ "$1" = --check ]; then echo 'ai-masked check: fixture'; exit 0; fi
echo '**Claim:** fixture'
exit 0""", {"wrong-mode": 0o775, "special-mode": 0o4755}.get(case, 0o755))
        masked = case == "masked"
        owner = "65534" if masked else "0"
        initial = "0 0 4294967295\n"
        single = "1000 1000 1\n"
        users = single if masked or case == "mixed-maps" else initial
        (root / "uid").write_text("0 0 2\n" if case == "unknown-map" else users)
        (root / "gid").write_text(single if masked else initial)
        (root / "status").write_text("Uid:\t1000\t1000\t1000\t1000\nGid:\t1000\t1000\t1000\t1000\n")
        script(root / "id", "echo 1000")
        cmd = ["/usr/bin/bwrap", "--unshare-user", "--uid", owner, "--gid", owner,
               "--unshare-net", "--die-with-parent", "--clearenv",
               "--setenv", "HOME", "/work/home", "--setenv", "PATH", "/work/bin:/usr/bin",
               "--setenv", "TMPDIR", "/tmp", "--setenv", "OPENAI_API_KEY", "fixture",
               "--dev", "/dev", "--dir", "/tmp", "--bind", str(root), "/work",
               "--chdir", "/work", "--ro-bind", "/usr/lib", "/usr/lib",
               "--symlink", "usr/lib", "/lib64", "--symlink", "usr/lib", "/lib",
               "--symlink", "usr/bin", "/bin", "--ro-bind", str(exe), "/probe",
               "--symlink", "/probe", "/proc/self/exe",
               "--ro-bind", str(root / "uid"), "/proc/self/uid_map",
               "--ro-bind", str(root / "gid"), "/proc/self/gid_map",
               "--ro-bind", str(root / "status"), "/proc/self/status",
               "--ro-bind", str(root / "id"), "/usr/bin/id"]
        for name in ("bash", "sh", "uname", "stat", "mkdir", "env", "cat"):
            cmd += ["--ro-bind", str(Path("/usr/bin", name).resolve()), "/usr/bin/" + name]
        parent = str(Path(FIXED).parent)
        target = parent if case != "parent-link" else "/other"
        cmd += ["--dir", target]
        if case == "parent-link":
            cmd += ["--dir", "/usr/local/lib", "--symlink", target, parent]
        if case == "link":
            cmd += ["--symlink", "/work/stub", FIXED]
        elif case != "missing":
            # An unmapped owner. env would run the direct harness if trusted.
            stub = "/usr/bin/env" if case == "wrong-owner" else str(root / "stub")
            cmd += ["--ro-bind", stub, target + "/ai-masked"]
        for path in ("/usr", "/usr/local", "/usr/local/lib", target):
            mode = "0755"
            if path == "/usr/local/lib":
                mode = {"unsafe-parent": "0775", "readonly-parent": "0555"}.get(case, mode)
            cmd += ["--chmod", mode, path]
        if setup:
            cmd.extend(setup(root, case))
        result = subprocess.run([*cmd, "--", "/probe", *args], capture_output=True,
                                stdin=subprocess.DEVNULL, text=True, timeout=12)
        return log.read_text().splitlines(), result


def check(route, exe, args, expected, home_only=False):
    failures = 0
    for case, verdict in VECTORS:
        log, result = run(case, exe, args, home_only)
        output = result.stdout + result.stderr
        ok = (log == ["fixed " + expected] and
              (route.startswith("usage-probe-") or result.returncode == 0) if verdict == "start"
              else not log and result.returncode != 0 and FIXED in output)
        if not ok:
            failures += 1
        detail = "" if ok or log else " " + " ".join(output.split())[:350]
        print(f"{'PASS' if ok else 'FAIL'} {route} {case}: {log} exit={result.returncode}{detail}")
    return failures
