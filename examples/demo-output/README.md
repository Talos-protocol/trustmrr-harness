# Market research run

**SYNTHETIC DEMO — NOT LIVE DATA**

Start with [report.md](report.md) for source coverage, rankings, evidence and limitations.

- [dashboard.html](dashboard.html): interactive offline evidence explorer; keep live data private.
- [signals.csv](signals.csv): normalized observations; keep live data private.
- [snapshot.json](snapshot.json): immutable evidence and configuration metadata.
- agent-report.md / agent-findings.json: optional, only produced by accepted AI runs.
- harness-result.json or Codex logs: optional execution records when applicable.

Snapshot ID: `7d4400b3ad147aee61d25de2a23d6f3bb68b2d74eef5e7eb7f71658c78a6c305`

To re-analyze without fetching data, from the toolkit root, run:

```sh
python3 run.py --snapshot "/path/to/this/snapshot.json" --agent codex
```

Replace the placeholder with the actual snapshot path.
An evidence-gate pass verifies evidence references, not proven demand. Respect source terms.
