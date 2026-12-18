"""Soft check: a finding says what goes wrong, not that something might.

A matter of judgment, so it never blocks: the reviewer gets this feedback once.
"""
import json, re, sys

VAGUE = re.compile(r"^(consider|maybe|perhaps|might want|could be|it would be nice)\b", re.I)
vague = [f"{f['file']}:{f['line']}" for f in json.load(sys.stdin)["findings"] if VAGUE.match(f["comment"].strip())]
if vague:
    print("Say what goes wrong and with which input, instead of a suggestion: " + ", ".join(vague))
    sys.exit(1)
