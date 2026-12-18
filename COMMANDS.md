# Complete command reference

Run all commands from the extracted project root unless stated otherwise.
Use `python3` 3.11+. Commands use a macOS/Linux/WSL shell; `open` is for
macOS (on Linux use `xdg-open`, or browse to the file in your file manager).

## 1. Discover and verify

```sh
python3 market.py --help
python3 run.py --help
python3 idea_lab.py --help
python3 producthunt_mcp.py --help
python3 install_harnesskit.py --help
python3 market.py --list-sources
make test
make demo
open .market/demo
```

## 2. Market collector: no model account needed

```sh
# A synthetic offline test (not real market evidence)
python3 market.py --demo --scale quick

# TrustMRR-only, current bounded official AI discovery
python3 market.py --scale standard --sources trustmrr

# Product Hunt official MCP only
python3 market.py --scale quick --sources producthunt

# Mixed sources
python3 market.py --scale standard --days 30 --sources trustmrr,producthunt,hn,github
python3 market.py --scale deep --days 60 --sources trustmrr,producthunt,hn,github --workers 2 --top 12

# Dated sources only, fixed as-of (no historical TrustMRR discovery)
python3 market.py --scale standard --days 30 --sources hn,github --as-of 2026-12-01

# Keep an output separate from .market/latest
python3 market.py --scale standard --sources trustmrr --out .market/trustmrr-check

# Collect a separate run without a model
python3 run.py --scale standard --scan-only --sources trustmrr,producthunt,hn,github

# Inspect the outputs
open .market/latest
open .market/trustmrr-check
open .market/runs
```

Default source settings live in `market.toml`. All live calls are bounded.
`--days` applies to dated sources, not a historical revenue trend for TrustMRR.

| Scale | Max records/source | Standard API requests/source | MCP requests/source | Total request cap |
|---|---:|---:|---:|---:|
| quick | 40 | 2 | 5 | 12 |
| standard | 120 | 6 | 11 | 36 |
| deep | 500 | 16 | 25 | 96 |

TrustMRR public discovery: exactly one request, at most 50 records before
deduplication and profile limits. Neither deep scale nor additional workers
increases that official sample. Other sources may return fewer observations.

## 3. Configure the source scale and categories

```sh
cp market.toml market.custom.toml
# Edit market.custom.toml in your editor; e.g. on macOS:
open -e market.custom.toml
python3 market.py --config market.custom.toml --scale standard --sources trustmrr,hn
```

To add a new custom scale, append this example to the TOML config (do not
duplicate an existing section):

```toml
[scales.research]
records_per_source = 200
requests_per_source = 8
mcp_requests_per_source = 13
max_total_requests = 48
```

```sh
python3 market.py --config market.custom.toml --scale research --days 45
```

Change `[weights]`, `[categories.*]`, `[sources.*]` in the copied file
as documented in METHODOLOGY.md. Use `examples/sources.toml` for authorized
CSV/RSS/JSON feeds. Never enable a source you do not have permission to
use. Generic adapters cannot be used to circumvent the dedicated
TrustMRR or Product Hunt access policy.

### Optional credentials

Defaults require no API key for public discovery, HN or the public MCP.
GitHub's standard authenticated API may allow more requests within the
toolkit caps. Export a token in your own shell using your secret manager;
do not paste it into config, logs, or source files. The variable names
are `GITHUB_TOKEN`, `PRODUCT_HUNT_TOKEN` (optional GraphQL adapter),
and `TRUSTMRR_API_KEY` (optional, permissioned).
TrustMRR API requires prior written permission for the intended data use,
including AI grounding; possession of a key is not sufficient.
Only once authorized, set `sources.trustmrr.enabled = false`, enable
`sources.trustmrr_api`, and set its `permission_confirmed = true` in the
custom TOML. Then run:

```sh
python3 market.py --config market.custom.toml --scale quick --sources trustmrr_api
```

The authenticated connector remains bounded by its hard 30-record and
3-request limits. See METHODOLOGY.md for details.

## 4. Install and check the bundled HarnessKit

```sh
cargo --version
python3 install_harnesskit.py --source
python3 install_harnesskit.py --check
# Equivalent:
make install
make kit-check
```

Rust/Cargo 1.89+; compiler toolchain required. Native binaries are built
into `.harnesskit/build/release/`. The upstream sources are in
`vendor/harnesskit/` and all dependency versions are locked. First
build requires registry access unless dependencies have been cached.
If Cargo is installed already but not found, load your Rust environment
per your installation instructions.

Existing binary reuse (optional, replace path with a real executable):

```sh
export MARKET_HARNESSKIT_BIN="/absolute/path/to/harnesskit"
python3 install_harnesskit.py --check
# Return to normal automatic discovery:
unset MARKET_HARNESSKIT_BIN
```

## 5. Codex analysis (recommended if you use Codex)

```sh
npm install -g @openai/codex
codex login
codex login status
python3 run.py --scale standard --days 30 --sources trustmrr,producthunt,hn,github --agent codex --task "Identify promising indie SaaS opportunities and validation experiments."
```

If using an existing Codex CLI, no npm install needed. The toolkit also
looks for the ChatGPT macOS app CLI; an explicit override is available:

```sh
export MARKET_CODEX_BIN="/absolute/path/to/codex"
```

Analyze a saved snapshot without another collection:

```sh
python3 run.py --snapshot .market/latest/snapshot.json --agent codex --codex-timeout 900 --task "Compare sectors and propose evidence-linked interview questions."
```

Optional `--codex-model MODEL` uses a model supported by your Codex
account. The wrapper's Codex mode is real HarnessKit MCP with a
read-only host and evidence-gated landing, not the native model ladder.
It cannot auto-escalate to Claude. The pinned bundled engine also
includes the native Codex ladder contribution; the wrapper uses the
previously established MCP path for compatibility.

## 6. Claude Code analysis

```sh
claude auth login
claude auth status
python3 run.py --snapshot .market/latest/snapshot.json --agent claude-code --task "Find promising indie SaaS opportunities"
```

Claude Code uses HarnessKit's native ladder; the model provider may
charge for calls. When OAuth expires, sign in again and reuse the path
printed by the failed run. `--model PROVIDER:MODEL` is an alternative
for an explicitly configured model provider; provider-specific setup
and costs apply.

## 7. Completely offline evidence-gated replay

After step 4, the following uses the included fixed synthetic fixture
and scripted model. It first rejects an invented evidence ID, then
accepts corrected evidence. No account, network or model credits
are used by this run.

```sh
python3 run.py --snapshot .harness/kits/indie-market/fixtures/snapshot.json --model "scripted:$PWD/.harness/kits/indie-market/scripted-model.json"
python3 idea_lab.py demo
```

Read the printed report and prototype path. The demo auto-approves
only its synthetic case. Open `examples/idea-lab-demo/prototype.html`
for the included example.

## 8. Idea Lab lifecycle

```sh
python3 idea_lab.py new "An invoice reconciliation assistant for small agencies"
python3 idea_lab.py grill
# Record a specific answer (unknown is an acceptable unvalidated answer):
python3 idea_lab.py grill --answer "customer=Small agency owners" --no-interactive
python3 idea_lab.py market --snapshot .market/latest/snapshot.json
# Alternatively collect a new, bounded snapshot:
# python3 idea_lab.py market --scale standard --days 30 --sources trustmrr,hn,github
python3 idea_lab.py review --agent codex
# Only after inspecting the evidence-gated review:
python3 idea_lab.py approve --yes
python3 idea_lab.py prototype
python3 idea_lab.py status
python3 idea_lab.py list
# Provide feedback and continue to a revised review:
python3 idea_lab.py feedback --text "Simplify the initial input screen."
python3 idea_lab.py resume --agent codex
# Review the new proposal, approve it explicitly, then regenerate.
python3 idea_lab.py approve --yes
python3 idea_lab.py prototype
```

Use `python3 idea_lab.py COMMAND --help` for options and optionally pass a
case ID after the command to select a specific idea. No unbounded
background agent or scheduler runs; each invocation is finite.

## 9. Where are my files?

| Path | What it contains |
|---|---|
| `.market/latest/` | Latest offline dashboard, deterministic live report, snapshot JSON, CSV |
| `.market/demo/` | Synthetic demo data |
| `.market/runs/<run-id>/` | Isolated collection or analysis run |
| `.idea-lab/` | Private ideas, answers, market evidence, reviews and prototypes |
| `.harness/runs/` | Engine journals |
| `.harnesskit/` | Local CLI build and Cargo cache |
| `examples/demo-output/` | Pre-generated synthetic report, JSON and CSV |
| `examples/idea-lab-demo/` | Pre-generated synthetic prototype and review |
| `vendor/harnesskit/` | Source and license |

All reports use Markdown; open them in VS Code, Obsidian or any Markdown
viewer. Open `prototype.html` in a browser. `report.md` contains
measurements and limitations. The optional `agent-report.md` is created
only if accepted by the kit. Codex and Claude execution records differ;
inspect the specific run folder printed by the wrapper.

## 10. Troubleshooting

- **HarnessKit not found:** run `python3 install_harnesskit.py --source`
  or point at a compatible executable. The old npm package is not used.
- **Rust network/build fails:** fix registry access in your normal
  terminal, ensure Cargo 1.89+ and compiler tools are available, then retry.
  Collection and deterministic reporting still work with Python alone.
- **Codex/Claude authentication error:** sign in with the appropriate CLI
  and rerun the exact printed resume command. Do not repeat API collection.
- **MCP error or rate limit:** inspect the source coverage table. Do not
  try to bypass authentication or access restrictions. Use enabled permitted
  sources, a smaller profile, or a previously saved snapshot.
- **No accepted findings:** review the engine run output. A failed or rejected
  submission is not an accepted result. The deterministic report remains.
- **TrustMRR missing or limited records:** expected possible outcome of the
  bounded discovery API, particularly during provider outages. It is not
  a comprehensive startup database.
- **Cannot see folders:** paths beginning with a dot are hidden in Finder
  (Cmd+Shift+. shows them). Run the commands from the project root.
- **Sharing:** send this source ZIP and synthetic examples. Do not share
  private API keys, auth data, or restricted datasets.

See [METHODOLOGY.md](METHODOLOGY.md) for collection semantics and the evidence
validation contract, and [VERIFICATION.md](VERIFICATION.md) for actual
testing coverage in this release.
