# Verification — 18 December 2026

Local testing on macOS arm64, Python 3.15.2 and Cargo 1.97.1:
- 48 Python tests passed, including TrustMRR permissions, request caps,
  normalization, deduplication, evidence gating, snapshot integrity,
  dashboard escaping / safe links, and empty-state rendering.
- Pinned HarnessKit CLI and engine source compiled in release mode using
  existing Cargo caches; earlier package verified both strict kit checks and
  fully offline scripted market and Idea Lab replays.
- Standard synthetic four-source run contains 133 signals, five observed
  categories and zero network requests.
- The dashboard is generated from the same snapshot as the text reports;
  it reflects the sample without changing category scores.

GitHub Actions tests Python 3.11 and 3.13, builds the pinned engine, and
runs both offline evidence-gated workflows. This is not a claim that CI
has already passed. Live sources and authenticated model providers depend
on service availability, user permission, account state and quota.
Only synthetic fixtures are published. The underlying engine source
provenance is in [vendor/harnesskit/SOURCE.md](vendor/harnesskit/SOURCE.md).
