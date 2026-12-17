"""Synthetic fixtures only. Never read the macOS defaults domain."""
import datetime
from pathlib import Path
import plistlib
import sys
import subprocess
import tempfile
import unittest
from unittest.mock import patch

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tools"))
import migrate as m


class MigrationTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name) / "Voxa"
        now = datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None, microsecond=0)
        self.legacy = {
            "saveHistory": False, "saveRaw": True, "historyDays": 7, "historyLimit": 10,
            "speechModel": 4, "customGGUF": "/synthetic/音.gguf", "speechLanguage": "es",
            "dictionary": "example", "unknown": b"opaque",
            "history": [
                {"date": now, "text": "sample", "raw": "synthetic", "seconds": 2.0,
                 "decode": 0.5, "cleanup": 0.1, "file": False},
                {"date": now - datetime.timedelta(days=10), "text": "expired"},
            ],
        }
        self.source = lambda: plistlib.dumps(self.legacy)
        self.journal = self.root / "settings/migration.plist"
        self.history = self.root / "history/entries-v1.plist"
        self.settings = self.root / "settings/preferences-v1.plist"
        self.models = self.root / "settings/models-v1.plist"

    def apply(self):
        return m.migrate(self.root, self.source)

    def rollback(self):
        return m.migrate(self.root, rollback=True)

    def test_repeat_and_rollback(self):
        self.apply()
        self.assertEqual(plistlib.loads(self.journal.read_bytes())["phase"], "committed")
        self.assertEqual(plistlib.loads(self.history.read_bytes())["entries"], self.legacy["history"][:1])
        settings = plistlib.loads(self.settings.read_bytes())["settings"]
        self.assertFalse(settings["saveHistory"])
        self.assertEqual(settings["unknown"], b"opaque")
        self.assertNotIn("history", settings)
        models = plistlib.loads(self.models.read_bytes())["models"]
        self.assertEqual(models["customGGUF"], self.legacy["customGGUF"])
        self.assertEqual(models["speechModel"], 4)
        self.assertFalse((self.root / "models").exists())
        backup, = self.history.parent.glob("legacy-*.plist")
        self.assertEqual(backup.read_bytes(), self.source())
        before = {p: p.stat().st_ino for p in (self.journal, backup, self.settings, self.models, self.history)}
        self.apply()
        for path, inode in before.items():
            self.assertEqual(path.stat().st_ino, inode)
            self.assertEqual(path.stat().st_mode & 0o077, 0)
        self.rollback()
        self.rollback()
        for path in (self.journal, self.settings, self.models, self.history):
            self.assertFalse(path.exists())
        self.assertEqual(backup.read_bytes(), self.source())
        self.apply()

    def test_live_meeting_sentinel_and_newest_first_count_limit(self):
        entry = self.legacy["history"][0]
        self.legacy["history"] = [dict(entry, file=True, decode=-1.0, text=str(i))
                                  for i in range(15)]
        self.apply()
        entries = plistlib.loads(self.history.read_bytes())["entries"]
        self.assertEqual(entries, self.legacy["history"][:10])
        self.apply()
        self.rollback()

    def test_bad_negative_timings_are_not_meeting_sentinels(self):
        entry = self.legacy["history"][0]
        for key, value, file in [("decode", -1, False), ("decode", -2, True),
                                 ("seconds", -1, True), ("cleanup", -1, True)]:
            self.legacy["history"] = [dict(entry, file=file, **{key: value})]
            with self.assertRaises(m.MigrationError):
                self.apply()
        self.assertFalse(self.journal.exists())

    def test_malformed_journal_cannot_remove_files(self):
        self.apply()
        before = {p: p.read_bytes() for p in (self.settings, self.history, self.models)}
        state = plistlib.loads(self.journal.read_bytes())
        for change in ({"version": True}, {"phase": "unknown"}, {"hashes": {}},
                       {"backup": "../bad"}, {"started": False}):
            self.journal.write_bytes(m.encode(dict(state, **change)))
            with self.assertRaises(m.MigrationError):
                self.rollback()
            for path, contents in before.items():
                self.assertEqual(path.read_bytes(), contents)

    def test_cli_with_disposable_home_and_mocked_export(self):
        # Run main in a separate interpreter. Mock subprocess.run before
        # loading the tool so the real defaults executable is never started.
        code = """
import runpy, subprocess, sys
from unittest.mock import patch
def fake_export(command, **kwargs):
    assert command == ["/usr/bin/defaults", "export", "sh.codework.voxa", "-"]
    assert sys.argv[1] == "migrate"
    return subprocess.CompletedProcess(command, 0, stdout=sys.stdin.buffer.read())
with patch("subprocess.run", fake_export), patch("sys.platform", "darwin"):
    sys.argv.pop(0)
    runpy.run_path(sys.argv[0], run_name="__main__")
"""
        for command, expected in [("migrate", b"Migration complete."),
                                  ("migrate", b"Already migrated."),
                                  ("rollback", b"Migration rolled back.")]:
            result = subprocess.run(
                [sys.executable, "-B", "-c", code, m.__file__, command],
                env={"HOME": self.temp.name}, input=self.source(), capture_output=True,
                timeout=10, check=True,
            )
            self.assertTrue(result.stdout.startswith(expected))
            self.assertEqual(result.stderr, b"")
            self.assertNotIn(b"synthetic", result.stdout)
            marker = Path(self.temp.name) / "Library/Application Support/Voxa/settings/migration.plist"
            self.assertEqual(marker.exists(), command == "migrate")

    def test_corrupt_records_abort_before_writes(self):
        for invalid in ({"history": [{"text": "missing date"}]}, {"history": ["invalid"]},
                        {"customGGUF": "relative"}, {"speechModel": 3}, {"saveHistory": "yes"}):
            with self.subTest(invalid=invalid), self.assertRaises(m.MigrationError):
                m.migrate(self.root, lambda: plistlib.dumps({**self.legacy, **invalid}))
        with self.assertRaises(plistlib.InvalidFileException):
            m.migrate(self.root, lambda: b"not a plist")
        self.assertFalse(any(self.root.rglob("*.plist")))

    def test_interruption_and_resume(self):
        publish = m.publish
        def interrupted(path, data, **kwargs):
            if path == self.models:
                raise OSError("fixture interrupted")
            publish(path, data, **kwargs)
        with patch.object(m, "publish", interrupted), self.assertRaises(OSError):
            self.apply()
        self.assertEqual(plistlib.loads(self.journal.read_bytes())["phase"], "pending")
        self.assertTrue(self.settings.exists())
        self.assertFalse(self.models.exists())
        self.apply()
        self.assertEqual(plistlib.loads(self.journal.read_bytes())["phase"], "committed")
        self.assertTrue(self.history.exists())

    def test_interrupted_rollback_is_resumable(self):
        self.apply()
        unlink = Path.unlink
        def interrupted(path, **kwargs):
            if path == self.models:
                raise OSError("fixture interrupted")
            unlink(path, **kwargs)
        with patch.object(Path, "unlink", interrupted), self.assertRaises(OSError):
            self.rollback()
        self.assertFalse(self.settings.exists())
        with self.assertRaises(m.MigrationError):
            self.apply()
        self.rollback()
        self.assertFalse(self.journal.exists())

    def test_changed_source_and_destinations_are_preserved(self):
        self.apply()
        before = self.settings.read_bytes()
        self.legacy["saveHistory"] = True
        with self.assertRaises(m.MigrationError):
            self.apply()
        self.assertEqual(self.settings.read_bytes(), before)
        self.history.write_bytes(b"newer")
        for action in (self.apply, self.rollback):
            with self.assertRaises(m.MigrationError):
                action()
        self.assertEqual(self.history.read_bytes(), b"newer")
        self.assertEqual(self.settings.read_bytes(), before)

    def test_corrupt_backup_blocks_rollback(self):
        self.apply()
        backup, = self.history.parent.glob("legacy-*.plist")
        backup.write_bytes(b"damaged")
        with self.assertRaises(m.MigrationError):
            self.rollback()
        self.assertTrue(self.history.exists())
        self.assertTrue(self.journal.exists())

    def test_empty_domain_does_not_commit_a_fresh_profile(self):
        self.legacy.clear()
        with self.assertRaises(m.MigrationError):
            self.apply()
        self.assertFalse(any(self.root.rglob("*.plist")))

    def test_changed_output_cannot_be_marked_committed(self):
        publish = m.publish

        def changed(path, data, **kwargs):
            publish(path, data, **kwargs)
            if path == self.history:
                self.settings.write_bytes(b"changed")

        with patch.object(m, "publish", changed), self.assertRaises(m.MigrationError):
            self.apply()
        self.assertEqual(plistlib.loads(self.journal.read_bytes())["phase"], "pending")
        with self.assertRaises(m.MigrationError):
            self.rollback()
        self.assertEqual(self.settings.read_bytes(), b"changed")

    def test_redirected_history_directory_is_rejected(self):
        self.root.mkdir()
        other = self.root / "other"
        other.mkdir(mode=0o700)
        self.history.parent.symlink_to(other, target_is_directory=True)
        with self.assertRaises(m.MigrationError):
            self.apply()
        self.assertFalse(any(other.iterdir()))

    def test_no_clobber_on_first_use(self):
        self.settings.parent.mkdir(parents=True, mode=0o700)
        self.settings.touch(mode=0o600)
        self.settings.write_bytes(b"existing")
        with self.assertRaises(m.MigrationError):
            self.apply()
        self.assertEqual(self.settings.read_bytes(), b"existing")


if __name__ == "__main__":
    unittest.main()
