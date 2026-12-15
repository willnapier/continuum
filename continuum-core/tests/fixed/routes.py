"""Run after building the four wrappers and five probes with cargo build."""
from pathlib import Path
import sys

from cases import check

BIN = Path(sys.argv[1]).resolve()
failures = 0
for name, harness, args in [
    ("continuum-claude", "claude", ["--model", "fixture"]),
    ("continuum-codex", "codex", ["exec", "fixture"]),
    ("continuum-gemini", "gemini", ["--model", "fixture"]),
    ("continuum-goose", "goose", ["session", "--name", "fixture"]),
    ("usage-probe-antigravity", "agy", []),
    ("usage-probe-claude-smoke", "claude", []),
    ("usage-probe-codex", "codex", []),
    ("usage-probe-codex-smoke", "codex", []),
    ("usage-probe-grok-smoke", "grok", []),
]:
    for home_only in (False, True):
        route = name + ("-home" if home_only else "-path")
        failures += check(route, BIN / name, args, harness, home_only)
print(f"{failures} failures")
sys.exit(bool(failures))
