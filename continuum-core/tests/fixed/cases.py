"""Identical test inputs in dotfiles and Continuum. No host root bind.

Each execution gets a fresh filesystem. Files owned by the invoking user
appear as 0 (host case) or 65534 (masked case). ID maps, status and id are
fixtures. stat, the component walk, modes and symlink handling are real.
"""
import hashlib
from pathlib import Path
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
FIXED = "/usr/local/lib/ai-footing/ai-masked"
VECTORS = [line.split() for line in (HERE / "vectors.tsv").read_text().splitlines()
           if line and not line.startswith("#")]


# Pin the same contract independently in both trees. A change needs a
# comparison against the sister repository before updating these hashes.
for path, digest in (
    (HERE / "vectors.tsv", "ca6bfa01505b3d561dd410fec566d8301d5dd4cbc86792ac30af4d82b3771cba"),
    (HERE.parents[1] / "src/fixed_path.rs", "0f5781efcecdfbe4c6887e0ac95eab7060b53b9dea222db150b6dd985b975cdc"),
):
    if hashlib.sha256(path.read_bytes()).hexdigest() != digest:
        raise RuntimeError(f"compare both copies of {path.name} before revising the pinned digest")


def probe_reply(name):
    # Invented successful replies. Exercise the entire probe, including
    # its exit status, without handing control to any real harness.
    return {
        "usage-probe-grok-smoke": """echo '{"text":"OK","stopReason":"end_turn"}'""",
        "usage-probe-claude-smoke": """echo '{"type":"result","is_error":false,"result":"OK"}'""",
        "usage-probe-codex-smoke": "echo OK",
        "usage-probe-codex": """read -r line
echo '{"id":0,"result":{}}'
read -r line
read -r line
echo '{"id":1,"result":{"rateLimits":{"planType":"fixture","primary":{"usedPercent":10,"windowDurationMins":300,"resetsAt":1}}}}'
read -r line""",
        "usage-probe-antigravity": """echo '{"status":"SUCCESS","num_turns":0,"usage":{"total_tokens":0},"command":{"name":"usage","data":{"groups":[{"name":"Fixture","buckets":[{"id":"gemini-weekly","window":"weekly","remaining_fraction":1}]}]}}}'""",
    }.get(name, "echo '**Claim:** fixture'")


def script(path, body, mode=0o755):
    path.write_text("#!/bin/sh\n" + body + "\n")
    path.chmod(mode)


def run(case, exe, args, home_only=False, setup=None):
    with tempfile.TemporaryDirectory(prefix="mask-route-") as temp:
        root = Path(temp)
        nested = case.startswith("masked-") and case != "masked-own-account"
        if nested:
            case = case.removeprefix("masked-")
        for name in ("bin", "home/.local/bin", "home/Books-text", "home/Papers-text"):
            (root / name).mkdir(parents=True)
        log = root / "log"
        log.touch()
        for harness in ("claude", "codex", "grok", "gemini", "goose", "agy",
                        "continuum-claude", "continuum-codex"):
            script(root / "bin" / harness, "echo direct >> /work/log; exit 98")
        for tool in ("sox", "curl", "ffmpeg", "jq"):
            script(root / "bin" / tool, "exit 99")
        for tool in ("uname", "id", "stat", "cat", "env"):
            script(root / "bin" / tool, f"echo shadow-{tool} >> /work/log; echo Darwin")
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
""" + probe_reply(Path(exe).name) + "\nexit 0", {"wrong-mode": 0o775, "special-mode": 0o4755}.get(case, 0o755))
        initial = "         0          0 4294967295\n"
        single = "      1000       1000          1\n"
        users, groups, identity, owner = {
            "masked": (single, single, "1000", "65534"),
            "effective-ids": (single, single, "1000", "65534"),
            "nonidentity": ("1000 2000 1", single, "1000", "65534"),
            "absent-uid": (single, single, "1000", "65534"),
            "absent-gid": (single, single, "1000", "65534"),
            "mixed-maps": (single, initial, "1000", "0"),
            "single-gid": (initial, single, "1000", "0"),
            "rootless-root": ("0 1000 1", "0 1000 1", "0", "0"),
            "overflow-identity": ("65534 65534 1", "65534 65534 1", "65534", "65534"),
            "masked-own-account": (single, single, "1000", "1000"),
            "initial-own-account": (initial, initial, "1000", "1000"),
            "mismatched-id": (single, single, "1001", "65534"),
            "empty-map": ("", initial, "1000", "0"),
            "extra-map": (single + "2000 2000 1", single, "1000", "65534"),
            "unknown-map": ("0 0 2", initial, "1000", "0"),
        }.get("masked" if nested else case, (initial, initial, "1000", "0"))
        (root / "uid").write_text(users)
        (root / "gid").write_text(groups)
        ids = ("\t" + identity) * 4
        if case == "effective-ids":
            ids = "\t1001\t1000\t1002\t1003"
        (root / "status").write_text(f"Uid:{ids}\nGid:{ids}\n")
        script(root / "id", "echo " + identity)
        group = "1000" if case == "bad-group" else owner
        cmd = ["/usr/bin/bwrap", "--unshare-user", "--uid", owner, "--gid", group,
               "--unshare-net", "--die-with-parent", "--clearenv",
               "--setenv", "HOME", "/work/home", "--setenv", "PATH", "/work/bin:/usr/bin",
               "--setenv", "AI_FOOTING", "masked", "--setenv", "AI_MASKED", "/work/bin/ai-masked",
               "--setenv", "AI_MASK_LAUNCHER", "/work/bin/ai-masked",
               "--setenv", "CONTINUUM_MASK_LAUNCHER", "/work/bin/ai-masked",
               "--setenv", "TMPDIR", "/tmp", "--setenv", "OPENAI_API_KEY", "fixture",
               "--dev", "/dev", "--dir", "/tmp", "--bind", str(root), "/work",
               "--chdir", "/work", "--ro-bind", "/usr/lib", "/usr/lib",
               "--symlink", "usr/lib", "/lib64", "--symlink", "usr/lib", "/lib",
               "--symlink", "usr/bin", "/bin", "--ro-bind", str(exe), "/probe",
               "--symlink", "/probe", "/proc/self/exe",
               "--ro-bind", str(root / "status"), "/proc/self/status",
               "--ro-bind", str(root / "id"), "/usr/bin/id"]
        for key in ("uid", "gid"):
            if case != "absent-" + key:
                cmd += ["--ro-bind", str(root / key), "/proc/self/" + key + "_map"]
        for name in ("bash", "sh", "uname", "stat", "mkdir", "env", "cat"):
            cmd += ["--ro-bind", str(Path("/usr/bin", name).resolve()), "/usr/bin/" + name]
        parent = str(Path(FIXED).parent)
        target = parent if case != "parent-link" else "/other"
        cmd += ["--dir", target]
        if case == "parent-link":
            cmd += ["--dir", "/usr/local/lib", "--symlink", target, parent]
        if case == "parent-owner":
            cmd += ["--ro-bind", "/usr/share/zoneinfo", parent]
        elif case == "link":
            cmd += ["--symlink", "/work/stub", FIXED]
        elif case != "missing":
            # An unmapped owner. env would run the direct harness if trusted.
            stub = "/usr/bin/env" if case == "wrong-owner" else str(root / "stub")
            cmd += ["--ro-bind", stub, target + "/ai-masked"]
        for path in ("/usr", "/usr/local", "/usr/local/lib", target):
            if case == "parent-owner" and path == target:
                continue
            unsafe = {"unsafe-usr": "/usr", "unsafe-local": "/usr/local", "unsafe-immediate": target}
            mode = "0775" if path == unsafe.get(case) else "0755"
            if path == "/usr/local/lib":
                mode = {"unsafe-parent": "0775", "readonly-parent": "0555", "special-parent": "1755"}.get(case, mode)
            cmd += ["--chmod", mode, path]
        if setup:
            cmd.extend(setup(root, case))
        result = subprocess.run([*cmd, "--", "/usr/bin/sh", "-c",
                                 ': > /work/ready && exec /probe "$@"', "fixture", *args], capture_output=True,
                                stdin=subprocess.DEVNULL, text=True, timeout=12)
        if not (root / "ready").exists():
            raise RuntimeError(f"fixture did not start: {result.stderr}")
        return log.read_text().splitlines(), result


def check(route, exe, args, expected, home_only=False):
    failures = 0
    for case, verdict, reason in VECTORS:
        log, result = run(case, exe, args, home_only)
        output = result.stdout + result.stderr
        if verdict == "start":
            ok = log == ["fixed " + expected] and result.returncode == 0
        else:
            # Rust test binaries report a rejected inner test as 101. The
            # other Rust builders use 113 in the test driver, except ask.
            code = 1
            if route in ("bridge", "native-sender", "core"):
                code = 101
            elif route == "mailcurator-claude":
                code = 42
            elif route not in ("prior-art", "nushell-reference") and not route.startswith(("continuum-", "usage-probe-")):
                code = 113
            elif route.startswith("continuum-dream-"):
                code = 113
            words = {"missing": ("missing", "cannot inspect"), "parent": ("parent",),
                     "file": ("regular file", "unsafe owner"), "namespace": ("namespace",)}
            ok = (not log and result.returncode == code and FIXED in output and "panicked at" not in output and
                  any(word in output for word in words[reason]))
            if route == "mailcurator-claude":
                ok &= "propagated:" in result.stderr
            shell = route.startswith("bash-") or route in ("nushell-reference", "prior-art", "claude-voice", "lask")
            if not shell and reason in ("file", "parent"):
                owner = "65534:65534" if case.startswith("masked-") else "0:0"
                ok &= f"need {owner} " in output
        if not ok:
            failures += 1
        detail = "" if ok or log else " " + " ".join(output.split())[:350]
        print(f"{'PASS' if ok else 'FAIL'} {route} {case}: {log} exit={result.returncode}{detail}")
    return failures
