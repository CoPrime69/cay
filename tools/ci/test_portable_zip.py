import re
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
        self.bin = self.dir / "bin"
        self.bin.mkdir()
        for name in [*portable_zip.PROGRAMS, *portable_zip.RUNTIME, "licences.txt"]:
            (self.bin / name).write_bytes(b"MZ")

    def write(self):
        return portable_zip.write_zip("0.1.0", self.bin, self.bin, self.bin / "licences.txt", self.dir / "out")

    def test_it_holds_both_programs_the_runtime_the_notes_and_the_licences_in_one_folder(self):
        path = self.write()
        self.assertEqual(path.name, "cay-0.1.0-windows-x64-portable.zip")
        with zipfile.ZipFile(path) as z:
            names = [n.split("/", 1) for n in z.namelist()]
        self.assertEqual({folder for folder, _ in names}, {"cay-0.1.0-windows-x64-portable"})
        self.assertEqual(
            sorted(n for _, n in names),
            sorted(["cay.exe", "cay-stt.exe", "msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll",
                    "WHAT-TO-TRY.txt", "LICENSE", "THIRD_PARTY_NOTICES.md", "THIRD_PARTY_LICENCES.txt", "OFL.txt"]),
        )

    def test_a_missing_file_stops_it_with_no_zip(self):
        for name in ["cay-stt.exe", "msvcp140.dll"]:
            (self.bin / name).unlink()
            with self.assertRaises(FileNotFoundError):
                self.write()
            self.assertFalse((self.dir / "out").exists())

    def test_cay_looks_for_the_same_runtime(self):
        doctor = (portable_zip.ROOT / "crates/cay-app/src/doctor.rs").read_text(encoding="utf8")
        names = re.search(r"const RUNTIME: \[&str; \d\] = \[(.*?)\];", doctor, re.DOTALL)[1]
        self.assertEqual(re.findall(r'"(.*?)"', names), portable_zip.RUNTIME)

    def test_the_notes_name_the_hotkeys(self):
        notes = (portable_zip.EXTRAS / "WHAT-TO-TRY.txt").read_text(encoding="utf8")
        for needed in ["Ctrl+Space", "Ctrl+Alt+Shift+Backspace"]:
            self.assertIn(needed, notes)


if __name__ == "__main__":
    unittest.main()
