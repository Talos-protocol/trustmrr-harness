"""Install the official HarnessKit CLI into this project; no sudo or global changes."""
from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent
HOME = ROOT / ".harnesskit"
NPM = HOME / "npm"
UPSTREAM = HOME / "upstream"
BUNDLED = ROOT / "vendor/harnesskit"
BUILD = HOME / "build"
KITS = tuple(ROOT / f".harness/kits/{name}/kit.json" for name in ("indie-market", "idea-lab"))


def find_harnesskit():
    """Prefer a project's installed upstream binary, then the user's PATH."""
    explicit = os.environ.get("MARKET_HARNESSKIT_BIN")
    if explicit:
        path = Path(explicit).expanduser()
        return str(path.resolve()) if path.is_file() and os.access(path, os.X_OK) else None
    for path in (BUILD / "release/harnesskit", NPM / "node_modules/.bin/harnesskit",
                 UPSTREAM / "rust/target/release/harnesskit", ROOT / ".venv/bin/harnesskit"):
        if path.is_file() and os.access(path, os.X_OK):
            return str(path)
    return shutil.which("harnesskit")


def invoke(cmd, **kwargs):
    print("+", " ".join(map(str, cmd)), flush=True)
    try:
        return subprocess.run([str(part) for part in cmd], **kwargs).returncode == 0
    except OSError as exc:
        print(f"Could not execute: {exc}", file=sys.stderr)
        return False


def install_source():
    if not shutil.which("cargo"):
        print("Source build requires Rust/Cargo 1.89+ and a C toolchain.", file=sys.stderr)
        return False
    HOME.mkdir(parents=True, exist_ok=True)
    source = BUNDLED if (BUNDLED / "rust/Cargo.toml").is_file() else UPSTREAM
    if source == UPSTREAM and not UPSTREAM.exists():
        if not shutil.which("git"):
            print("Git is required when the bundled source is absent.", file=sys.stderr)
            return False
        if not invoke(["git", "clone", "--depth", "1",
                       "https://github.com/Talos-protocol/harnesskit.git", UPSTREAM], cwd=ROOT):
            return False
    rust = source / "rust"
    if not (rust / "Cargo.toml").is_file():
        print(f"Incomplete source at {source}.", file=sys.stderr)
        return False
    env = dict(os.environ, CARGO_HOME=os.environ.get("CARGO_HOME", str(HOME / "cargo-cache")),
               CARGO_TARGET_DIR=str(BUILD))
    print("Building from:", source, flush=True)
    return invoke(["cargo", "build", "--locked", "--release", "-p", "hk-harness",
                   "-p", "hk-engine"], cwd=rust, env=env)


def check(binary):
    results = [invoke([binary, "--project", ROOT, "kit", "check", kit, "--strict"], cwd=ROOT)
               for kit in KITS]
    return all(results)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--check", action="store_true", help="strict kit check, do not install")
    p.add_argument("--source", action="store_true", help="build the bundled Rust source if missing (default)")
    p.add_argument("--skip-check", action="store_true", help="install without strict fixture check")
    args = p.parse_args()
    binary = find_harnesskit()
    if not binary and os.environ.get("MARKET_HARNESSKIT_BIN"):
        print("MARKET_HARNESSKIT_BIN is set but is not an executable file. Correct it or unset it.", file=sys.stderr)
        return 2
    if not binary and not args.check:
        ok = install_source()
        binary = find_harnesskit() if ok else None
    if not binary:
        print("Official HarnessKit CLI is not installed. Check network access and retry "
              "python3 install_harnesskit.py from a regular terminal.", file=sys.stderr)
        return 2
    if not invoke([binary, "--help"], cwd=ROOT):
        return 2
    print("HarnessKit CLI:", binary)
    if args.check or not args.skip_check:
        if not check(binary):
            print("HarnessKit exists, but the strict kit check failed; inspect the output.", file=sys.stderr)
            return 3
    print("Ready: python3 run.py --scale standard --agent codex (requires signed-in Codex CLI)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
