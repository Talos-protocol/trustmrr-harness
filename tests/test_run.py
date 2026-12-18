import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import install_harnesskit
import market
import run


class ResumeTests(unittest.TestCase):
    def test_saved_snapshot_integrity(self):
        with tempfile.TemporaryDirectory() as t:
            p = Path(t) / "snapshot.json"
            doc = {"schema_version": 1, "records": [{"id": "demo"}], "demo": True}
            doc["snapshot_id"] = market.digest(doc)
            p.write_text(json.dumps(doc))
            self.assertEqual(run.load_saved_snapshot(p), doc)
            doc["demo"] = False
            p.write_text(json.dumps(doc))
            with self.assertRaisesRegex(ValueError, "integrity"):
                run.load_saved_snapshot(p)

    def test_resume_without_subprocess_scan(self):
        with tempfile.TemporaryDirectory() as t:
            root = Path(t)
            p = root / "snapshot.json"
            settings, active, weights, categories = market.load_config(market.ROOT / "market.toml", "quick")
            doc = market.snapshot(settings, active, weights, categories, market.ROOT,
                                  market.date("2026-12-16"), demo=True)
            p.write_text(json.dumps(doc))
            with patch.object(run, "ROOT", root), patch("sys.argv", ["run.py", "--snapshot", str(p), "--scan-only"]), patch.object(run.subprocess, "run") as subprocess:
                self.assertEqual(run.main(), 0)
                subprocess.assert_not_called()
            [saved] = list((root / ".market/runs").glob("*/snapshot.json"))
            self.assertEqual(json.loads(saved.read_text()), doc)
            self.assertEqual(json.loads(p.read_text()), doc)


class AuthenticationResultTests(unittest.TestCase):
    def test_provider_auth_error_is_distinct_from_evidence_rejection(self):
        with tempfile.TemporaryDirectory() as t:
            p = Path(t) / "harness-result.json"
            p.write_text(json.dumps({"attempts": [{"session": {"is_error": True,
                         "final_text": "Failed to authenticate: OAuth session expired and could not be refreshed"}}]}))
            self.assertTrue(run.authentication_failed(p))
            p.write_text(json.dumps({"attempts": [{"session": {"is_error": False,
                         "final_text": "This finding was rejected by the evidence gate"}}]}))
            self.assertFalse(run.authentication_failed(p))
            p.write_text("malformed")
            self.assertFalse(run.authentication_failed(p))


class InstallerTests(unittest.TestCase):
    def test_local_install_preferred_over_path(self):
        with tempfile.TemporaryDirectory() as t:
            base = Path(t)
            binary = base / "node_modules/.bin/harnesskit"
            binary.parent.mkdir(parents=True)
            binary.write_text("#!/bin/sh\n")
            binary.chmod(0o755)
            with patch.dict(os.environ, {"MARKET_HARNESSKIT_BIN": ""}), patch.object(install_harnesskit, "BUILD", base/"not-installed"), patch.object(install_harnesskit, "NPM", base), patch.object(install_harnesskit.shutil, "which", return_value="/some/path/harnesskit"):
                self.assertEqual(install_harnesskit.find_harnesskit(), str(binary))

    def test_explicit_binary_preferred_and_invalid_fails_closed(self):
        with tempfile.TemporaryDirectory() as t:
            binary = Path(t) / "my harnesskit"
            binary.write_text("#!/bin/sh\n")
            binary.chmod(0o755)
            with patch.dict(os.environ, {"MARKET_HARNESSKIT_BIN": str(binary)}):
                self.assertEqual(install_harnesskit.find_harnesskit(), str(binary.resolve()))
            with patch.dict(os.environ, {"MARKET_HARNESSKIT_BIN": str(binary / "missing")}), patch.object(
                install_harnesskit.shutil, "which", return_value="/some/path/harnesskit"
            ):
                self.assertIsNone(install_harnesskit.find_harnesskit())

    def test_check_validates_both_kits(self):
        with patch.object(install_harnesskit, "invoke", side_effect=[False, True]) as invoke:
            self.assertFalse(install_harnesskit.check("fake-harnesskit"))
            names = [Path(call.args[0][-2]).parent.name for call in invoke.call_args_list]
            self.assertEqual(names, ["indie-market", "idea-lab"])

    def test_bundled_source_build_not_npm_or_git(self):
        with tempfile.TemporaryDirectory() as t:
            home = Path(t)
            source = home / "vendor"
            (source / "rust").mkdir(parents=True)
            (source / "rust/Cargo.toml").write_text("[workspace]\n")
            with patch.object(install_harnesskit, "HOME", home / "state"), patch.object(
                install_harnesskit, "BUNDLED", source
            ), patch.object(install_harnesskit, "BUILD", home / "build"), patch.object(
                install_harnesskit.shutil, "which", return_value="/bin/cargo"
            ), patch.object(install_harnesskit, "invoke", return_value=True) as invoke:
                self.assertTrue(install_harnesskit.install_source())
                invoke.assert_called_once()
                self.assertEqual(invoke.call_args.args[0][:4], ["cargo", "build", "--locked", "--release"])
                self.assertEqual(invoke.call_args.kwargs["cwd"], source / "rust")


if __name__ == "__main__":
    unittest.main()
