# Example kit: answers from a handbook, with sources

Answers questions from a fixed set of documents, and refuses sources that are not in it. Explained in the [Kit cookbook](../../14-kit-cookbook.md#answer-from-your-documents-with-sources).

| File | Role |
|---|---|
| `kit.json` | the spec: a `corpus` environment, the answer's shape, two checks |
| `sources.py` | hard check: every cited page is in the handbook; "not found" is an allowed answer |
| `grounded.py` | soft check: the numbers in an answer are on the cited pages |
| `handbook.json` | the documents |
| `tests.json` | samples for `kit check` |

```bash
npx harnesskit kit check kit.json --strict
npx harnesskit --project . run --harness kit.json --agent claude-code \
  --task "How many unused leave days can I carry over?"
```
