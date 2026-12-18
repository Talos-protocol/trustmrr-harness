"""Mock wire-level tests: no Product Hunt credentials or external network."""
import io
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch
from datetime import date as calendar_date

import market
import producthunt_mcp as ph
import sources

ROOT = Path(__file__).resolve().parents[1]


class Response(io.BytesIO):
    def __init__(self, data, headers=None):
        super().__init__(data)
        self.headers = headers or {"Content-Type": "application/json"}


class FakeOpener:
    """Emulate only public MCP messages, including a session-bound SSE result."""
    def __init__(self, *, old=False, failure_at=None, bad_schema=False):
        self.messages = []
        self.old = old
        self.failure_at = failure_at
        self.bad_schema = bad_schema
        self.calls = 0

    def open(self, request, timeout):
        self.assertion(request.full_url == ph.URL)
        msg = json.loads(request.data)
        headers = {k.lower(): v for k,v in request.header_items()}
        self.messages.append((msg,headers))
        self.assertion("authorization" not in headers)
        self.assertion(headers["accept"] == "application/json, text/event-stream")
        if msg["method"] != "initialize":
            self.assertion(headers["mcp-session-id"] == "fixture-session")
            self.assertion(headers["mcp-protocol-version"] == "2025-06-18")
        if msg["method"] == "notifications/initialized":
            self.assertion("id" not in msg)
            return Response(b"")
        if msg["method"] == "initialize":
            data = {"protocolVersion":"2025-06-18","capabilities":{"tools":{}},
                    "serverInfo":{"name":"fixture","version":"0"}}
        elif msg["method"] == "tools/list":
            name = "get_leaderboard" if self.old else "get_product_leaderboard"
            required = ["date","unexpected"] if self.bad_schema else ["date"]
            data = {"tools":[{"name":"submit_launch","inputSchema":{}},
                             {"name":name,"annotations":{"readOnlyHint":True},
                              "inputSchema":{"type":"object","properties":{"date":{"type":"string"},
                                "limit":{"type":"integer","maximum":8}},"required":required}}]}
        elif msg["method"] == "tools/call":
            self.calls+=1
            if self.calls==self.failure_at:
                data={"isError": True}
            else:
                self.assertion(msg["params"]["name"] in ph.LEADERBOARD)
                day = msg["params"]["arguments"]["date"]
                self.assertion(msg["params"]["arguments"]["limit"]<=8)
                # Synthetic example nested shape, not a real harvested payload.
                data = {"structuredContent":{"leaderboard":{"products":[{"rank":1,
                    "product":{"name":"Fixture AI app","slug":"fixture"},
                    "ranked_launch":{"id":day,"slug":"fixture-launch","tagline":"AI agent","points":22},
                    "category":{"name":"AI","slug":"ai"}}]}}}
        else:
            raise AssertionError("unexpected RPC")
        d={"jsonrpc":"2.0","id":msg["id"],"result":data}
        if msg["method"]=="tools/call":
            return Response(("event: message\ndata: "+json.dumps(d)+"\n\n").encode(),
                            {"Content-Type":"text/event-stream"})
        return Response(json.dumps(d).encode(), {"Content-Type":"application/json",
                                                  "Mcp-Session-Id":"fixture-session"})

    @staticmethod
    def assertion(ok):
        if not ok:
            raise AssertionError("invalid outbound MCP request")


class ProductHuntMCPTests(unittest.TestCase):
    def setUp(self):
        self.settings, self.active, _, _ = market.load_config(ROOT/"market.toml","quick")
        self.windows={"recent":(sources.date("2026-11-16"),sources.date("2026-12-16")),
                      "previous":(sources.date("2026-10-17"),sources.date("2026-11-16"))}
        self.opts={"kind":"producthunt_mcp","items_per_day":8,"rpm":60}

    def test_default_uses_mcp_not_graphql(self):
        self.assertEqual(self.active["producthunt"]["kind"],"producthunt_mcp")
        self.assertNotIn("producthunt_graphql",self.active)

    def test_wire_protocol_session_budget_and_sse(self):
        fake=FakeOpener()
        with patch.object(ph,"build_opener",return_value=fake), patch.object(sources.time,"sleep"):
            rows,status=sources.collect("producthunt",self.opts,self.settings,self.windows,ROOT)
        self.assertEqual(status["status"],"ok")
        self.assertEqual(status["requests"],5)
        self.assertEqual(len(rows),2)
        self.assertEqual({r["window"] for r in rows},{"recent","previous"})
        self.assertEqual(rows[0]["engagement"],22)
        self.assertTrue(rows[0]["url"].startswith("https://www.producthunt.com/products/fixture"))
        self.assertEqual(rows[0]["date_precision"],"leaderboard_day_pacific")
        self.assertEqual(fake.calls,2)
        self.assertEqual(len(status["sampled_days"]["recent"]),1)
        self.assertTrue(status["sample_limited"])
        self.assertTrue(all(x[0]["params"].get("name") != "submit_launch" for x in fake.messages))

    def test_legacy_tool_name_and_partial_result(self):
        fake=FakeOpener(old=True,failure_at=2)
        with patch.object(ph,"build_opener",return_value=fake), patch.object(sources.time,"sleep"):
            rows,status=sources.collect("producthunt",self.opts,self.settings,self.windows,ROOT)
        self.assertEqual(status["status"],"partial")
        self.assertEqual(len(rows),1)
        self.assertEqual(fake.messages[-1][0]["params"]["name"],"get_leaderboard")

    def test_schema_change_stops_before_calls(self):
        fake=FakeOpener(bad_schema=True)
        with patch.object(ph,"build_opener",return_value=fake), patch.object(sources.time,"sleep"):
            rows,status=sources.collect("producthunt",self.opts,self.settings,self.windows,ROOT)
        self.assertFalse(rows)
        self.assertEqual(fake.calls,0)
        self.assertEqual(status["status"],"error")

    def test_no_write_tool_is_allowed(self):
        client=ph.PublicMCP(sources.Client(5,60,1))
        with self.assertRaisesRegex(sources.SourceError,"allowlist"):
            client.leaderboard("submit_launch",{},calendar_date(2026,12,1),2)
        self.assertEqual(client.budget.requests,0)

    def test_text_json_and_no_invention(self):
        row={"product_slug":"example","product_name":"Example","votes_count":13}
        result={"content":[{"type":"text","text":json.dumps({"products":[row]})}]}
        parsed=ph.extract_rows(result)
        r=ph.normalize("ph",parsed[0],calendar_date(2026,12,1))
        self.assertEqual(r["engagement"],13)
        self.assertEqual(r["url"],"https://www.producthunt.com/products/example")
        with self.assertRaisesRegex(sources.SourceError,"structured"):
            ph.extract_rows({"content":[{"type":"text","text":"An unstructured leaderboard"}]})
        self.assertIsNone(ph.normalize("ph",{"name":"No evidence URL"},calendar_date(2026,12,1)))

    def test_equal_completed_pacific_windows(self):
        for bounds in self.windows.values():
            days=ph.complete_days(bounds)
            self.assertTrue(days)
            self.assertEqual(len(ph.choose_days(days,3)),3)
            for day in days:
                marker=ph.normalize("ph",{"product_slug":"demo","name":"Demo"},day)["date"]
                self.assertTrue(bounds[0]<=sources.date(marker)<bounds[1])

    def test_limit_budget_and_disallow_both_adapters(self):
        text=(ROOT/"market.toml").read_text().replace(
            'kind = "producthunt"\nenabled = false','kind = "producthunt"\nenabled = true')
        with tempfile.TemporaryDirectory() as td:
            p=Path(td)/"market.toml";p.write_text(text)
            with self.assertRaisesRegex(ValueError,"double-counting"):
                market.load_config(p,"quick")
        fake=FakeOpener()
        settings={**self.settings,"mcp_requests_per_source":11}
        with patch.object(ph,"build_opener",return_value=fake), patch.object(sources.time,"sleep"):
            rows,status=sources.collect("ph",{**self.opts,"limit":4},settings,self.windows,ROOT)
        self.assertLessEqual(len(rows),4)
        self.assertLessEqual(status["requests"],11)

    def test_no_full_day_reports_error_without_http(self):
        windows={"recent":(sources.date("2026-12-15"),sources.date("2026-12-16")),
                 "previous":(sources.date("2026-12-14"),sources.date("2026-12-15"))}
        rows,status=sources.collect("ph",self.opts,self.settings,windows,ROOT)
        self.assertFalse(rows)
        self.assertEqual(status["requests"],0)
        self.assertIn("complete Pacific",status["note"])


if __name__=="__main__":
    unittest.main()
