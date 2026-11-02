import tempfile
import unittest
import zipfile
from pathlib import Path

import portable_zip


class WriteZip(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.dir = Path(self.tmp.name)
        self.exe = self.dir / "bin"
        self.exe.mkdir()
        (self.exe / "cay.exe").write_bytes(b"MZ")

    def names(self, **kw):
        path = portable_zip.write_zip("0.1.0", self.exe, self.dir / "out", **kw)
        with zipfile.ZipFile(path) as z:
            return path, z.namelist()

    def test_it_holds_the_app_the_fetch_script_the_notes_and_the_licences(self):
        path, names = self.names(with_stt=False)
        self.assertEqual(path.name, "cay-0.1.0-windows-x64-portable.zip")
        self.assertEqual(
            sorted(n.split("/", 1)[1] for n in names),
            sorted(["cay.exe", "fetch-models.cmd", "WHAT-TO-TRY.txt", "LICENSE", "THIRD_PARTY_NOTICES.md"]),
        )

    def test_everything_sits_in_one_folder(self):
        _, names = self.names(with_stt=False)
        self.assertEqual({n.split("/")[0] for n in names}, {"cay-0.1.0-windows-x64-portable"})

    def test_the_extension_and_the_models_stay_out(self):
        _, names = self.names(with_stt=False)
        for n in names:
            self.assertNotIn("extension", n)
            self.assertFalse(n.endswith((".gguf", ".crx")), n)

    def test_the_speech_worker_goes_in_only_when_asked(self):
        _, names = self.names(with_stt=False)
        self.assertFalse(any(n.endswith("cay-stt.exe") for n in names))
        (self.exe / "cay-stt.exe").write_bytes(b"MZ")
        _, names = self.names(with_stt=True)
        self.assertTrue(any(n.endswith("cay-stt.exe") for n in names))

    def test_a_missing_binary_stops_it_with_no_zip(self):
        (self.exe / "cay.exe").unlink()
        with self.assertRaises(FileNotFoundError):
            portable_zip.write_zip("0.1.0", self.exe, self.dir / "out", with_stt=False)
        self.assertFalse((self.dir / "out").exists())

    def test_the_notes_name_the_setup_and_the_limits(self):
        notes = (portable_zip.EXTRAS / "WHAT-TO-TRY.txt").read_text(encoding="utf8")
        for needed in ["fetch-models.cmd", "Ctrl+Alt+Space", "open notepad", "Ctrl+Alt+Shift+Backspace"]:
            self.assertIn(needed, notes)

    def test_the_script_fetches_through_the_app(self):
        script = (portable_zip.EXTRAS / "fetch-models.cmd").read_text(encoding="utf8")
        self.assertIn("doctor --fetch-models", script)


if __name__ == "__main__":
    unittest.main()
