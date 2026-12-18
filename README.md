<div align="center">

# TrustMRR Harness

**Find signal, not hype.**

An open-source, evidence-gated market research harness for indie hackers.
Turn verified revenue observations, product launches and developer activity into
ranked categories, testable business hypotheses and clickable prototypes.

[Quick start](#quick-start) · [Sample report](examples/demo-output/report.md) · [Interactive demo](https://talos-protocol.github.io/trustmrr-harness/) · [Commands](COMMANDS.md) · [Methodology](METHODOLOGY.md)

![Python 3.11+](https://img.shields.io/badge/Python-3.11%2B-3670a0)
![Apache 2.0](https://img.shields.io/badge/license-Apache--2.0-53cba4)
![HarnessKit](https://img.shields.io/badge/powered%20by-HarnessKit-2d425e)

</div>

## Why this exists

A trending launch is not customer demand. MRR alone is not market size.
A model's confident idea is not evidence.

TrustMRR Harness combines bounded **TrustMRR discovery**, **Product Hunt MCP**,
**Hacker News** and **GitHub** observations in an auditable snapshot, then uses
[HarnessKit](https://github.com/Talos-protocol/harnesskit) to require traceable
evidence before an AI research finding can land. It is designed for
founders exploring what to build, not for copying businesses or predicting returns.

| Collect | Analyze | Validate | Prototype |
|---|---|---|---|
| Normalize four market sources | Rank categories with configurable weights | Grill assumptions and require evidence IDs | Generate a local interactive mock-up after approval |

## Quick start

Requires Python 3.11+. Collection and offline dashboards use only the Python standard library.

```bash
git clone https://github.com/Talos-protocol/trustmrr-harness.git
cd trustmrr-harness

# Synthetic data, zero requests, no credentials.
python3 market.py --demo --scale quick
open .market/demo/dashboard.html  # macOS; open in any browser otherwise
```

### Start with TrustMRR

```bash
python3 market.py --scale standard --sources trustmrr
open .market/latest/dashboard.html
```

### Cross-check across four sources

```bash
python3 market.py --scale deep --days 30 \
  --sources trustmrr,producthunt,hn,github
```

TrustMRR discovery is one bounded, current sample per run (at most 50 before
deduplication). Deep does not enlarge that fixed sample or recover history.
A source outage appears in the coverage report; missing data is not zero demand.

## Evidence into action

```mermaid
flowchart LR
    A[TrustMRR discovery] --> E[Bounded snapshot]
    B[Product Hunt MCP] --> E
    C[Hacker News] --> E
    D[GitHub] --> E
    E --> F[Rank and explore]
    E --> G[HarnessKit evidence gate]
    G --> H[Research questions]
    H --> I[Idea Lab]
    I --> J[Human approval]
    J --> K[Clickable prototype]
```

### Install HarnessKit and use Codex

Rust/Cargo 1.89+, a C toolchain, and an authenticated Codex CLI are required
for AI analysis. The installer builds a pinned HarnessKit Rust source snapshot,
validates both kits and avoids relying on an unpublished npm package.

```bash
python3 install_harnesskit.py
npm install -g @openai/codex  # if Codex is not already installed
codex login

python3 run.py --snapshot .market/latest/snapshot.json --agent codex \
  --task "Find promising indie SaaS opportunities and falsifiable validation experiments"
```

The wrapper uses the real HarnessKit MCP engine for Codex. Use
`--agent claude-code` with an authenticated Claude CLI to use the native ladder.
Both modes require exact snapshot IDs and evidence references; rejected
findings do not land. The deterministic report remains available regardless
of model authentication or rejection.

### Go from an idea to a prototype

```bash
python3 idea_lab.py new "A feedback workflow for small product teams"
python3 idea_lab.py grill
python3 idea_lab.py market --snapshot .market/latest/snapshot.json
python3 idea_lab.py review --agent codex
# Read the review, then explicitly approve the current proposal:
python3 idea_lab.py approve --yes
python3 idea_lab.py prototype
```

The model critiques assumptions; a constrained renderer builds a local mock-up.
There is no background deployment, live backend or automatic approval.
For a no-credit synthetic example after installing the engine:

```bash
python3 idea_lab.py demo
```

## Inspect the output

Every market run has a self-contained navigable dashboard and portable reports.

| File | Purpose |
|---|---|
| `dashboard.html` | Offline category rankings, source coverage, searchable/filterable evidence |
| `report.md` | Deterministic scores, citations and methodology |
| `README.md` | Snapshot ID, artifact guide and replay command |
| `snapshot.json` | Integrity-checked input to the evidence gate |
| `signals.csv` | Normalized observations |
| `agent-report.md` | Optional accepted AI research questions |
| `prototype.html` | Idea Lab's approved interactive mock-up |

Explore the synthetic [market report](examples/demo-output/report.md),
[verified replay](examples/market-agent-demo/agent-report.md) and
[idea review](examples/idea-lab-demo/review.md). The browser demo is synthetic,
not a representation of actual current MRR.

## Configure your research

| Profile | Records/source ceiling | Standard requests/source | Total request cap |
|---|---:|---:|---:|
| quick | 40 | 2 | 12 |
| standard | 120 | 6 | 36 |
| deep | 500 | 16 | 96 |

Adjust `market.toml` to change sources, caps, date windows, categories and
scoring weights, or add explicitly permitted CSV, RSS and JSON sources.
See [all commands](COMMANDS.md) and the [full methodology](METHODOLOGY.md).
The Product Hunt MCP uses separate handshake-aware ceilings.

## Responsible use

This is an **independent community integration**, not affiliated with or
endorsed by TrustMRR, Product Hunt, Hacker News, or GitHub. HarnessKit source
provenance and its license are documented in [vendor/harnesskit/SOURCE.md](vendor/harnesskit/SOURCE.md).

- Use public discovery only for bounded private research in accordance with
  provider rules. Do not construct a historical directory, scrape restricted
  pages, bypass limits, or redistribute provider data without permission.
- Authenticated TrustMRR API is disabled by default and requires prior written
  permission for intended AI/data use. An API key alone is insufficient.
- The dashboard contains the exact local snapshot. **Never upload a live
  dashboard or snapshot without authorization.** The public example is synthetic.
- Scores describe the selected sample. Evidence-gate acceptance checks
  references and structure, not business viability, verified demand or future revenue.

## Contribute

Found a source/schema issue, want to improve the evidence gate, or have a
better research workflow? Read [CONTRIBUTING.md](CONTRIBUTING.md), open an issue,
and test against synthetic fixtures first.

```bash
make test
make demo
make kit-check
```

Licensed under [Apache 2.0](LICENSE). See [VERIFICATION.md](VERIFICATION.md)
for what was actually tested. If useful, star the repository and share the
synthetic demo with another builder.
