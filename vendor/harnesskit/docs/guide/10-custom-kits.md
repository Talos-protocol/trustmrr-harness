# 10 · Your own kit

When none of the built-in kits fits your kind of work (support replies, data jobs, media pipelines, games), describe your own in a JSON **spec**. A spec says:
- what the model works on (the environment);
- which tools it gets;
- what its result must look like;
- how the result is checked;
- where it goes when accepted.

Tools, checks and the landing step are **commands**, so you write them in any language.

This page is the reference for what a kit is made of. Three ways to get one:

| | |
|---|---|
| **Have it built** | `npx harnesskit build "<the work>"` interviews you and writes a proven kit. See [Have a kit built for you](11-build-a-kit.md). |
| **Start from a skeleton** | `npx harnesskit kit new <name>` writes a small working kit in `.harness/kits/<name>/` to edit. |
| **Copy a complete one** | The [cookbook](14-kit-cookbook.md) has four, for different shapes of work. |

Whichever way, prove it with [`harnesskit kit check`](12-test-a-kit.md) and then [use it](13-use-your-kit.md).

## A complete example: refund replies

[`examples/refund-kit/`](examples/refund-kit) is a working kit for answering refund requests. It has:
- a lookup tool;
- a hard policy check that **proves** a reply is within policy;
- a soft tone check;
- a landing step that "sends" the reply, marked **irreversible** so it's only ever sent once.

Prove it works, then try it, with no model and no cost. The scripted model's first reply breaks the policy:

```bash
cd docs/guide/examples/refund-kit
npx harnesskit kit check refund.json --strict          # every check, the tool and a whole run, on samples
npx harnesskit --project . run --harness refund.json --model scripted:scripted-model.json \
  --task "Customer on order A-1001: the blender arrived broken, I want my money back."
cat outbox.jsonl
```

The first reply refunds 59.90 on a 49.90 order. The `policy` check refuses it with its reason, the model corrects the amount, and the run ends `verified` with exactly one message in `outbox.jsonl`. Swap `--model` for a real model (or `--agent claude-code`) to use it for real.

The spec, `refund.json`:

```json
{
  "name": "refund-reply",
  "instructions": "You answer refund requests. Look the order up, decide within the policy (refunds only within 30 days of delivery, never more than the order total), and write the reply to the customer.",
  "environment": { "kind": "workspace", "read_only": true, "shell": false, "code_index": false },
  "tools": [
    { "name": "order_lookup", "description": "An order by id: total, status and days since delivery.", "read_only": true,
      "input_schema": { "type": "object", "properties": { "order_id": { "type": "string" } }, "required": ["order_id"] },
      "command": "python3 \"$HK_SPEC_DIR/lookup.py\"" }
  ],
  "finish": { "name": "reply", "description": "Your decision and the message to the customer.",
    "schema": { "type": "object", "required": ["order_id", "decision", "amount", "message"], "properties": {
      "order_id": { "type": "string" },
      "decision": { "type": "string", "enum": ["refund", "deny"] },
      "amount":   { "type": "number", "minimum": 0 },
      "message":  { "type": "string", "minLength": 20 } } } },
  "checks": [
    { "id": "policy", "hard": true, "proof": true, "command": "python3 \"$HK_SPEC_DIR/policy.py\"" },
    { "id": "tone", "command": "python3 \"$HK_SPEC_DIR/tone.py\"" }
  ],
  "advisory": ["tone"],
  "land": { "command": "python3 \"$HK_SPEC_DIR/send.py\"" },
  "irreversible": true,
  "fingerprint": "python3 -c 'import json,sys; s=json.load(sys.stdin); print(s[\"decision\"], s[\"amount\"])'",
  "budgets": { "max_steps": 10 }
}
```

The check, `policy.py`. It reads the submission on stdin. It exits 0 to pass, 1 to fail with the reason on stdout, and 2 when it could not run:

```python
import json, sys

s = json.load(sys.stdin)
try:
    orders = json.load(open("orders.json"))
except (OSError, ValueError) as e:
    # The check could not run. Exit 2: that is not the reply's fault, so it must not count against it.
    print(f"Cannot read orders.json: {e}")
    sys.exit(2)
order = orders.get(s["order_id"])
if order is None:
    print(f"There is no order {s['order_id']}.")
    sys.exit(1)
if s["decision"] == "refund" and order["days_since_delivery"] > 30:
    print("Refunds are only possible within 30 days of delivery.")
    sys.exit(1)
if s["amount"] > order["total"]:
    print(f"The refund ({s['amount']}) is more than the order total ({order['total']}).")
    sys.exit(1)
```

## A kit's folder

A kit is a folder you commit. `harnesskit build` and `kit new` put it in `.harness/kits/<name>/`:

```text
.harness/kits/refund-replies/
  kit.json            the spec (this page)
  lookup.py           one script per tool, check and landing step
  policy.py
  send.py
  tests.json          samples for kit check
  requirements.json   optional: each decision and where it came from
  interview.json      optional: what the kit's owner was asked, and answered
  README.md
```

Only the spec is required. The spec's file name is yours to choose; `kit.json` is the convention.

## How commands talk to the harness

All commands run in the workspace root, with `HK_ROOT` (the workspace) and `HK_SPEC_DIR` (the folder the spec is in) set. Refer to your scripts as `"$HK_SPEC_DIR/…"` so the kit works from anywhere. They inherit your environment, so secrets come from environment variables, never from the spec.

| Command | Gets on stdin | Answers with |
|---|---|---|
| **tool** | its arguments as JSON (also in `HK_ARGS`) | stdout is the result. A non-zero exit makes it an error the model sees. |
| **check** | the submission as JSON | exit 0 passes. Any other exit fails, with stdout as the feedback, except exit 2, which means the check *couldn't run* (inconclusive, not a failure). |
| **land** | `{"submission": …, "support": "verified" \| "partial" \| …}` | JSON on stdout, recorded as `landed` |
| **fingerprint** | a submission as JSON | the submission in a canonical form, so two attempts can be compared |

Tools time out after `timeout_s` (default 120). The model's own commands run in the sandbox. Your spec's tools, checks and landing step are your code, and are **not** sandboxed.

**Rules that save you later:**
- **A check that crashes fails the result.** Any exit other than 0 or 2 is a failure, and a Python traceback exits 1. Catch what can go wrong in the check itself (a missing file, a service that is down) and exit 2.
- **A failing check says why, and what would be right.** Its stdout is all the model gets to fix its result. "These are not handbook pages: X. The pages are: A, B, C." beats "invalid source".
- **A check is hard only on objective evidence.** A hard check that is wrong blocks good work every time. Judgment goes in a soft check.
- **A script that acts on the world looks at `HK_DRY_RUN`.** `kit check` sets it to `1`: do nothing real, and print what you would have done.
- **Checks read, they don't write.** A check may run several times per task. Side effects belong in the landing step, which runs once.
- **Landing gets every result, with its support.** A `rejected` result still reaches it. Decide there what to do with one the checks didn't pass.

## Every field

| Field | Required | Meaning |
|---|---|---|
| `name` | yes | The kit's name, shown in records and `runs`. |
| `version` | no | Recorded with each run. |
| `extends` | no | Start from a built-in kit (`solve`, `locate`, `answer`, `analyze`, `bare`) and change it. Its tools, brief and checks are kept, and yours are added. |
| `instructions` | yes, unless `extends` | The system prompt. With `extends`, it's appended to the kit's own. |
| `environment` | no | What the model works on (below). Default: none. |
| `tools` | no | Command tools: `name`, `description`, `input_schema` (JSON Schema), `command`, `read_only`, `timeout_s`. |
| `finish` | no | The finish tool: `name`, `description`, `schema` (JSON Schema of the result). Without it, the run ends when the model answers in plain text. |
| `checks` | no | `id`, `command`, `hard` (default false: soft), `proof`, `kind` (a label for the failure, default `failed`), `timeout_s`. |
| `advisory` | no | Check ids (or `id:kind`) whose failures are recorded but never block or trigger a retry. |
| `land` | no | `{ "command": … }`: where an accepted result goes. |
| `irreversible` | no | Landing acts on the world and can't be undone or repeated (a message sent, a payment made). See below. Requires `land`. |
| `fingerprint` | no | A command that prints a submission canonically. Default: the submission's answer or first file. |
| `memory` | no | `working_state` (default) or `none`. Shared memory still comes from `[memory]` in the config. |
| `budgets` | no | `max_steps`, `max_attempts`, `max_consults`, `max_tokens`, `max_wall_ms`. |
| `control` | no | `plan`, `review` (use the advisor), `soft_retries`, `stuck_errors`, `stuck_repeats`, `warn_steps_left`. |
| `context` | no | `keep_recent_turns`, `maintain_every`, `high_water`, `low_water`, `supersede`. These tune how the conversation is compacted. |

Unknown fields are errors, so a typo doesn't silently do nothing.

**`environment.kind`:**
- `workspace`: files in the workspace root. Options: `read_only`, `shell` (give it a sandboxed shell), `code_index` (code search tools), `sandbox` (`auto`/`os`/`none`).
- `corpus`: documents to search, set with `corpus` (a JSON file, as for [answer](04-kits.md#answer-questions-over-documents)).
- `data`: the CSV and SQLite files in the workspace, query-only, as for [analyze](04-kits.md#analyze-questions-about-csv-or-sqlite-data).
- `none`: only your tools.

## What the ladder does with these flags

On the model ladder (`--agent claude-code`), three spec fields change how the conductor works:

- **`"proof": true`** on a check: its pass *proves* the result right, not merely that nothing looks wrong. Examples: a refund within policy, a level cleared, loudness in range. A proven result is accepted without a review. Mark a check `proof` only when its pass really settles the question.
- **`"irreversible": true`**: every tier works in draft, so landing is held back. Nothing is run twice to check or audit it, and the ladder lands the accepted result **once**.
- **`"fingerprint"`**: lets the `agree` judge compare two independent attempts ("the same decision and amount"), so a second blind run can confirm a result without a reviewer.

## Using your kit

```bash
npx harnesskit run --harness path/to/kit.json --model …            # embedded
npx harnesskit run --harness path/to/kit.json --agent claude-code   # on the ladder
```

Every other way (your agent's sessions, CI, batches, Python and TypeScript, teams) is in [Use your kit](13-use-your-kit.md).

## From code instead

If you'd rather write the tools, checks and landing in Python or TypeScript than as commands, start from a built-in kit or a spec, and register functions on it with `@h.tool`, `@h.check`, `@h.land`, `@h.provider` and `@h.hook`. You can pass a spec as a dict or object instead of a file. See [From code](15-from-code.md).
