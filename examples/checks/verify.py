"""Approve a draft that cites at least two http(s) sources; otherwise send it back with feedback."""
import json
import sys

draft = json.load(sys.stdin)["trigger"]["data"]
sources = [s for s in draft.get("sources", []) if str(s).startswith("http")]
if len(sources) >= 2:
    print(json.dumps({"kind": "approved", "data": draft}))
else:
    print(json.dumps({"kind": "feedback", "data": {"why": "cite at least two http(s) sources"}}))
