# 12 · Test a kit

A kit is code that decides which results are accepted. A check that never fails, or one that fails good work, is worse than no check. `harnesskit kit check` proves a kit works **without a model and without acting on the world**:

```bash
npx harnesskit kit check .harness/kits/refund-replies/kit.json
```

```text
Kit refund-reply (.harness/kits/refund-replies/kit.json)
  ok    spec         loads and builds
  ok    check        policy · a refund within policy: pass
  ok    check        policy · more than the order total: fail
  ok    check        policy · 45 days after delivery: fail
  ok    check        tone · thanks the customer: pass
  ok    check        tone · curt: fail
  ok    tool         order_lookup · a known order: ok
  ok    tool         order_lookup · an unknown order: error
  ok    run          a refund over the total is refused, corrected, and sent once: finished, verified, 3 steps, landed (dry run)
The kit works.
```

It answers four questions:

| | Question | How |
|---|---|---|
| 1 | Does it load? | The spec parses and builds, names are unique, and every script it names exists. |
| 2 | Do its parts do what they claim? | Each check is given results it must pass and fail. Each tool is called. |
| 3 | Does a whole task work? | A scripted model plays a task through the kit, and the run must end the way you said. |
| 4 | Why is it built this way? | With `--traced`: every decision names where it came from. |

Run it after every change to a kit, and in CI.

## The samples: `tests.json`

Samples live in `tests.json`, next to the spec. This one is from the [refund example](examples/refund-kit):

```json
{
  "workspace": ".",
  "checks": [
    { "check": "policy", "name": "a refund within policy",
      "submission": { "order_id": "A-1001", "decision": "refund", "amount": 49.90, "message": "Thank you for your patience. We refunded your order in full." },
      "expect": "pass" },
    { "check": "policy", "name": "more than the order total",
      "submission": { "order_id": "A-1001", "decision": "refund", "amount": 59.90, "message": "Thank you for your patience. We refunded your order in full." },
      "expect": "fail", "feedback_contains": "more than the order total" },
    { "check": "policy", "name": "the orders file is missing: the check cannot run",
      "submission": { "order_id": "A-1001", "decision": "refund", "amount": 49.90, "message": "Thank you for your patience. We refunded your order in full." },
      "files": { "orders.json": "not json" },
      "expect": "inconclusive" }
  ],
  "tools": [
    { "tool": "order_lookup", "name": "a known order", "input": { "order_id": "A-1001" }, "output_contains": "49.9" },
    { "tool": "order_lookup", "name": "an unknown order", "input": { "order_id": "Z-9" }, "expect": "error", "output_contains": "No order Z-9" }
  ],
  "runs": [
    { "name": "a refund over the total is refused, corrected, and sent once",
      "task": "Customer on order A-1001: the blender arrived broken, I want my money back.",
      "model": "scripted-model.json",
      "expect": { "outcome": "finished", "support": "verified", "landed_contains": "dry_run" },
      "land": true }
  ]
}
```

### `workspace`

The folder the kit works on in every sample, relative to the spec: its data, documents or code. **Each sample gets a fresh copy**, so samples can't affect each other and nothing in your kit folder is changed. Left out, each sample starts in an empty folder.

Folders named `.git`, `node_modules`, `target`, `.venv`, `runs`, `memory` and `worktrees` are not copied.

### `checks`

| Field | Meaning |
|---|---|
| `check` | The check's `id` in the spec. |
| `name` | What the sample shows. It appears in the report. |
| `submission` | A result, in the shape of the kit's finish schema. |
| `expect` | `pass`, `fail`, or `inconclusive` (the check couldn't run). |
| `feedback_contains` | For a failing sample: words the check's message must contain. Case and spacing are ignored. |
| `files` | Files written into the workspace copy for this sample only: `{ "path": "text" }`. A value that isn't a string is written as JSON. Use it to vary the world: a missing order, a broken file. |

A sample that must pass is also checked against the kit's finish schema. A "right result" the kit could never produce is reported.

### `tools`

| Field | Meaning |
|---|---|
| `tool` | The tool's `name` in the spec. |
| `input` | Its arguments. They are checked against the tool's `input_schema`. |
| `expect` | `ok` (default) or `error`. |
| `output_contains` | Words the output must contain. |
| `files` | As for checks. |

### `runs`

A whole task, played by a scripted model: a list of the turns a model would take.

| Field | Meaning |
|---|---|
| `task` | The task text. |
| `model` | A scripted model file, relative to the spec. Or: |
| `script` | The turns inline. |
| `expect.outcome` | `finished`, `exhausted`, … (see [the result](15-from-code.md#the-result)). |
| `expect.support` | `verified`, `partial`, `unverified` or `rejected`. |
| `expect.landed_contains` | Words the landing step's record must contain. Needs `"land": true`. |
| `land` | Run the landing step too. Default: held back. |
| `files` | As for checks. |

A turn is one of:

```json
[
  { "call": { "name": "order_lookup", "input": { "order_id": "A-1001" } } },
  { "calls": [ { "name": "fs_view", "input": { "path": "a.py" } }, { "name": "fs_view", "input": { "path": "b.py" } } ] },
  { "say": "Plain text, for a kit without a finish tool." }
]
```

Write at least two runs: one where a wrong result is refused and then corrected (it ends `verified`), and one where the model never gets it right (it ends `rejected`). The second shows what your users see when the kit says no.

## Nothing real happens

Three things keep a check from touching the world:

1. **Fresh copies.** Every sample runs in a temporary copy of the workspace.
2. **`HK_DRY_RUN=1`** is set for every tool, check and landing command. A script that sends, pays, posts or deletes must look at it:

   ```python
   import json, os, sys

   landed = json.load(sys.stdin)
   if os.environ.get("HK_DRY_RUN") == "1":
       print(json.dumps({"sent": False, "dry_run": True}))
       sys.exit(0)
   send_email(landed["submission"])
   ```

3. **Landing is held back** unless the sample says `"land": true`. For a kit marked `"irreversible": true`, a sample with `"land": true` is **refused** unless the landing script mentions `HK_DRY_RUN`. A kit can't be tried by sending a real email.

Your scripts are still your code, and run with your permissions. A tool that calls a real API in a sample calls the real API, unless it looks at `HK_DRY_RUN`.

## A finished kit: `--strict`

Without flags, missing samples are warnings. With `--strict` they are failures. A finished kit has:

- a passing and a failing sample for **every** check;
- a sample for **every** tool;
- at least one scripted run;
- the landing step tried at least once (`"land": true`), when there is one;
- a landing script that looks at `HK_DRY_RUN`, when the kit is `irreversible`;
- failing checks that say why;
- real descriptions on its tools.

```bash
npx harnesskit kit check .harness/kits/refund-replies/kit.json --strict
```

## Why it is built this way: `--traced`

With `--traced`, the kit must also carry `requirements.json`: each decision it makes and where the decision came from.

```json
{
  "need": "Answer refund requests: look the order up, decide within policy, send the reply",
  "decisions": [
    { "decision": "A refund larger than the order total is blocked", "where": "checks.policy", "source": "answer:over-total" },
    { "decision": "Orders are read from orders.json", "where": "tools.order_lookup", "source": "file:orders.json" },
    { "decision": "The kit sends the reply", "where": "land", "source": "need", "quote": "send the reply" }
  ]
}
```

| Source | Verified how |
|---|---|
| `answer:<id>` | `interview.json` (beside the spec, or `--interview FILE`) has a question with that id, answered, and the answer isn't "I don't know". |
| `file:<path>` | The file exists in the project, or beside the spec. |
| `need` | `quote` is given and appears in the `need` text. |

Anything else fails. So does a question in the interview that was never answered.

`interview.json` is the record of what the kit's owner was asked:

```json
{
  "need": "Answer refund requests: look the order up, decide within policy, send the reply",
  "questions": [
    { "id": "over-total", "question": "If a reply promises a refund larger than the order's total, should it be blocked, or sent with a warning?",
      "options": ["Blocked", "Sent with a warning"], "answer": "Blocked", "by": "terminal" }
  ]
}
```

[`harnesskit build`](11-build-a-kit.md) writes both files. Writing a kit by hand, you can keep them too: six months on, they say why a check blocks what it blocks.

## In CI

A kit is code. Check it on every change:

```yaml
# .github/workflows/kits.yml
name: kits
on:
  pull_request:
    paths: [".harness/kits/**"]
jobs:
  check:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: actions/setup-node@v4
        with: { node-version: 22 }
      - run: npm ci
      - run: |
          for spec in .harness/kits/*/kit.json; do
            npx harnesskit kit check "$spec" --strict
          done
```

No model and no keys are needed. `--json` prints the report as JSON: `{"passed": true, "kit": …, "lines": [{"level": "ok" | "note" | "warn" | "fail", "area": …, "text": …}]}`. The command exits `1` when anything fails.

## What the report says, and what to do

| Message | Meaning and fix |
|---|---|
| `unknown field …` | A typo in the spec. Unknown fields are errors, so a misspelt `checks` doesn't silently check nothing. |
| `… runs $HK_SPEC_DIR/x.py, which does not exist` | The script isn't beside the spec, or the name is wrong. |
| `expected inconclusive, got fail (Traceback …)` | Your check **crashed**, and a crash counts as a failure: the model is told its result is wrong when your script is. Catch the error and `exit 2`. |
| `expected fail, got pass` | The check lets a wrong result through. This is the one that matters most. |
| `expected pass, got fail` | The check blocks good work. Loosen it, or make it a soft check. |
| `the check fails without saying why` | Print the reason on stdout. It is all the model gets to fix its result. |
| `the sample is not a result the kit can produce` | A passing sample doesn't fit the finish schema: a missing field or a wrong type. |
| `no sample it fails` | A check that never fails checks nothing. Add a wrong result. |
| `support unverified, expected verified` | A soft check failed in the run, or the model finished without the finish tool. Read the run's reason in the message. |
| `support partial, expected verified` | A check was inconclusive in the run: it couldn't run. |
| `not run. Landing cannot be undone …` | The kit is `irreversible` and its landing script never looks at `HK_DRY_RUN`. Make it. |
| `the landing step is treated as repeatable` (note) | Fine when landing writes a file. If it sends or pays, set `"irreversible": true`. |
| `check … is marked proof but is soft` | A check whose pass proves the result should also block when it fails. Set `"hard": true`. |
| `it cites answer …, which nobody gave` | A decision names a question that was never answered. Ask, then record the answer. |

## Edge cases worth a sample

Most kits that misbehave in use do so on input nobody tried. For each check and tool, add a sample for:

- **the thing that isn't there:** an unknown order id, a file that doesn't exist, an empty list;
- **the boundary:** exactly 30 days, exactly the order total, zero;
- **the broken world:** the data file missing or unreadable (expect `inconclusive`, not `fail`);
- **the honest "no":** a result that correctly says nothing was found;
- **the wrong shape:** a number sent as a string is coerced before your check sees it; a missing required field never reaches your check at all, because the schema refuses it first.

## Other ways to look at a kit

```bash
npx harnesskit run --harness kit.json --model scripted:scripted-model.json --task "…"   # one scripted run, for real: it lands
npx harnesskit runs show <run-id>                                                       # what happened, step by step
npx harnesskit runs replay <run-id>                                                     # the same run again, without a model
echo '{"order_id": "A-1001", "decision": "refund", "amount": 10, "message": "Thank you, refunded."}' | python3 policy.py; echo "exit $?"
```

The last line is the fastest loop while writing a check: a check is only a program that reads a result on stdin.
