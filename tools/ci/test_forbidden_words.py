import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from forbidden_words import BANNED_FILE, banned_hash, changelog_sections, find, has_banned, load_terms
from test_changelog import git

SCRIPT = str(Path(__file__).with_name("forbidden_words.py"))

LOG = """# Changelog

Intro mentions Globex, outside any checked section.

## [Unreleased]

- Faster router.

## [0.4.0] - 2027-01-12

- Added a thing.

## [0.3.0] - 2026-12-01

- Old entry mentioning acme.
"""


class LoadTermsTest(unittest.TestCase):
    def test_skips_comments_and_blank_lines(self):
        text = "# header\n\nAcme\n  made with  \n"
        self.assertEqual(load_terms(text), ["acme", "made with"])


class FindTest(unittest.TestCase):
    def test_case_insensitive_whole_word(self):
        self.assertEqual(find(["acme"], "Fix by ACME."), ["acme"])

    def test_part_of_a_longer_word_does_not_match(self):
        self.assertEqual(find(["acme"], "acmes and preacme"), [])

    def test_phrase_matches_across_whitespace(self):
        self.assertEqual(find(["generated with"], "Generated\n  with care"), ["generated with"])

    def test_hyphenated_term(self):
        self.assertEqual(find(["co-authored-by"], "Co-Authored-By: x"), ["co-authored-by"])

    def test_email_term(self):
        self.assertEqual(find(["me@example.com"], "mail me@example.com."), ["me@example.com"])

    def test_clean_text(self):
        self.assertEqual(find(["acme", "globex"], "release: 0.4.0"), [])

    def test_identifiers_file_names_and_domains_do_not_match(self):
        # Skill ids, file names and the sites skills drive are names, not attribution.
        for text in ["Add acme_web.compose", "acme_code.open", "Update ACME.md", "the acme.ai adapter"]:
            self.assertEqual(find(["acme"], text), [], text)

    def test_prose_name_still_matches(self):
        for text in ["Written by Acme.", "start Acme Code there", "acme-code"]:
            self.assertEqual(find(["acme"], text), ["acme"], text)

    def test_attribution_lines_still_match(self):
        # The `.` rule must not let a trailer or footer through: its domains are skipped, its words are not.
        terms = ["acme", "co-authored-by", "generated with"]
        trailer = "Co-Authored-By: Acme Bot <noreply@acme.com>"
        footer = "Generated with [Acme Code](https://acme.com/acme-code)"
        self.assertEqual(find(terms, trailer), ["acme", "co-authored-by"])
        self.assertEqual(find(terms, footer), ["acme", "generated with"])


class BannedTest(unittest.TestCase):
    BANNED = {banned_hash("acmecorp")}

    def test_any_case_inside_identifiers_and_domains(self):
        for text in ["ACMECORP", "see acmecorp.nl", "fn acmecorp_view()", "acmecorp-island", "path/acmecorp/x.rs"]:
            self.assertTrue(has_banned(self.BANNED, text), text)

    def test_split_in_two_words(self):
        for text in ["acme corp", "acme-corp", "Acme_Corp", "acme\ncorp"]:
            self.assertTrue(has_banned(self.BANNED, text), text)

    def test_a_longer_word_and_clean_text_pass(self):
        for text in ["acmecorporation", "preacmecorp", "acme", "release: 0.4.0", ""]:
            self.assertFalse(has_banned(self.BANNED, text), text)

    def test_the_committed_list_holds_only_hashes(self):
        lines = BANNED_FILE.read_text(encoding="utf-8").split()
        self.assertTrue(lines)
        for line in lines:
            self.assertRegex(line, r"^[0-9a-f]{64}$")


class MainTest(unittest.TestCase):
    def run_script(self, title="", words="acme\n", body="", messages=("Add a thing",), base_message="Base",
                   changelog="## [Unreleased]\n", base=None, added=None):
        """Run the script in a temp repo whose range base..HEAD holds one commit per message."""
        with tempfile.TemporaryDirectory() as root:
            Path(root, "VERSION").write_text("0.0.0\n", encoding="utf-8")
            Path(root, "CHANGELOG.md").write_text(changelog, encoding="utf-8")
            git(root, "init", "-q")
            git(root, "commit", "-q", "--allow-empty", "-m", base_message)
            base_sha = git(root, "rev-parse", "HEAD") if base is None else base
            for message in messages:
                git(root, "commit", "-q", "--allow-empty", "-m", message)
            for name, text in (added or {}).items():
                Path(root, name).parent.mkdir(parents=True, exist_ok=True)
                Path(root, name).write_text(text, encoding="utf-8")
            if added:
                git(root, "add", "-A")
                git(root, "commit", "-q", "-m", "Add files")
            banned = Path(root, ".git", "banned.sha256")
            banned.write_text(banned_hash("zorblatt") + "\n", encoding="utf-8")
            env = {**os.environ, "PR_TITLE": title, "PR_BODY": body, "FORBIDDEN_WORDS": words,
                   "BANNED_FILE": str(banned)}
            return subprocess.run(
                [sys.executable, SCRIPT, base_sha, "HEAD"], cwd=root, env=env, capture_output=True, text=True
            )

    def test_banned_word_fails_wherever_it_appears_without_being_printed(self):
        cases = [dict(title="Add Zorblatt island"), dict(body="like zorblatt.nl"), dict(messages=("Copy zorb latt",)),
                 dict(added={"src/a.rs": "// from zorblatt\n"}), dict(added={"docs/zorblatt_notes.md": "clean\n"})]
        for case in cases:
            out = self.run_script(**case)
            self.assertEqual(out.returncode, 1, case)
            self.assertIn("banned word", out.stdout, case)
            self.assertNotIn("zorblatt", out.stdout.lower(), case)

    def test_clean_files_pass(self):
        out = self.run_script(added={"src/a.rs": "clean\n"})
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)


if __name__ == "__main__":
    unittest.main()

    def test_clean_run_passes_without_a_warning(self):
        out = self.run_script()
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertNotIn("::warning::", out.stdout)

    def test_word_in_the_title_fails_without_printing_the_term(self):
        out = self.run_script(title="ping secret-name", words="secret-name\n")
        self.assertEqual(out.returncode, 1)
        self.assertIn("::error::PR title contains a term from the FORBIDDEN_WORDS secret", out.stdout)
        self.assertNotIn("secret-name", out.stdout)

    def test_word_in_the_unreleased_section_fails(self):
        out = self.run_script(changelog="## [Unreleased]\n\n- Acme support.\n")
        self.assertEqual(out.returncode, 1)
        self.assertIn("::error::CHANGELOG.md contains", out.stdout)

    def test_unset_secret_warns_and_skips_the_word_list(self):
        out = self.run_script(title="Acme", words="")
        self.assertEqual(out.returncode, 0, out.stdout)
        self.assertIn("::warning::FORBIDDEN_WORDS is empty", out.stdout)

    def test_unset_secret_still_checks_attribution(self):
        out = self.run_script(words="", body="Generated with a tool")
        self.assertEqual(out.returncode, 1)

    def test_attribution_in_a_commit_message_fails(self):
        out = self.run_script(messages=("Add a thing", "Fix it\n\nCo-authored-by: Someone <a@example.com>"))
        self.assertEqual(out.returncode, 1)
        self.assertIn("contains 'co-authored-by'", out.stdout)
        self.assertEqual(out.stdout.count("::error::commit "), 1)

    def test_attribution_in_the_pr_body_fails(self):
        out = self.run_script(body="## What\n\nGENERATED   WITH a tool")
        self.assertEqual(out.returncode, 1)
        self.assertIn("::error::PR body contains 'generated with'", out.stdout)

    def test_commits_and_body_are_checked_for_the_two_patterns_only(self):
        # The word list covers the title and the changelog; commits and the body may name a tool in prose.
        out = self.run_script(messages=("Update the Acme adapter",), body="Acme")
        self.assertEqual(out.returncode, 0, out.stdout)

    def test_commits_outside_the_range_are_not_checked(self):
        out = self.run_script(base_message="Old\n\nCo-authored-by: Someone <a@example.com>")
        self.assertEqual(out.returncode, 0, out.stdout)

    def test_unknown_or_empty_base_fails_instead_of_passing(self):
        for base in ["0" * 40, ""]:
            out = self.run_script(base=base)
            self.assertNotEqual(out.returncode, 0, base)


class ChangelogSectionsTest(unittest.TestCase):
    def test_unreleased_and_current_version_only(self):
        text = changelog_sections(LOG, "0.4.0")
        self.assertIn("Faster router", text)
        self.assertIn("Added a thing", text)
        self.assertNotIn("Old entry", text)
        self.assertNotIn("Globex", text)

    def test_version_without_section(self):
        text = changelog_sections(LOG, "0.9.0")
        self.assertIn("Faster router", text)
        self.assertNotIn("Added a thing", text)
