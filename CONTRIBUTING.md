# Contributing

Thank you for helping make indie market research reproducible.

1. Open an issue describing the research problem and expected behavior.
2. Fork, create a focused branch, and add or update tests using synthetic fixtures.
3. Run `python3 -m unittest discover -s tests -v` and `make demo`.
4. For custom kit changes, run `python3 install_harnesskit.py --check`.
5. Submit a small PR explaining behavior, evidence, and source-access implications.

Use public APIs, authorized exports, or local fixtures only. Do not submit
live records, tokens, account/session files, or unlicensed datasets. Keep
provider request ceilings and permission gates intact. New adapters must
document permissions, pagination, normalization, failure modes and quotas.
Do not make claims of proven demand from sample rankings. Changes to scoring
must explain effects on comparability. Keep dependencies minimal; Python
collection is standard-library only.

For security issues, see [SECURITY.md](SECURITY.md).
