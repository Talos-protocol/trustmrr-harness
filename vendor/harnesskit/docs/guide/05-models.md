# 5 · Models and the ladder

HarnessKit runs models in two ways:

| | **Embedded** (`--model`) | **The ladder** (`--agent claude-code`) |
|---|---|---|
| Who runs the loop | HarnessKit's engine | Claude Code sessions, inside the harness |
| Models | any provider below, or a function you write | Claude models (Haiku, Sonnet, Opus) through your Claude Code login |
| Pays with | the provider's API key | your Claude Code plan |
| One model or several | one, plus an optional advisor | several: cheapest first, moving up only when the evidence says so |
| Learns where to start | no | yes (the conductor) |

## Embedded: any model by name

A model is named `<provider>:<model>`.

### Anthropic

```bash
export ANTHROPIC_API_KEY=sk-ant-…          # or ANTHROPIC_AUTH_TOKEN for a bearer token
npx harnesskit run --model anthropic:claude-haiku-5-5 --task "…"
```

`ANTHROPIC_BASE_URL` points it at a proxy or gateway (default `https://api.anthropic.com`).

### OpenAI-compatible endpoints

`openai-compatible:<endpoint>/<model>`. The model id may itself contain `/` and `:` (for example `openai-compatible:ollama/qwen3:8b`).

| Endpoint | Default address | Address from | Key from |
|---|---|---|---|
| `ollama` | `http://localhost:11434/v1` | `OLLAMA_BASE_URL` | none |
| `lmstudio` | `http://localhost:1234/v1` | n/a | none |
| `vllm` | `http://localhost:8000/v1` | `VLLM_BASE_URL` | `VLLM_API_KEY` |
| `openrouter` | `https://openrouter.ai/api/v1` | n/a | `OPENROUTER_API_KEY` |
| `groq` | `https://api.groq.com/openai/v1` | n/a | `GROQ_API_KEY` |
| `together` | `https://api.together.xyz/v1` | n/a | `TOGETHER_API_KEY` |
| `deepseek` | `https://api.deepseek.com` | n/a | `DEEPSEEK_API_KEY` |
| `modal` | n/a | `MODAL_LLM_URL` (`/v1` is added) | `MODAL_LLM_API_KEY` |
| `kaggle` | n/a | `MODEL_PROXY_URL` | `MODEL_PROXY_API_KEY` |
| `env` (any other server) | n/a | `HK_OPENAI_BASE_URL` | `HK_OPENAI_API_KEY` |

```bash
npx harnesskit run --model openai-compatible:ollama/qwen3-coder --task "…"
npx harnesskit run --model openai-compatible:openrouter/qwen/qwen3-coder --task "…"
HK_OPENAI_BASE_URL=https://my-gateway/v1 HK_OPENAI_API_KEY=… \
  npx harnesskit run --model openai-compatible:env/my-model --task "…"
```

If an endpoint rejects a feature (forced tool choice, parallel tool calls, strict schemas, a seed), HarnessKit retries without it automatically.

### Your own model call

From Python or TypeScript you can make the model call yourself and hand back the result: a local model, a gateway with your own auth, a mock. See [From code](15-from-code.md#your-own-model).

### For tests: `scripted:<file.json>`

A list of replies played back in order. It's useful for testing hooks, checks and specs without spending anything.

### Set a default

```toml
[harness]
model   = "anthropic:claude-haiku-5-5"   # used when --model is not given
advisor = "anthropic:claude-opus-5-5"    # consulted when the model is stuck
```

Without a default, `harnesskit run` (embedded) stops with `no model: give one (--model provider:model) or set [harness] model in harnesskit.toml`.

### An advisor

`--advisor` (or `[harness] advisor`) names a stronger model that is consulted only when the run is stuck. A run is stuck after repeated errors or the same call over and over. Two more switches use it:
- `--plan` (or `[harness] plan = true`): the advisor writes a plan before the first step.
- `--review` (or `[harness] review = true`): the advisor reviews the result before it's accepted.

### Model profiles

The engine plans each run from the model's profile:
- the context window and output limits;
- how much of a tool result to show;
- the temperature;
- caching;
- whether to force tool calls and allow parallel calls.

Known models have built-in profiles; unknown ones get safe defaults.

```bash
npx harnesskit profile --model openai-compatible:ollama/qwen3-coder     # see it
npx harnesskit run --model … --profile '{"context_window": 32000, "temperature": 0}'
```

Or set it permanently:

```toml
[harness.profile]
context_window = 32000
temperature = 0.0
```

Note: `profile` for an `anthropic:` model currently needs `ANTHROPIC_API_KEY` set, even though it only prints.

---

## The ladder: Opus-level results from cheaper models

```bash
npx harnesskit run --agent claude-code --task "total() ignores the quantity; fix it"
```

This needs the [Claude Code](https://claude.com/claude-code) command (`claude`), signed in. Each tier runs as a Claude Code session on your own login, so there are no API keys involved. Set `HARNESSKIT_CLAUDE` if the command lives elsewhere, and `HARNESSKIT_CLAUDE_ARGS` for extra arguments.

### How a task climbs

1. **Start.** The cheapest tier starts: Haiku, unless the record says tasks like this one need more.
2. **Work.** The tier works through the harness's tools only (`tier_tools = "harness"`): a sandboxed shell and checked edits, with Claude Code's own Bash, Edit, Write and web tools turned off.
3. **Judge.** The engine looks at the evidence:

   | Evidence | What happens |
   |---|---|
   | no result, or a hard check rejected it | the task moves up |
   | tests that failed before pass after, with no new failures, or a spec check marked `proof` passed | accepted |
   | nothing objective either way | the conductor decides: accept, check it (a second blind run that must agree, or a Sonnet review), retry with advice, or move up |
   | the last tier | its result is kept |

4. **Hand off.** A tier that takes over sees each earlier result, why it wasn't accepted, and the diff. By default it continues from those changes (`handoff = "keep"`); with `"reset"` it starts from the original state.
5. **Leave a lesson.** When a stronger model fixes a weaker one's mistake, it writes a one-line lesson that later tasks of the same kind see.

The run prints a summary on stderr, for example `haiku (accept, $0.0071) · accepted · $0.0071`. On stdout it prints the full record: every attempt with its model, decision, cost and evidence, plus the **ladder id**.

### The conductor

With `learn = true` (the default), the conductor estimates two things for each kind of task, from your project's record:
- how often each model is right;
- how far each check can be trusted.

It then picks the option worth the most: `value × P(right) − cost`.

Every attempt is labeled by what happened next:
- tests passed: right;
- the checks rejected it: wrong;
- the next model kept the result: right;
- the next model rewrote it: wrong;
- your own verdict.

A share of accepted results (`audit`, 10%) is sent up anyway, so the estimates don't drift.

```bash
npx harnesskit models                       # per kind of task: how often each tier was right, what it would do now
npx harnesskit models --harness locate      # one kind of task
npx harnesskit models rate <ladder-id> right    # or wrong: your verdict is the strongest label
```

**Shadow mode** lets the ladder learn from work a person does anyway:

```bash
npx harnesskit run --agent claude-code --shadow --task "…"      # drafts, never lands anything
npx harnesskit models truth <ladder-id> what-i-did.json          # e.g. {"files": ["src/cart.py"]} or {"answer": "…"}
```

Every attempt is then labeled against what you actually did.

`harnesskit runs replay <ladder-id>` re-derives the conductor's decisions from the record as it stood then, without calling a model. It shows why each decision was made. See [Runs](18-runs.md).

### Settings

All of these are in `[models]` in `harnesskit.toml`. Most also have a flag on `harnesskit run --agent claude-code`.

| Setting | Default | Flag | Meaning |
|---|---|---|---|
| `ladder` | `["haiku", "sonnet", "opus"]` | `--ladder haiku,sonnet,opus` | Tiers, cheapest first. A tier is a Claude model (`haiku`, `sonnet`, `opus`, `claude-opus-5-5`, `anthropic:…`) with an optional effort: `@low`, `@medium`, `@high`, `@xhigh`, `@max` (e.g. `haiku,haiku@high,opus`). |
| `verifier` | `"sonnet"` | `--verifier sonnet` / `none` | Reviews results no test proves. A lean session with no tools that sees the task, the result, the diff and the changed files. `""` or `none` for no reviewer. |
| `learn` | `true` | `--no-learn` | The conductor. Off: the fixed ladder, and every unproven result goes to the verifier. |
| `value` | `1.0` | `--value 5` | What a right result is worth to you, in dollars. Higher spends more to be sure. |
| `judges` | `["agree", "review"]` | `--judges agree` | Checks the conductor may use: `agree` (a second run of the same model must give the same answer) and `review` (the verifier). |
| `audit` | `0.1` | `--audit 0.2` | Share of accepted results sent up anyway, to keep the estimates honest. |
| `retry` | `true` | `--no-retry` | Allow one more try with advice before moving up. |
| `route` | `true` | `--no-route` | Start at the tier similar earlier tasks needed (without the conductor). |
| `handoff` | `"keep"` | `--handoff reset` | Whether a stronger model continues from the earlier changes (`keep`) or starts over (`reset`). |
| `lessons` | `true` | n/a | Leave a lesson when a stronger model fixes a weaker one. |
| `minute` | `0.0` | n/a | What a minute of waiting is worth to you, in dollars. Above 0, it moves up or hands off sooner in interactive use. |
| `consult` | `""` | n/a | The model the `consult` tool asks (default: the ladder's top tier, Opus by default). |
| `consults` | `2` | n/a | How many consults a run may make. |
| `tier_tools` | `"harness"` | n/a | `harness`: tiers act only through the harness's sandboxed tools. `all`: their own Claude Code tools too. |
| `escalation` | `"auto"` | n/a | In an agent's own session: hand a rejected result up automatically (`auto`), only when it calls `escalate` (`tool`), or never (`off`). |
| `claude` | `"claude"` | n/a | The Claude Code command that runs a tier. |

### Costs, honestly

The costs HarnessKit prints are list-price equivalents of the tokens each session used, including reviews, second runs and consults. On a Claude Code subscription you aren't billed per token. The figures tell you which setup is cheaper.

On 74 benchmark tasks, the conductor matched Opus alone (59.3 vs 60 solved) at $0.103 a task against $0.149. On coding alone, though, it reached 17.7 of 20 at Opus's price, where Opus alone solved all 20. The details are in the [README](../../README.md#results).

### Ladders in teams and agent sessions

- `harnesskit team --agent claude-code`: the planner runs on the top tier, and each task climbs the ladder in its own worktree. See [Teams](06-teams.md).
- In Claude Code or Codex sessions, a rejected result is handed up the ladder (`escalation`). The agent can also call `consult` or `escalate` itself. See [Agents](03-agents.md#when-the-result-is-rejected-escalation).
