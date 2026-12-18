import copy
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import market
import sources
from sources import date, record

ROOT = Path(__file__).resolve().parents[1]
KIT = ROOT/".harness/kits/indie-market"
CFG = ROOT/"market.toml"


class MarketTests(unittest.TestCase):
    def settings(self):
        return market.load_config(CFG, "quick")

    def test_demo_reproducible_and_limited(self):
        s,a,w,c = self.settings()
        now=date("2026-12-16T00:00:00Z")
        d=market.snapshot(s,a,w,c,ROOT,now,True)
        self.assertEqual(d, market.snapshot(s,a,w,c,ROOT,now,True))
        self.assertTrue(d["demo"])
        self.assertTrue(all(x["requests"]==0 and x["records"]<=40 for x in d["sources"]))
        self.assertTrue(all(0<=x["score"]<=100 for x in d["trends"]))
        self.assertIn("NOT LIVE DATA", market.report(d))

    def test_momentum_and_missing_revenue(self):
        s,a,w,c=self.settings()
        rows=[]
        for i,(cat,win) in enumerate([("ai","recent"),("ai","recent"),("developer-tools","previous")]):
            r=record("hn",i+1,cat,"https://example.com/"+str(i),category=cat)
            r.update(category=cat,window=win)
            rows.append(r)
        status=[{"source":"hn","status":"ok"}]
        t=market.aggregate(rows,status,w,c,10)[0]
        self.assertEqual(t["share_change_pp"],100)
        self.assertIsNone(t["median_verified_mrr_usd"])
        self.assertIsNone(t["components"]["revenue"])
        status[0]["status"]="partial"
        self.assertIsNone(market.aggregate(rows,status,w,c,10)[0]["share_change_pp"])

    def test_imported_revenue_not_verified(self):
        s,a,w,c=self.settings()
        r=record("import","1","ai","https://example.com/item",mrr=9000,growth=30,basis="imported")
        r.update(category="ai",window="snapshot")
        t=market.aggregate([r],[{"source":"import","status":"ok"}],w,c,10)[0]
        self.assertIsNone(t["median_verified_mrr_usd"])
        self.assertIsNone(t["share_change_pp"])

    def test_source_budget_config_rejects_overrun(self):
        with tempfile.TemporaryDirectory() as td:
            p=Path(td)/"market.toml"
            p.write_text(CFG.read_text().replace("max_total_requests = 12","max_total_requests = 1"))
            with self.assertRaisesRegex(ValueError,"reserve"):
                market.load_config(p,"quick")

    def test_disabled_selection_rejected(self):
        with self.assertRaisesRegex(ValueError,"enable"):
            market.load_config(CFG,"quick",sources=["trustmrr_api"])

    def test_classification_alias_and_word_boundary(self):
        _,_,_,cats=self.settings()
        r=record("x","1","Mail utility","https://example.com/a")
        self.assertEqual(market.classify(r,cats),"other")
        r["source_category"]="developer-tools"
        self.assertEqual(market.classify(r,cats),"developer-tools")

    def test_export_report_and_csv_formula_escape(self):
        s,a,w,c=self.settings()
        d=market.snapshot(s,a,w,c,ROOT,date("2026-12-16"),True)
        d["records"][0]["title"]="=1+1"
        with tempfile.TemporaryDirectory() as td:
            out=Path(td)
            market.export(d,out)
            self.assertTrue((out/"report.md").is_file())
            self.assertIn(d["snapshot_id"], (out/"README.md").read_text())
            self.assertIn("NOT LIVE DATA", (out/"README.md").read_text())
            self.assertIn("'=1+1",(out/"signals.csv").read_text())
            self.assertEqual(json.loads((out/"snapshot.json").read_text()),d)


class AdapterTests(unittest.TestCase):
    def setUp(self):
        self.s,_,_,_=market.load_config(CFG,"quick")
        self.windows={"recent":(date("2026-11-16"),date("2026-12-16")),
                      "previous":(date("2026-10-17"),date("2026-11-16"))}

    def test_trustmrr_permission_gate_no_requests(self):
        rows,status=sources.collect("trustmrr",{"kind":"trustmrr","permission_confirmed":False},self.s,self.windows,ROOT)
        self.assertFalse(rows); self.assertEqual(status["requests"],0)
        self.assertIn("permission",status["note"])

    def test_trustmrr_units_and_snapshot_cap(self):
        pages=[]
        def fake(client,url,params,headers):
            client.requests+=1; pages.append(params)
            return {"data":[{"slug":"demo","name":"Demo","category":"ai","revenue":{"mrr":12345,"last30Days":30000},"growth30d":0.25}],"meta":{"hasMore":True}}
        with patch.dict(os.environ,{"TRUSTMRR_API_KEY":"fake"}), patch.object(sources.Client,"get",fake):
            rows,status=sources.collect("trustmrr",{"kind":"trustmrr","permission_confirmed":True,"max_requests":16},self.s,self.windows,ROOT)
        self.assertEqual(len(rows),1)
        self.assertEqual(rows[0]["mrr_usd"],123.45)
        self.assertEqual(rows[0]["revenue_growth_30d_pct"],25)
        self.assertEqual(rows[0]["window"],"snapshot")
        self.assertLessEqual(len(pages),3)
        self.assertTrue(status["sample_limited"])

    def test_hn_two_windows_dedupe_and_date_filter(self):
        def fake(client,url,params):
            client.requests+=1
            stamp=params["numericFilters"].split(">=")[1].split(",")[0]
            item={"objectID":stamp,"title":"Show HN: AI agent","created_at":sources.iso(date(int(stamp))),"points":3,"num_comments":2}
            return {"hits":[item,item,{"objectID":"out","title":"Out","created_at":"2000-01-01"}],"nbPages":3}
        with patch.object(sources.Client,"get",fake):
            rows,status=sources.collect("hn",{"kind":"hn"},self.s,self.windows,ROOT)
        self.assertEqual(status["requests"],2)
        self.assertEqual({r["window"] for r in rows},{"recent","previous"})
        self.assertEqual(len(rows),2)
        self.assertTrue(status["sample_limited"])

    def test_github_filters_and_engagement(self):
        def fake(client,url,params,headers):
            client.requests+=1
            self.assertIn("is:public",params["q"])
            start=params["q"].split("created:")[1].split("..")[0]
            return {"items":[{"id":start,"full_name":"demo/demo","html_url":"https://github.com/demo/demo","created_at":start,"stargazers_count":10,"topics":["api"]}],"total_count":1}
        with patch.object(sources.Client,"get",fake):
            rows,status=sources.collect("github",{"kind":"github"},self.s,self.windows,ROOT)
        self.assertEqual(len(rows),2)
        self.assertEqual(rows[0]["engagement"],10)

    def test_producthunt_pagination_shape_and_permission(self):
        def fake(client,url,headers,payload):
            client.requests+=1
            start=payload["variables"]["lo"]
            return {"data":{"posts":{"nodes":[{"id":start,"name":"Demo","tagline":"AI agent","url":"https://example.com/demo","createdAt":start,"votesCount":5,"commentsCount":2}],"pageInfo":{"hasNextPage":False,"endCursor":None}}}}
        with patch.dict(os.environ,{"PRODUCT_HUNT_TOKEN":"fake"}), patch.object(sources.Client,"get",fake):
            rows,status=sources.collect("ph",{"kind":"producthunt","usage_confirmed":True},self.s,self.windows,ROOT)
            self.assertEqual(len(rows),2)
            self.assertEqual(rows[0]["engagement"],7)
            _,status=sources.collect("ph",{"kind":"producthunt","usage_confirmed":False},self.s,self.windows,ROOT)
            self.assertEqual(status["requests"],0)

    def test_generic_json_snapshot(self):
        def fake(client,url,params,headers):
            client.requests+=1
            return {"data":[{"id":"1","name":"Demo","url":"https://example.com/demo","metrics":{"views":8}}]}
        with patch.object(sources.Client,"get",fake):
            rows,status=sources.collect("directory",{"kind":"json","mode":"snapshot","url":"https://example.com/api","items_path":"data","fields":{"title":"name","engagement":"metrics.views"}},self.s,self.windows,ROOT)
        self.assertEqual(rows[0]["window"],"snapshot")
        self.assertEqual(rows[0]["engagement"],8)
        self.assertEqual(status["requests"],1)

    def test_file_import_and_rss(self):
        rows,status=sources.collect("file",{"kind":"file","path":"examples/example-signals.csv"},self.s,self.windows,ROOT)
        self.assertEqual({r["window"] for r in rows},{"recent","previous","snapshot"})
        self.assertEqual(status["requests"],0)
        feed=b"<rss><channel><item><title>Demo</title><link>https://example.com/demo</link><pubDate>Tue, 01 Dec 2026 10:00:00 GMT</pubDate></item></channel></rss>"
        def fake(client,url,headers,raw):
            client.requests+=1
            return feed
        with patch.object(sources.Client,"get",fake):
            rows,status=sources.collect("rss",{"kind":"rss","url":"https://example.com/rss"},self.s,self.windows,ROOT)
        self.assertEqual(len(rows),1)
        self.assertEqual(rows[0]["window"],"recent")

    def test_partial_retains_records_and_reports_error(self):
        def fake(client,url,params):
            client.requests+=1
            if client.requests==2:
                raise sources.SourceError("HTTP 429 rate limited")
            return {"hits":[{"objectID":"abc","title":"AI agent","created_at":"2026-12-01"}],"nbPages":1}
        with patch.object(sources.Client,"get",fake):
            rows,status=sources.collect("hn",{"kind":"hn"},self.s,self.windows,ROOT)
        self.assertEqual(status["status"],"partial")
        self.assertEqual(len(rows),1)
        self.assertIn("429",status["note"])


class KitCommandTests(unittest.TestCase):
    def command(self,cmd,args,env=None):
        return subprocess.run([sys.executable,str(KIT/"kit.py"),cmd],input=json.dumps(args),text=True,capture_output=True,env={**os.environ,"HK_DRY_RUN":"1",**(env or {})},cwd=ROOT)
    def test_all_harnesskit_command_samples(self):
        tests=json.loads((KIT/"tests.json").read_text())
        for t in tests["checks"]:
            with self.subTest(t=t["name"]):
                r=self.command("check",t["submission"])
                self.assertEqual(r.returncode,0 if t["expect"]=="pass" else 1,r.stdout+r.stderr)
                self.assertIn(t.get("feedback_contains",""),r.stdout)
        for t in tests["tools"]:
            with self.subTest(t=t["name"]):
                r=self.command({"market_overview":"overview","trend_evidence":"evidence"}[t["tool"]],t["input"])
                self.assertEqual(r.returncode,1 if t.get("expect")=="error" else 0,r.stdout+r.stderr)
                self.assertIn(t["output_contains"],r.stdout)
        good=tests["checks"][0]["submission"]
        for support,saved in [("verified",False),("rejected",False)]:
            r=self.command("land",{"support":support,"submission":good})
            self.assertEqual(r.returncode,0,r.stdout+r.stderr)
            self.assertEqual(json.loads(r.stdout)["saved"],saved)
        with tempfile.TemporaryDirectory() as td:
            p=Path(td)/"snapshot.json"
            p.write_text((KIT/"fixtures/snapshot.json").read_text())
            env={"HK_DRY_RUN":"0","MARKET_SNAPSHOT":str(p)}
            r=self.command("land",{"support":"verified","submission":good},env)
            self.assertTrue(json.loads(r.stdout)["saved"])
            self.assertTrue((p.parent/"agent-report.md").is_file())
            d=json.loads(p.read_text());d["as_of"]="tampered";p.write_text(json.dumps(d))
            r=self.command("check",good,env)
            self.assertEqual(r.returncode,2)


if __name__=="__main__":
    unittest.main()
