# TrustMRR Market Toolkit

**Start here.** This distribution combines the TrustMRR-first Indie Market Radar,
Product Hunt MCP, Hacker News and GitHub collectors, two real HarnessKit custom
kits, and the interactive Idea Lab prototype workflow.

## 1. Extract and open

On macOS, double-click `trustmrr-market-toolkit-complete.zip` in Finder.
Open Terminal and change to the folder you extracted. Example:

```sh
cd ~/Downloads/trustmrr-market-toolkit
python3 --version
```

When the ZIP is somewhere else, adjust the path. Use Python 3.11 or newer.
On Linux use your file manager or `unzip`; on Windows use WSL for the
shell-based HarnessKit tools.

## 2. Try the toolkit without an account or network

```sh
python3 market.py --demo --scale quick
open .market/demo/dashboard.html
python3 -m unittest discover -s tests -v
```

The demo is synthetic. You can also open `examples/demo-output/report.md`
in a Markdown viewer immediately. No Python packages need installing.

## 3. Get current TrustMRR market signals

```sh
python3 market.py --scale standard --sources trustmrr
open .market/latest
```

For a cross-market analysis:

```sh
python3 market.py --scale deep --days 30 --sources trustmrr,producthunt,hn,github
open .market/latest
```

Read `README.md` and `report.md` first; the structured output is `snapshot.json` and
`signals.csv`. A larger scale collects more dated signals, not more than the
fixed TrustMRR discovery sample (up to 50 records). The source status table
shows any failures or missing data. TrustMRR collection uses an official
public discovery endpoint, not HTML scraping. Respect source terms; keep
real snapshots private. The authenticated API is disabled by default.

## 4. Install HarnessKit for verified AI research

Skip this step if all you want is collection and ranking.
Install the Rust toolchain (Rust/Cargo 1.89+) and the platform's C compiler.
On macOS, if needed, use `xcode-select --install` and install Rust from
https://rustup.rs/. Then:

```sh
cargo --version
python3 install_harnesskit.py --source
python3 install_harnesskit.py --check
```

The first compile may take several minutes and needs Cargo registry access.
It builds the bundled source locally; no npm HarnessKit package is required.
If you already have a compatible binary, see [COMMANDS.md](COMMANDS.md).

## 5. Start using Codex or Claude Code

Install the official Codex CLI if not already installed:

```sh
npm install -g @openai/codex
codex login
codex login status
```

Use the snapshot from step 3; do not collect the same live data again:

```sh
python3 run.py --snapshot .market/latest/snapshot.json --agent codex --task "Find promising indie SaaS opportunities, supporting evidence and validation experiments."
```

The command prints a new run folder. Its deterministic `report.md` is
always independent of the model; `agent-report.md` is only produced if
the evidence gate accepts the model's submission. Model/provider
authentication and quotas apply.

For Claude Code instead, install the official CLI, sign in with
`claude auth login`, check `claude auth status`, and replace
`--agent codex` with `--agent claude-code`.

## 6. Grill an idea and build a prototype

```sh
python3 idea_lab.py new "A product feedback tool for freelance developers"
python3 idea_lab.py grill
python3 idea_lab.py market --snapshot .market/latest/snapshot.json
python3 idea_lab.py review --agent codex
# Read the printed review before approving:
python3 idea_lab.py approve --yes
python3 idea_lab.py prototype
python3 idea_lab.py status
```

Open the printed `prototype.html` path in a browser. It is an offline
clickable mock-up, not a production application. To see a synthetic
end-to-end prototype with no paid model, run `python3 idea_lab.py demo`
after installing HarnessKit.

## What to read next

- [COMMANDS.md](COMMANDS.md): all routine commands, customization and troubleshooting.
- [METHODOLOGY.md](METHODOLOGY.md): source methods, budgets, evidence rules and architecture.
- [VERIFICATION.md](VERIFICATION.md): release verification and known limitations.
- `market.toml`: editable configuration.
- `.harness/kits/`: two HarnessKit custom kits (hidden in Finder; press Cmd+Shift+. to show).
- `vendor/harnesskit/`: pinned source, upstream guide and license.

Share the ZIP (which contains only synthetic example data), **not** a ZIP
of your private run folders or API keys.
