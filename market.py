"""Collect repeatable market signals, compute rankings, and export a snapshot."""
from __future__ import annotations

import argparse
import csv
import hashlib
import io
import json
import math
import os
import re
import statistics
import sys
import tempfile
import tomllib
from urllib.parse import urlsplit
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timedelta, timezone
from pathlib import Path

from sources import collect, date, iso, record
from dashboard import render as render_dashboard

ROOT = Path(__file__).resolve().parent
KINDS = {"hn", "github", "producthunt", "producthunt_mcp", "trustmrr", "trustmrr_discovery", "file", "rss", "json"}
COMPONENTS = {"presence", "momentum", "breadth", "engagement", "revenue"}


def load_config(path, scale=None, days=None, workers=None, top=None, sources=None):
    cfg = tomllib.loads(Path(path).read_text())
    market = cfg["market"]
    selected_scale = scale or market["scale"]
    if selected_scale not in cfg["scales"]:
        raise ValueError(f"unknown scale: {selected_scale}")
    settings = {**market, **cfg["scales"][selected_scale], "scale": selected_scale}
    settings.setdefault("mcp_requests_per_source", min(100, max(5, settings["requests_per_source"] + 3)))
    for k, v in (("days", days), ("workers", workers), ("top", top)):
        if v is not None:
            settings[k] = v
    def integer(key, obj, lo, hi):
        v = obj.get(key)
        if type(v) is not int or not lo <= v <= hi:
            raise ValueError(f"{key} must be an integer from {lo} to {hi}")
    for k, lo, hi in [("days", 1, 365), ("workers", 1, 12), ("top", 1, 30),
                      ("timeout_seconds", 1, 120), ("records_per_source", 2, 2000),
                      ("requests_per_source", 2, 100), ("mcp_requests_per_source", 5, 100), ("max_total_requests", 1, 300)]:
        integer(k, settings, lo, hi)
    configured = cfg["sources"]
    if sources is not None:
        unknown = set(sources) - configured.keys()
        if unknown:
            raise ValueError(f"unknown sources: {', '.join(sorted(unknown))}")
        disabled = [x for x in sources if not configured[x].get("enabled")]
        if disabled:
            raise ValueError(f"enable sources in config first: {', '.join(disabled)}")
    active = {name: spec for name, spec in configured.items()
              if spec.get("enabled") is True and (sources is None or name in sources)}
    if not active:
        raise ValueError("no enabled sources")
    if len(active) > 20:
        raise ValueError("at most 20 enabled sources per scan")
    ph = [spec for spec in active.values() if spec.get("kind") in {"producthunt", "producthunt_mcp"}]
    if len(ph) > 1:
        raise ValueError("select only one Product Hunt adapter to avoid double-counting")
    tm = [spec for spec in active.values() if spec.get("kind") in {"trustmrr", "trustmrr_discovery"}]
    if len(tm) > 1:
        raise ValueError("select only one TrustMRR adapter to avoid double-counting")
    total = 0
    for name, spec in active.items():
        if not re.fullmatch(r"[a-z0-9][a-z0-9_-]{0,39}", name):
            raise ValueError(f"invalid source name: {name}")
        if spec.get("kind") not in KINDS:
            raise ValueError(f"invalid adapter for {name}")
        if spec["kind"] in {"json", "rss"}:
            host = urlsplit(spec.get("url", "")).hostname or ""
            if any(host == domain or host.endswith("." + domain) for domain in ("trustmrr.com", "producthunt.com")):
                raise ValueError(f"use the dedicated permission-gated adapter for {name}")
        for k, lo, hi in [("limit", 2, 2000), ("max_requests", 2, 100), ("rpm", 1, 60)]:
            if k in spec:
                integer(k, spec, lo, hi)
        if spec["kind"] == "producthunt_mcp":
            if "max_requests" in spec:
                integer("max_requests", spec, 5, 100)
            if "items_per_day" in spec:
                integer("items_per_day", spec, 1, 20)
        total += {"file": 0, "rss": 1, "trustmrr_discovery": 1}.get(spec["kind"],
                       spec.get("max_requests", settings["mcp_requests_per_source"]
                                if spec["kind"] == "producthunt_mcp" else settings["requests_per_source"]))
    if total > settings["max_total_requests"]:
        raise ValueError(f"enabled sources reserve {total} requests; scale cap is {settings['max_total_requests']}. Lower per-source limits or increase the cap.")
    weights = cfg["weights"]
    if set(weights) != COMPONENTS or any(type(v) not in (int, float) or not math.isfinite(v) or v < 0 for v in weights.values()) or sum(weights.values()) <= 0:
        raise ValueError("weights must contain all five finite nonnegative components and at least one positive value")
    categories = cfg["categories"]
    if not categories or "other" in categories:
        raise ValueError("configure categories; 'other' is reserved")
    aliases = set()
    for slug, definition in categories.items():
        if not re.fullmatch(r"[a-z0-9][a-z0-9_-]{0,39}", slug):
            raise ValueError("category keys must be lowercase slugs")
        if not isinstance(definition.get("label"), str) or not definition["label"].strip():
            raise ValueError(f"missing label for {slug}")
        for key in ("keywords", "aliases"):
            if not isinstance(definition.get(key, []), list) or not all(isinstance(x, str) and x.strip() for x in definition.get(key, [])):
                raise ValueError(f"invalid {key} for {slug}")
        names = {a.casefold() for a in [slug, *definition.get("aliases", [])]}
        if names & aliases:
            raise ValueError(f"overlapping aliases for {slug}")
        aliases |= names
    return settings, active, weights, categories


def classify(row, categories):
    source = row["source_category"].casefold()
    for slug, spec in categories.items():
        if source and source in {slug, *(x.casefold() for x in spec.get("aliases", []))}:
            return slug
    text = f"{row['title']} {row['description']}".casefold()
    counts = {slug: sum(bool(re.search(r"(?<!\w)" + re.escape(word.casefold()) + r"(?!\w)", text))
                        for word in spec.get("keywords", [])) for slug, spec in categories.items()}
    if not counts or max(counts.values()) == 0:
        return "other"
    return sorted(counts, key=lambda s: (-counts[s], s))[0]


def median(values):
    values = [v for v in values if v is not None]
    return round(statistics.median(values), 2) if values else None


def average(values):
    return sum(values)/len(values) if values else None


def aggregate(rows, statuses, weights, categories, top):
    # Only successful, populated, comparable windows contribute to momentum.
    good = {s["source"] for s in statuses if s["status"] == "ok"}
    recent = [r for r in rows if r["window"] == "recent"]
    previous = [r for r in rows if r["window"] == "previous"]
    current = [r for r in rows if r["window"] != "previous"]
    by_source = {s: [r for r in current if r["source"] == s] for s in {r["source"] for r in current}}
    comparable = {s for s in good if any(r["source"] == s for r in recent)
                  and any(r["source"] == s for r in previous)}
    engagement = {}
    for s, group in by_source.items():
        vals = sorted(r["engagement"] for r in group if r["engagement"] is not None and r["window"] == "recent")
        if vals:
            from bisect import bisect_left, bisect_right
            for r in group:
                v = r["engagement"]
                if v is not None and r["window"] == "recent":
                    engagement[r["id"]] = (bisect_left(vals, v)+bisect_right(vals, v))/2/len(vals)
    result = []
    for cat in sorted({r["category"] for r in current}):
        if cat == "other":
            continue  # unclassified is visible in coverage but isn't a trend
        cur = [r for r in current if r["category"] == cat]
        rec = [r for r in cur if r["window"] == "recent"]
        prev = [r for r in previous if r["category"] == cat]
        snap = [r for r in cur if r["window"] == "snapshot"]
        sources = sorted({r["source"] for r in cur})
        presence = average([sum(r["category"] == cat for r in group)/len(group)
                            for group in by_source.values()])
        deltas = []
        for s in sorted(comparable):
            now = [r for r in recent if r["source"] == s]
            before = [r for r in previous if r["source"] == s]
            deltas.append(sum(r["category"] == cat for r in now)/len(now) -
                          sum(r["category"] == cat for r in before)/len(before))
        delta = average(deltas)
        verified = [r for r in cur if r["revenue_basis"].startswith("payment-provider verified")]
        growth = [r["revenue_growth_30d_pct"] for r in verified if r["revenue_growth_30d_pct"] is not None]
        scoring_growth = [r["revenue_growth_30d_pct"] for r in verified
                          if r["revenue_growth_30d_pct"] is not None
                          and "fastestGrowingStartups" not in r.get("discovery_groups", "")]
        components = {"presence": presence,
                      "momentum": None if delta is None else (delta + 1)/2,
                      "breadth": len(sources)/len(by_source),
                      "engagement": average([engagement[r["id"]] for r in rec if r["id"] in engagement]),
                      "revenue": sum(v > 0 for v in scoring_growth)/len(scoring_growth) if scoring_growth else None}
        valid = {k: v for k,v in components.items() if v is not None and weights[k] > 0}
        denom = sum(weights[k] for k in valid)
        score = round(100*sum(weights[k]*v for k,v in valid.items())/denom, 1) if denom else None
        # Evidence is diversified by source in the report, not selected by revenue.
        ranked = sorted(cur, key=lambda r: (-(engagement.get(r["id"], 0)), r["id"]))
        first = [next(r for r in ranked if r["source"] == s) for s in sources]
        picked = (first + [r for r in ranked if r not in first])[:6]
        confidence = "higher sample coverage" if len(cur) >= 10 and len(sources) >= 2 and len(comparable & set(sources)) >= 2 else "limited sample coverage"
        result.append({"id": cat, "label": categories[cat]["label"], "score": score,
                       "recent_count": len(rec), "previous_count": len(prev), "snapshot_count": len(snap),
                       "sources": sources, "comparable_sources": sorted(comparable),
                       "share_change_pp": round(delta*100, 2) if delta is not None else None,
                       "median_verified_mrr_usd": median([r["mrr_usd"] for r in verified]),
                       "verified_mrr_count": sum(r["mrr_usd"] is not None for r in verified),
                       "median_verified_revenue_growth_pct": median(growth),
                       "verified_growth_count": len(growth),
                       "components": {k: round(v, 4) if v is not None else None for k,v in components.items()},
                       "coverage": confidence, "evidence_ids": [r["id"] for r in picked]})
    result.sort(key=lambda t: (-(t["score"] if t["score"] is not None else -1), -t["recent_count"], t["id"]))
    return result[:top]


def demo_data(active, now, days):
    """Entirely synthetic, dates relative to requested as-of; no live claims."""
    rows, statuses = [], []
    sample = {"ai": (8, 3), "developer-tools": (6, 4), "productivity": (5, 5),
              "marketing": (2, 5), "design": (2, 1)}
    for s, spec in active.items():
        revenue_snapshot = spec["kind"] in {"trustmrr", "trustmrr_discovery"}
        n = 0
        for cat, counts in sample.items():
            for idx, (win, count) in enumerate(zip(("recent", "previous"), counts)):
                if revenue_snapshot and idx:
                    continue
                for i in range(count if not revenue_snapshot else min(count, 2)):
                    n += 1
                    window = "snapshot" if revenue_snapshot else win
                    url = f"https://example.com/demo/{s}/{n}"
                    r = record(s, n, f"Demo {cat} signal {n}", url, "Synthetic example only",
                               timestamp=None if window == "snapshot" else now - timedelta(days=idx*days, hours=(i+1)/10*days*24),
                               category=cat, engagement=n if window != "snapshot" else None,
                               mrr=100*n if revenue_snapshot else None, growth=2*n-6 if revenue_snapshot else None,
                               basis="payment-provider verified (synthetic simulation)" if revenue_snapshot else "none")
                    r["window"] = window
                    rows.append(r)
        statuses.append({"source": s, "kind": "synthetic", "status": "ok", "requests": 0, "records": n,
                         "sample_limited": True, "note": "Synthetic demonstration, not collected data",
                         "windows": {w: sum(r["source"] == s and r["window"] == w for r in rows)
                                     for w in ("recent","previous","snapshot")}})
    return rows, statuses


def digest(obj):
    return hashlib.sha256(json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()).hexdigest()


def snapshot(settings, active, weights, categories, root, as_of, demo=False):
    days = settings["days"]
    windows = {"recent": (as_of - timedelta(days=days), as_of),
               "previous": (as_of - timedelta(days=days*2), as_of - timedelta(days=days))}
    if demo:
        rows, statuses = demo_data(active, as_of, days)
        # Demo still obeys each source's record limit.
        kept = []
        for source, spec in active.items():
            limit = spec.get("limit", settings["records_per_source"])
            quotas = {"recent": (limit+1)//2, "previous": limit//2, "snapshot": limit}
            if spec["kind"] in {"trustmrr", "trustmrr_discovery"}:
                quotas = {"recent": 0, "previous": 0, "snapshot": min(limit, 50 if spec["kind"] == "trustmrr_discovery" else 30)}
            if spec["kind"] == "producthunt_mcp":
                requests = spec.get("max_requests", settings["mcp_requests_per_source"])
                cap = min(limit//2, max(0, (requests-3)//2)*spec.get("items_per_day",8))
                quotas = {"recent": cap, "previous": cap, "snapshot": 0}
            for w, q in quotas.items():
                kept.extend([r for r in rows if r["source"] == source and r["window"] == w][:q])
            status = next(s for s in statuses if s["source"] == source)
            status["records"] = sum(r["source"] == source for r in kept)
            status["windows"] = {w: sum(r["source"] == source and r["window"] == w for r in kept) for w in quotas}
        rows = kept
    else:
        if {"trustmrr", "trustmrr_discovery"} & {s["kind"] for s in active.values()} and as_of.date() != datetime.now(timezone.utc).date():
            raise ValueError("TrustMRR supplies a current snapshot, not a historical as-of view")
        with ThreadPoolExecutor(max_workers=settings["workers"]) as pool:
            futures = [pool.submit(collect, name, opts, settings, windows, root) for name, opts in active.items()]
            rows, statuses = [], []
            for future in futures:
                data, status = future.result()
                rows.extend(data)
                statuses.append(status)
    for row in rows:
        row["category"] = classify(row, categories)
    rows.sort(key=lambda r: r["id"])
    trends = aggregate(rows, statuses, weights, categories, settings["top"])
    doc = {"schema_version": 1, "demo": demo, "as_of": iso(as_of), "settings": settings,
           "windows": {k: {"start": iso(lo), "end_exclusive": iso(hi)} for k,(lo,hi) in windows.items()},
           "weights": weights, "configuration_id": digest({"settings": settings, "sources": active, "weights": weights, "categories": categories}),
           "sources": statuses, "records": rows, "trends": trends,
           "unclassified_count": sum(r["category"] == "other" for r in rows),
           "limitations": [
               "Rankings describe a bounded, selected sample, not the entire indie-developer market.",
               "Show HN, Product Hunt and GitHub activity are attention proxies; indie ownership and commercial demand are not verified.",
               "Current and previous windows are equal-length UTC event-date slices; engagement is observed at scan time, not historical engagement.",
               "Product Hunt MCP samples complete Pacific-day leaderboards; their observation dates use local noon as a day marker, not an exact release time. Points reflect ranked launches, not all launches.",
               "Revenue snapshots have no launch date; they contribute to presence and verified revenue signals, not event momentum.",
               "TrustMRR public discovery is selected for recent additions and high growth. Its verified revenue metrics describe that biased sample, not market-wide typical revenue or growth. Fastest-growing group members are excluded from the revenue score component.",
               "Momentum is a change in category share within comparable source samples, not market growth; missing signals are omitted and weights renormalized.",
               "Records deduplicate within each source by native ID; cross-source mentions can refer to the same product.",
               "Categories use configurable keyword rules; unclassified records are excluded from trend rankings.",
               "Source errors and limits can bias samples. No report predicts profitability."]}
    doc["snapshot_id"] = digest(doc)
    return doc


def write(path, data):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    # Atomic replace so the harness never reads a partly written snapshot.
    with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=path.parent, delete=False) as f:
        name = f.name
        f.write(data)
    try:
        os.replace(name, path)
    finally:
        if os.path.exists(name):
            os.unlink(name)


def md(value):
    return str(value).replace("\\", "\\\\").replace("|", "\\|").replace("[", "\\[").replace("]", "\\]").replace("<", "&lt;").replace(">", "&gt;").replace("\n", " ")


def report(doc, analysis=None):
    d = doc
    mode = "SYNTHETIC DEMO — NOT LIVE DATA" if d["demo"] else "Bounded live-source sample"
    lines = ["# Indie Market Radar", "", f"**{mode}** · as of {d['as_of']}", "",
             f"Scale: {d['settings']['scale']} · {d['settings']['days']}-day windows · {len(d['records'])} signals · {d['unclassified_count']} unclassified",
             "", "## Coverage", "",
             "| Source | Status | Recent | Previous | Snapshot | Requests | Limited | Note |",
             "|---|---|---:|---:|---:|---:|---|---|"]
    for s in d["sources"]:
        w = s["windows"]
        lines.append(f"| {md(s['source'])} | {s['status']} | {w.get('recent',0)} | {w.get('previous',0)} | {w.get('snapshot',0)} | {s['requests']} | {'yes' if s['sample_limited'] else 'no'} | {md(s['note'])} |")
    for s in d["sources"]:
        if s.get("sampled_days"):
            lines += ["", f"**{md(s['source'])} sampled leaderboard days (Pacific):** " +
                      "; ".join(f"{md(win)}: {', '.join(days)}" for win,days in s["sampled_days"].items())]
    lines += ["", "## Category rankings", "", "| Category | Score / 100 | Recent | Prior | Snapshot | Share Δ (pp) | Sources | Median verified MRR (n) |",
              "|---|---:|---:|---:|---:|---:|---:|---:|"]
    def value(x):
        return "—" if x is None else x
    for t in d["trends"]:
        mrr = "—" if t["median_verified_mrr_usd"] is None else f"${t['median_verified_mrr_usd']:,.2f} ({t['verified_mrr_count']})"
        lines.append(f"| {md(t['label'])} | {value(t['score'])} | {t['recent_count']} | {t['previous_count']} | {t['snapshot_count']} | {value(t['share_change_pp'])} | {len(t['sources'])} | {mrr} |")
    if not d["trends"]:
        lines += ["", "No classified current evidence. Check coverage or broaden the source configuration."]
    records = {r["id"]: r for r in d["records"]}
    lines += ["", "## Evidence by category", ""]
    for t in d["trends"]:
        lines += [f"### {md(t['label'])}", f"{t['coverage']}; comparable sources: {', '.join(t['comparable_sources']) or 'none'}.",
                  "Component values: " + ", ".join(f"{k}: {value(v)}" for k,v in t["components"].items()),
                  f"Median verified 30-day revenue growth: {value(t['median_verified_revenue_growth_pct'])}% (n={t['verified_growth_count']})" if t["verified_growth_count"] else "Verified revenue growth: not available.", ""]
        for eid in t["evidence_ids"]:
            r = records[eid]
            lines.append(f"- {md(r['title'])} — {md(r['source'])}, {r['window']} · {md(r['url'])} · ID: `{eid}`")
        lines.append("")
    if analysis is not None:
        lines += ["## Research questions (agent suggestions, not established facts)", ""]
        for item in analysis["findings"]:
            lines.append(f"- **{md(next(t['label'] for t in d['trends'] if t['id'] == item['trend_id']))}** / {item['action']}: {md(item['question'])}")
            lines.extend(f"  - Evidence: {md(records[e]['url'])}" for e in item["evidence_ids"])
        lines.append("")
    lines += ["## Method and limitations", "", *[f"- {x}" for x in d["limitations"]],
              "", "Weights: " + ", ".join(f"{k}={v}" for k,v in d["weights"].items()),
              "", f"Configuration ID: `{d.get('configuration_id', 'not recorded')}`",
              f"Snapshot ID: `{d['snapshot_id']}`", ""]
    return "\n".join(lines)


def export(doc, out):
    write(out / "report.md", report(doc))
    write(out / "dashboard.html", render_dashboard(doc))
    if doc["records"]:
        with io.StringIO(newline="") as f:
            writer = csv.DictWriter(f, fieldnames=list(dict.fromkeys(k for r in doc["records"] for k in r)))
            writer.writeheader()
            for r in doc["records"]:
                # Prevent spreadsheet formula injection from untrusted source strings.
                writer.writerow({k: "'" + v if isinstance(v, str) and v.lstrip().startswith(("=", "+", "-", "@")) else v for k,v in r.items()})
            write(out / "signals.csv", f.getvalue())
    else:
        write(out / "signals.csv", "id,source,title,url,date,category,window\n")
    write(out / "snapshot.json", json.dumps(doc, indent=2, ensure_ascii=False) + "\n")
    mode = "SYNTHETIC DEMO — NOT LIVE DATA" if doc.get("demo") else "LIVE SAMPLE — NOT A COMPLETE MARKET CENSUS"
    write(out / "README.md", "\n".join([
        "# Market research run", "", f"**{mode}**", "",
        "Start with [report.md](report.md) for source coverage, rankings, evidence and limitations.",
        "", "- [dashboard.html](dashboard.html): interactive offline evidence explorer; keep live data private.",
        "- [signals.csv](signals.csv): normalized observations; keep live data private.",
        "- [snapshot.json](snapshot.json): immutable evidence and configuration metadata.",
        "- agent-report.md / agent-findings.json: optional, only produced by accepted AI runs.",
        "- harness-result.json or Codex logs: optional execution records when applicable.",
        "", f"Snapshot ID: `{doc['snapshot_id']}`", "",
        "To re-analyze without fetching data, from the toolkit root, run:",
        "", "```sh", 'python3 run.py --snapshot "/path/to/this/snapshot.json" --agent codex',
        "```", "", "Replace the placeholder with the actual snapshot path.",
        "An evidence-gate pass verifies evidence references, not proven demand. Respect source terms.",
        ""
    ]))



def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--config", type=Path, default=ROOT/"market.toml")
    p.add_argument("--scale", help="profile name from the configuration")
    p.add_argument("--days", type=int)
    p.add_argument("--workers", type=int)
    p.add_argument("--top", type=int)
    p.add_argument("--sources", help="comma-separated names of enabled sources")
    p.add_argument("--as-of", help="UTC ISO timestamp; day-only means midnight UTC")
    p.add_argument("--out", type=Path, default=ROOT/".market/latest")
    p.add_argument("--demo", action="store_true", help="synthetic, offline, no network or credentials")
    p.add_argument("--list-sources", action="store_true")
    args = p.parse_args()
    try:
        if args.list_sources:
            for name, opts in tomllib.loads(args.config.read_text())["sources"].items():
                print(f"{name}: {opts['kind']} ({'enabled' if opts.get('enabled') else 'disabled'})")
            return 0
        settings, active, weights, categories = load_config(args.config, args.scale, args.days, args.workers, args.top,
                                                            [s.strip() for s in args.sources.split(",")] if args.sources else None)
        as_of = date(args.as_of) if args.as_of else datetime.now(timezone.utc).replace(microsecond=0)
        if as_of is None:
            raise ValueError("invalid --as-of timestamp")
        # Demo files must never overwrite the default live snapshot.
        out = ROOT/".market/demo" if args.demo and args.out == ROOT/".market/latest" else args.out
        doc = snapshot(settings, active, weights, categories, args.config.resolve().parent, as_of, args.demo)
        export(doc, out)
        print(f"{'DEMO' if args.demo else 'LIVE SAMPLE'}: {len(doc['records'])} signals, {len(doc['trends'])} categories. Report: {out/'report.md'}")
        for s in doc["sources"]:
            print(f"  {s['source']}: {s['status']}, {s['records']} records; {s['note']}")
        return 0 if doc["records"] else 2
    except (KeyError, OSError, ValueError, TypeError) as e:
        print(f"Configuration/scan error: {e}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
