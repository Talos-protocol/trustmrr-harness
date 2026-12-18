# 17 · Command reference

Run commands as `npx harnesskit …` (npm), `uv run harnesskit …` (uv), or `harnesskit …` (on your PATH). Every command takes `--project <folder>`, and `--help` shows every flag.

**Exit codes:**

| Code | Meaning |
|---|---|
| `0` | Success. |
| `1` | The command ran but failed, for example a run that ended in `error`, or `doctor` finding a problem. |
| `2` | A usage error: a bad flag, a missing folder, an unknown value. |

Messages go to stderr; results (often JSON) go to stdout, so `| jq` works. A closed pipe (`| head`) ends quietly.

## Setup

| Command | What it does |
|---|---|
| `init [--agent A]… [--model M] [--launcher CMD] [--starter-skills]` | Writes `harnesskit.toml`, `.harness/skills/` and `.harness/hooks/`, the `.gitignore` entries, and each named agent's files. Run it again to add agents. Agents: `claude-code`, `codex`, `cursor`, `copilot`, `antigravity`, `devin`. |
| `sync [--launcher CMD]` | Refreshes the agents' files and compiled skills after you edit the config or skills. |
| `uninstall [--agent A]…` | Disconnects the named agents, or all of them. The config, skills, hooks and memory stay. |
| `doctor` | Checks the config, agents, launcher, sandbox, models and keys, memory, skills and web search. Read-only. |

## Doing work

### `run`

Runs a kit on a task.

| Flag | Meaning |
|---|---|
| `--task TEXT` / `--task-file F` / `--issue REF` | The task. `--issue` takes `owner/repo#12`, an issue URL, or `#12` (for this repo's `origin`). It is read with `gh`, else the REST API with `GITHUB_TOKEN`. The issue text is fenced as untrusted. |
| `--harness K` | A kit (`solve`, `locate`, `answer`, `analyze`, `bare`, `plan`, `build`), a spec file, or `team` (default: `[harness] default`). |
| `--workspace DIR` | The folder to work on (default: the project). |
| `--model M` | `provider:model` (default `[harness] model`). Embedded mode. |
| `--agent claude-code` | The model ladder through Claude Code instead of embedded mode. |
| `--advisor M`, `--plan`, `--review` | The stronger model, and asking it for a plan or a review. |
| `--profile JSON` | Model profile overrides. |
| `--memory shared\|run\|off` | Memory for this run. |
| `--sandbox auto\|os\|none` | Isolation for the model's commands. |
| `--skills DIR`… | Extra skill folders. |
| `--no-hooks` | Without the project's hooks and policy. |
| `--corpus FILE` | Documents for `answer`. |
| `--max-steps N`, `--seed N`, `--run-id ID` | Limits and identity. Reusing the run id of an interrupted run resumes it from its journal. |
| `--out FILE`, `--trace` | Also write the result to a file; record a detailed trace. |

Ladder-only flags (with `--agent claude-code`):

| Flag | Meaning |
|---|---|
| `--ladder` | The tiers, cheapest first, e.g. `haiku,sonnet,opus`. |
| `--verifier` | The reviewer, or `none`. |
| `--handoff keep\|reset` | Whether a stronger model continues from earlier changes. |
| `--no-route`, `--no-learn`, `--no-retry` | Turn off routing, the conductor, or retrying with advice. |
| `--value $`, `--audit 0..1`, `--judges agree,review` | Conductor settings. |
| `--shadow` | Draft only, never land. |

See [Models](05-models.md#settings).

### `team`

Splits a change across several runs in git worktrees and merges them. Flags: `--task` or `--plan FILE`, `--agent claude-code`, `--model`, `--planner`, `--advisor`, `--parallel N`, `--check CMD`, `--sandbox`, `--max-steps`, `--dry-run`. See [Teams](06-teams.md).

## Your own kits

| Command | What it does |
|---|---|
| `build ["NEED"] [--model M \| --agent claude-code] [--answers FILE] [--fresh] [--max-steps N] [--sandbox S] [--json]` | Has a kit built for your own kind of work. It asks you about the work, writes the kit into `.harness/kits/`, and proves it. Without `NEED`, it asks, or continues the interview in progress. Exits `3` when it is waiting for answers. See [Have a kit built for you](11-build-a-kit.md). |
| `kit check SPEC [--strict] [--traced] [--interview FILE] [--no-runs] [--json]` | Proves a kit works without a model: it loads, its checks pass and fail their samples, its tools answer, its scripted runs end as expected. Nothing real is done. `--strict`: missing samples fail. `--traced`: every decision names its source. Exits `1` on a failure. See [Test a kit](12-test-a-kit.md). |
| `kit new NAME [--dir DIR] [--lang python\|node]` | Writes a small working kit to start from: a spec, a check, a landing step, samples and a README, in `.harness/kits/NAME/`. |
| `guide [TOPIC] [--search WORDS]` | This guide, offline. No argument lists the pages; `guide kits` prints one; `guide kits#solve` prints one section. Read-only. |

## Looking back

| Command | What it does |
|---|---|
| `runs [--week] [--json]` | Recorded runs, newest first: id, kit, model, outcome, support, steps, tokens. |
| `runs show ID` | A run's result and its last events. |
| `runs replay ID` | Re-runs a recorded run from its journal without calling a model. For a ladder, it re-derives the conductor's decisions from the record as it stood. See [Runs](18-runs.md). |
| `models [--harness K] [--json]` | What the conductor learned per kind of task, and what it would do now. |
| `models rate LADDER right\|wrong` | Your verdict on a ladder's result: the strongest label the conductor learns from. |
| `models truth LADDER FILE` | What you actually did on a task the ladder drafted in `--shadow`, as JSON (`{"answer": …}` or `{"files": [...]}`). |

## Memory, board and skills

| Command | What it does |
|---|---|
| `memory review` | Proposed and quarantined notes: accept, reject, skip, quit (interactive). From a script it lists them. |
| `memory list [--status S] [--limit N]` | Notes by status: `active` (default), `proposed`, `quarantined`, `retired`. |
| `memory search QUERY [--k N]` | Search, including proposed notes. |
| `memory accept ID…` / `reject ID…` / `forget ID…` | Review without the prompt. `forget` deletes the text. |
| `memory stats` | Counts as JSON. |
| `board` | Agents active in the last 30 minutes, claims, recent posts. |
| `board post KIND TEXT` | Posts a `finding`, `decision`, `question` or `status`. |
| `board release RESOURCE` | Frees a claim, whoever holds it: a path, `file:src/a.py`, or `task:name`. |
| `skills list` / `show NAME` | The project's skills. |
| `skills lint` | Names, descriptions, size, scopes, references, overlaps. Exits 1 on errors. |
| `skills report` | How runs that saw each skill ended, with a score. |
| `skills compile` | Writes the skills into the connected agents' folders (part of `sync`). |

## Plumbing

These are what agents and clients run. You rarely need them by hand.

| Command | What it does |
|---|---|
| `mcp [--harness K] [--root DIR] [--memory M] [--model M] …` | Serves one kit over MCP on stdio. This is what an agent's MCP config starts. `--model` sizes tool results for the agent's model. |
| `hook --host AGENT [--event pre-tool\|session-start\|prompt\|session-end]` | The native hook an agent runs on its own tools. |
| `serve` | The session protocol (JSON-RPC, one message per line) on stdio, for any language. |
| `harnesses` | Lists the kits. |
| `profile --model M [--profile JSON]` | The profile the engine plans by for a model. |
