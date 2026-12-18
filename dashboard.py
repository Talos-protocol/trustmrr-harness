"""Render a single-file, offline market dashboard from an existing snapshot."""
from html import escape
from math import isfinite
from urllib.parse import urlsplit


def h(value):
    return escape(str(value if value is not None else "—"), quote=True)


def score(value):
    return min(100.0, max(0.0, float(value))) if isinstance(value, (int, float)) and isfinite(value) else 0.0


def link(record):
    name = h(record.get("title", "Untitled"))
    try:
        url = str(record.get("url", ""))
        parsed = urlsplit(url)
        if parsed.scheme == "https" and parsed.hostname and not parsed.username and not parsed.password:
            return f'<a href="{h(url)}" target="_blank" rel="noopener noreferrer">{name}</a>'
    except ValueError:
        pass
    return name


def money(value):
    return f"${value:,.0f}" if isinstance(value, (int, float)) and isfinite(value) else "—"


def options(values):
    return '<option value="">All</option>' + "".join(f'<option value="{h(v)}">{h(v)}</option>' for v in sorted(set(values)))


def render(doc):
    records = doc["records"]
    trends = doc["trends"]
    statuses = doc["sources"]
    demo = doc.get("demo") is True
    ranked = "".join(
        f'<div class="rank"><div class="rank-label"><strong>{h(t["label"])}</strong><span>{score(t["score"]):.1f}/100</span></div>'
        f'<div class="track"><div class="fill" style="width:{score(t["score"]):.1f}%"></div></div>'
        f'<div class="rank-meta">{h(t["recent_count"])} recent · {h(t["previous_count"])} prior · {h(t["snapshot_count"])} undated · median verified MRR {money(t.get("median_verified_mrr_usd"))} (n={h(t.get("verified_mrr_count", 0))})</div></div>'
        for t in trends
    ) or '<p>No ranked categories in this sample.</p>'
    coverage = "".join(
        f'<div class="source"><strong>{h(s["source"])}</strong><span>{h(s["status"])} · {h(s["records"])} records</span><small>{h(s.get("note", ""))}</small></div>'
        for s in statuses
    )
    table = "".join(
        f'<tr data-source="{h(r.get("source", ""))}" data-category="{h(r.get("category", ""))}">'
        f'<td>{link(r)}<small>{h(r.get("id"))}</small></td><td>{h(r.get("source"))}</td><td>{h(r.get("category"))}</td>'
        f'<td>{h(r.get("window"))}</td><td>{money(r.get("mrr_usd"))}</td><td>{h(r.get("revenue_basis"))}</td></tr>'
        for r in records
    )
    limitations = "".join(f'<li>{h(x)}</li>' for x in doc.get("limitations", []))
    title = "Synthetic demo · not live data" if demo else "Live sample · keep private"
    return f'''<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">
<title>TrustMRR Harness — market dashboard</title>
<style>
:root{{--bg:#0b1220;--panel:#121f30;--border:#2b3d51;--fg:#ecf3fc;--muted:#a4b7ca;--accent:#50e3bc;--warning:#ffdf99; color-scheme:dark}}
*{{box-sizing:border-box}}body{{margin:0;background:var(--bg);color:var(--fg);font:15px/1.5 system-ui,sans-serif}}main{{max-width:1176px;margin:auto;padding:32px 24px 56px}}
header{{display:flex;align-items:center;justify-content:space-between;gap:12px;flex-wrap:wrap;border-bottom:1px solid var(--border);padding-bottom:18px}}.brand{{font-weight:700;letter-spacing:.02em}}.marker{{color:var(--accent);font-size:22px}}.flag{{font-weight:650;background:#332a1b;color:var(--warning);border:1px solid #665331;border-radius:6px;padding:7px 12px;font-size:13px}}
h1{{font-size:clamp(32px,5vw,51px);line-height:1.12;letter-spacing:-.04em;margin:30px 0 8px}}h2{{font-size:21px;letter-spacing:-.02em;margin:0 0 16px}}p,small,.muted{{color:var(--muted)}}small{{display:block;font-size:12px;overflow-wrap:anywhere}}.metrics{{display:grid;grid-template-columns:repeat(auto-fit,minmax(145px,1fr));gap:12px;margin:26px 0}}
.metric,section{{background:var(--panel);border:1px solid var(--border);border-radius:12px;padding:20px}}.metric b{{display:block;font-size:30px;letter-spacing:-.04em;font-variant-numeric:tabular-nums}}.layout{{display:grid;grid-template-columns:1.55fr 1fr;gap:14px;margin-bottom:14px}}.rank{{padding:12px 0;border-bottom:1px solid var(--border)}}.rank:last-child{{border:0}}.rank-label{{display:flex;justify-content:space-between;gap:12px}}.rank-label span{{color:var(--accent);font-variant-numeric:tabular-nums}}.track{{background:#24354a;height:8px;border-radius:8px;margin:8px 0}}.fill{{background:var(--accent);height:8px;border-radius:8px}}.rank-meta{{font-size:12px;color:var(--muted)}}.source{{display:grid;gap:3px;padding:10px 0;border-bottom:1px solid var(--border)}}.source:last-child{{border:0}}.source span{{font-size:13px;color:var(--accent)}}
.filters{{display:grid;grid-template-columns:2fr 1fr 1fr;gap:10px;margin:14px 0}}label{{display:grid;gap:5px;font-size:13px;color:var(--muted)}}input,select{{min-width:0;font:inherit;color:var(--fg);background:#0d1726;border:1px solid var(--border);padding:10px;border-radius:7px}}input:focus,select:focus,a:focus{{outline:2px solid var(--accent);outline-offset:2px}}
.table-wrap{{overflow:auto;max-height:520px}}table{{border-collapse:collapse;width:100%;text-align:left;font-size:13px}}td,th{{padding:10px;border-bottom:1px solid var(--border);vertical-align:top}}th{{position:sticky;top:0;background:#1a293b;color:var(--muted)}}tr[hidden]{{display:none}}a{{color:var(--accent);text-decoration:none}}a:hover{{text-decoration:underline}}details{{margin-top:14px}}summary{{cursor:pointer;color:var(--muted)}}code{{overflow-wrap:anywhere;color:var(--muted)}}footer{{margin-top:18px}}@media(max-width:720px){{.layout,.filters{{grid-template-columns:1fr}}main{{padding:20px 14px}}section{{padding:14px}}}}@media print{{:root{{color-scheme:light;--bg:#fff;--panel:#fff;--fg:#111;--muted:#444;--border:#ccc;--accent:#195f52}}.table-wrap{{max-height:none}}th{{background:white}}}}
</style></head><body><main>
<header><div class="brand"><span class="marker" aria-hidden="true">◈</span> TRUSTMRR HARNESS / MARKET RADAR</div><div class="flag">{title}</div></header>
<h1>Indie market signals</h1><p>As of {h(doc["as_of"])} · {h(doc["settings"]["scale"])} profile · {h(doc["settings"]["days"])}-day comparison windows</p>
<div class="metrics"><div class="metric"><small>Signals</small><b>{len(records):,}</b></div><div class="metric"><small>Ranked categories</small><b>{len(trends)}</b></div><div class="metric"><small>Sources sampled</small><b>{len(statuses)}</b></div><div class="metric"><small>API requests</small><b>{sum(s.get("requests", 0) for s in statuses)}</b></div></div>
<div class="layout"><section><h2>Category rankings</h2><p class="muted">Composite scores compare this sample, not market size or proven demand.</p>{ranked}</section><section><h2>Source coverage</h2>{coverage}</section></div>
<section><h2>Evidence explorer</h2><div class="filters"><label>Search evidence<input id="query" type="search" placeholder="Title, identifier, category"></label><label>Source<select id="source">{options(r.get("source", "") for r in records)}</select></label><label>Category<select id="category">{options(r.get("category", "") for r in records)}</select></label></div>
<p id="count" role="status" aria-live="polite">Showing {len(records)} of {len(records)} signals</p><div class="table-wrap" tabindex="0" aria-label="Evidence table"><table><thead><tr><th scope="col">Evidence</th><th scope="col">Source</th><th scope="col">Category</th><th scope="col">Window</th><th scope="col">MRR</th><th scope="col">Revenue basis</th></tr></thead><tbody id="evidence">{table}</tbody></table></div><details><summary>Methodology and limitations</summary><ul>{limitations}</ul></details></section>
<footer><small>Snapshot <code>{h(doc.get("snapshot_id"))}</code> · Generated locally. No external scripts, tracking or network requests on load.</small></footer>
</main><script>
const query=document.getElementById('query'),source=document.getElementById('source'),category=document.getElementById('category'),rows=Array.from(document.querySelectorAll('#evidence tr')),count=document.getElementById('count');
function filter(){{const q=query.value.trim().toLowerCase();let visible=0;for(const row of rows){{row.hidden=!(row.textContent.toLowerCase().includes(q)&&(!source.value||row.dataset.source===source.value)&&(!category.value||row.dataset.category===category.value));if(!row.hidden)visible++;}}count.textContent='Showing '+visible+' of '+rows.length+' signals';}}
query.addEventListener('input',filter);source.addEventListener('change',filter);category.addEventListener('change',filter);
</script></body></html>'''
