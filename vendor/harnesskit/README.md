<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/logo-dark.svg">
    <img alt="HarnessKit" src="docs/assets/logo-light.svg" width="340">
  </picture>
</p>

<h3 align="center">The agent harness that gets Opus-level results from a suite of cheaper models.</h3>

<p align="center">
  One Rust engine for every agent, script and model in a project. It gives the agent the context it
  needs up front, checks every result against real evidence, and runs a conductor that learns from the
  project's record when a cheap model is enough and when to bring in a stronger one.
</p>

<p align="center">
  <img alt="Status: early development" src="https://img.shields.io/badge/status-early%20development-c2410c">
  <img alt="Engine: Rust" src="https://img.shields.io/badge/engine-Rust%201.89-000000?logo=rust">
  <img alt="Clients: Python and TypeScript" src="https://img.shields.io/badge/clients-Python%20%7C%20TypeScript-3776AB">
  <img alt="Agents: Claude Code, Codex and four more" src="https://img.shields.io/badge/agents-Claude%20Code%20%7C%20Codex%20%7C%20%2B4-52525B">
  <img alt="Evals: pre-registered" src="https://img.shields.io/badge/evals-pre--registered-15803D">
</p>

<p align="center">
  <a href="#results">Results</a> ·
  <a href="#quickstart">Quickstart</a> ·
  <a href="docs/guide/README.md"><b>User guide</b></a> ·
  <a href="#how-it-works">How it works</a> ·
  <a href="#features">Features</a> ·
  <a href="#use-it-from-code">From code</a> ·
  <a href="#roadmap">Roadmap</a> ·
  <a href="#documentation">Docs</a>
</p>

---

## Why HarnessKit

- **A suite of models, not one.** Haiku does the work first. A task moves to Sonnet or Opus only when the evidence says the result is not good enough, and the stronger model continues from what was tried instead of starting over.
- **Evidence decides, not the model's say-so.** Tests that failed before and pass after, a schema, a query that reconciles. Hard checks block only on objective evidence, and every result carries a support label.
- **It learns from your project.** Every attempt is recorded with what happened after it. The conductor uses that record to decide where to start, how to check, and when to move up, and it gets better with use.
- **One engine everywhere.** The same policy, skills, hooks and shared memory in Claude Code, Codex, a Python script and CI, because the `harnesskit` command and the Python and TypeScript packages all wrap the same Rust binary.

## Results

74 tasks from three public benchmarks, run through Claude Code in host mode. Each round was pre-registered (tasks, hypotheses and analysis written down before the first trial).

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/results-dark.svg">
    <img alt="Tasks resolved against cost per task. Haiku 5.5 alone: 44.0 of 74 at $0.007. Opus 5.5 alone: 60 at $0.149. HarnessKit fixed ladder: 61 at $0.145. HarnessKit conductor round 4: 61 at $0.114. Round 5: 59.3 at $0.103, averaged over 3 runs." src="docs/assets/results-light.svg" width="780">
  </picture>
</p>

- **Opus's accuracy for 31% less.** The conductor resolved 59.3 of 74 (mean of 3 runs) against Opus 5.5 alone's 60, at $0.103 a task against $0.149. The paired difference is −0.9 points (95% CI −7.7 to +5.9). The cost difference is −$0.046 a task (95% CI −$0.064 to −$0.026).
- **Haiku carries most of the load.** In round 5, Haiku's own result was accepted in 61% of trials, and the suite solved 15 more tasks than Haiku alone.
- **Better than Opus on multi-hop research.** Every HarnessKit setup answered 20 of 30 MuSiQue questions, where Opus alone answered 17. Round 4's conductor did it at $0.042 a task, about a quarter of Opus's cost.
- **Triage at a quarter of the price.** 21.7 of 24 SWE-bench Lite localizations at $0.034 a task, 27% of Opus's cost.

| Setup | MuSiQue<br><sub>30 questions</sub> | Aider Polyglot<br><sub>20 Python exercises</sub> | SWE-bench Lite<br><sub>24 issues, file localization</sub> | All 74 | Cost a task |
|---|---:|---:|---:|---:|---:|
| Haiku 5.5 alone | 14.0 | 9.3 | 20.7 | 44.0 (59%) | $0.007 |
| Opus 5.5 alone | 17 | **20** | 23 | 60 (81%) | $0.149 |
| HarnessKit, fixed ladder | **20** | 17 | **24** | **61 (82%)** | $0.145 |
| HarnessKit conductor, round 4 | **20** | **20** | 21 | **61 (82%)** | $0.114 |
| HarnessKit conductor, round 5 <sub>(3 runs)</sub> | **20.0** | 17.7 | 21.7 | 59.3 (80%) | **$0.103** |

**Not there yet.** On coding, the round 5 conductor solved 17.7 of 20 at Opus's own price, where Opus alone solved all 20. Round 5 also missed its pre-registered cost target of 60% of Opus ($0.0895 a task). The fixes are in the [roadmap](docs/design/29-roadmap.md).

<details>
<summary><b>Methodology</b></summary>

- **Tasks.**
  - MuSiQue-Ans: 30 multi-hop questions from the dev set.
  - Aider Polyglot: 20 Python exercises.
  - SWE-bench Lite: 24 issues, where the task is to name the file that needs the fix.

  The task IDs are listed in [`evals/experiments/`](evals/experiments).
- **Agent and models.** Claude Code in host mode, with Claude Haiku 5.5, Sonnet 5.5 and Opus 5.5. The ladders run Haiku, then Sonnet, then Opus, with Sonnet as the reviewer.
- **Pre-registration.** Each round's hypotheses, task list and analysis were committed before its first trial. Examples: [`engine5-PLAN.md`](evals/experiments/engine5-PLAN.md) and `evals/experiments/engine5-*.json`.
- **Statistics.** Results are paired by task, with bootstrap 95% intervals. Round 5 averages each task over 3 independent runs, and each run learns from its own copy of the warm-up record.
- **Cost.** List-price equivalent of the tokens each session used, including reviews, second runs and advice.
- **Caveats.**
  - Opus alone, the fixed ladder and round 4 ran once each, in earlier rounds.
  - Haiku alone scored between 42 and 47 of 74 across rounds, so a difference of a few tasks between rounds is noise.
- **Data.** [`evals/experiments/results/`](evals/experiments/results), summarized in [`engine5-summary.json`](evals/experiments/results/engine5-summary.json).

</details>

## Quickstart

```bash
npm i -D @hkkit/cli                 # Node 22.18+; or, for a Python project: uv add --dev harnesskit-cli
npx harnesskit init --agent claude-code --agent codex
npx harnesskit doctor
```

The engine comes prebuilt for macOS (arm64, x64), Linux (x64, arm64; glibc 2.28+) and Windows (x64). The packages named `harnesskit` on npm and PyPI are unrelated projects: ours are **`@hkkit/cli`** and **`harnesskit-cli`**, and both give you the `harnesskit` command. To run it without installing, use `npx @hkkit/cli <command>` or `uvx --from harnesskit-cli harnesskit <command>`.

<details>
<summary><b>From source</b></summary>

```bash
git clone https://github.com/Talos-protocol/harnesskit && cd harnesskit
make package        # the engine, the npm package (ts/hkkit-cli-*.tgz) and a wheel (python/dist/)
```

Or the full release set for this machine, installed and checked in fresh projects:

```bash
scripts/release/build-platform.sh aarch64-apple-darwin darwin-arm64 macosx_11_0_arm64 python3.11
scripts/release/pack.sh && scripts/release/verify.sh python3.11
```

</details>

New here? **[The user guide](docs/guide/README.md)** walks through everything: [a five-minute quickstart](docs/guide/02-quickstart.md), [each agent](docs/guide/03-agents.md), [the kits](docs/guide/04-kits.md), [models](docs/guide/05-models.md), [teams](docs/guide/06-teams.md), [skills](docs/guide/07-skills.md), [memory](docs/guide/08-memory-and-board.md), [hooks](docs/guide/09-hooks-and-policy.md), [your own kit](docs/guide/10-custom-kits.md), [code](docs/guide/15-from-code.md), and [every setting](docs/guide/16-configuration.md) and [command](docs/guide/17-commands.md).

Open your agent in the project and give it a task. It calls `hk_start` and gets back:
- the code or data the task needs;
- the project skills that fit the task;
- what shared memory recalls;
- what other agents are currently working on.

Its edits and commands go through the project's policy, and its result is checked before it is accepted. What it learns goes to shared memory for the next agent.

<details>
<summary><b>What <code>init</code> writes</b> (only inside the project; <code>harnesskit uninstall</code> removes it)</summary>

```
harnesskit.toml            one config: default harness, models, skills, policy, hooks, memory
.harness/skills/           the project's skills (SKILL.md folders, in git)
.harness/hooks/            hook scripts (in git)
.harness/memory/           shared memory and the live board for every agent here (ignored by git)
.harness/runs/<id>/        each run's journal, result and launch record (ignored by git)
.mcp.json, .claude/        Claude Code: the MCP server, native hooks, compiled skills
.codex/, .agents/skills/   Codex (and Cursor, Copilot, Antigravity, Devin with --agent)
```

</details>

### Save a human-readable run report

Add `--report-dir` to an embedded or agent-ladder run to save a shareable Markdown
summary alongside the unchanged machine-readable result.

```bash
npx harnesskit run --agent claude-code --task "Review the checkout flow" --report-dir ./checkout-report
```

The bundle contains `report.md` (outcome, evidence, attempts, usage and result),
`result.json` (the same JSON printed to stdout), and `README.md` (an artifact
guide). The report directory must be new; existing artifacts are never
overwritten. `--out` still writes JSON separately. Reports contain task and
result content: review them for sensitive information before sharing.

**Without an agent app:**

```bash
# Haiku first; Sonnet or Opus only when the evidence says so
npx harnesskit run --agent claude-code --task "total() ignores the quantity; fix it"

# A GitHub issue as the task
npx harnesskit run --agent claude-code --issue acme/shop#12

# A team: a plan, git worktrees and a merge queue
npx harnesskit team --agent claude-code --task "store money as integer cents"

# A kit for your own kind of work: it interviews you, writes the kit, and proves it
npx harnesskit build "Answer refund requests: look the order up, decide within policy, send the reply"
npx harnesskit kit check .harness/kits/refund-replies/kit.json     # prove a kit works, without a model

npx harnesskit models          # what the conductor has learned, per kind of task
npx harnesskit runs            # recorded runs; `runs replay <id>` re-runs one without a model
npx harnesskit memory review   # notes agents proposed, for a person to accept or reject
```

### Run the ladder with Codex

Install a recent [Codex CLI](https://learn.chatgpt.com/docs/cli/reference) and
sign in with `codex login`. Select model IDs available to your account, cheapest first:

```bash
harnesskit run --agent codex --ladder gpt-5.4-mini,gpt-5.4 --verifier gpt-5.4 --task "Review the checkout flow"
```

Each tier is a fresh `codex exec --json` session connected to the same HarnessKit
MCP engine, so its submission still goes through the harness evidence gate.
Use `@low`, `@medium`, `@high` or another supported reasoning effort in a tier.
Without `--verifier` the regular evidence-only ladder rules apply. The default
harness-only mode uses a read-only Codex sandbox, disables the native shell and
web search, and lets the harness govern its own tools. Codex user configuration
is not loaded for these isolated sessions; authentication and system policies
still apply. `[models] tier_tools = "all"` permits workspace-write native tools.

Codex reports token usage but not dollar spend: total cost is unknown, and
cost-based conductor learning, route persistence, lessons and Claude-backed
consults are disabled for this backend. Teams, builder and interactive model
escalation still use their existing Claude Code implementation. Set
`HARNESSKIT_CODEX` to a custom CLI path, and optionally
`HARNESSKIT_CODEX_ENV=INPUT_FILE,PROJECT_SETTING` to pass named environment
variables to the per-run MCP server.

## How it works

```mermaid
flowchart LR
    T([Task]) --> B[Brief<br/>context · skills · memory]
    B --> C{Conductor}
    C -->|start where the<br/>record says| M[Model tier<br/>Haiku → Sonnet → Opus]
    M --> E{Evidence}
    E -->|proved| A([Accepted])
    E -->|unproven| K{Check<br/>agreement · review}
    K -->|passes| A
    K -->|fails| C
    E -->|no result · rejected| C
    C -->|retry with advice<br/>or move up| M
    A --> R[(Experience<br/>record)]
    R -.->|learns from| C
```

1. **The brief.** Before the first model call, the engine gathers what the task needs: the relevant code or documents, the failing tests, the project skills that fit, and what shared memory recalls.
2. **The ladder.** The cheapest model works first, through the harness's tools only: a sandboxed shell and checked edits. If the result is rejected, the next tier gets what was tried, why it failed and the diff.
3. **The evidence.** Tests that failed before and pass after prove a result, and so does any check a spec marks as proof. An unproven result is accepted, checked, or sent up.
4. **The conductor.** For each kind of task, it estimates from the project's record how often each model is right and how far each check can be trusted. It then picks the option with the best expected value (`value × P(right) − cost`):
   - where to start;
   - whether to check, with a second blind run that must agree or a Sonnet review;
   - whether to retry with advice or move up, and to which model.
5. **The record.** Every attempt is labeled by what happened next:
   - tests passed: right;
   - the checks rejected it: wrong;
   - the next model kept the result: right;
   - the next model rewrote it: wrong;
   - your own verdict, given with `harnesskit models rate`.

   A share of accepted results is audited, so the estimates stay unbiased. When a stronger model fixes a weaker one's mistake, it writes a one-line lesson, and later tasks of the same kind see it.

Details: [the conductor (doc 28)](docs/design/28-conductor.md).

## Features

| | |
|---|---|
| **Harnesses** ([guide](docs/guide/04-kits.md)) | Presets: `solve` (code), `locate` (triage), `answer` (questions over documents), `analyze` (CSV and SQLite), `plan` (the team planner) and `bare`. Or a JSON spec whose tools, checks and landing step are commands in any language. |
| **The builder** ([guide](docs/guide/11-build-a-kit.md)) | `harnesskit build` is a kit that builds kits. It reads the project, asks you what it can't work out, shows you the design, writes the kit, and proves it. It may not assume: every decision names its source (an answer you gave, a file, or your own words), and that is checked. |
| **Kit tests** ([guide](docs/guide/12-test-a-kit.md)) | `harnesskit kit check` proves a kit without a model: each check passes a right sample and fails a wrong one, each tool answers, and a scripted task runs through it. Nothing real happens: scripts see `HK_DRY_RUN=1`, and landing that can't be undone is never tried. |
| **Two ways to drive it** | *Embedded*: the engine runs the loop with any model (`anthropic:…`, any OpenAI-compatible endpoint, or a function you write). *Host mode*: an agent with its own loop drives it through `harnesskit mcp`. |
| **Conductor** | Learned start tier, checks and escalation; agreement checks and reviews; audits; lessons; retry with advice; `consult` (a cheap session asks the strongest model and keeps the task); shadow mode; decision replay. |
| **Checks** | Hard checks block only on objective evidence. Soft checks advise. Every result is labeled verified, partial, unverified or rejected, and a run never ends empty-handed when a result exists. |
| **Hooks** | Typed lifecycle events: `run_start`, `before_model`, `after_model`, `before_tool`, `after_tool`, `before_submit`, `after_check`, `on_stuck`, `run_end`. Write them in Rust, as a command, or in Python or TypeScript. Every decision is journaled, so a replay gives the same answers. |
| **Policy** | Protected paths, no hook bypass or force-push, no changes to agent config, and secret redaction. It also applies inside each agent's own tools, through `harnesskit hook`. |
| **Skills** | `SKILL.md` folders ranked against each task by BM25, weighted by how earlier runs that used them ended. The best few go into context and the rest stay readable on demand. They are compiled into each agent's own skills folder. |
| **Shared memory** | One SQLite store per project, safe for concurrent processes. It holds facts and procedures with provenance. A proposed note becomes memory only when a second agent confirms it or a person accepts it. A note goes stale when the code it describes changes. |
| **Live board** | Agents claim files with leases. An agent editing a file another agent holds is told to re-read it and keep both changes. Claims are released as soon as a result is accepted. |
| **Teams** | `harnesskit team` plans tasks with owned files and runs them in git worktrees, with a model per task. It merges them through a queue that runs the project's check after each merge. |
| **Context** | Context built by code before the first step, stale reads superseded, long results kept as artifacts, compaction by code, and history that stays prompt-cache friendly. |
| **Beyond code** | A spec can mark the checks that prove a result (`"proof": true`), say how to compare two results (`"fingerprint"`), and declare actions that cannot be undone (`"irreversible": true`, so the accepted result lands once). This covers support replies, data work, media pipelines and games. |

## Use it from code

The same engine runs in-process (PyO3, N-API) or as a child process.

```python
from harnesskit import Harness

h = Harness("analyze", root="data/", model="anthropic:claude-haiku-5-5", advisor="anthropic:claude-opus-5-5")

@h.check(hard=True)
def reconciles(sub):
    return totals_match(sub["sql"]) or "Totals do not reconcile."

@h.hook("before_tool", tools=["data_sql"])
def paid_only(call, event):
    if "status" not in call["input"]["query"]:
        return {"deny": "Totals must filter on status."}

print(h.run("What is the total amount of paid orders?")["landed"])
```

```ts
import { Harness } from "@hkkit/cli";

const h = new Harness("solve", { root: ".", model: "openai-compatible:ollama/qwen3-coder" })
  .hook("before_tool", ({ input }) => (String(input.command).includes("kubectl") ? { deny: "Deploys go through CI." } : undefined), { tools: ["shell"] });

const result = await h.run("add(2, 3) returns -1; fix it");
```

## Configuration

Everything lives in one file, `harnesskit.toml`:

```toml
[models]
ladder     = ["haiku", "sonnet", "opus"]   # add effort with "haiku@high"
verifier   = "sonnet"
escalation = "auto"     # hand a rejected result up the ladder automatically
learn      = true       # false: the fixed ladder, every unproven result reviewed
value      = 1.0        # what a right result is worth to you, in dollars; higher buys more certainty
judges     = ["agree", "review"]
audit      = 0.1        # share of accepted results the next model audits
tier_tools = "harness"  # tiers act only through the harness's sandboxed tools
```

## Supported agents

| Agent | Integration | Live runs |
|---|---|---|
| Claude Code | MCP server, native hooks, compiled skills, model tiers as sessions | Yes, all the results above |
| Codex | MCP server and skills (`.codex/`, `.agents/skills/`) | Yes, host-mode rounds |
| Antigravity | Config files written by `init` and removed by `uninstall` | Partial pilots |
| Cursor, GitHub Copilot, Devin | Config files written by `init` and removed by `uninstall` (tested) | Not yet |

## Roadmap

| Phase | What | Status |
|---|---|---|
| 1 | A trustworthy conductor: code labeled by how much the next model kept, independent second runs, lean tiers | Built. Coding target missed by $0.001 a task. |
| 2 | General, cheaper, safer: proof checks, fingerprints, irreversible actions, consult, retry with advice, shadow mode, replay, sandboxed tiers | Built. Accuracy target met, cost target missed. |
| 3 | Plans and workflows learn: plan templates per kind of task, kept or retired by their record | Planned |
| 4 | `harnesskit improve`: diagnose from journals, propose one edit, trial it against the current version, keep it or retire it | Planned |
| 5 | Learning the person's demands: corrections become checks, ratings become labels, done-checks per kind of task | Planned |
| 6 | Proven in the field: Terminal-Bench 2.1 and SWE-bench Verified against each agent's own harness | Planned |

The full plan, with each phase's gate: [doc 29](docs/design/29-roadmap.md).

## Architecture

| Path | Contents |
|---|---|
| `rust/crates/hk-kernel` | The general harness kernel: model profiles, the journaled loop, context and memory policies, control decisions and checks. It has no domain knowledge. |
| `rust/crates/hk-harness` | Environments, presets, specs, project config, skills, hooks, shared memory and board, the conductor, agent installers, the team orchestrator, and the `harnesskit` command. |
| `rust/crates/hk-context`, `hk-memory`, `hk-evidence`, `hk-core` | The context, memory and evidence engines, plus their shared building blocks (BM25, personalized PageRank, append-only log). |
| `rust/crates/hk-engine` | The engines' service binary (JSON-RPC, MCP, command line). |
| `rust/crates/hk-py`, `hk-node` | In-process bindings for Python (PyO3) and Node (N-API). |
| `python/` | The `harnesskit` Python package: client and command. |
| `ts/` | The `harnesskit` npm package: client and command, plus the eval tooling (`ts/src/evals`). |
| `skills/` | Starter skills (`harnesskit init --starter-skills`). |
| `evals/` | Benchmarks, pre-registered experiments and their results. |
| `docs/design/` | Design docs. |
| `site/` | The website (its pages still describe the earlier TypeScript product). |

## Development

Requires Rust 1.89+, Node with pnpm, and Python 3.11+ with uv.

```bash
make test       # Rust, then the TypeScript and Python clients against the built binary
make lint       # rustfmt and clippy
make package    # the npm package and a wheel for this machine
```

## Project status

| Area | State |
|---|---|
| Engine: kernel, presets, specs, sandbox, journal and replay | Done. Tested with scripted models, a local HTTP server and the benchmarks' graders. |
| Conductor | Done. Measured in pre-registered rounds 4 and 5 ([results](#results)). |
| Hooks, skills, project config | Done. Tested in Rust, through the binary, and from Python and TypeScript on both transports. |
| Shared memory and board in host mode | Done. Tested with several concurrent `harnesskit mcp` servers and native hooks. |
| Team | Done. Tested with scripted models on a git repository (worktrees, merge queue, check). |
| Web search, GitHub issues | Brave, Tavily, Exa and SearXNG; `gh` or the REST API. Tested offline, not yet against the live services. |
| Packages | npm `@hkkit/cli` (plus per-platform engine packages) and PyPI `harnesskit-cli` (per-platform wheels), built, install-tested on every platform and published by `.github/workflows/engine-release.yml` on a version tag. |

## Documentation

| Doc | Topic |
|---|---|
| **[User guide](docs/guide/README.md)** | **How to use everything: install, agents, kits, models, teams, skills, memory, hooks, having a kit built for you, testing and using it, a cookbook of complete kits, code, configuration, commands, troubleshooting. Also offline: `harnesskit guide`** |
| [25 · The harness engine](docs/design/25-harness-engine.md) | The engine and its loop |
| [26 · Across languages](docs/design/26-engine-across-languages.md) | One engine for Rust, Python and TypeScript |
| [27 · One engine](docs/design/27-one-engine.md) | Project config, skills, hooks, shared memory, team |
| [28 · The conductor](docs/design/28-conductor.md) | A model ladder that learns from the project's record |
| [29 · Roadmap](docs/design/29-roadmap.md) | A general harness that improves itself |
| [All design docs](docs/design) | From the spec and runtime onward |

## License

[Apache-2.0](LICENSE)
