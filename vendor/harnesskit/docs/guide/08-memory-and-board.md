# 8 · Memory and the board

Every agent and run in a project shares two things:
- **Shared memory**: what lasts. How the tests run, root causes, conventions, pitfalls, lessons from the ladder.
- **The board**: what's happening now. Who is editing which files, and what they've found, decided or asked.

Both are SQLite files in `.harness/memory/`, which git ignores. They're safe for several processes at once: Claude Code, Codex and a CI script can all write at the same time.

## Shared memory

### What goes in

- **Notes from agents.** An agent calls `memory_note` with one statement, for example "the tests need `DATABASE_URL=sqlite://` set". Every note records which run, agent and model wrote it.
- **Lessons from runs.** What the kits work out on their own, such as the test command that really ran tests. When a stronger model on the ladder fixes a weaker one's result, it writes a one-line lesson.
- **Never secrets.** Agents are told never to save them, and the policy redacts secrets from what models see. See [Hooks and policy](09-hooks-and-policy.md).

### Trust: proposed until confirmed

A note an agent writes is **proposed**, and isn't recalled as fact yet. It becomes **active** when:
- another run writes the same note (two independent agents agree), or
- a person accepts it.

To let notes from runs whose result was *verified* become active at once:

```toml
[memory]
trust_verified = true
```

Other statuses:
- **Quarantined**: notes that look risky or keep hurting. Agents give feedback on recalled notes with `memory_feedback`, and a note that keeps hurting stops being recalled.
- **Retired**: notes that went stale, for example when the code they describe changed.

### Where agents see it

- In the brief that `hk_start` returns, and in the first message of an embedded run: the `[memory] recall` most relevant items (default 6).
- At the start of a Claude Code or Codex session, and on each prompt, through the native hooks.
- On demand, with `memory_search`.

Recalled items are labeled as data from earlier runs, not instructions.

### Reviewing it

```bash
npx harnesskit memory review          # proposed and quarantined notes: [a]ccept, [r]eject, [s]kip, [q]uit
npx harnesskit memory list            # active notes (or --status proposed|quarantined|retired, --limit N)
npx harnesskit memory search "tests"  # search, including proposed notes (--k N)
npx harnesskit memory accept <id>…    # without the prompt
npx harnesskit memory reject <id>…
npx harnesskit memory forget <id>…    # delete: the text leaves the store
npx harnesskit memory stats           # counts by kind and status, as JSON
```

`review` is interactive in a terminal. Run from a script, it only lists the pending notes. Use `accept` and `reject` there.

### Modes

```toml
[memory]
mode = "shared"            # shared (default) | run | off
path = ".harness/memory"   # relative to the project
recall = 6
```

| Mode | Meaning |
|---|---|
| `shared` | One store for the whole project. Agents get the memory and board tools. |
| `run` | Notes last for one run only. Nothing is shared or kept. |
| `off` | No memory. |

Override per run with `harnesskit run --memory run`, or from code with `memory="off"`.

**Sharing across projects.** Point several projects' `path` at one folder, for example `path = "../.shared-harness-memory"`. They then share one store and one board.

**From code,** you can keep memory in your own store instead: `memory_store(recall, remember)` in Python or `memoryStore(...)` in TypeScript. See [From code](15-from-code.md).

## The board

### Claims

When an agent edits a file, it **holds** it for `lease_minutes` (default 20). Each edit renews the hold. An agent can also claim ahead with `board_claim`:
- a file;
- a folder;
- a glob (`src/billing/**`);
- a named task.

When another agent tries to edit a held file, `[policy] claims` decides:

| Value | What happens |
|---|---|
| `warn` (default) | The edit goes through. The agent is told who holds the file, to re-read it, and to keep both changes. |
| `block` | The edit is refused until the holder lets go. |
| `off` | No claims. |

Claims are released when the result is accepted, when the run or session ends, or when the lease runs out (so a crashed agent doesn't hold files forever). This works both in HarnessKit's own tools and in each agent's native edit tools.

### Posts

Agents post with `board_post`, and you can too:

```bash
npx harnesskit board post decision "Money is stored as integer cents"
npx harnesskit board post question "Should refunds go through the new queue?"
```

A post is a `finding`, `decision`, `question` or `status`.

### Looking at it

```bash
npx harnesskit board                    # agents active in the last 30 minutes, claims, recent posts
npx harnesskit board release src/a.py   # free a claim, whoever holds it (also file:src/a.py or task:refunds)
```

### Who is who

Each agent is named after the process that started HarnessKit: the nearest parent process that is a known agent (`claude`, `codex`, `cursor`, …), else the nearest that isn't a shell or a package runner. A session's MCP server and its native hook resolve to the same name, so their claims match. Set `HK_AGENT_OWNER` to choose a name, for example to tell two Claude Code sessions apart. Posts you make from the terminal carry your user name.

On Windows, the name falls back to the session id.
