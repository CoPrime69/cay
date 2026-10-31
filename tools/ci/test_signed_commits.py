import unittest

from signed_commits import fetch_commits, unverified


def commit(sha, verified, reason="valid"):
    return {"sha": sha, "commit": {"verification": {"verified": verified, "reason": reason}}}


class SignedCommitsTest(unittest.TestCase):
    def test_all_verified_passes(self):
        self.assertEqual(unverified([commit("a" * 40, True), commit("b" * 40, True)]), [])

    def test_unverified_commit_is_reported_with_reason(self):
        commits = [commit("a" * 40, True), commit("b" * 40, False, "unsigned")]
        self.assertEqual(unverified(commits), ["bbbbbbb (unsigned)"])

    def test_missing_verification_counts_as_unverified(self):
        self.assertEqual(unverified([{"sha": "c" * 40, "commit": {}}]), ["ccccccc (no verification data)"])

    def test_fetch_follows_pages_until_a_short_page(self):
        pages = {1: [commit(str(i), True) for i in range(100)], 2: [commit("x", True)]}
        urls = []

        def get_json(url):
            urls.append(url)
            page = int(url.rsplit("page=", 1)[1])
            return {"commits": pages.get(page, [])}

        got = fetch_commits("o/r", "base1", "head2", get_json)
        self.assertEqual(len(got), 101)
        self.assertEqual(len(urls), 2)
        self.assertIn("/repos/o/r/compare/base1...head2?per_page=100&page=1", urls[0])


if __name__ == "__main__":
    unittest.main()
