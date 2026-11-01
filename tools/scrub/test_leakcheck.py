import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from leakcheck import css_unescape, find_leaks, load_deny

SCRIPT = str(Path(__file__).with_name("leakcheck.py"))


def kinds(page, deny_text=""):
    return [leak.kind for leak in find_leaks(page, load_deny(deny_text))]


class CleanPageTest(unittest.TestCase):
    def test_synthetic_page_has_no_findings(self):
        page = """<!DOCTYPE html><html><head><meta charset="utf-8"><style>.a{z-index:2147483647}</style></head>
<body><div role="main" class="x1n2onr6" data-testid="chat-list"><span>Kavo Limu</span>
<a href="/kavo/0004821930">Sela</a><a href="mailto:kavo.limu@ribat.example">m</a><a href="tel:+00 04821 93017">t</a>
<img src="data:image/gif;base64,R0lGODlhAQABAAAAACH5BAEKAAEALAAAAAABAAEAAAICTAEAOw==" alt="Kavo">
<svg xmlns="http://www.w3.org/2000/svg" viewbox="0 0 24 24"><path d="M100 200 300 400 500 600Z"></path></svg>
</div></body></html>"""
        self.assertEqual(find_leaks(page, []), [])


class EmailTest(unittest.TestCase):
    def test_email_in_text(self):
        self.assertEqual(kinds("<p>write to asha.verma@mailbox.acme</p>"), ["email"])

    def test_email_in_attribute(self):
        self.assertEqual(kinds('<span data-jid="jane.doe@c.us"></span>'), ["email"])

    def test_reserved_domains_are_synthetic(self):
        page = "<p>a@kavo.example b@example.com c@x.test d@y.invalid e@sub.example.org</p>"
        self.assertEqual(kinds(page), [])


class PhoneTest(unittest.TestCase):
    def test_phone_formats(self):
        for number in ["+44 7700 900123", "07700900123", "+1 (202) 555-0143", "+४४ ७७०० ९००१२३"]:
            with self.subTest(number=number):
                self.assertEqual(kinds(f"<p>call {number} now</p>"), ["phone"])

    def test_long_digit_runs_count_as_phones(self):
        self.assertEqual(kinds('<div id="thread-340282366841710300949128"></div>'), ["phone"])

    def test_digits_joined_to_letters_count_as_phones(self):
        for page in ['<div id="user_919876543210"></div>', '<div class="c919876543210"></div>',
                     '<div id="row-919876543210abc"></div>']:
            with self.subTest(page=page):
                self.assertEqual(kinds(page), ["phone"])

    def test_phones_in_attribute_names(self):
        for page in ['<div data-chat-447700900123="" class="a"></div>', '<div _ngcontent-ng-c2711393557=""></div>']:
            with self.subTest(page=page):
                self.assertEqual(kinds(page), ["phone"])
        self.assertEqual(kinds('<div _ngcontent-ng-c0007113935=""></div>'), [])  # as scrub renames it

    def test_synthetic_phone_starts_with_000(self):
        self.assertEqual(kinds("<p>call +00 04821 93017 or 00048219301</p>"), [])

    def test_short_numbers_are_not_phones(self):
        self.assertEqual(kinds("<p>10:30, 01/11/2026, 3 unread, 1234567</p>"), [])

    def test_css_and_geometry_numbers_are_skipped(self):
        page = ('<style>.a{z-index:2147483647}</style><div style="z-index:2147483647">'
                '<svg viewbox="0 0 24 24"><path d="M100 200 300 400 500 600"></path><polygon points="10 20 30 40 50 60">'
                "</polygon></svg></div>")
        self.assertEqual(kinds(page), [])


class UrlTest(unittest.TestCase):
    def test_url_with_user_id(self):
        page = '<a href="https://www.chatsite.acme/direct/t/34028236684/">x</a>'
        self.assertIn("url", kinds(page))

    def test_url_with_hex_id_in_query(self):
        self.assertEqual(kinds('<a href="https://mail.acme/u/0?th=18c2f0a9b3d4e5f6">x</a>'), ["url"])

    def test_url_with_email(self):
        self.assertIn("url", kinds('<a href="https://drive.acme/share?u=asha@mailbox.acme">x</a>'))

    def test_urls_without_ids_and_reserved_hosts_pass(self):
        page = ('<svg xmlns="http://www.w3.org/2000/svg"></svg><a href="https://kavo.example/u/1234567">x</a>'
                '<a href="https://www.chatsite.acme/explore/">y</a>')
        self.assertEqual(kinds(page), [])


class DenyTest(unittest.TestCase):
    def test_case_insensitive(self):
        self.assertEqual(kinds("<p>Hi PRAKASH</p>", "Prakash\n"), ["deny"])

    def test_term_hidden_by_character_references(self):
        self.assertEqual(kinds("<p>&#80;rakash</p>", "prakash"), ["deny"])

    def test_term_in_class_comment_and_tag_name(self):
        for page in ['<div class="by-prakash"></div>', "<!-- prakash -->", "<prakash-card></prakash-card>"]:
            with self.subTest(page=page):
                self.assertEqual(kinds(page, "prakash"), ["deny"])

    def test_whitespace_and_width_variants(self):
        self.assertEqual(kinds("<p>Prakash  Kumar</p>", "prakash kumar"), ["deny"])
        self.assertEqual(kinds("<p>ＰＲＡＫＡＳＨ</p>", "prakash"), ["deny"])

    def test_term_in_raw_text_the_parser_drops(self):
        self.assertEqual(kinds("<p>a</p><style>.prakash{}", "prakash"), ["deny"])

    def test_report_names_the_deny_line_not_the_term(self):
        [leak] = find_leaks("<p>a</p>\n<p>prakash</p>", load_deny("# names\n\nprakash\n"))
        self.assertNotIn("prakash", str(leak).lower())
        self.assertIn("deny-list line 3", str(leak))
        self.assertEqual(leak.line, 2)

    def test_load_deny_skips_comments_and_blanks(self):
        self.assertEqual(load_deny("# x\n\n  Asha  Verma \n"), [(3, "asha verma")])


class ActiveContentTest(unittest.TestCase):
    def test_flags_scripts_handlers_frames_and_external_resources(self):
        pages = ["<script>1</script>", '<div onclick="x()"></div>', '<iframe src="data:,"></iframe>',
                 '<img src="https://cdn.acme/a.png">', '<a href="javascript:void(0)">x</a>',
                 "<style>.a{background:url(https://cdn.acme/a.png)}</style>", '<link rel="stylesheet" href="a.css">',
                 '<img srcset="a.png 2x">', "<style>@import 'a.css';</style>",
                 "<style>.a{background:image-set('//cdn.acme/a.png' 1x)}</style>",
                 r'<div style="background:u\72l(https://cdn.acme/a.png)"></div>']
        for page in pages:
            with self.subTest(page=page):
                self.assertEqual(kinds(page), ["active"])

    def test_markup_in_a_style_inside_svg_or_math(self):
        for page in ["<svg><style>.a{}<img src=x onerror=alert(1)></style></svg>",
                     "<svg><style>.b{}<script>alert(2)</script></style></svg>",
                     "<math><style><img src=x onerror=alert(3)></style></math>",
                     "<svg><style>.a{background:u&#114;l(&#104;ttps:&#47;&#47;cdn.acme/a.png)}</style></svg>"]:
            with self.subTest(page=page):
                self.assertEqual(kinds(page), ["active"])
        self.assertEqual(kinds('<svg><style>[data-u="asha&#64;mailbox.acme"]{}</style></svg>'), ["email"])
        for page in ["<svg><style>.a&gt;.b{}&lt;img&gt;</style></svg>",
                     "<style>@media (width < 600px){.a>.b{}}</style>", "<svg/><style>.a<.b{}</style>",
                     "<svg></svg><style>.a<.b{}</style>"]:
            with self.subTest(page=page):
                self.assertEqual(kinds(page), [])

    def test_a_tag_in_any_style_whatever_the_parser_thinks_encloses_it(self):
        # After a stray </math> or </svg> the browser is still inside svg or math; character references are read
        # as inside svg.
        for page in ["<svg></math><style><IMG src=x onerror=alert(1)></style></svg>",
                     "<math></svg><style><script>alert(2)</script></style></math>",
                     "<style>.a{}</stylex><img src=x onerror=alert(3)></style>",
                     "<svg></math><style>.a{background:u&#114;l(&#104;ttps:&#47;&#47;cdn.acme/a.png)}</style></svg>"]:
            with self.subTest(page=page):
                self.assertEqual(kinds(page), ["active"])
        self.assertEqual(kinds('<svg></math><style>[data-u="asha&#64;mailbox.acme"]{}</style></svg>'), ["email"])
        self.assertEqual(kinds("<style>@media (400px <= width<600px){.a::after{content:'<'}}</style>"), [])

    def test_a_style_ends_where_the_browser_ends_it(self):
        # On every Python, whichever way its html.parser reads these end tags.
        for end in ["</style x>", "</style/>", "</style\n>", "</STYLE\tx='>'>", '</style x=">">']:
            with self.subTest(end=end):
                page = f"<style>.a{{}}{end}<img src=x onerror=alert(1)><style>.c{{}}</style>"
                self.assertEqual(kinds(page), ["active", "active"])  # the src and the handler
                self.assertEqual(kinds(f"<style>.a{{}}{end}.b{{}}</style>"), [])  # text, as in the browser
                self.assertEqual(kinds(f"<style>.a{{}}{end}<p>asha@mailbox.acme</p>"), ["email"])

    def test_what_the_end_tag_of_a_style_holds_is_checked(self):
        self.assertEqual(kinds("<style>.a{}</style x=asha@mailbox.acme><p>t</p>"), ["email"])
        self.assertEqual(kinds("<style>.a{}</style/asha@mailbox.acme"), ["email"])
        self.assertEqual(kinds("<style>.a{}</STYLE x=asha@mailbox.acme><p>t</p>"), ["email"])
        self.assertEqual(kinds("<style>.a{}</style x='-->asha@mailbox.acme>'><p>t</p>"), ["email"])
        self.assertEqual(kinds("<style>.a{}</style x=Prakash>", "prakash"), ["deny"])
        leaks = find_leaks("<style>.a{}</style\nx=asha@mailbox.acme>\n<p>asha2@mailbox.acme</p>", [])
        self.assertEqual([(leak.line, leak.where) for leak in leaks], [(2, "processing instruction"), (3, "text")])

    def test_css_escapes_are_decoded_before_anything_is_matched(self):
        for page in [r"<style>.a{background:\75 rl(https:\2f\2f cdn.acme/a.png)}</style>",
                     r'<style>.a{background-image:image-set("https:\2f\2f cdn.acme/a.png" 1x)}</style>',
                     r'<style>@\69mport "https:\2f\2f cdn.acme/a.css";</style>',
                     r'<div style="background:\75 rl(a.png)"></div>',
                     r"<svg><style>.a{background:\&#55;5 rl(a.png)}</style></svg>",  # the reference is read first
                     '<style>.a{background-image:image-set("/\\\n/cdn.acme/a.png" 1x)}</style>',  # a string goes on
                     '<div style="background-image:image-set(\'/\\&#13;&#10;/cdn.acme/a.png\' 1x)"></div>']:
            with self.subTest(page=page):
                self.assertEqual(kinds(page), ["active"])
        self.assertEqual(kinds(r'<style>[data-u="asha\40 mailbox.acme"]{}</style>'), ["email"])
        self.assertEqual(kinds(r'<div style="--u:asha\40 mailbox.acme"></div>'), ["email"])
        self.assertEqual(kinds(r"<style>.md\:flex{display:flex}.a::after{content:'\e900'}.b{x:\\75 rl(a.png)}</style>"),
                         [])

    def test_css_unescape_follows_css_syntax(self):
        # \ and 1 to 6 hex digits with one optional whitespace, or \ and any other character but a newline;
        # zero, surrogates and code points past U+10FFFF become U+FFFD; a decoded backslash stays escaped; \ and a
        # newline, which go on with a string, are dropped.
        self.assertEqual(css_unescape("\\75 rl(\\2f\\2F h\\0 x\\D800 y\\110000 z\\10ffffA"
                                      "\\41\r\nB\\31  2\\5c\\\\\\\"\\\n!/\\\r\n/\\\f/\\\\\n"),
                         "url(//h\ufffdx\ufffdy\ufffdz\U0010ffffAAB1 2\\\\\\\\\"!///\\\\\n")

    def test_a_self_closing_style_opens_a_style(self):
        # The HTML parser ignores the / in <style/>, so what follows is CSS up to </style>, tags and all.
        for page in ["<style/>.a{background:url(https://cdn.acme/a.png)}</style>",
                     "<style/><b></b>.a{background:url(https://cdn.acme/a.png)}</style>"]:
            with self.subTest(page=page):
                self.assertEqual(kinds(page), ["active"])
        self.assertEqual(kinds("<style/>.a{z-index:2147483647}</style><p>call 07700900123</p>"), ["phone"])
        # Python's parser drops a style still open at the end of the page; the browser reads it to the end.
        for page in ["<style>.a{background:url(https://cdn.acme/a.png)}", "<svg><style/></svg><p>call 07700900123</p>"]:
            with self.subTest(page=page):
                self.assertEqual(kinds(page), ["active"])


class CliTest(unittest.TestCase):
    def run_cli(self, page, deny=None):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp, "page.html")
            path.write_text(page, encoding="utf-8")
            args = [sys.executable, SCRIPT, str(path)]
            if deny is not None:
                Path(tmp, "deny.txt").write_text(deny, encoding="utf-8")
                args += ["--deny", str(Path(tmp, "deny.txt"))]
            return subprocess.run(args, capture_output=True, encoding="utf-8")

    def test_exit_codes(self):
        self.assertEqual(self.run_cli("<p>Kavo</p>").returncode, 0)
        result = self.run_cli("<p>Prakash</p>", deny="prakash\n")
        self.assertEqual(result.returncode, 1)
        self.assertNotIn("prakash", (result.stdout + result.stderr).lower())


if __name__ == "__main__":
    unittest.main()
