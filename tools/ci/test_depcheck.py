import unittest

from depcheck import violations


def package(name, *deps):
    return {
        "id": f"path+file:///repo/{name}#0.0.0",
        "name": name,
        "dependencies": [{"name": d, "kind": None} for d in deps],
    }


def metadata(*packages, members=None):
    ids = [p["id"] for p in packages] if members is None else members
    return {"packages": list(packages), "workspace_members": ids}


class DepcheckTest(unittest.TestCase):
    def test_platform_windows_may_depend_on_windows(self):
        meta = metadata(package("cay-platform-windows", "windows", "windows-sys"))
        self.assertEqual(violations(meta), [])

    def test_other_crate_on_windows_is_flagged(self):
        meta = metadata(package("cay-core", "windows"))
        self.assertEqual(violations(meta), ["cay-core depends directly on windows"])

    def test_other_crate_on_windows_sys_is_flagged(self):
        meta = metadata(package("cay-app", "serde", "windows-sys"))
        self.assertEqual(violations(meta), ["cay-app depends directly on windows-sys"])

    def test_dev_dependency_counts(self):
        pkg = package("cay-core")
        pkg["dependencies"] = [{"name": "windows", "kind": "dev"}]
        self.assertEqual(
            violations(metadata(pkg)), ["cay-core depends directly on windows (dev)"]
        )

    def test_non_member_packages_are_ignored(self):
        meta = metadata(package("some-dep", "windows-sys"), members=[])
        self.assertEqual(violations(meta), [])

    def test_similar_names_are_not_flagged(self):
        meta = metadata(package("cay-core", "windows-core", "windows-targets"))
        self.assertEqual(violations(meta), [])


if __name__ == "__main__":
    unittest.main()
