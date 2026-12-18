# 14 · Kit cookbook

Four complete kits, each for a different shape of work. Every one is in [`examples/`](examples) with its scripts and samples, and passes `kit check --strict`. Copy the closest one and change it, or use them to see how the decisions are made.

| Kit | Shape of the work | Shows |
|---|---|---|
| [Review a change](#review-a-change) | read code, report findings | a read-only kit; checking that claims point at real things |
| [Add your rules to a built-in kit](#add-your-rules-to-a-built-in-kit) | data questions, with house rules | `extends`: one check on top of `analyze` |
| [Answer from your documents, with sources](#answer-from-your-documents-with-sources) | questions over a fixed set of pages | the `corpus` environment; "not found" as a right answer |
| [Act on the world, once](#act-on-the-world-once) | decide, then send | a tool, a proof check, irreversible landing |

Try any of them without a model:

```bash
git clone https://github.com/Talos-protocol/harnesskit && cd harnesskit/docs/guide/examples
npx harnesskit kit check pr-review-kit/kit.json --strict
```

## How to decide what a check should be

The same three questions settle every check in these kits:

1. **Can a program tell, on evidence nobody wrote for the occasion?** A file that doesn't exist, a total that exceeds a limit, a page that isn't in the handbook. Then it is a **hard** check: it blocks.
2. **Is it a matter of judgment, or evidence that may itself be wrong?** Tone, vagueness, a number that *might* be invented. Then it is **soft**: one round of feedback, never a blocked result.
3. **Does its pass settle that the result is right?** Then also mark it **`proof`**, and the [ladder](13-use-your-kit.md#what-the-ladder-does-with-your-kit) accepts the result without a second opinion. Most checks only show that nothing is visibly wrong; those are not proof.

A hard check that is wrong blocks good work every day. When in doubt, make it soft.

---

## Review a change

[`examples/pr-review-kit`](examples/pr-review-kit). An agent reads a change and reports problems. The risk with review agents is confident findings about code that isn't there, so the kit checks every finding's location.

**The decisions:**

| Decision | Why |
|---|---|
| `"read_only": true`, `"shell": false` | A reviewer must not be able to change what it reviews. |
| `findings.real` is **hard** | "This file has 8 lines and the finding cites line 412" is objective. |
| `verdict.consistent` is **hard** | Approving with an open bug is a contradiction a program can see. |
| `findings.specific` is **soft** | Whether a comment is vague is a judgment. It gets feedback once. |
| No `proof` check | Real locations don't prove the review is *right*. On the ladder, a second opinion may still be taken. |
| A `fingerprint` | Two reviews agree when they reach the same verdict on the same lines, so a second blind review can confirm the first. |
| Landing writes `REVIEW.md` | Repeatable, so not `irreversible`. |

The result's shape, from `kit.json`:

```json
{
  "name": "review",
  "schema": {
    "type": "object",
    "required": ["verdict", "summary", "findings"],
    "additionalProperties": false,
    "properties": {
      "verdict": { "type": "string", "enum": ["approve", "request_changes"] },
      "summary": { "type": "string", "minLength": 10 },
      "findings": {
        "type": "array",
        "items": {
          "type": "object",
          "required": ["file", "line", "severity", "comment"],
          "additionalProperties": false,
          "properties": {
            "file": { "type": "string" },
            "line": { "type": "integer", "minimum": 1 },
            "severity": { "type": "string", "enum": ["bug", "risk", "nit"] },
            "comment": { "type": "string", "minLength": 20 }
          }
        }
      }
    }
  }
}
```

The hard check, `findings.py`. It runs in the repository under review, so paths are checked against the real files:

```python
import json, os, sys

review = json.load(sys.stdin)
problems = []
for f in review["findings"]:
    path = f["file"]
    if os.path.isabs(path) or ".." in path.split("/"):
        problems.append(f"{path}: give the path from the repository root.")
        continue
    if not os.path.isfile(path):
        problems.append(f"{path}: there is no such file in the repository.")
        continue
    try:
        with open(path, encoding="utf-8", errors="replace") as fh:
            lines = sum(1 for _ in fh)
    except OSError as e:
        print(f"Cannot read {path}: {e}")
        sys.exit(2)  # could not run: not the review's fault
    if f["line"] > lines:
        problems.append(f"{path}:{f['line']}: the file has only {lines} lines.")
if problems:
    print("These findings point at places that do not exist:\n- " + "\n- ".join(problems))
    sys.exit(1)
```

Run it:

```bash
npx harnesskit run --harness pr-review-kit/kit.json --workspace path/to/repo --agent claude-code \
  --task "Review the change to src/cart.py: total() now takes a discount."
```

**Make it yours:**
- Give it the diff. Put `git diff main...` in the task, or add a tool whose command is `git diff "$(git merge-base HEAD main)"`.
- Post the review instead of writing a file: change `write_review.py` to call `gh pr review`, set `"irreversible": true`, and keep the `HK_DRY_RUN` branch.
- Add a house rule as a check: "every `bug` finding names the input that triggers it".
- For CI, see [Use your kit](13-use-your-kit.md#in-ci).

**Edge cases the samples cover:** a line past the end of the file, a file that doesn't exist, an approval with no findings (a right answer), changes requested over a nit only, a reviewer that never fixes its finding (the run ends `rejected`).

---

## Add your rules to a built-in kit

[`examples/sales-report-kit`](examples/sales-report-kit). The built-in [`analyze`](04-kits.md#analyze-questions-about-csv-or-sqlite-data) kit already answers questions about data with SQL, and checks that the SQL runs and that the answer's numbers come from its result. What it can't know is *your* rules: which orders count as revenue.

`"extends"` keeps everything the built-in kit has and adds yours. The whole spec:

```json
{
  "name": "sales-report",
  "version": "1",
  "extends": "analyze",
  "instructions": "House rules for sales figures:\n- Revenue counts only orders with status 'paid'. Refunded and pending orders are not revenue.\n- Orders with is_test = 1 are test orders. Never count them.\n- amount_cents is in cents. Report money in dollars with two decimals.",
  "checks": [
    { "id": "revenue.rules", "hard": true, "kind": "house_rules", "command": "python3 \"$HK_SPEC_DIR/rules.py\"" }
  ],
  "budgets": { "max_steps": 20 }
}
```

- `instructions` are **appended** to the built-in kit's own.
- The check gets the built-in kit's result: for `analyze`, `{"sql": "…", "answer": "…"}`.
- Its tools, brief, checks, finish tool and landing step (`answer.json`) all stay.

The check, `rules.py`:

```python
import json, re, sys

sql = re.sub(r"\s+", " ", json.load(sys.stdin)["sql"].lower())
if "orders" not in sql:
    sys.exit(0)  # the rules are about orders; other tables are not this check's business
problems = []
if not re.search(r"is_test\s*(=\s*0|<>\s*1|!=\s*1|is\s+not\s+1)|not\s+is_test", sql):
    problems.append("it counts test orders: filter on is_test = 0")
if re.search(r"\b(sum|avg|total)\s*\(", sql) and "amount_cents" in sql and not re.search(r"status\s*=\s*'paid'", sql):
    problems.append("it adds up orders that are not revenue: filter on status = 'paid'")
if problems:
    print("The final query breaks the house rules: " + "; ".join(problems) + ".")
    sys.exit(1)
```

Run it on a folder of CSV or SQLite files:

```bash
npx harnesskit run --harness sales-report-kit/kit.json --workspace sales-report-kit/data --agent claude-code \
  --task "What was our revenue in March 2026, in dollars?"
```

**The rule appears twice on purpose:** in the instructions, so the model gets it right the first time, and in the check, so a result that ignores it can't be accepted. Instructions make right results likely. Checks make wrong ones impossible to accept.

**Make it yours:**
- The same pattern works on `solve` ("no change may touch `migrations/`"), `locate` and `answer`.
- A text match on SQL is simple and has limits: it can't tell a filter in a subquery from one in the outer query. When the rule matters more, reconcile instead: run a second, known-good query in the check and compare totals.
- To stop a bad query *before* it runs instead of after, use a `before_tool` [hook](09-hooks-and-policy.md) on `data_sql`.

**Edge cases the samples cover:** a query that counts the test order, one that counts refunded and pending orders, and one that doesn't touch `orders` at all (the check stays out of its way).

---

## Answer from your documents, with sources

[`examples/docs-answer-kit`](examples/docs-answer-kit). Employees ask questions; the answers must come from the handbook and name the page. The failure to design against is a fluent answer the handbook doesn't back.

**The decisions:**

| Decision | Why |
|---|---|
| `"environment": { "kind": "corpus" }` | The agent gets `search`, `related` and `read` over your documents, and nothing else: no files, no shell, no web. |
| A `found` field | "The handbook does not say" must be a result the kit **accepts**. Without it, an honest "I don't know" looks like a failure, and models learn to invent. |
| `sources.exist` is **hard** | A cited page is in the handbook or it isn't. |
| `answer.grounded` is **soft** | A number missing from the cited page is *usually* invented, but an answer may add two numbers up. Evidence that can be wrong never blocks. |
| No landing step | The answer is the result. Whoever called the kit uses it. |

The documents are one JSON file, a list of `{url, title, text}`:

```json
[
  { "url": "handbook/leave", "title": "Leave", "text": "Full-time employees get 25 days of paid leave a year. …" },
  { "url": "handbook/expenses", "title": "Expenses", "text": "Expenses are claimed in the finance tool within 30 days of the purchase, with a receipt. …" }
]
```

The hard check, `sources.py`:

```python
import json, sys

s = json.load(sys.stdin)
try:
    pages = {p["url"] for p in json.load(open("handbook.json"))}
except (OSError, ValueError, KeyError, TypeError) as e:
    print(f"Cannot read handbook.json: {e}")
    sys.exit(2)
if s["found"] and not s["sources"]:
    print("The answer is marked found but names no handbook page. Name the page(s) it comes from, "
          "or set found to false if the handbook does not say.")
    sys.exit(1)
if not s["found"] and s["sources"]:
    print("The answer is marked not found but cites pages. If those pages answer the question, set found to true.")
    sys.exit(1)
unknown = [u for u in s["sources"] if u not in pages]
if unknown:
    print(f"These are not handbook pages: {', '.join(unknown)}. The pages are: {', '.join(sorted(pages))}.")
    sys.exit(1)
```

Note the failure message **lists the real pages**. A check's message is the model's only way to fix its result: say what is wrong *and* what would be right.

Run it:

```bash
cd docs-answer-kit
npx harnesskit --project . run --harness kit.json --agent claude-code \
  --task "How many unused leave days can I carry over?"
```

**Make it yours:**
- Build the documents file from your wiki or docs folder with a small script, and rebuild it when they change. The kit reads it fresh on every run.
- For questions that need the live web, add a [`[web]` provider](16-configuration.md#web) instead of a corpus.
- Call it from a chat bot with [Python or TypeScript](13-use-your-kit.md#from-python-or-typescript), and show the sources with the answer.

**Edge cases the samples cover:** a page that isn't in the handbook, an answer with no source, a question the handbook doesn't answer, a figure the cited page doesn't have, and a broken handbook file (the check is inconclusive, and the answer isn't blamed).

---

## Act on the world, once

[`examples/refund-kit`](examples/refund-kit), walked through in [Your own kit](10-custom-kits.md#a-complete-example-refund-replies). An agent decides a refund and a reply is sent. Sending can't be undone, which changes the design.

**The decisions:**

| Decision | Why |
|---|---|
| A read-only `order_lookup` tool | The agent needs facts it can't guess. `"read_only": true` tells the engine its results can be dropped from context and fetched again. |
| `policy` is **hard** and **`proof`** | "Within 30 days and not above the total" is the whole policy. A reply that passes is right, not merely plausible. |
| `tone` is soft, and listed in `advisory` | Recorded, never blocking, never a reason to retry. |
| `"irreversible": true` | A message sent twice is a real mistake. The ladder works in draft and lands the accepted reply once. |
| `send.py` looks at `HK_DRY_RUN` | So the kit can be proven without sending anything. |
| A `fingerprint` of decision and amount | Two attempts agree when they decide the same thing, whatever the wording. |

The landing step:

```python
import json, os, sys

d = json.load(sys.stdin)
# `harnesskit kit check` sets HK_DRY_RUN=1: say what would happen, and send nothing.
if os.environ.get("HK_DRY_RUN") == "1":
    print(json.dumps({"sent": False, "dry_run": True, "would_send_to_order": d["submission"]["order_id"]}))
    sys.exit(0)
with open("outbox.jsonl", "a") as f:
    f.write(json.dumps(d["submission"]) + "\n")
print(json.dumps({"sent": True, "support": d["support"]}))
```

**Make it yours:**
- Send only what the checks passed, and queue the rest for a person:

  ```python
  if d["support"] != "verified":
      queue_for_review(d["submission"])
      print(json.dumps({"sent": False, "queued_for_review": True}))
      sys.exit(0)
  ```

- Make landing safe to repeat anyway: send with an idempotency key (the run id, or a hash of the submission), so a retry after a network error can't send twice.
- Start in [`--shadow`](13-use-your-kit.md#what-the-ladder-does-with-your-kit): the kit drafts beside the person who answers refunds today, nothing is sent, and you compare.

**Edge cases the samples cover:** a refund over the total, a refund after 30 days, an order that doesn't exist, a broken orders file, a curt reply, and the lookup tool on an unknown order.

---

## More shapes, briefly

| You want | Build it from |
|---|---|
| **Code changes with your own gate** ("the linter must pass", "no new dependencies") | `"extends": "solve"` plus a hard check that runs your command. The built-in regression check stays. |
| **Triage that files a ticket** | `"extends": "locate"` plus a landing step that creates the ticket. Mark it `irreversible`. |
| **Extraction from a document** (invoice → fields) | A `workspace` environment, read-only; a finish schema with the fields; a hard check that totals add up and dates parse; a soft check for fields left empty. |
| **A classifier** (label a support ticket) | `"environment": { "kind": "none" }`; a finish schema with an `enum`; no checks are needed for the label's shape, because the schema enforces it. Add a hard check only for rules between fields. |
| **A step in a pipeline** | No landing step. Call it from [code](15-from-code.md) and use `result["submission"]`. |
| **A human approves before anything happens** | Land into a queue (a file, a ticket, a draft) instead of acting. The kit's result is the proposal. |
| **A long job in parts** | A [team](06-teams.md) plan whose tasks each use your kit. |

Not sure which shape fits? Describe the work to [`harnesskit build`](11-build-a-kit.md) and let it ask.
