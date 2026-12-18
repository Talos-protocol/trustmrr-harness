import copy
import json
import tomllib
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import idea_lab
import codex_runner
from lab_core import QUESTIONS, check_review, frontier, make_bundle, render_prototype
from market import digest
from run import load_saved_snapshot

KIT=idea_lab.KIT.parent
SNAP=load_saved_snapshot(KIT/"fixtures/snapshot.json")
BUNDLE=json.loads((KIT/"fixtures/bundle.json").read_text())
SUB=json.loads((KIT/"tests.json").read_text())["checks"][0]["submission"]


class LabTests(unittest.TestCase):
    def test_frontier(self):
        self.assertEqual(frontier({}),["customer","pain"])
        self.assertEqual(set(frontier({"customer":"a","pain":"b"})),{"alternative","frequency","channel"})
        self.assertFalse(frontier({key:"x" for key in QUESTIONS}))

    def test_bundle_and_evidence_provenance(self):
        self.assertIsNone(check_review(BUNDLE,SNAP,SUB))
        bad=copy.deepcopy(SUB);bad["signals"][0]["evidence_ids"]=["invented:999"]
        self.assertIn("Unknown",check_review(BUNDLE,SNAP,bad))
        bad=copy.deepcopy(SUB);bad["bundle_id"]="stale"
        self.assertIn("mismatch",check_review(BUNDLE,SNAP,bad))
        bad=copy.deepcopy(SUB);bad["signals"]=[]
        self.assertIn("needs relevant evidence",check_review(BUNDLE,SNAP,bad))

    def test_demo_cannot_attach_to_real_case(self):
        with tempfile.TemporaryDirectory() as t, patch.object(idea_lab,"LAB",Path(t)):
            case,state=idea_lab.new_case("Real idea")
            with self.assertRaisesRegex(ValueError,"Synthetic"):
                idea_lab.attach_snapshot(case,state,KIT/"fixtures/snapshot.json")

    def create_approved(self,case,state):
        state["answers"]={k:"x" for k in QUESTIONS}
        idea_lab.save(case,state);idea_lab.attach_snapshot(case,state,KIT/"fixtures/snapshot.json")
        snap=load_saved_snapshot(case/"snapshot.json")
        bundle=make_bundle(state,snap["snapshot_id"],None)
        sub=copy.deepcopy(SUB);sub["bundle_id"]=bundle["bundle_id"]
        out=case/"reviews"/"review-test";out.mkdir(parents=True)
        idea_lab.dump(out/"bundle.json",bundle);idea_lab.dump(out/"snapshot.json",snap)
        idea_lab.dump(out/"review.json",{"support":"verified","submission":sub})
        state["current_review"]=out.name;idea_lab.save(case,state)
        return out

    def test_approval_and_invalidation(self):
        with tempfile.TemporaryDirectory() as t, patch.object(idea_lab,"LAB",Path(t)):
            case,state=idea_lab.new_case("Demo",demo=True);out=self.create_approved(case,state)
            with self.assertRaisesRegex(ValueError,"approval"):
                idea_lab.prototype(case,state)
            idea_lab.approve(case,state,True)
            path=idea_lab.prototype(case,state); self.assertTrue(path.is_file())
            old=path.read_bytes()
            idea_lab.set_answer(case,state,"customer","new segment")
            self.assertIsNone(state["current_review"])
            self.assertIsNone(state["approved"])
            self.assertNotIn("alternative",state["answers"])
            self.assertEqual(path.read_bytes(),old)

    def test_tampered_review_invalidates_approval(self):
        with tempfile.TemporaryDirectory() as t, patch.object(idea_lab,"LAB",Path(t)):
            case,state=idea_lab.new_case("Demo",demo=True);out=self.create_approved(case,state)
            idea_lab.approve(case,state,True)
            obj=json.loads((out/"review.json").read_text());obj["submission"]["prototype"]["name"]="Different"
            idea_lab.dump(out/"review.json",obj)
            with self.assertRaisesRegex(ValueError,"approval"):
                idea_lab.prototype(case,state)

    def test_codex_uses_exact_idea_kit_and_bounded_tools(self):
        out=Path("/tmp/idea review")
        cmd=codex_runner.codex_command("codex","harnesskit",out,"run1",kit=idea_lab.KIT,
               tools=["hk_start","idea_context","market_evidence","submit_idea_review"],
               extra_env={"LAB_BUNDLE":out/"bundle.json"},prompt="Review only")
        config={}
        for idx,val in enumerate(cmd):
            if val=="-c":
                config.update(tomllib.loads(cmd[idx+1]))
        decoded=[tomllib.loads(cmd[idx+1]) for idx,val in enumerate(cmd) if val=="-c"]
        tables=[d["mcp_servers"]["indie_market"] for d in decoded if "mcp_servers" in d]
        self.assertIn({"env":{"LAB_BUNDLE":str(out/"bundle.json")}},tables)
        self.assertTrue(any(str(idea_lab.KIT) in t.get("args",[]) for t in tables))
        self.assertIn({"enabled_tools":["hk_start","idea_context","market_evidence","submit_idea_review"]},tables)
        self.assertIn("read-only",cmd)
        self.assertNotIn("danger-full-access",cmd)

    def test_prototype_escapes_script_data(self):
        with tempfile.TemporaryDirectory() as t:
            p=Path(t)/"prototype.html"
            proto=copy.deepcopy(SUB["prototype"]);proto["screens"][0]["body"]="</script><script>alert(1)</script>"
            render_prototype(proto,p,True)
            body=p.read_text()
            self.assertNotIn("</script><script>alert(1)",body)
            self.assertIn("Simulation complete",body)
            self.assertIn("no requests",body)


if __name__=="__main__": unittest.main()
