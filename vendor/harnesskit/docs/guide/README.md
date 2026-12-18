# HarnessKit user guide

HarnessKit puts one harness around every agent, script and model in a project. The harness:
- gives the agent the context it needs up front;
- keeps its edits and commands inside the project's rules;
- checks every result against real evidence before accepting it;
- remembers what was learned, for the next agent.

This guide covers everything you can do with it, in the order you are likely to need it.

## Start here

| You want to… | Read |
|---|---|
| Install it | [1 · Install](01-install.md) |
| See it work in five minutes | [2 · Quickstart](02-quickstart.md) |
| Use it from Claude Code, Codex, Cursor, Copilot, Antigravity or Devin | [3 · Agents](03-agents.md) |
| Pick the right kit for a job: code, triage, research, data, planning | [4 · The kits](04-kits.md) |
| Choose models, and have cheap models do most of the work | [5 · Models and the ladder](05-models.md) |
| Split a big change across several agents | [6 · Teams](06-teams.md) |
| Teach every agent how your project works | [7 · Skills](07-skills.md) |
| Let agents share what they learn, and see who is editing what | [8 · Memory and the board](08-memory-and-board.md) |
| Block risky actions, or add your own rules | [9 · Hooks and policy](09-hooks-and-policy.md) |
| Understand what a kit for your own kind of work is made of | [10 · Your own kit](10-custom-kits.md) |
| Have a kit built for you: describe the work, answer its questions | [11 · Have a kit built for you](11-build-a-kit.md) |
| Prove a kit works, without a model | [12 · Test a kit](12-test-a-kit.md) |
| Run a kit you built: terminal, agents, CI, code | [13 · Use your kit](13-use-your-kit.md) |
| Copy a complete kit: review, data rules, documents, sending | [14 · Kit cookbook](14-kit-cookbook.md) |
| Drive it from Python or TypeScript | [15 · From code](15-from-code.md) |
| Look up a setting | [16 · Configuration reference](16-configuration.md) |
| Look up a command | [17 · Command reference](17-commands.md) |
| Inspect, replay and audit runs | [18 · Runs and replay](18-runs.md) |
| Fix something that does not work | [19 · Troubleshooting](19-troubleshooting.md) |

The whole guide is also in the command itself, for you and for your agents: `harnesskit guide`, `harnesskit guide kits`, `harnesskit guide --search "dry run"`.

## Words used in this guide

- **Kit** (or harness): a ready-made setup for one kind of work. A kit has its own tools, its own brief, its own checks and its own finish step. HarnessKit comes with `solve`, `locate`, `answer`, `analyze`, `plan`, `bare` and `build`, and you can have your own built (`harnesskit build`) or write it as a JSON spec.
- **Run**: one task done by one kit with one model. Each run is recorded in `.harness/runs/<id>/`.
- **Brief**: what the kit works out before the model's first step: relevant code or data, what the tests say now, matching skills and memory.
- **Spec**: the JSON file that describes a kit of your own. It sits in a folder with its scripts and samples.
- **Check**: a test of the result. A **hard** check blocks acceptance and is used only for objective evidence. A **soft** check only gives advice.
- **Support**: how well the result is backed: `verified`, `partial`, `unverified` or `rejected`.
- **Host mode**: an agent with its own loop, such as Claude Code, uses HarnessKit's tools through MCP.
- **Embedded mode**: HarnessKit runs the loop itself, calling a model API or a function you provide.
- **Ladder**: the models from cheapest to strongest (for example Haiku, then Sonnet, then Opus). A task moves up only when the evidence says the result is not good enough.
- **Conductor**: the part of the ladder that learns from your project's history where to start, how to check, and when to move up.

## Two ways to use it

**With an agent you already use.** Run `harnesskit init --agent claude-code` once. From then on, Claude Code gets the brief, the checks, shared memory and the policy every time you give it a task. You don't type any HarnessKit commands for this. See [Agents](03-agents.md).

**Without an agent app.** `harnesskit run` does a task from the terminal, a script or CI:
- `--agent claude-code` climbs the model ladder through your Claude Code login;
- `--model` uses any model API directly.

`harnesskit team` splits a larger change across several runs. See [Kits](04-kits.md), [Models](05-models.md) and [Teams](06-teams.md).

Both ways read the same `harnesskit.toml` and share the same memory, skills, hooks and records.
