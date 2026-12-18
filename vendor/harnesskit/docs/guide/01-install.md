# 1 · Install

HarnessKit is one program, `harnesskit`, available from npm and PyPI. Install it into the project you want agents to work on, so every agent and teammate runs the same version.

## Which package

| Your project | Install | Run it as |
|---|---|---|
| Node or TypeScript (has a `package.json`) | `npm i -D @hkkit/cli` (or `pnpm add -D`, `yarn add -D`) | `npx harnesskit …` |
| Python, managed with uv | `uv add --dev harnesskit-cli` | `uv run harnesskit …` |
| Python, with pip and a virtual environment | `pip install harnesskit-cli` | `harnesskit …` (with the venv active) |
| Anything else (Go, Rust, a docs folder…) | either of the above, or install it globally (`npm i -g @hkkit/cli`) | `harnesskit …` |

> **Watch the name.** The packages called plain `harnesskit` on npm and on PyPI belong to unrelated projects. Ours are **`@hkkit/cli`** on npm and **`harnesskit-cli`** on PyPI. Both install a command named `harnesskit`, and the Python import is `harnesskit` too. Never run `npx harnesskit` in a folder where `@hkkit/cli` isn't installed: npx would download the other package.

> **PyPI.** Releases go to npm first. Until the Python wheels are on PyPI, each [GitHub release](https://github.com/Talos-protocol/harnesskit/releases) carries them. Install the one for your platform with `pip install harnesskit_cli-<version>-cp311-abi3-<platform>.whl`.

**Requirements**

- Node 22.18 or newer for the npm package, or Python 3.11 or newer for the Python one.
- A prebuilt engine for:
  - macOS: Apple silicon and Intel;
  - Linux: x64 and arm64, glibc 2.28 or newer (Ubuntu 20.04+, Debian 11+, RHEL 8+);
  - Windows: x64.

  Nothing needs compiling, and Rust is not required.
- Git, for `team`, and for finding the project root when there is no `harnesskit.toml` yet.
- The [Claude Code](https://claude.com/claude-code) command (`claude`), signed in, only if you want the model ladder (`run --agent claude-code`, `team --agent claude-code`). It uses your own Claude Code login, not an API key.

## Try it without installing

```bash
npx @hkkit/cli --version
uvx --from harnesskit-cli harnesskit --version
```

That's fine for a look around. For real use, install it into the project: the agent configs `init` writes start HarnessKit the way the project installed it (next section).

## How agents start it (the launcher)

`harnesskit init` writes config files that tell each agent how to start `harnesskit`. It picks the command from how the project installed it:

| What it finds | Command it writes |
|---|---|
| `@hkkit/cli` in `package.json` (`dependencies` or `devDependencies`) | `npx --no-install harnesskit` |
| `harnesskit` in `pyproject.toml` and a `uv.lock` | `uv run --quiet harnesskit` |
| `harnesskit` in `pyproject.toml`, or `.venv/bin/harnesskit` | `.venv/bin/harnesskit` |
| none of these | the full path of the `harnesskit` binary that ran `init` |

If you run it through the npm or Python wrapper, the wrapper passes the right command along itself. To choose it yourself, run `harnesskit init --launcher "<command>"`. After changing how the project installs HarnessKit, run `harnesskit sync`.

## Check the install

```bash
npx harnesskit doctor
```

`doctor` checks:
- the config;
- each connected agent's files;
- the launcher;
- the sandbox;
- the configured models and their keys;
- shared memory and skills.

Each line starts with `ok`, `note` (information, nothing wrong) or `FAIL`, and the command exits with code 1 when something fails. It never writes anything. For example, it doesn't create the memory folder.

## Upgrade

```bash
npm i -D @hkkit/cli@latest      # or: uv add --dev harnesskit-cli --upgrade-package harnesskit-cli
npx harnesskit sync             # refresh the agents' configs and compiled skills
```

Your config, skills, hooks, memory and run records are kept. They live in your project, not in the package.

## Remove

```bash
npx harnesskit uninstall        # disconnect every agent: removes what init wrote for them
npm rm @hkkit/cli               # or: uv remove --dev harnesskit-cli
```

`uninstall` leaves `harnesskit.toml`, `.harness/skills/`, `.harness/hooks/` and `.harness/memory/` in place, so reconnecting later brings everything back. Delete them by hand if you want them gone.

## Build from source

Requires Rust 1.89+, Node with pnpm, and Python 3.11+ with uv.

```bash
git clone https://github.com/Talos-protocol/harnesskit && cd harnesskit
make package        # the engine, the npm package (ts/hkkit-cli-*.tgz) and a wheel (python/dist/)
```

To use a binary you built yourself with the npm or Python package, set `HARNESSKIT_BIN=/path/to/harnesskit`.

The release set for your machine, built, installed in fresh projects and checked the way CI does:

```bash
scripts/release/build-platform.sh aarch64-apple-darwin darwin-arm64 macosx_11_0_arm64 python3.11
scripts/release/pack.sh && scripts/release/verify.sh python3.11
```

## Install problems

| Message | Fix |
|---|---|
| `the engine for <platform> is not installed. Reinstall without skipping optional dependencies` | The engine comes as an optional dependency for your platform. Reinstall without `--omit=optional` / `--no-optional`. In CI, don't cache `node_modules` across operating systems. |
| `there is no prebuilt engine for <platform>` | Your platform isn't prebuilt, for example Windows on Arm. Build from source and set `HARNESSKIT_BIN`. |
| Linux: `GLIBC_2.28 not found`, or `harnesskit: not found` on Alpine | The prebuilt engine needs glibc 2.28 or newer. On older distributions, or on musl-based ones such as Alpine, build from source and set `HARNESSKIT_BIN`. |
| `HARNESSKIT_BIN points at …, which does not exist` | Fix or unset the variable. |
| `npx harnesskit` runs something that isn't HarnessKit | `@hkkit/cli` isn't installed in this folder, so npx fetched the unrelated `harnesskit` package. Install `@hkkit/cli`, or use `npx --no-install harnesskit`. |
| Python: `the in-process engine is not in this install` | You asked for `transport="native"` but installed without the native module, for example from source. Install a wheel, or leave `transport` unset: the client then runs `harnesskit serve` as a child process instead. |

More in [Troubleshooting](19-troubleshooting.md).
