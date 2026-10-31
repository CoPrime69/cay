import unittest

from versioncheck import check

CARGO = '[workspace]\nmembers = []\n\n[workspace.package]\nversion = "0.3.0"\n'


class VersioncheckTest(unittest.TestCase):
    def test_equal_versions_pass(self):
        self.assertEqual(check("0.3.0\n", CARGO), [])

    def test_mismatch_fails(self):
        self.assertEqual(
            check("0.4.0\n", CARGO),
            ["VERSION is 0.4.0 but [workspace.package] version is 0.3.0"],
        )

    def test_missing_workspace_version_fails(self):
        self.assertEqual(
            check("0.3.0", "[workspace]\nmembers = []\n"),
            ["Cargo.toml has no [workspace.package] version"],
        )


if __name__ == "__main__":
    unittest.main()
