import unittest
from datetime import timezone, datetime
from pathlib import Path
from market import load_config, snapshot, export
from dashboard import render

ROOT = Path(__file__).resolve().parents[1]


class DashboardTests(unittest.TestCase):
    def setUp(self):
        settings, active, weights, categories = load_config(ROOT / "market.toml", "quick")
        self.doc = snapshot(settings, active, weights, categories, ROOT, datetime(2026, 12, 18, tzinfo=timezone.utc), True)

    def test_offline_demo_shows_counts_and_controls(self):
        html = render(self.doc)
        self.assertIn("Synthetic demo · not live data", html)
        self.assertIn(f"Showing {len(self.doc['records'])} of {len(self.doc['records'])} signals", html)
        self.assertIn('id="query"', html)
        self.assertIn('id="source"', html)
        self.assertIn('id="category"', html)
        self.assertIn("default-src 'none'", html)
        self.assertNotIn('<script src=', html)

    def test_untrusted_record_is_escaped_and_script_urls_blocked(self):
        self.doc["records"][0].update(title='<img src=x onerror=alert(1)>',
                                      url="javascript:alert(1)", category='" onmouseover="alert(1)')
        html = render(self.doc)
        self.assertNotIn('<img src=x', html)
        self.assertNotIn('href="javascript:', html)
        self.assertIn("&lt;img src=x", html)
        self.assertIn("&quot; onmouseover=&quot;", html)

    def test_empty_snapshot_still_renders(self):
        self.doc.update(records=[], trends=[])
        html = render(self.doc)
        self.assertIn("No ranked categories", html)
        self.assertIn("Showing 0 of 0 signals", html)
