# 15 · From code

The Python and TypeScript packages drive the same Rust engine as the command line. You can use:
- any kit, or a spec;
- the project's config, skills, hooks and shared memory;
- your own code for any part of the run.

**What you can supply from code:**

| Part | Python | TypeScript |
|---|---|---|
| tools | `@h.tool()` | `h.tool(name, decl, fn)` |
| checks | `@h.check(hard=…)` | `h.check(id, fn, { hard })` |
| hooks | `@h.hook(event, tools=…)` | `h.hook(event, fn, { tools })` |
| context computed before the model starts | `@h.provider(name)` | `h.provider(name, fn)` |
| where the result goes | `@h.land` | `h.land(fn)` |
| the model call itself | `@h.model` | `h.model(fn)` |
| a memory store of your own | `h.memory_store(recall, remember)` | `h.memoryStore(recall, remember)` |

The engine runs **in your process** (PyO3 in Python, N-API in Node) when the native module is installed, which the wheels and npm packages include. Otherwise it runs as a `harnesskit serve` child process. Both behave the same. To choose, pass `transport="native"` or `"process"`, or set `HK_HARNESS_TRANSPORT`.

## Python

```bash
uv add harnesskit-cli          # or: pip install harnesskit-cli   (Python 3.11+)
```

```python
from harnesskit import Harness

h = Harness(
    "analyze",                                  # a kit, a spec file path, or a spec as a dict (default: the project's)
    root="data/",                               # the workspace
    model="anthropic:claude-haiku-5-5",         # default: [harness] model
    advisor="anthropic:claude-opus-5-5",        # optional
)

@h.tool(read_only=True)
def fx_rate(currency: str) -> str:
    "The exchange rate from a currency to EUR."          # the docstring is the tool's description
    return "1 USD = 0.92 EUR"                            # the schema comes from the type hints

@h.check(hard=True)                                      # hard only when the evidence is objective
def reconciles(sub):
    return totals_match(sub["sql"]) or "Totals do not reconcile with the ledger."

@h.hook("before_tool", tools=["data_sql"])
def paid_only(call, event):
    if "status" not in call["input"]["query"]:
        return {"deny": "Totals must filter on status."}

@h.land
def store(submission, support, landed):
    save_answer(submission["answer"], verified=(support == "verified"))

result = h.run("What is the total amount of paid orders, in EUR?")
print(result["outcome"], result["support"], result["submission"])
```

**Constructor options:**
- `harness`, `root`, `model`, `transport` and `skills` (extra skill folders).
- Any other keyword goes into the launch:
  - `advisor`, `plan`, `review`, `sandbox`, `max_steps`;
  - `memory` (`"shared"`, `"run"`, `"off"`);
  - `run_id`, `seed`, `trace`, `corpus`, `profile`;
  - `agent` (the name on the board);
  - `project` (where `harnesskit.toml` is, when `root` is elsewhere);
  - `hooks=False` (skip the project's hooks and policy).

**Async:** `await h.run_async(task)` lets handlers be coroutines. The engine waits in a worker thread.

**Progress:** set `h.on_event = lambda e: print(e)` to receive the run's events as they happen.

**Errors:** a handler that raises doesn't crash the run:
- a tool that raises becomes a tool error the model sees;
- a check that raises is inconclusive;
- a hook that raises is skipped, unless `fail_closed=True`.

Configuration problems, such as an unknown kit or no model, raise `HarnessError`.

## TypeScript

```bash
npm i @hkkit/cli               # Node 22.18+
```

```ts
import { Harness } from "@hkkit/cli";

const h = new Harness("solve", { root: ".", model: "openai-compatible:ollama/qwen3-coder" })
  .tool("ticket", { description: "The text of a ticket by id.", readOnly: true,
                    inputSchema: { type: "object", properties: { id: { type: "string" } }, required: ["id"] } },
        async ({ id }) => fetchTicket(id))
  .check("no_todo", (sub) => !String(sub.summary).includes("TODO") || "Finish the TODOs before submitting.")
  .hook("before_tool", ({ input }) => (String(input.command).includes("kubectl") ? { deny: "Deploys go through CI." } : undefined), { tools: ["shell"] });

h.onEvent = (e) => console.error(e.kind ?? e);
const result = await h.run("add(2, 3) returns -1; fix it");
console.log(result.outcome, result.support);
```

**Options** (`HarnessOptions`):
- `root`, `model`, `advisor`, `profile`, `transport`, `plan`, `review`;
- `memory`, `skills`, `projectHooks` (default `true`), `agent`, `project`;
- `sandbox`, `maxSteps`, `runId`, `seed`, `trace`, `corpus`, `specDir`.

The package also exports `HarnessError`, `ModelError`, `toolCall`, `textReply`, `harnessBinary()` and `loadNative()`. `@hkkit/cli/engine` gives low-level access to the engine service.

## The result

`run` returns:

| Field | Meaning |
|---|---|
| `run_id` | the run's id. Its record is in `.harness/runs/<run_id>/`. |
| `outcome` | `finished`, `exhausted` (out of steps or attempts), `env_done`, `stopped` (a hook stopped it), `refused`, `error` |
| `support` | `verified`, `partial`, `unverified`, `rejected`, or null when there's no result |
| `reason` | why it ended that way, when it isn't obvious |
| `submission` | the result, shaped by the kit's finish schema |
| `landed` | what the landing step returned (for `solve`: the changed files and the summary) |
| `steps`, `usage`, `usage_by_model`, `wall_ms` | effort and tokens |
| `harness`, `model`, `environment`, `skills`, `consults`, `journal` | what ran it |

## Your own model

Make the model call yourself: a gateway with custom auth, a model HarnessKit has no adapter for, or a fake for tests. The function gets the request and the role (`"main"` or `"advisor"`), and returns a step result. The request is in HarnessKit's own format (`system`, `messages` made of parts, `tools`, `tool_choice`, `max_output_tokens`, `temperature`, …), so convert it for your API:

```python
from harnesskit import Harness, tool_call, text_reply, ModelError

h = Harness("bare", root=".", model="my-gateway:large")   # the name picks the profile

@h.model
def call(request, role):
    reply = my_gateway.chat(request["messages"], tools=request["tools"])
    if reply.rate_limited:
        raise ModelError("rate limited", kind="transient")   # transient | overflow | unsupported | fatal
    if reply.tool:
        return tool_call(reply.tool.name, reply.tool.args, id=reply.tool.id)
    return text_reply(reply.text)
```

In TypeScript, use `h.model(async (request, role) => …)` with `toolCall(...)` / `textReply(...)`, and throw `new ModelError(message, kind)`.

## Stepping a run yourself

`h.start(task)` returns a `Session`. Each step yields an **effect**, the thing the engine needs from you:
- `tool`, `check`, `provide`, `land`, `model`, `recall`, `remember`, `hook`: answer it;
- `event`: progress, just read it;
- `done`: the run's result;
- `error`: the run failed.

`h.answer(effect)` answers an effect with your registered handlers. `run` is that loop.

```python
with h.start("…") as s:
    gen = s.effects()
    effect = next(gen)
    while True:
        print("engine asks for", effect["kind"])
        try:
            effect = gen.send(h.answer(effect))
        except StopIteration as stop:
            result = stop.value
            break
```

## Any other language

`harnesskit serve` speaks the same session protocol as JSON-RPC, one message per line on stdin/stdout. Any language that can start a process can drive a run. The Python and TypeScript clients are thin wrappers over it, and the clearest reference for the messages.
