"""Soft check: the numbers in an answer appear in the pages it cites.

A number that is in none of the cited pages is usually invented, but an answer may
also add two numbers up, so this only gives feedback once and never blocks.
"""
import json, re, sys

s = json.load(sys.stdin)
if not s["found"]:
    sys.exit(0)
try:
    pages = {p["url"]: p["text"] for p in json.load(open("handbook.json"))}
except (OSError, ValueError, KeyError, TypeError) as e:
    print(f"Cannot read handbook.json: {e}")
    sys.exit(2)
cited = " ".join(pages.get(u, "") for u in s["sources"])
missing = [n for n in re.findall(r"\d+", s["answer"]) if n not in re.findall(r"\d+", cited)]
if missing:
    print(f"The answer says {', '.join(missing)}, which the cited pages do not. Check the figure against the page.")
    sys.exit(1)
