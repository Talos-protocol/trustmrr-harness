"""Hard check: an answer cites pages that are in the handbook.

Objective either way: a page is in handbook.json or it is not. An answer marked
found needs at least one source; one marked not found must not cite any.
"""
import json, sys

s = json.load(sys.stdin)
try:
    pages = {p["url"] for p in json.load(open("handbook.json"))}
except (OSError, ValueError, KeyError, TypeError) as e:
    print(f"Cannot read handbook.json: {e}")
    sys.exit(2)
if s["found"] and not s["sources"]:
    print("The answer is marked found but names no handbook page. Name the page(s) it comes from, "
          "or set found to false if the handbook does not say.")
    sys.exit(1)
if not s["found"] and s["sources"]:
    print("The answer is marked not found but cites pages. If those pages answer the question, set found to true.")
    sys.exit(1)
unknown = [u for u in s["sources"] if u not in pages]
if unknown:
    print(f"These are not handbook pages: {', '.join(unknown)}. The pages are: {', '.join(sorted(pages))}.")
    sys.exit(1)
