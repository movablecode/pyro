#!/usr/bin/env python3
"""Unit tests for tools/pyro_pak.py (SKIP_FILES root-only matching + verify require checks)."""

import tempfile
import unittest
import zipfile
from pathlib import Path

import pyro_pak


class TestPyroPak(unittest.TestCase):
    def _make_plugin(self, root: Path, include_engine_settings: bool = True):
        (root / "pyro-plugin.moon").write_text('{ name: "demo", version: "1.0.0", entry: "init.lua" }\n')
        (root / "settings.lua").write_text("return { volume = 0.5 }\n")  # root runtime settings -> MUST be skipped
        (root / "engine").mkdir(parents=True, exist_ok=True)
        if include_engine_settings:
            (root / "engine" / "settings.lua").write_text("return {}\n")  # nested module -> MUST be included
        (root / "init.lua").write_text(
            '-- local old = require("ignored.comment")\n'
            'local s = require("engine.settings")\n'
            'local ok, opt = pcall(require, "data.optional")\n'
            'return { s = s, opt = opt }\n'
        )

    def test_root_settings_skipped_nested_kept(self):
        with tempfile.TemporaryDirectory() as td:
            src = Path(td) / "plugin"
            src.mkdir()
            self._make_plugin(src, include_engine_settings=True)
            pak = Path(td) / "demo.pak"
            self.assertEqual(pyro_pak.cmd_pack(str(src), str(pak)), 0)
            with zipfile.ZipFile(pak, "r") as zf:
                names = set(zf.namelist())
            self.assertNotIn("settings.lua", names)
            self.assertIn("engine/settings.lua", names)
            self.assertEqual(pyro_pak.cmd_verify(str(pak)), 0)

    def test_verify_rejects_missing_required_module(self):
        with tempfile.TemporaryDirectory() as td:
            src = Path(td) / "plugin"
            src.mkdir()
            self._make_plugin(src, include_engine_settings=False)
            pak = Path(td) / "bad.pak"
            self.assertEqual(pyro_pak.cmd_pack(str(src), str(pak)), 0)
            self.assertEqual(pyro_pak.cmd_verify(str(pak)), 1)

    def test_verify_accepts_package_init_lua(self):
        with tempfile.TemporaryDirectory() as td:
            src = Path(td) / "plugin"
            src.mkdir()
            (src / "pyro-plugin.moon").write_text('{ name: "demo", version: "1.0.0", entry: "init.lua" }\n')
            (src / "pkg").mkdir()
            (src / "pkg" / "init.lua").write_text("return {}\n")
            (src / "init.lua").write_text('local p = require("pkg")\nreturn p\n')
            pak = Path(td) / "pkg.pak"
            self.assertEqual(pyro_pak.cmd_pack(str(src), str(pak)), 0)
            self.assertEqual(pyro_pak.cmd_verify(str(pak)), 0)


if __name__ == "__main__":
    unittest.main()
