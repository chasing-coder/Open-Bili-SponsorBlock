"""Exercise publication and rollback with an isolated production directory."""

from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import obsb


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name) / "obsb"
        production = root / "production"
        self.releases = production / "releases"
        self.releases.mkdir(parents=True)
        self.pointer = production / "current.txt"
        self.pointer.write_text("previous\n", encoding="ascii")
        self.start_patch(patch.multiple(
            obsb, ROOT=root, PROD=production, RELEASES=self.releases,
            CURRENT=self.pointer, TARGET=root / "target",
        ))
        self.start_patch(patch.object(obsb, "cargo"))

        binary = obsb.TARGET / "release" / obsb.EXE
        binary.parent.mkdir(parents=True)
        binary.write_bytes(b"test executable")
        private = root.parent / "private"
        private.mkdir()
        (private / "weights.pt").write_bytes(b"private")
        (private / "analyze.py").write_bytes(b"private")

    def start_patch(self, replacement):
        replacement.start()
        self.addCleanup(replacement.stop)

    def test_failed_check_preserves_previous_version(self):
        with patch.object(obsb, "verify", side_effect=RuntimeError("missing asset")):
            with self.assertRaisesRegex(RuntimeError, "missing asset"):
                obsb.publish()
        self.assertEqual(self.pointer.read_text(), "previous\n")
        self.assertEqual(list(self.releases.iterdir()), [])

    def test_only_release_files_are_copied(self):
        with patch.object(obsb, "verify"):
            obsb.publish()
        version = self.pointer.read_text().strip()
        release = obsb.version_path(version)
        self.assertEqual({p.name for p in release.iterdir()}, {obsb.EXE, "frontend"})
        for _, name in obsb.assets():
            self.assertFalse((obsb.DEV / "frontend" / name).samefile(release / "frontend" / name))

    def test_version_cannot_escape_release_directory(self):
        with self.assertRaises(ValueError):
            obsb.version_path("../development")


if __name__ == "__main__":
    unittest.main()
