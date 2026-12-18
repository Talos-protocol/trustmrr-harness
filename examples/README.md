# Source adapters

Copy the relevant block from `sources.toml` into the project configuration,
enable it, and replace placeholder URLs with permitted endpoints. Use a new source
name each time. The generic JSON adapter supports GET requests, optional
pagination, filters and dot-separated field mappings. It does not crawl
arbitrary web pages or bypass access controls. RSS and CSV are single bounded
reads. CSV monetary fields must be USD, not cents. Imported financial amounts
are labeled unverified and do not contribute to verified-revenue scoring.
The example CSV is synthetic; its dates are fixed for reproducible testing.

For a JSON directory without event dates, set `mode = "snapshot"` in that
source's configuration. The analysis will treat it as an undated snapshot
rather than inventing launch dates.
