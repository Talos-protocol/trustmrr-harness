"""Public discovery is one bounded current sample, never an HTML crawl."""
import unittest
from pathlib import Path
from datetime import datetime, timezone
from unittest.mock import patch
import tempfile

import market
import sources

ROOT = Path(__file__).resolve().parents[1]
CFG = ROOT / "market.toml"


def entry(slug, mrr=125.75, growth=42.5):
    return {"slug": slug, "name": f"Example {slug}", "category": "Developer Tools",
            "description": "Example tool", "revenue": {"mrr": mrr, "last30Days": 300.20},
            "growth30d": growth, "paymentProvider": "stripe", "website": "https://example.com",
            "founder": {"email": "example@example.com"}, "onSale": True}


class DiscoveryTests(unittest.TestCase):
    def setUp(self):
        self.settings, self.active, self.weights, self.categories = market.load_config(CFG, "quick")
        self.windows = {"recent": (sources.date("2026-11-16"), sources.date("2026-12-16")),
                        "previous": (sources.date("2026-10-17"), sources.date("2026-11-16"))}

    def fetch(self, payload, **opts):
        def fake(client, url):
            self.assertEqual(url, sources.TRUSTMRR_DISCOVERY_URL)
            self.assertEqual(client.cap, 1)
            client.reserve(url)
            return payload
        with patch.object(sources.Client, "get", fake) as get:
            rows, status = sources.collect("trustmrr", {"kind": "trustmrr_discovery", **opts},
                                           self.settings, self.windows, ROOT)
        return rows, status

    def test_mapping_units_and_overlap(self):
        rows, status = self.fetch({
            "recentlyAddedStartups": [entry("both"), entry("new", 0, -5)],
            "fastestGrowingStartups": [entry("both"), entry("fast", None, None)]})
        self.assertEqual(status["status"], "ok")
        self.assertEqual(status["requests"], 1)
        self.assertEqual(status["windows"], {"snapshot": 3})
        self.assertTrue(status["sample_limited"])
        by_name = {row["title"]: row for row in rows}
        both = by_name["Example both"]
        self.assertEqual(both["mrr_usd"], 125.75)
        self.assertEqual(both["revenue_30d_usd"], 300.20)
        self.assertEqual(both["revenue_growth_30d_pct"], 42.5)
        self.assertEqual(both["discovery_groups"], "recentlyAddedStartups, fastestGrowingStartups")
        self.assertEqual(by_name["Example new"]["mrr_usd"], 0)
        self.assertEqual(by_name["Example new"]["revenue_growth_30d_pct"], -5)
        self.assertIsNone(by_name["Example fast"]["mrr_usd"])
        self.assertIsNone(by_name["Example fast"]["revenue_growth_30d_pct"])
        self.assertTrue(all(row["date"] is None and row["window"] == "snapshot" for row in rows))
        self.assertTrue(all("founder" not in row and "onSale" not in row for row in rows))
        self.assertEqual(market.classify(both, self.categories), "developer-tools")

    def test_limit_balanced_and_maximum(self):
        payload = {"recentlyAddedStartups": [entry(f"new{i}") for i in range(25)],
                   "fastestGrowingStartups": [entry(f"fast{i}") for i in range(25)]}
        rows, status = self.fetch(payload, limit=4, max_requests=99)
        self.assertEqual([row["title"] for row in rows], ["Example new0", "Example fast0", "Example new1", "Example fast1"])
        self.assertEqual(status["requests"], 1)
        rows, status = self.fetch(payload, limit=2000)
        self.assertEqual(len(rows), 50)
        self.assertEqual(status["requests"], 1)

    def test_unexpected_schema_and_extra_rows_fail_closed(self):
        for payload in ({}, {"recentlyAddedStartups": [], "fastestGrowingStartups": [entry(str(i)) for i in range(26)]}):
            with self.subTest():
                rows, status = self.fetch(payload)
                self.assertFalse(rows)
                self.assertEqual(status["status"], "error")
                self.assertEqual(status["requests"], 1)

    def test_fastest_group_not_used_as_growth_score(self):
        rows, status = self.fetch({"recentlyAddedStartups": [entry("new", 80, -2)],
                                   "fastestGrowingStartups": [entry("fast", 9000, 900)]})
        for row in rows:
            row["category"] = market.classify(row, self.categories)
        trend = market.aggregate(rows, [status], self.weights, self.categories, 10)[0]
        self.assertEqual(trend["components"]["revenue"], 0)
        self.assertEqual(trend["verified_growth_count"], 2)
        self.assertIsNone(trend["share_change_pp"])

    def test_default_config_and_duplicate_provider(self):
        self.assertEqual(self.active["trustmrr"]["kind"], "trustmrr_discovery")
        for scale in ("quick", "standard", "deep"):
            market.load_config(CFG, scale)
        with tempfile.TemporaryDirectory() as t:
            config = Path(t) / "market.toml"
            config.write_text(CFG.read_text().replace('kind = "trustmrr"\nenabled = false', 'kind = "trustmrr"\nenabled = true'))
            with self.assertRaisesRegex(ValueError, "only one TrustMRR"):
                market.load_config(config, "standard")

    def test_historical_snapshot_rejected(self):
        with self.assertRaisesRegex(ValueError, "current snapshot"):
            market.snapshot(self.settings, {"trustmrr": self.active["trustmrr"]},
                            self.weights, self.categories, ROOT, sources.date("2000-01-01"))


if __name__ == "__main__":
    unittest.main()
