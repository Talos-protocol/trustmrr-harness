"""One-command scan + HarnessKit research. Requires HarnessKit for the model step."""
import argparse
import json
import os
import shlex
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path
from uuid import uuid4

from install_harnesskit import find_harnesskit
from codex_runner import run_codex
from market import digest, export

ROOT = Path(__file__).resolve().parent
KIT = ROOT / ".harness/kits/indie-market/kit.json"


def load_saved_snapshot(path):
    doc = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(doc, dict) or doc.get("schema_version") != 1:
        raise ValueError("unsupported snapshot schema")
    if doc.get("snapshot_id") != digest({k: v for k, v in doc.items() if k != "snapshot_id"}):
        raise ValueError("snapshot integrity mismatch; use an unmodified collector output")
    if not isinstance(doc.get("records"), list) or not doc["records"]:
        raise ValueError("snapshot has no signals")
    return doc


def authentication_failed(path):
    """Recognize a provider authentication failure, not rejected evidence."""
    try:
        result = json.loads(path.read_text(encoding="utf-8"))
        for attempt in result.get("attempts", []):
            session = attempt.get("session") or {}
            message = str(session.get("final_text") or "").casefold()
            if session.get("is_error") and any(marker in message for marker in (
                "failed to authenticate", "oauth session expired", "authentication failed",
                "not logged in", "please run /login"
            )):
                return True
    except (OSError, ValueError, TypeError, AttributeError):
        pass
    return False


def resume_command(out, args):
    cmd = ["python3", "run.py", "--snapshot", str(out/"snapshot.json"),
           "--task", args.task, "--max-steps", str(args.max_steps)]
    cmd += ["--model", args.model] if args.model else ["--agent", args.agent]
    if args.agent == "codex":
        if args.codex_model:
            cmd += ["--codex-model", args.codex_model]
        cmd += ["--codex-timeout", str(args.codex_timeout)]
    return shlex.join(cmd)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--config", type=Path, default=ROOT/"market.toml")
    p.add_argument("--scale")
    p.add_argument("--days", type=int)
    p.add_argument("--workers", type=int)
    p.add_argument("--top", type=int)
    p.add_argument("--sources")
    p.add_argument("--demo", action="store_true")
    p.add_argument("--snapshot", type=Path, help="reuse a saved, integrity-checked snapshot; no API collection")
    p.add_argument("--task", default="Identify promising categories and original research questions to validate with prospective customers.")
    p.add_argument("--scan-only", action="store_true", help="collect and score, no AI model")
    group = p.add_mutually_exclusive_group()
    group.add_argument("--model", help="HarnessKit provider:model")
    group.add_argument("--agent", choices=["codex", "claude-code"], help="Codex via official HarnessKit MCP, or Claude Code ladder")
    p.add_argument("--codex-model", help="optional Codex CLI model override; default uses the CLI's configured model")
    p.add_argument("--codex-timeout", type=int, default=600, help="outer Codex process timeout in seconds (60..1800)")
    p.add_argument("--max-steps", type=int, default=18)
    args = p.parse_args()
    if not args.scan_only and not (args.model or args.agent):
        p.error("provide --model, --agent codex, --agent claude-code, or --scan-only")
    if args.snapshot and (args.demo or any(getattr(args, name) is not None
                           for name in ("scale", "days", "workers", "top", "sources"))):
        p.error("--snapshot cannot be combined with collection overrides or --demo")
    if args.max_steps < 1 or args.max_steps > 100:
        p.error("--max-steps must be 1..100")
    if args.agent == "codex" and args.max_steps != 18:
        p.error("Codex's MCP run uses the budgets in kit.json; --max-steps is for embedded/Claude runs")
    if args.codex_model and args.agent != "codex":
        p.error("--codex-model requires --agent codex")
    if not 60 <= args.codex_timeout <= 1800:
        p.error("--codex-timeout must be 60..1800")
    out = ROOT/".market/runs"/(datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")+"-"+uuid4().hex[:8])
    if args.snapshot:
        try:
            doc = load_saved_snapshot(args.snapshot.resolve())
            export(doc, out)
        except (OSError, ValueError, KeyError, TypeError) as exc:
            print(f"Could not resume snapshot: {exc}", file=sys.stderr)
            return 2
        print(f"Reused {len(doc['records'])} signals; report: {out/'report.md'}", flush=True)
        if args.scan_only:
            return 0
    else:
        cmd = [sys.executable, str(ROOT/"market.py"), "--config", str(args.config.resolve()), "--out", str(out)]
        for name in ["scale", "days", "workers", "top", "sources"]:
            value = getattr(args, name)
            if value is not None:
                cmd.extend(["--"+name, str(value)])
        if args.demo:
            cmd.append("--demo")
        rc = subprocess.run(cmd, cwd=ROOT).returncode
        if rc or args.scan_only:
            return rc
    hk = find_harnesskit()
    if not hk:
        print("HarnessKit CLI not found. Run python3 install_harnesskit.py from your terminal.", file=sys.stderr)
        print("Resume without recollection:", file=sys.stderr)
        print("  " + resume_command(out, args), file=sys.stderr)
        return 2
    if args.agent == "codex":
        rc = run_codex(hk, out, args.task, args.codex_model, args.codex_timeout)
        if rc:
            print("Resume the saved snapshot without new collection:", file=sys.stderr)
            print("  " + resume_command(out, args), file=sys.stderr)
        return rc
    env = dict(os.environ, MARKET_SNAPSHOT=str(out/"snapshot.json"))
    env.pop("HK_DRY_RUN", None)
    # Keep each run's immutable snapshot isolated; no model-driven fetching.
    cmd = [hk, "--project", str(ROOT), "run", "--harness", str(KIT), "--task", args.task,
           "--max-steps", str(args.max_steps), "--memory", "run", "--out", str(out/"harness-result.json")]
    cmd += ["--model", args.model] if args.model else ["--agent", args.agent]
    result = subprocess.run(cmd, cwd=ROOT, env=env)
    if not (out/"agent-findings.json").is_file():
        if args.agent == "claude-code" and authentication_failed(out/"harness-result.json"):
            print("Claude Code authentication failed before analysis. Re-authenticate in your terminal:", file=sys.stderr)
            print("  claude auth login\n  claude auth status", file=sys.stderr)
        elif result.returncode:
            print(f"HarnessKit exited with status {result.returncode}. Inspect the result.", file=sys.stderr)
        else:
            print("No evidence-gate-verified findings landed. Inspect the HarnessKit result.", file=sys.stderr)
        print("Resume the saved snapshot without new collection:", file=sys.stderr)
        print("  " + resume_command(out, args), file=sys.stderr)
        return result.returncode or 3
    if result.returncode:
        return result.returncode
    # Landing itself checks support and exact evidence, independent of CLI exit code.
    print("Agent research questions:", out/"agent-report.md")
    return 0


if __name__ == "__main__":
    sys.exit(main())
