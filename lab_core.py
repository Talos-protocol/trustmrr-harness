"""Idea Lab state, interview frontier, evidence checks and deterministic prototype renderer."""
from __future__ import annotations

import html
import json
from pathlib import Path

from market import digest, md, write

# Prerequisites make each interview round a frontier, not a fixed questionnaire.
QUESTIONS = {
    "customer": ((), "Who has the problem? Describe one narrow user segment and context.", "Start with a reachable individual or small team, not everyone."),
    "pain": ((), "What specific painful task happens today? What happens if it is not solved?", "Name one observable workflow and consequence, not a feature."),
    "alternative": (("customer", "pain"), "What do those users do instead, including doing nothing?", "Identify the actual workaround and why it persists."),
    "frequency": (("pain",), "When does the problem recur and how have you observed it?", "Use behavior from real users; say unknown if not observed."),
    "channel": (("customer",), "Where can you reach ten of these users without building first?", "Choose a specific community or direct interview channel."),
    "payment": (("alternative", "frequency"), "Who would pay, out of what budget, and what is your evidence?", "Treat willingness to pay as untested until users commit."),
    "mvp": (("alternative", "pain"), "What is the smallest workflow that would prove the idea is useful?", "One input, one meaningful transformation, one result."),
    "kill": (("channel", "payment", "mvp"), "What observable result would make you stop or pivot?", "Set an interview or test threshold before investing in a full build."),
    "constraints": (("mvp",), "What constraints matter (privacy, platform, time, cost, skill)?", "Prefer a small offline prototype with no irreversible actions."),
}


def frontier(answers):
    return [key for key, (deps, _, _) in QUESTIONS.items()
            if key not in answers and all(d in answers for d in deps)]


def sealed(obj, key):
    return {**obj, key: digest(obj)}


def verify(obj, key):
    return isinstance(obj, dict) and obj.get(key) == digest({k:v for k,v in obj.items() if k != key})


def make_bundle(state, snapshot_id, previous=None):
    return sealed({"case_id":state["id"], "idea":state["idea"], "answers":state["answers"],
                   "feedback":state["feedback"], "previous_review":previous,
                   "snapshot_id":snapshot_id}, "bundle_id")


def check_review(bundle, snapshot, sub):
    """Deterministic checks bind a proposal to exact input and real observation IDs."""
    def string(x, lo=1, hi=500):
        return isinstance(x,str) and lo <= len(x.strip()) <= hi and len(x) <= hi
    def keys(x, expected):
        return isinstance(x,dict) and set(x)==set(expected)
    def strings(x, lo, hi, maxlen=500):
        return isinstance(x,list) and lo<=len(x)<=hi and all(string(v,1,maxlen) for v in x)
    if not verify(bundle,"bundle_id") or snapshot.get("snapshot_id") != bundle["snapshot_id"]:
        return "Invalid review context."
    required = ["bundle_id","snapshot_id","verdict","summary","signals","risks","experiments","prototype"]
    if not keys(sub,required):
        return "Submit exactly the review schema."
    if sub["bundle_id"] != bundle["bundle_id"] or sub["snapshot_id"] != snapshot["snapshot_id"]:
        return "Bundle or snapshot ID mismatch."
    if sub["verdict"] not in ("test","pivot","hold") or not string(sub["summary"],8,600):
        return "Use test, pivot or hold with a concise hypothesis."
    current={r["id"] for r in snapshot["records"] if r["window"]!="previous"}
    if not isinstance(sub["signals"],list) or len(sub["signals"])>5:
        return "Use at most five candidate market signals."
    if sub["verdict"]=="test" and not sub["signals"]:
        return "A test verdict needs relevant evidence, otherwise choose hold or pivot."
    for signal in sub["signals"]:
        if not keys(signal,["hypothesis","evidence_ids"]) or not string(signal["hypothesis"],8,500):
            return "Each signal needs a hypothesis and supporting IDs."
        ids=signal["evidence_ids"]
        if not strings(ids,1,4,100) or len(set(ids))!=len(ids) or any(i not in current for i in ids):
            return "Unknown or non-current evidence ID; use market_evidence."
    if not strings(sub["risks"],2,6,400):
        return "Identify at least two distinct unverified assumptions or risks."
    experiments=sub["experiments"]
    if not isinstance(experiments,list) or not 1<=len(experiments)<=3:
        return "Provide one to three falsifiable experiments."
    for e in experiments:
        if not keys(e,["hypothesis","test","success_criterion"]) or not all(string(v,4,400) for v in e.values()):
            return "Each experiment needs a hypothesis, test and success criterion."
    proto=sub["prototype"]
    if not keys(proto,["name","goal","screens"]) or not string(proto["name"],1,80) or not string(proto["goal"],4,240):
        return "Provide a named, scoped prototype."
    if not isinstance(proto["screens"],list) or not 2<=len(proto["screens"])<=4:
        return "Provide two to four screens for one linear workflow."
    for page in proto["screens"]:
        if not keys(page,["title","body","fields","action"]) or not string(page["title"],1,80) or not string(page["body"],1,350) or not string(page["action"],1,40) or not strings(page["fields"],0,3,60):
            return "Each screen needs title, body, up to three field labels and an action."
    return None


def markdown_review(bundle, snapshot, sub):
    rows={r["id"]:r for r in snapshot["records"]}
    lines=["# Idea review", "", f"**Idea:** {md(bundle['idea'])}", f"**Verdict:** {sub['verdict'].upper()} (hypothesis, not proof)", "",
           ("**SYNTHETIC DEMO, NOT LIVE MARKET DATA**" if snapshot["demo"] else "**Bounded market sample, not proof of demand or profitability**"),
           f"Snapshot as of: {snapshot['as_of']}", "", md(sub["summary"]), "", "## Interview answers", ""]
    lines += [f"- **{k}**: {md(v)}" for k,v in bundle["answers"].items()]
    lines += ["", "## Source coverage", ""]
    lines += [f"- {md(s['source'])}: {s['status']}, {s['records']} records; {md(s['note'])}" for s in snapshot["sources"]]
    lines += ["", "## Candidate market signals", ""]
    for signal in sub["signals"]:
        lines.append(f"- Hypothesis: {md(signal['hypothesis'])}")
        lines.extend(f"  - {md(rows[i]['title'])} · {md(rows[i]['source'])} · {md(rows[i]['url'])} · `{i}`" for i in signal["evidence_ids"])
    if not sub["signals"]:
        lines.append("No relevant signals identified: do not interpret missing evidence as no competition.")
    lines += ["","## Risks and open assumptions","",*[f"- {md(r)}" for r in sub["risks"]],"","## Validation experiments",""]
    for e in sub["experiments"]:
        lines.extend([f"- {md(e['hypothesis'])}",f"  - Test: {md(e['test'])}",f"  - Success criterion: {md(e['success_criterion'])}"])
    proto=sub["prototype"]
    lines += ["","## Proposed throwaway prototype","",f"**{md(proto['name'])}** — {md(proto['goal'])}",""]
    lines += [f"{i+1}. {md(s['title'])}: {md(s['body'])}" for i,s in enumerate(proto["screens"])]
    lines += ["","This review validates provenance and format only, not the truth of hypotheses. A human must approve this revision before rendering the prototype.",
              f"Bundle: `{bundle['bundle_id']}`",f"Snapshot: `{snapshot['snapshot_id']}`",""]
    return "\n".join(lines)


def render_prototype(proto, path, demo=False):
    """Build a functional offline flow from constrained data. No generated executable code."""
    # JSON escaped to prevent script-tag injection; all values go through textContent.
    data=json.dumps(proto,ensure_ascii=True).replace("<","\\u003c").replace(">","\\u003e").replace("&","\\u0026")
    page="""<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Idea Lab · Prototype</title><style>
:root{font-family:Inter,ui-sans-serif,system-ui,sans-serif;color:#142829;background:#eff5f1}*{box-sizing:border-box}
body{margin:0;min-height:100vh;display:flex;justify-content:center;padding:32px 18px}
main{width:min(100%,720px);margin:auto}header{display:flex;align-items:center;gap:12px;justify-content:space-between;margin-bottom:18px}
header span{font-size:12px;font-weight:700;letter-spacing:.04em;color:#28665d}small{color:#546a65}
h1{font-size:32px;margin:10px 0;letter-spacing:-.04em}p{line-height:1.5;color:#46625c}section{background:#fff;border:1px solid #d1e3dc;border-radius:18px;padding:28px;box-shadow:0 9px 30px #193c3010}
.progress{height:4px;background:#dceae4;border-radius:4px;margin:0 0 22px;overflow:hidden}.progress i{display:block;height:100%;background:#287d68;transition:width .2s}
label{display:block;font-size:14px;font-weight:650;margin:15px 0 6px}input{font:inherit;padding:12px;border:1px solid #bccfc7;border-radius:8px;width:100%;background:#fbfdfb}
dl{font-size:14px;background:#f5faf7;padding:12px 16px;border-radius:8px;margin-top:18px}dt{font-weight:650;color:#46625c}dd{margin:2px 0 9px;overflow-wrap:anywhere}
footer{display:flex;gap:10px;flex-wrap:wrap;justify-content:space-between;margin-top:25px}button{font:inherit;font-weight:650;border-radius:9px;border:1px solid #bcd1c7;padding:11px 17px;cursor:pointer;background:#fff;color:#24594e}
button.primary{background:#195d50;color:#fff;border-color:#195d50}button:disabled{opacity:.35;cursor:default}#notice{margin-top:14px;font-size:13px}
@media(max-width:500px){section{padding:20px}h1{font-size:27px}}
</style></head><body><main><header><span>Idea Lab · PROTOTYPE</span><small id="mode"></small></header><h1 id="name"></h1><p id="goal"></p><section><div class="progress"><i id="progress"></i></div><small id="step"></small><h2 id="title"></h2><p id="body"></p><div id="fields"></div><dl id="summary" hidden></dl><p id="notice" aria-live="polite"></p><footer><button id="back">Back</button><button id="next" class="primary"></button></footer></section><p><small>Local interactive mockup. Inputs stay in browser memory; no requests, payments, sign-ups or real data processing.</small></p></main>
<script>
const spec=__DATA__, demo=__DEMO__; let index=0;const values=spec.screens.map(()=>[]);
const e=id=>document.getElementById(id);e('name').textContent=spec.name;e('goal').textContent=spec.goal;e('mode').textContent=demo?'Synthetic demo':'Concept test';
function paint(){const s=spec.screens[index];e('step').textContent='Step '+(index+1)+' of '+spec.screens.length;e('progress').style.width=(100*(index+1)/spec.screens.length)+'%';e('title').textContent=s.title;e('body').textContent=s.body;e('fields').replaceChildren();e('notice').textContent='';s.fields.forEach((label,j)=>{const l=document.createElement('label'),i=document.createElement('input');i.id='field-'+index+'-'+j;l.htmlFor=i.id;l.textContent=label;i.placeholder='Enter sample information';i.value=values[index][j]||'';i.addEventListener('input',()=>values[index][j]=i.value);e('fields').append(l,i)});const summary=e('summary');summary.replaceChildren();for(let n=0;n<index;n++){spec.screens[n].fields.forEach((label,j)=>{if(values[n][j]){const dt=document.createElement('dt'),dd=document.createElement('dd');dt.textContent=label;dd.textContent=values[n][j];summary.append(dt,dd)}})}summary.hidden=!summary.children.length;e('back').disabled=index===0;e('next').textContent=s.action}
e('back').onclick=()=>{if(index>0){index--;paint()}};e('next').onclick=()=>{if(index<spec.screens.length-1){index++;paint()}else{e('notice').textContent='Simulation complete. No real action was taken.';e('next').textContent='Restart demo';e('next').onclick=()=>{index=0;values.forEach(v=>v.length=0);e('next').onclick=next;paint()}}};const next=e('next').onclick;paint();
</script></body></html>"""
    write(path,page.replace("__DEMO__","true" if demo else "false").replace("__DATA__",data))
