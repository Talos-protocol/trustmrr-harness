# Full methodology — TrustMRR Harness

**Start with [START_HERE.md](START_HERE.md) and the [complete command reference](COMMANDS.md).**

A reusable, configurable indie-developer market research harness built on
[Talos Protocol's HarnessKit](https://github.com/Talos-protocol/harnesskit).
Collect bounded observations, normalize them into a dated evidence snapshot,
rank product categories, and have a model propose evidence-linked questions
for customer discovery. Useful for exploring what people are shipping, where
attention is concentrated, and how the sample changes — not for copying
specific startups or predicting their revenue.

**No model or external package is needed for collection, scoring, exports or the
demo.** The optional AI step uses the real HarnessKit custom-kit protocol.

## Idea Lab: from an idea to a prototype

This project now includes a second real HarnessKit custom kit, **idea-lab**.
It combines a persistent, dependency-aware idea interview, the existing
market collectors, an evidence-gated AI critique, a small experiment plan,
and an original, offline clickable prototype. No always-on model or external
database is needed.

```sh
# Offline synthetic demonstration through the official compiled HarnessKit
python3 idea_lab.py demo

# Start a real idea (private state in .idea-lab/)
python3 idea_lab.py new "A tool that helps freelancers collect project feedback"
python3 idea_lab.py grill
# Questions are presented in dependency order; answer "unknown" if untested.
# Pause with Enter; re-run grill to resume. An explicit CLI answer also works:
# python3 idea_lab.py grill --answer 'customer=Freelance product designers'

# Option A: reuse your intact market snapshot with no new requests
python3 idea_lab.py market --snapshot .market/latest/snapshot.json
# Option B: collect fresh bounded current market data
python3 idea_lab.py market --scale standard --sources trustmrr,producthunt,hn,github

# Run the skeptical review against pinned interview + market evidence
python3 idea_lab.py review --agent claude-code
# Or, with the official Codex CLI installed and signed in:
python3 idea_lab.py review --agent codex

# Read the printed review.md, then approve that exact revision
python3 idea_lab.py approve --yes
python3 idea_lab.py prototype
# Open the printed prototype.html locally; it simulates a 2-4-screen flow.

# Continue on another day; preserve all prior proposals and prototypes
python3 idea_lab.py feedback --text "The review screen needs a simpler first action."
python3 idea_lab.py resume --agent claude-code
# resume stops at the next human approval. Read, approve, then prototype again.
python3 idea_lab.py status
python3 idea_lab.py list
```

Commands accept an optional idea ID in place of the default latest real
idea; demo ideas are excluded from default selection when a real idea exists.
The interview frontier covers target user, pain, current alternative,
frequency/evidence, distribution, payment, minimum workflow, kill criterion,
and constraints. Editing a prerequisite invalidates dependent answers and
any previous approval. The AI review must reference the exact case bundle,
exact snapshot and valid current evidence IDs; unrelated/missing evidence
must be labeled as uncertainty. It outputs a test/pivot/hold hypothesis,
risks, measurable experiments, and the proposed prototype.

The AI sends only a constrained screen specification to the landing step;
the renderer generates a real local interactive HTML file using a fixed
template. Buttons navigate the workflow, inputs persist in memory, review
screens show previous sample inputs, and completion simulates an action.
There is no backend, network, login, real data processing, arbitrary
generated executable code, or deployment. This is an early usability
prototype, not a production app or proof of demand. No prototype is
generated for a real idea until a human approves the exact verified review.
Synthetic demo mode automatically approves only its own clearly labeled fixture.

State is private; do not commit .idea-lab/ or share source datasets.
Each review copies a pinned market snapshot for provenance, uses a separate
HarnessKit run and has a 600-second outer timeout. Review failures do not
advance the state. Feedback invalidates the current approval and starts a
new revision while preserving earlier files. The per-idea lock prevents
concurrent work on the same idea. There is no background scheduler or
automatic deployment; invoke resume when ready for the next bounded run.
Do not build a historical TrustMRR database.

To use the Codex backend, install the [official CLI](https://learn.chatgpt.com/docs/cli)
in a normal terminal (if needed): `npm install -g @openai/codex`, then
`codex login`. The bundled engine snapshot includes native Codex ladder support, but this
toolkit intentionally uses the Codex MCP wrapper. It connects to HarnessKit with the Idea Lab
tools and disables automatic Claude consultation/escalation. Claude Code
and Codex both use their own authenticated CLI sessions. The offline
scripted demo requires neither login nor model credits.

Run the Idea Lab engine validation directly:

```sh
make lab-check
python3 -m unittest discover -s tests -v
```

## Quick start

Requirements: Python 3.11+; macOS/Linux or WSL on Windows for HarnessKit's
shell-based custom commands. Run these commands from this project directory.

```sh
# Try it without network, API keys or a model (synthetic data only)
python3 market.py --demo --scale quick

# Analyze current public signals from HN, GitHub, Product Hunt MCP and TrustMRR
python3 market.py --scale standard

# Product Hunt only, via the official MCP (no GraphQL developer token)
python3 market.py --scale quick --sources producthunt

# Select only particular sources and customize the scale
python3 market.py --scale deep --days 60 --workers 2 --top 8 --sources hn,github

# Show enabled/disabled sources and run local tests
python3 market.py --list-sources
python3 -m unittest discover -s tests -v
```

Reports go to `.market/latest/` by default. Demo reports go to `.market/demo/`
so they cannot accidentally replace the default live snapshot. Every run
can be saved separately with `--out .market/my-run`.

### Activate HarnessKit

Install HarnessKit into this project using its bundled, pinned Rust source.
No npm dependency, Git clone, sudo or shell configuration changes are required.
The installer builds both the CLI and engine with the upstream Cargo lockfile,
then strictly checks both market and Idea Lab kits.

```sh
python3 install_harnesskit.py
# Check an installed binary without downloads:
python3 install_harnesskit.py --check
# Equivalent explicit source installation:
python3 install_harnesskit.py --source
```

Requires Rust/Cargo 1.89+ and a C toolchain on macOS/Linux (or WSL).
The first Cargo build must fetch dependencies unless their cache is available.
If a compatible HarnessKit installation is already available, use
`export MARKET_HARNESSKIT_BIN=/absolute/path/to/harnesskit`. The installer
also detects local builds and PATH installations. The maintainer's source
provenance is recorded in [vendor/harnesskit/SOURCE.md](vendor/harnesskit/SOURCE.md).
No global PATH update is required for `run.py`. The formerly attempted
`@hkkit/cli` npm package returned 404; this edition does not rely on it.

```sh
# One command: collect an isolated snapshot, then use the HarnessKit model ladder
# (requires a signed-in Claude Code CLI)
python3 run.py --scale quick --agent claude-code

# Or use a model endpoint you configure; example from the upstream docs:
# export ANTHROPIC_API_KEY=...  # use your shell's secret management
python3 run.py --scale standard --model anthropic:claude-haiku-5-5 \
  --task "Find evidence-backed questions for researching developer-tool demand."

# Offline demo collector; if using a real model, only the collector is offline:
python3 run.py --demo --scale quick --agent claude-code

# Only collect + score, save an isolated run (no model needed)
python3 run.py --scale standard --scan-only

# Reuse an existing snapshot; no live API calls, original files preserved
python3 run.py --snapshot .market/latest/snapshot.json --agent claude-code \
  --task "Find promising indie SaaS opportunities"

```

The wrapper is recommended for concurrent or repeated runs because each run
gets an isolated directory under `.market/runs/`. Model calls happen after
collection and receive only bounded snapshot tools. A resumed run checks the
snapshot hash and creates a separate report directory; it does not modify the
original run. Collection overrides cannot be combined with `--snapshot`.
For direct CLI use with the project-local installation, add the chosen binary
directory printed by the installer to PATH, or use its full executable path:

```sh
python3 market.py --demo --scale quick
MARKET_SNAPSHOT="$PWD/.market/demo/snapshot.json" \
  harnesskit --project . run --harness .harness/kits/indie-market/kit.json \
  --agent claude-code --task "Prioritize research questions; demo only"
```

### Claude Code authentication

The Claude Code ladder needs a valid local Claude Code sign-in. An OAuth
expiry is a provider error, not an evidence-gate rejection. If the engine
reports "OAuth session expired", run these commands in your own terminal:

```sh
claude auth login
claude auth status
# After sign-in, optionally test with a short model request:
claude -p "Reply with OK if you are working."
```

Resume your existing snapshot rather than collecting again. The wrapper
identifies the authentication error from the engine result and prints an
exact resume command. It cannot refresh your account credentials for you.

For Codex / Claude Code sessions, HarnessKit can install and sync the default
kit with `harnesskit init --agent codex` or `--agent claude-code`; follow its
[agent guide](https://github.com/Talos-protocol/harnesskit/blob/main/docs/guide/03-agents.md).
Prepare a snapshot with `market.py` first, then ask the agent to call the
market tools. Restart the agent after syncing. Do not grant connected host
agents arbitrary source access; the toolkit
wrapper enforces run-specific snapshot and tool boundaries.

## Data sources

| Source | Signal | Default | Setup |
|---|---|---|---|
| [Hacker News / Algolia](https://hn.algolia.com/api) | Show HN launches, points + comments | On | No key; configure tags / search query |
| [GitHub](https://docs.github.com/en/rest/search/search) | New public SaaS-topic repositories and stars | On | No key required for public search; optional GITHUB_TOKEN |
| [Product Hunt official MCP](https://www.producthunt.com/mcp/install) | Ranked launches and points/votes sampled from daily leaderboards | On | Public read-only MCP; no GraphQL developer key. OAuth-capable host if sign-in is required. |
| [Product Hunt legacy GraphQL](https://api.producthunt.com/v2/docs) | Recent posts, votes + comments | Off | Optional alternative; PRODUCT_HUNT_TOKEN and usage permission. Do not combine with MCP. |
| [TrustMRR public discovery](https://trustmrr.com/mcp) | Bounded current sample: recently added and fastest-growing startups, verified MRR and revenue | On | Public AI endpoint equivalent to the discovery MCP tool; no API key |
| [TrustMRR authenticated API](https://trustmrr.com/docs/api/list-startups) | Permissioned filtered revenue sample | Off | TRUSTMRR_API_KEY and prior written permission covering AI/data workflow; do not combine with discovery |
| File | Permissioned CSV/JSON exports | Configure | Path + optional field mapping |
| RSS / Atom | Dated launches, articles or product announcements | Configure | Permitted HTTPS feed |
| JSON API | Any documented permissioned product directory or trend API | Configure | HTTPS endpoint, optional auth, paths and paging parameters |

A source is an **attention proxy**, not proof of indie ownership. TrustMRR's
bootstrapped filter is a better proxy than repository stars, but still not a
complete population of indie developers. Product Hunt and GitHub can contain
larger teams and companies.

### TrustMRR: public discovery (default)

The official [AI discovery endpoint](https://trustmrr.com/api/ai/discovery)
is the HTTP equivalent of the `discover_startups` tool on TrustMRR's
[discovery MCP server](https://trustmrr.com/mcp). It is explicitly designed
for bounded AI discovery; no API key, OAuth, login, HTML scraping or
browser automation is needed. It returns two fixed cached groups of up to
25 entries each: recent additions and fastest-growing active startups.
The adapter makes exactly one request per scan, deduplicates overlapping
entries, alternates the groups when applying the record cap, and never
stores excluded founder/contact/listing fields.

```sh
# Live TrustMRR only; keep its output separate from the main report
python3 market.py --scale standard --sources trustmrr --out .market/trustmrr-check

# Live sources + optional agent analysis
python3 run.py --scale deep --days 30 --sources trustmrr,producthunt,hn,github \
  --agent claude-code --task "Find promising indie SaaS opportunities"
```

The public discovery amounts are in USD and rolling revenue growth is
represented as a percentage; the authenticated v1 API below has different
units (cents and decimal growth). Missing values remain missing, not zero.
Public discovery is a current, selected sample, even on the deep profile.
It does not supply event dates, pagination, search or historical data.
Revenue medians describe the observed sample only; members of the
fastest-growing group are excluded from the revenue score component.
Discovery includes no bootstrapped-only filter and is not representative
of all startups. See [official AI access guidance](https://trustmrr.com/llms.txt).

Use this default only for bounded private research. Do not scrape the site,
accumulate a historical directory or redistribute its data. Obtain any
necessary permissions before commercial reuse, systematic retention,
publication or wider deployment. Do not collect founder/contact data.

### TrustMRR: permissioned authenticated API (optional)

TrustMRR's [API Acceptable Use Policy](https://trustmrr.com/terms#api-acceptable-use-policy)
requires prior written permission for grounding AI models with its
authenticated API data and restricts systematic reconstruction/republication.
An API key alone does not confer that permission. Do not enable the
authenticated connector until your intended collection, AI grounding,
retention and sharing are authorized. Once authorized, disable the public
`sources.trustmrr` adapter and configure the alternative:

```toml
[sources.trustmrr_api]
kind = "trustmrr"
enabled = true
permission_confirmed = true
token_env = "TRUSTMRR_API_KEY"
rpm = 10
limit = 20
max_requests = 2
[sources.trustmrr_api.filters]
sort = "growth-desc"
fundingStatus = "bootstrapped"
# minMrr = 50000  # $500, v1 request uses cents
```

Supply the key securely in your environment; never commit it or share it.
The adapter allows 10 items/page and hard caps the sample to three
requests / 30 startups per scan, even on the deep scale. It stops on
429 or 403 rather than using other accounts or scraping. MRR and rolling
revenue convert from USD cents to USD; growth converts from decimal to
percentage. No startup-details endpoints are bulk crawled.

### Product Hunt: official MCP (default)

The new Product Hunt source calls `https://mcp.producthunt.com/mcp` directly
over Streamable HTTP and **does not use the GraphQL API or PRODUCT_HUNT_TOKEN**.
It negotiates the MCP protocol, discovers the available read-only leaderboard
tool (`get_product_leaderboard` or legacy `get_leaderboard`), and calls that
tool only. No account/profile/draft tools, launch submission, arbitrary
tool invocation, external product URLs, or model-driven requests are allowed.

```sh
# Check server reachability, negotiated protocol and leaderboard schema.
python3 producthunt_mcp.py --probe

# Collect a small sample and generate the standard report.
python3 market.py --scale quick --sources producthunt
python3 market.py --scale standard --sources hn,github,producthunt
python3 run.py --scale standard --sources producthunt --agent claude-code
```

MCP reads use public data, so the direct reader first attempts an anonymous
connection. The official server supports browser OAuth for authenticated
connections. The direct reader deliberately **does not handle credentials or
OAuth tokens**; if public access is denied, use the official
[installation guide](https://www.producthunt.com/mcp/install) to connect
the server to an OAuth-capable host.

For Codex:

```sh
codex mcp add producthunt --url https://mcp.producthunt.com/mcp
codex mcp login producthunt
```

For Claude Code:

```sh
claude mcp add --transport http --scope user producthunt https://mcp.producthunt.com/mcp
# In Claude Code, run /mcp and select Authenticate if prompted.
```

An authenticated Codex/Claude/ChatGPT host can also make public read calls
and export selected records as a JSON/CSV file. Import that permissioned
export with the file adapter (see `examples/sources.toml`), disabling the
direct Product Hunt source for that scan to avoid double-counting.
The host's OAuth session is separate from this Python process.

MCP uses complete Pacific calendar days contained in each equal-length UTC
window. The adapter samples the same number of days in both windows;
days are spread across each window, and a single-day sample uses the latest
complete day. `--days 2` or more is recommended because a 24-hour UTC
window might not contain a complete Pacific day. The snapshot explicitly
records selected leaderboard dates. The date marker is local noon
(day precision), not a claimed exact launch time. Points/votes are
Product Hunt leaderboard attention only, not all marketplace launches.

```toml
[sources.producthunt]
kind = "producthunt_mcp"
enabled = true
items_per_day = 8
rpm = 12
# Optional overrides:
# limit = 80
# max_requests = 11
```

The MCP budget counts initialize + initialized + catalogue lookup and
each leaderboard call. The control plane uses at least three requests;
the remaining requests are divided into pairs across current/prior windows.
The advertised tool schema also caps per-day limits. The adapter never
guesses missing votes or product URLs. It stops with a coverage error
if no supported structured response can be parsed; a public product slug
may be used to construct the canonical Product Hunt URL.

Product Hunt is for bounded personal/internal research. Review its
applicable terms and obtain necessary permission for commercial reuse,
public redistribution or bulk storage. The original GraphQL source is
available as the opt-in `producthunt_graphql` source:
only set its `usage_confirmed = true` after checking the
[API usage conditions](https://api.producthunt.com/v2/docs).
The two adapters cannot be enabled together for a scan. Attribution links
are preserved in reports.

### Configure other websites

Copy one of the entries in `examples/sources.toml` into `market.toml`. Update
its name, endpoint or file, enable it, and add mappings for the required
title and source URL. Optional canonical fields:

| Field | Meaning |
|---|---|
| id | Source's stable item ID; URL used if absent |
| title, url | Required; HTTP(S) citation URL |
| description, category | Optional text and category used for classification |
| date | ISO date/timestamp or RSS date; undated imports are snapshots |
| engagement | Numeric source-specific attention metric |
| mrr_usd, revenue_30d_usd | USD (not cents); imported revenue is unverified |
| revenue_growth_30d_pct | Percentage (10 means +10%) |

For JSON APIs, `fields` maps canonical keys to dot-separated nested paths,
`items_path` identifies the list and `page_param`, `size_param`,
`start_param`, `end_param` and `more_path` can configure pagination.
Set `mode = "snapshot"` for an undated directory (only one bounded series;
date filter parameters are omitted). API endpoints must be HTTPS.
The source adapter must be explicitly enabled by the human operator;
models cannot change sources or pass arbitrary URLs. For sites with no
permitted API/feed/export, implement a new adapter in `sources.py` after
reviewing its access rules. This is not an unrestricted website crawler.
Dedicated adapters can't be bypassed with generic TrustMRR/Product Hunt URLs.

## Configuration and scaling

Choose presets at runtime, or edit `market.toml`. All counts are upper bounds,
not guarantees of returned results.

| Scale | Max records per source | Standard API requests/source | Product Hunt MCP requests (incl. handshake) | Total request reservation cap |
|---|---:|---:|---:|---:|
| quick | 40 | 2 | 5 | 12 |
| standard | 120 | 6 | 11 | 36 |
| deep | 500 | 16 | 25 | 96 |

Dated collectors split both record and request allowances between recent and
previous windows. The MCP collector spends its control-plane requests first, then divides the remaining allowance into pairs; it may return fewer records than the scale ceiling. A configured source may override its `limit`,
`max_requests` and `rpm`; the scan refuses to start if total reserved
requests exceed the profile's cap. TrustMRR public discovery reserves one
request and returns at most 50 entries (40 on quick by default), independently
of the other source budgets. The authenticated TrustMRR cap always applies. A slow or
unavailable endpoint does not cause an unbounded retry loop.

Other knobs:

- `[market]`: default scale, lookback days (1–365), top categories, workers
  (1–12, concurrency across sources only), HTTP timeout.
- `[scales.NAME]`: define your own profile, e.g. 1,000 records and 30
  requests per source with a total cap of 120. Reference it with `--scale NAME`.
- `[sources.NAME]`: enable/disable, query, API filters, token variable,
  pacing rate, record/request limits and field mappings.
- `[categories.SLUG]`: change labels, exact category aliases, keyword lists.
- `[weights]`: adjust presence, momentum, breadth, engagement, revenue.
- `--as-of 2026-12-16T00:00:00Z`: fixed end timestamp for reproducibility.
  Direct revenue snapshots cannot be reconstructed historically.
- `harnesskit.toml`: default kit, learning/audit/model ladder; real model
  calls have provider costs. `kit.json` sets model step, attempt, token,
  consult and wall-time budgets. The wrapper exposes `--max-steps`.
  These are limits for the engine, **not guaranteed USD cost caps**.

## How ranking works

Every dated source samples two equal-duration UTC windows: recent
`[as_of - days, as_of)` and previous `[as_of - 2*days, as_of - days)`.
Undated snapshot records are separate. IDs are deterministic per source,
with duplicates removed by native ID (or URL). Cross-source matches are **not**
merged into unique products.

Categories use aliases first, then count keyword matches in title and
description; ties use a stable slug sort. Unclassified observations are
reported but do not become ranked trends. The model does not fabricate metrics.

| Component | Default weight | How measured (0–1) |
|---|---:|---|
| Presence | 25% | Mean category share in each nonempty current/snapshot source sample |
| Momentum | 35% | (1 + mean recent share minus prior share) / 2 across successful sources with nonempty equal windows |
| Breadth | 20% | Fraction of nonempty current/snapshot sources featuring the category |
| Engagement | 10% | Average within-source percentile of recent event attention (ties use midrank) |
| Revenue | 10% | Fraction of verified growth observations greater than zero; unavailable if none |

Score = 100 × weighted mean of available components. Missing components are
omitted and weights renormalized. The report includes individual component
values, share change in **percentage points**, event/snapshot counts, source
coverage, median verified MRR and median verified revenue growth where available.
Missing financial values are never interpreted as zero. Numeric engagement is
observed at scan time; older events have had longer to accumulate attention.
Scores depend on the configured sample and are not probabilities, representative
market-share estimates or comparable across substantially changed configurations.

Always inspect coverage. A failure is retained as error/partial; source
limits are flagged, and if no evidence returns, the script exits 2 and
writes an empty report with explicit source errors. If only partial sources
return, rankings can still be produced but the report discloses sampling
limits; partial sources do not contribute to momentum comparisons.
Use a fixed config and compare recurring snapshots only with the same
methodology. This is not a guaranteed historical time series.

## Harness architecture

```text
market.toml + profile + source settings
                  |
     bounded per-source collectors
                  |
       normalize, dedupe, classify
                  |
    compare windows + deterministic score
                  |
           snapshot.json (hashed)
              /           \
      report / CSV    HarnessKit custom kit
                          | market_overview
                          | trend_evidence
                          | model ladder / embedded model
                          | submit_research
                          | hard evidence check
                          v
              agent-report.md + agent-findings.json
```

The kit uses the upstream custom JSON spec, with `environment.kind = none`
and read-only command tools. The collector, not the model, fetches network
data. The only side effect of successful landing is an atomic local report
write. The gate checks the exact snapshot hash, at most five distinct trend
IDs and one to six distinct current evidence IDs per trend. It rejects stale,
invented, cross-category and prior-window IDs. The finish schema restricts the
action and requires a bounded research question. Nothing is marked as a
proof check: verified support here means evidence identifiers and shape
passed, **not** that the hypothesis is true or the market sample complete.
The model's questions are hypotheses to test through interviews or experiments.
Unverified/rejected submissions do not land.

### Outputs

- `snapshot.json`: source status, timestamps, records, ranked categories,
  limitations, settings, and integrity hash.
- `signals.csv`: normalized observations for private analysis or a dashboard
  (spreadsheet formula prefixes escaped; only redistribute if licensed).
- `README.md`: output guide and snapshot ID for replay.
- `report.md`: coverage table, ranked categories, measured values,
  evidence links and methodology.
- `agent-report.md` and `agent-findings.json`: created only when the evidence
  gate passes. Hypotheses are labeled as questions.
- `harness-result.json`: engine's run record when using the wrapper.
- `.harness/runs/`: HarnessKit's own run journals (depending on execution mode).

For sources whose usage terms authorize it, use cron/CI or another scheduler
with `run.py --scan-only --sources hn,github` to perform periodic scans.
Do not use TrustMRR discovery to build a historical database or systematically
retain/reconstruct its data without permission. Keep keys in secret managers
and reports private. Re-run `run.py --snapshot PATH --agent claude-code` to
analyze an existing report without collecting again. No scheduler is installed.

## Verification and limitations

See [VERIFICATION.md](VERIFICATION.md) for the tests run on this distribution.
The toolkit contains synthetic fixtures only. Live collectors depend on current
source availability, permissions, rate limits and service schemas; an API
error does not establish that there is no market demand. The offline replay
uses the same evidence gates but does not call a paid model or establish
live provider authentication. Use the live commands in your own terminal.

Sources: [HarnessKit custom kit reference](https://github.com/Talos-protocol/harnesskit/blob/main/docs/guide/10-custom-kits.md),
[kit testing](https://github.com/Talos-protocol/harnesskit/blob/main/docs/guide/12-test-a-kit.md),
[HN search](https://hn.algolia.com/api), [GitHub search](https://docs.github.com/en/rest/search/search),
[Official Product Hunt MCP](https://www.producthunt.com/mcp/install), [Product Hunt API](https://api.producthunt.com/v2/docs), [Product Hunt posts schema](https://api-v2-docs.producthunt.com/query/posts/),
[TrustMRR API](https://trustmrr.com/docs/api/list-startups), [TrustMRR terms](https://trustmrr.com/terms).
