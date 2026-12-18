# 7 · Skills

A skill is a short how-to for your project: "how we run the tests", "how to add a migration", "check totals two ways". Write it once in `.harness/skills/`, and every agent and run in the project gets it when a task calls for it. Claude Code, Codex, scripts and CI all use the same files.

## Start with the starter skills

```bash
npx harnesskit init --starter-skills         # copies them into .harness/skills/, where you own and edit them
```

| Skill | For kit | What it teaches |
|---|---|---|
| `reproduce-before-fixing` | solve | Reproduce a reported bug with a failing test before changing code |
| `smallest-change` | solve | Keep a change to what the task asks for |
| `localize-from-a-report` | locate | Find the files a report is about, from its anchors (errors, names, traces) |
| `multi-hop-questions` | answer | Write the chain of facts, answer each hop from a passage |
| `check-your-totals` | analyze | Filters, units, duplicates and joins; compute it two ways |
| `split-into-tasks` | plan | Split a change so several agents can work at once |
| `working-with-other-agents` | all | Use the shared memory and the board |
| `verify-before-submit` | all | Check the result against the task before submitting |
| `writing-skills` | all | Write or improve a skill for this project |
| `building-kits` | all | Build a kit for someone's own kind of work: interview, write, prove with `kit check` |

## Write your own

A skill is a folder with a `SKILL.md`, in the [Agent Skills](https://agentskills.io) layout:

```
.harness/skills/
└── add-a-migration/
    ├── SKILL.md
    └── references/
        └── naming.md        # optional, read on demand
```

```markdown
---
name: add-a-migration
description: "Add a database migration with Alembic and test it both ways. Use when a task changes a model, a column, a table or an index."
metadata:
  harnesskit:
    harness: solve          # optional: only for these kits (solve, locate, answer, analyze, plan)
---
# Add a migration

1. Generate it: `alembic revision --autogenerate -m "<what changed>"`. Done when a file appears in `migrations/versions/`.
2. Read the generated file and remove anything unrelated to the task.
3. Run `alembic upgrade head`, then `alembic downgrade -1`, then `upgrade head` again. Done when all three succeed.
4. Naming rules are in references/naming.md.
```

**The rules** (checked by `harnesskit skills lint`):
- **`name`**: lowercase letters, digits and hyphens, at most 64 characters, and the same as the folder name.
- **`description`**: required, under 1024 characters. Say what the skill does, then "Use when …" with the words a task would contain. Selection matches tasks against the description, so it does most of the work.
- **Body**: numbered steps, ideally each with a "Done when" check, under about 150 lines. Put long material in `references/`, which the agent reads with `skill_read` when it needs it.
- **Scope**: `metadata.harnesskit.harness` names the kits a skill is for. Leave it out to offer the skill to every kit. Lint warns about kits that don't exist.
- **References**: files the body mentions must exist.
- **Overlaps**: lint warns when two descriptions overlap so much that selection can't tell them apart.

After editing, run:

```bash
npx harnesskit skills lint        # problems, with the file and the fix
npx harnesskit sync               # compile into the agents' skills folders
```

## How a skill gets picked

For each task, skills are ranked by code, not by a model:
1. **Match.** BM25 relevance of the task's words to each skill's name and description (counted twice) and the start of its body.
2. **Track record.** That score is multiplied by `0.5 + prior`. The prior is how often runs that saw the skill ended verified, with a partial counting half. A skill with no runs yet starts at one success in two.
3. **Select.** The top `top_k` (default 3) go into the brief, within a size budget. A skill too long to include is listed by name. The rest stay available through `skill_read`.

So a skill that keeps showing up in failed runs gradually drops out of selection, and a skill that keeps helping rises.

## Measure them

```bash
npx harnesskit skills list         # every skill, its kit and the first line of its description
npx harnesskit skills show <name>  # one skill as the agents see it
npx harnesskit skills report       # for each skill: runs that saw it, verified, partial, failed, and a score
```

`report` flags a skill with at least five runs and a score under 0.3. Such a skill is either wrong or matched to the wrong tasks: fix its description or remove it.

## Where skills come from

`[skills] paths` lists the folders to load (default `[".harness/skills"]`). A folder can hold `<skill>/SKILL.md`, or `<kit>/<skill>/SKILL.md` to scope skills by folder. Add a shared folder to give several projects the same skills:

```toml
[skills]
paths = [".harness/skills", "../team-skills"]
top_k = 3
compile = true          # write them into each connected agent's own skills folder
```

For a single run, add folders with `harnesskit run --skills extra/`, or from code with `skills=[…]`.

## Compiled into each agent

With `compile = true`, `sync` (and `skills compile`) writes each skill into the agents' own folders:
- `.claude/skills/` for Claude Code;
- `.agents/skills/` for Codex, Cursor, Copilot, Antigravity and Devin.

So a skill also works when the agent picks it up on its own, outside a HarnessKit task. Compiled folders carry a `.harnesskit-generated` mark:
- only changed skills are rewritten;
- skills you remove are removed;
- folders without the mark (skills you wrote directly for an agent) are never touched.

Keep editing the originals in `.harness/skills/`: compiled copies are overwritten.
