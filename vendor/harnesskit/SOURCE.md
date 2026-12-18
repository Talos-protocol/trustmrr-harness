# Bundled HarnessKit source

- Repository: https://github.com/Talos-protocol/harnesskit
- Base upstream commit: `422088fddf49af797a4b546f36189b508755ebcb`
- Exported revision: `6c3fbc7073aca9d78991c74d6df86698a3029582` (local contribution snapshot, including the Markdown report and native Codex ladder commits).
- License: Apache-2.0; the upstream LICENSE file is included.
- Contents: Rust workspace, locked dependency manifest, embedded guide documents, upstream README and license. These are sufficient for the CLI and engine source build. The web site, client SDKs, Git history, dependencies and compiled executables are not required for this toolkit and are omitted.

The source is exported from the existing local contribution checkout rather than fetched afresh. No claim is made that this corresponds to a currently released upstream version or its current main branch. The toolkit's Codex integration uses its original read-only MCP route. The bundled code also contains the native Codex ladder and Markdown report export contributions.
