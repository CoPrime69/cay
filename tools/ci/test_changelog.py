import subprocess
import tempfile
import unittest
from pathlib import Path

from changelog import base_version, check

LOG = """# Changelog

## [Unreleased]

## [0.4.0] - 2027-01-12

### Added

- Something.
"""


def git(root, *args):
    """Run git in `root` with a throwaway identity and no signing; return its stripped stdout."""
    cmd = ["git", "-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", *args]
    return subprocess.run(cmd, cwd=root, check=True, capture_output=True, text=True).stdout.strip()


class ChangelogTest(unittest.TestCase):
    def test_unchanged_version_needs_no_heading(self):
        self.assertEqual(check("0.3.0", "0.3.0", "# Changelog\n"), [])

    def test_changed_version_with_heading_passes(self):
        self.assertEqual(check("0.3.0", "0.4.0", LOG), [])

    def test_changed_version_without_heading_fails(self):
        self.assertEqual(
            check("0.4.0", "0.5.0", LOG),
            ["VERSION changed to 0.5.0 but CHANGELOG.md has no '## [0.5.0] - YYYY-MM-DD' heading"],
        )

    def test_heading_without_date_fails(self):
        log = "## [0.4.0]\n"
        self.assertEqual(len(check("0.3.0", "0.4.0", log)), 1)

    def test_impossible_date_fails(self):
        log = "## [0.4.0] - 2027-02-30\n"
        self.assertEqual(
            check("0.3.0", "0.4.0", log),
            ["CHANGELOG.md heading for 0.4.0 has an invalid date: 2027-02-30"],
        )

    def test_version_is_matched_literally(self):
        log = "## [0x4x0] - 2027-01-12\n"
        self.assertEqual(len(check("0.3.0", "0.4.0", log)), 1)

    def test_base_without_version_file_is_not_a_release(self):
        # The scaffold introduces VERSION (0.0.0); there is no earlier version to release from.
        self.assertEqual(check(None, "0.0.0", "# Changelog\n"), [])


class BaseVersionTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.repo = tmp.name
        git(self.repo, "init", "-q")
        git(self.repo, "commit", "-q", "--allow-empty", "-m", "empty")
        self.without_version = git(self.repo, "rev-parse", "HEAD")
        Path(self.repo, "VERSION").write_text("0.3.0\n", encoding="utf-8")
        git(self.repo, "add", "VERSION")
        git(self.repo, "commit", "-q", "-m", "version")
        self.with_version = git(self.repo, "rev-parse", "HEAD")

    def test_reads_version_at_base(self):
        self.assertEqual(base_version(self.with_version, self.repo), "0.3.0")

    def test_base_without_version_file_is_none(self):
        self.assertIsNone(base_version(self.without_version, self.repo))

    def test_unknown_or_empty_base_fails_instead_of_passing(self):
        for base in ["0" * 40, ""]:
            with self.assertRaises(subprocess.CalledProcessError, msg=base):
                base_version(base, self.repo)


if __name__ == "__main__":
    unittest.main()
