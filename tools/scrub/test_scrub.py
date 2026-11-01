import contextlib
import io
import random
import re
import tempfile
import unicodedata
import unittest
from html.parser import HTMLParser
from pathlib import Path

from leakcheck import find_leaks, load_deny
from scrub import PLACEHOLDER_IMAGE, load_keep, main, scrub

# Every name, number and address below is invented. Phone numbers are from the UK range reserved for drama
# (07700 900000-900999); the mail domains are not real.
PAGE = """<!DOCTYPE html>
<html lang="en-IN"><head><meta charset="utf-8"><title>Asha Verma - Chats</title>
<link rel="stylesheet" href="https://static.cdn.acme/app.css">
<style>.avatar{background:url("https://pps.cdn.acme/v/123456789/photo.jpg")} @import url(x.css); .b>.c{color:red}</style>
<script>window.me = "asha.verma@mailbox.acme"; if (a < b) {}</script></head>
<body onload="boot()">
<!-- user 447700900123 -->
<div id="app" role="application" class="x1n2onr6 app">
 <header data-testid="conversation-header" class="_amid">
  <img src="https://pps.cdn.acme/v/t61/asha.jpg" srcset="a.jpg 2x" alt="Asha Verma" class="avatar" width="40">
  <span title="Asha Verma" dir="auto">Asha Verma</span>
  <span class="status">online</span>
 </header>
 <div role="listbox" aria-label="Chat list" tabindex="-1">
  <div role="option" aria-selected="true" data-id="false_447700900123@c.us_3EB0C767D26A1A4C2F" id="chat-447700900123">
   <span id="name-447700900123">Asha Verma</span><span aria-labelledby="name-447700900123">राहुल शर्मा</span>
  </div>
  <div role="option" aria-selected="false"><span>Ravi Menon</span><span>Asha &amp; Ravi</span></div>
 </div>
 <div class="message-in" data-pre-plain-text="[10:30, 01/11/2026] Asha Verma: ">
  <span class="selectable-text">Call me on +44 7700 900123 or mail asha.verma@mailbox.acme</span>
  <a href="https://wa.acme/447700900123?text=hello%20Asha#top" onclick="track()">wa link</a>
  <a href="mailto:asha.verma@mailbox.acme">mail</a><a href="tel:+447700900123">call</a>
  <a href="javascript:void(0)">x</a><a href="#name-447700900123">jump</a>
  <span email="ravi.menon@corp.acme" name="Ravi Menon">Send it</span>
 </div>
 <iframe src="https://ads.acme/frame"><p>inside frame</p></iframe>
 <noscript><p>enable javascript</p></noscript>
 <footer>
  <div contenteditable="true" role="textbox" aria-label="Type a message" data-tab="10" spellcheck="true"></div>
  <input type="text" placeholder="Search" value="Asha">
  <button aria-label="Send" data-testid="send" style="background-image:url(https://cdn.acme/s.png)">
   <span data-icon="send"></span>Send</button>
  <svg viewbox="0 0 24 24"><path d="M100 200 300 400 500 600Z"></path><use href="#icon-send"></use>
   <image href="https://cdn.acme/a.png"></image></svg>
 </footer>
</div></body></html>
"""
KEEP = frozenset({"Send", "Chat list", "Type a message", "online", "Search"})
DROPPED = {"script", "iframe", "noscript"}
VOID_DROPPED = {"link"}


class Tags(HTMLParser):
    """Start tags, attributes and text nodes of a page, outside dropped elements."""

    def __init__(self, page):
        super().__init__(convert_charrefs=True)
        self.tags, self.attrs, self.texts, self.skip = [], [], [], 0
        self.feed(page)
        self.close()

    def handle_starttag(self, tag, attrs):
        if tag in DROPPED:
            self.skip += 1
        if not self.skip and tag not in VOID_DROPPED:
            self.tags.append(tag)
            self.attrs.append(dict(attrs))

    def handle_endtag(self, tag):
        if tag in DROPPED:
            self.skip -= 1

    def handle_data(self, data):
        if not self.skip and data.strip() and self.lasttag not in ("style", "script"):
            self.texts.append(data)


def devanagari(text):
    return all(0x900 <= ord(c) <= 0x97F for c in text if not c.isspace())


class StructureTest(unittest.TestCase):
    def setUp(self):
        self.out = scrub(PAGE, KEEP)
        self.before, self.after = Tags(PAGE), Tags(self.out)

    def attr(self, tags, name, index=None):
        return [a[name] for a in tags.attrs if name in a]

    def test_tag_sequence_is_kept(self):
        self.assertEqual(self.before.tags, self.after.tags)
        self.assertTrue(self.out.startswith("<!DOCTYPE html>\n<html"))

    def test_roles_aria_state_testids_classes_and_layout_attributes_are_kept(self):
        for name in ["role", "aria-selected", "data-testid", "class", "tabindex", "dir", "lang", "contenteditable",
                     "spellcheck", "type", "data-icon", "data-tab", "viewbox", "d", "width"]:
            with self.subTest(attribute=name):
                self.assertEqual(self.attr(self.before, name), self.attr(self.after, name))

    def test_allow_listed_text_and_labels_are_kept(self):
        self.assertIn('aria-label="Send"', self.out)
        self.assertIn('aria-label="Chat list"', self.out)
        self.assertIn('placeholder="Search"', self.out)
        self.assertIn(">online<", self.out)
        self.assertRegex(self.out, r"</span>Send</button>")

    def test_allow_list_matches_whole_values_only(self):
        self.assertNotIn("Send it", self.out)

    def test_every_other_text_is_replaced_with_the_same_shape(self):
        pairs = list(zip(self.before.texts, self.after.texts, strict=True))
        for old, new in pairs:
            with self.subTest(text=old):
                if old.strip() in KEEP:
                    self.assertEqual(old, new)
                    continue
                self.assertNotEqual(old, new)
                self.assertEqual(len(old.split()), len(new.split()))
                if "@" not in old:
                    self.assertEqual([c.isspace() for c in old], [c.isspace() for c in new])

    def test_ids_and_references_stay_linked(self):
        ids = self.attr(self.after, "id")
        [ref] = self.attr(self.after, "aria-labelledby")
        self.assertIn(ref, ids)
        self.assertNotIn("447700900123", ref)
        self.assertIn(f'href="#{ref}"', self.out)
        self.assertIn('href="#icon-send"', self.out)
        self.assertIn('id="app"', self.out)


class RemovalTest(unittest.TestCase):
    def setUp(self):
        self.out = scrub(PAGE, KEEP)

    def test_scripts_handlers_frames_and_comments_are_gone(self):
        for needle in ["<script", "window.me", "onload", "onclick", "<iframe", "inside frame", "<noscript",
                       "enable javascript", "<!--", "<link", "javascript:"]:
            with self.subTest(needle=needle):
                self.assertNotIn(needle, self.out)

    def test_images_get_a_placeholder_and_no_external_url_survives(self):
        self.assertIn(f'<img src="{PLACEHOLDER_IMAGE}"', self.out)
        self.assertIn(f'<image href="{PLACEHOLDER_IMAGE}"', self.out)
        self.assertNotIn("srcset", self.out)
        self.assertNotIn("acme", self.out)
        self.assertNotIn("@import", self.out)
        self.assertIn(".avatar{background:none}", self.out)
        self.assertIn(".b>.c{color:red}", self.out)
        self.assertIn('style="background-image:none"', self.out)

    def test_a_comment_start_inside_a_css_string_is_not_a_comment(self):
        out = scrub('<style>.a::after{content:"/*"}.b{color:red}</style>')
        self.assertEqual(out, '<style>.a::after{content:"/*"}.b{color:red}</style>')

    def test_css_comments_and_external_urls_are_removed(self):
        out = scrub("<style>/* by kavo */.a{background:image-set('//cdn.acme/a.png' 1x)}"
                    r".b{background:u\72l(https://cdn.acme/b.png)}</style>"
                    '<div style="background:image-set(&quot;https://cdn.acme/c.png&quot; 1x)"></div>')
        for needle in ["kavo", "/*", "acme", "//"]:
            with self.subTest(needle=needle):
                self.assertNotIn(needle, out)
        self.assertEqual(find_leaks(out, []), [])

    def test_style_inside_svg_or_math_is_escaped_like_text(self):
        # There a <style> holds markup, not raw text: Chromium builds these img and script elements.
        for page in ["<svg><style>.a{}<img src=x onerror=alert(1)></style></svg>",
                     "<svg><style>.b{}<script>alert(2)</script></style></svg>",
                     "<math><style><img src=x onerror=alert(3)></style></math>"]:
            with self.subTest(page=page):
                out = scrub(page)
                self.assertNotIn("<img", out)
                self.assertNotIn("<script", out)
                self.assertEqual(find_leaks(out, []), [])
        out = scrub("<svg><style>.a>.b{fill:red}</style></svg><svg/><style>.a>.b{}</style>")
        self.assertEqual(out, "<svg><style>.a&gt;.b{fill:red}</style></svg><svg /><style>.a>.b{}</style>")
        # The browser decodes character references there, so they are decoded before the CSS is read.
        page = "<svg><style>.a&gt;.b{fill:red}</style></svg>"
        self.assertEqual(scrub(page), page)
        out = scrub('<svg><style>[data-u="asha&#64;mailbox.acme"]'
                    "{background:u&#114;l(&#104;ttps:&#47;&#47;cdn.acme/a.png)}</style></svg>")
        self.assertNotIn("acme", out)
        self.assertEqual(find_leaks(out, []), [])

    def test_no_tag_opens_in_a_style_whatever_the_parser_thinks_encloses_it(self):
        # After a stray </math> or </svg> the browser is still inside svg or math: a < that would open a tag becomes
        # the CSS escape \\3c.
        for page in ["<svg></math><style><IMG src=x onerror=alert(1)></style></svg>",
                     "<math></svg><style><script>alert(2)</script></style></math>",
                     "<style>.a{}</stylex><img src=x onerror=alert(3)></style>"]:
            with self.subTest(page=page):
                out = scrub(page)
                self.assertNotIn("<img", out.lower())
                self.assertNotIn("<script", out)
                self.assertEqual(find_leaks(out, []), [])
        # Character references there are left for the leak check, which reads them as inside svg and fails.
        out = scrub("<svg></math><style>.a{background:u&#114;l(&#104;ttps:&#47;&#47;cdn.acme/a.png)}</style></svg>")
        self.assertEqual([leak.kind for leak in find_leaks(out, [])], ["active"])
        out = scrub("<svg></math><style><!<img src=x onerror=alert(4)><?x><<!--img src=x onerror=alert(5)></style>")
        self.assertNotRegex(out.partition("<style>")[2].rpartition("</style>")[0], r"<[a-zA-Z/!?]")
        self.assertEqual(find_leaks(out, []), [])

    def test_a_style_ends_where_the_browser_ends_it(self):
        # On every Python, whichever way its html.parser reads these end tags. What follows is markup and text
        # like any other: handlers go, names are replaced, and the next style still applies.
        page = "<style>.a{{color:red}}{}<img src=x onerror=alert(3)><p>Prakash Sharma</p><style>.c{{}}</style>"
        start, results = f'<style>.a{{color:red}}</style><img src="{PLACEHOLDER_IMAGE}"><p>', set()
        for end in ["</style>", "</style x>", "</style/>", "</style\n>", "</STYLE\tx='>'>", '</style x=">">',
                    '</style x="--><script>alert(1)</script>">']:
            with self.subTest(end=end):
                out = scrub(page.format(end))
                results.add(out)
                self.assertTrue(out.startswith(start), out)
                self.assertTrue(out.endswith("</p><style>.c{}</style>"), out)
                self.assertNotIn("Prakash", out)
                self.assertEqual(find_leaks(out, []), [])
        self.assertEqual(len(results), 1, results)
        self.assertEqual(scrub("<!-- </style x> --><p></p>"), "<p></p>")  # a comment around one stays whole

    def test_text_after_the_end_of_a_style_is_text(self):
        page = "<style>.a::after{content:'<b>'}</style x>@media (width < 600px){.a>.b{}}</style>"
        out = scrub(page)
        self.assertTrue(out.startswith("<style>.a::after{content:'\\3c b>'}</style>@"), out)
        self.assertNotIn("media", out)
        self.assertIn(" &lt; ", out)
        self.assertEqual(find_leaks(out, []), [])

    def test_a_style_open_at_the_end_of_the_page_keeps_its_css(self):
        self.assertEqual(scrub("<style>.a{color:red}"), "<style>.a{color:red}")
        self.assertEqual(scrub("<style>.a{color:red}</style x"), "<style>.a{color:red}</style>")
        self.assertEqual(scrub("<style>.a{}<img src=x onerror=alert(1)>"), "<style>.a{}< img src=x onerror=alert(1)>")
        self.assertEqual(scrub("<script>alert(1)"), "")

    def test_a_media_range_and_a_legacy_comment_in_a_style_still_apply(self):
        # Outside a CSS string the < gets a space after it, which keeps a range like `400px<width` valid, and
        # the <!-- that old pages wrap their CSS in becomes a space, which the CSS parser skips like <!--.
        page = "<style><!--\n@media (400px<width) and (width<calc(900px)){.a{}}\n--></style>"
        self.assertEqual(scrub(page), "<style> \n@media (400px< width) and (width< calc(900px)){.a{}}\n--></style>")

    def test_css_escapes_that_hide_a_resource_or_an_id_are_decoded(self):
        for page in [r"<style>.a{background:\75 rl(https:\2f\2f cdn.acme/u/34028236684/a.png)}</style>",
                     r'<style>.a{background-image:image-set("https:\2f\2f cdn.acme/u/34028236684/a.png" 1x)}</style>',
                     r'<style>@\69mport "https:\2f\2f cdn.acme/u/34028236684/a.css";.a{}</style>',
                     r'<div style="background:\75 rl(https:\2f\2f cdn.acme/u/34028236684/a.png)"></div>',
                     r"<svg><style>.a{fill:\75 rl(https:\2f\2f cdn.acme/u/34028236684/a.png)}</style></svg>",
                     '<style>.a{background-image:image-set("/\\\n/cdn.acme/u/34028236684/a.png" 1x)}</style>']:
            with self.subTest(page=page):
                out = scrub(page)
                self.assertNotIn("acme", out)
                self.assertNotIn("34028236684", out)
                self.assertEqual(find_leaks(out, []), [])
        # An id written with escapes, as CSS.escape writes one that starts with a digit, follows its element.
        out = scrub(r'<div id="123e4567-e89b-12d3-a456-426614174000"></div><style>#\31 23e4567-e89b-12d3-a456-'
                    r"426614174000{color:red}</style>")
        stand_in = Tags(out).attrs[0]["id"]
        self.assertIn(f"<style>#{stand_in}{{color:red}}</style>", out)
        # A decoded backslash stays escaped, so the browser does not decode the result a second time.
        out = scrub(r"<style>.a{background:\75 rl(a.png)}.b{x:\5c 75 rl(b.png)}</style>")
        self.assertEqual(find_leaks(out, []), [])
        self.assertIn(r".b{x:\\75 rl(b.png)}", out)

    def test_css_escapes_that_hide_nothing_are_kept(self):
        # Decoding them would break the rule: `.md:flex` selects nothing.
        page = r"<style>.md\:flex{display:flex}.w-1\/2{width:50%}.\32xl\:p-4{}.i::before{content:'\e900'}</style>"
        self.assertEqual(scrub(page), page)
        page = page.replace("{}", "{background:url(a.png)}")
        self.assertEqual(scrub(page), page.replace("url(a.png)", "none"))

    def test_css_in_a_cdata_section_of_an_svg_style_still_applies(self):
        # Inside svg the browser reads <![CDATA[ ... ]]> as text, without decoding character references in it.
        out = scrub("<svg><style><![CDATA[ .st0>.a{fill:red} .b::after{content:'&lt;'} ]]></style></svg>")
        self.assertEqual(out, "<svg><style> .st0&gt;.a{fill:red} .b::after{content:'&amp;lt;'} </style></svg>")
        self.assertEqual(scrub("<svg><style><![CDATA[ .a>.b{fill:red} </style></svg>"),  # read to the end
                         "<svg><style> .a&gt;.b{fill:red} </style></svg>")
        out = scrub("<svg><style><![CDATA[ <img src=x onerror=alert(1)> ]]>&lt;img src=x onerror=alert(2)&gt;"
                    "</style></svg>")
        self.assertNotRegex(out, r"<(?!/?s(?:vg|tyle)>)")
        self.assertEqual(find_leaks(out, []), [])

    def test_nested_dropped_elements_are_dropped_whole(self):
        out = scrub("<noscript><noscript>a</noscript>Kavo</noscript><p>Send</p>", KEEP)
        self.assertEqual(out, "<p>Send</p>")

    def test_links_are_rewritten(self):
        hrefs = [a["href"] for a in Tags(self.out).attrs if "href" in a]
        wa, mail, tel, js = hrefs[:4]
        self.assertRegex(wa, r"^/000\d{9}\?[a-z]{4}=[a-z]{5}%20[A-Z][a-z]{3}#[a-z]{3}$")
        self.assertRegex(mail, r"^mailto:[a-z]{4}\.[a-z]{5}@[a-z]+\.example$")
        self.assertRegex(tel, r"^tel:\+000\d{9}$")
        self.assertEqual(js, "#")

    def test_page_passes_the_leak_check(self):
        deny = load_deny("Asha\nVerma\nRavi\nMenon\nराहुल\n447700900123\nmailbox.acme\n")
        self.assertEqual(find_leaks(self.out, deny), [])


class ConsistencyTest(unittest.TestCase):
    def test_output_is_deterministic(self):
        self.assertEqual(scrub(PAGE, KEEP), scrub(PAGE, KEEP))

    def test_a_name_maps_to_one_stand_in_everywhere(self):
        tags = Tags(scrub(PAGE, KEEP))
        name = tags.texts[1]
        self.assertEqual(tags.texts[3], name)
        self.assertEqual([a["alt"] for a in tags.attrs if "alt" in a], [name])
        self.assertIn(name, [a.get("title") for a in tags.attrs])
        first, last = name.split()
        self.assertTrue(tags.texts[0].startswith(f"{first} {last} - "))
        self.assertIn(f"{first} &amp; ", scrub(PAGE, KEEP))
        plain = [a["data-pre-plain-text"] for a in tags.attrs if "data-pre-plain-text" in a][0]
        self.assertTrue(plain.endswith(f" {first} {last}: "))
        self.assertEqual([a["value"] for a in tags.attrs if "value" in a], [first])

    def test_an_email_or_phone_maps_to_one_stand_in(self):
        out = scrub(PAGE, KEEP)
        mail = re.search(r'href="mailto:([^"]+)"', out).group(1)
        self.assertEqual(out.count(mail), 2)  # the link and the message text
        phones = {re.sub(r"\D", "", p) for p in re.findall(r"\+0[\d ]{9,}\d", out)}
        self.assertEqual(len(phones), 1)

    def test_different_words_get_different_stand_ins(self):
        out = scrub("<p>Asha</p><p>Ravi</p><p>Mira</p><p>Asha</p>")
        texts = Tags(out).texts
        self.assertEqual(len(set(texts)), 3)
        self.assertEqual(texts[0], texts[3])

    def test_devanagari_stays_devanagari(self):
        tags = Tags(scrub(PAGE, KEEP))
        [new] = [t for t in tags.texts if devanagari(t)]
        self.assertEqual(len(new), len("राहुल शर्मा"))
        self.assertNotEqual(new, "राहुल शर्मा")
        self.assertEqual(unicodedata.category(new[1]), unicodedata.category("राहुल"[1]))

    def test_no_short_word_keeps_its_original(self):
        letters = "abcdefghijklmnopqrstuvwxyz"
        words = [*letters, *letters.upper(), *(a + b for a, b in zip(letters, letters[1:]))]
        texts = Tags(scrub("".join(f"<p>{w}</p>" for w in words))).texts
        for old, new in zip(words, texts, strict=True):
            with self.subTest(word=old):
                self.assertNotEqual(old.casefold(), new.casefold())

    def test_latin_letter_case_and_digits_keep_their_class(self):
        new = Tags(scrub("<p>Ab1 cD2</p>")).texts[0]
        self.assertRegex(new, r"^[A-Z][a-z]\d [a-z][A-Z]\d$")


class AttributeTest(unittest.TestCase):
    def test_free_text_in_unknown_and_data_attributes_is_replaced(self):
        out = scrub('<span email="ravi.menon@corp.acme" name="Ravi Menon" data-x="Hello there" data-y="open"></span>')
        attrs = Tags(out).attrs[0]
        self.assertTrue(attrs["email"].endswith(".example"))
        self.assertNotIn("Ravi", attrs["name"])
        self.assertNotIn("Hello", attrs["data-x"])
        self.assertEqual(attrs["data-y"], "open")

    def test_lowercase_tokens_in_text_attributes_are_replaced(self):
        out = scrub('<img alt="kavo" title="limu"><input value="sela"><button aria-label="send"></button>')
        for word in ["kavo", "limu", "sela", "send"]:
            with self.subTest(word=word):
                self.assertNotIn(word, out)

    def test_a_word_replaced_in_text_is_replaced_in_kept_attributes(self):
        out = scrub('<span>@kavolimu</span><span>Ribat</span><p>send me the draft</p>'
                    '<div data-user="kavolimu" data-testid="UserAvatar-Container-kavolimu" class="row profile_Ribat"'
                    ' id="chat-ribat"></div><label for="chat-ribat">x</label><a href="#chat-ribat">j</a>'
                    '<div data-testid="send" class="draft-row" aria-selected="true"></div><p>true</p>',
                    frozenset({"Send"}))
        attrs = Tags(out).attrs
        self.assertNotIn("kavolimu", out)
        self.assertNotIn("ribat", out.lower())
        self.assertRegex(attrs[3]["data-testid"], r"^UserAvatar-Container-[a-z]{8}$")
        self.assertRegex(attrs[3]["class"], r"^row profile_[A-Z][a-z]{4}$")
        self.assertEqual(attrs[4]["for"], attrs[3]["id"])
        self.assertEqual(attrs[5]["href"], "#" + attrs[3]["id"])
        self.assertEqual(attrs[6]["data-testid"], "send")  # a word of the keep list stays
        self.assertEqual(attrs[6]["aria-selected"], "true")  # ARIA state stays
        self.assertNotIn("draft", out)  # a word of the message

    def test_a_word_shown_only_in_alt_or_title_is_replaced_in_kept_attributes(self):
        out = scrub('<img alt="Kavolimu" src="x.png"><span title="Ribatsel"></span>'
                    '<div data-user="kavolimu" class="u-ribatsel"></div>')
        self.assertNotIn("kavolimu", out.lower())
        self.assertNotIn("ribatsel", out.lower())

    def test_words_styled_by_inline_css_are_kept_in_kept_attributes(self):
        out = scrub('<style>.hidden{display:none}[data-state="open"]{color:red}#chat-ribat{}</style>'
                    '<p>hidden open ribat</p><div class="hidden" data-state="open" id="chat-ribat"></div>')
        tags = Tags(out)
        self.assertEqual(tags.attrs[-1], {"class": "hidden", "data-state": "open", "id": "chat-ribat"})
        self.assertNotIn("hidden", tags.texts[0])  # page text is still replaced
        self.assertNotIn("ribat", tags.texts[0])
        self.assertEqual([leak.where for leak in find_leaks(out, load_deny("ribat"))], ["<style>", "<div id>"])

    def test_ids_in_inline_css_selectors_and_attribute_names_follow_renamed_ids(self):
        out = scrub('<style>#u-447700900123>.a{color:red}@media (min-width:600px){:is(.m-0123456789abcdef0123){}}'
                    '[data-user="asha.verma@mailbox.acme"],.row[_ngcontent-ng-c2711393557]{content:"a>b"}</style>'
                    '<div id="u-447700900123" class="m-0123456789abcdef0123" data-user="asha.verma@mailbox.acme"'
                    ' _ngcontent-ng-c2711393557="">x</div>')
        attrs = Tags(out).attrs[1]
        angular = next(name for name in attrs if name.startswith("_ngcontent"))
        self.assertRegex(attrs["id"], r"^u-000\d{9}$")
        self.assertRegex(angular, r"^_ngcontent-ng-c000\d{7}$")
        self.assertIn(f'<style>#{attrs["id"]}>.a{{color:red}}@media (min-width:600px){{:is(.{attrs["class"]}){{}}}}'
                      f'[data-user="{attrs["data-user"]}"],.row[{angular}]{{content:"a>b"}}</style>', out)
        self.assertEqual(find_leaks(out, []), [])

    def test_hex_ids_in_attribute_names_follow_their_selector_whatever_the_case(self):
        out = scrub('<style>[data-v-0123456789ABCDEF0123]{}#m-0123456789ABCDEF0123{}</style>'
                    '<div data-v-0123456789ABCDEF0123="" id="m-0123456789ABCDEF0123">x</div>')
        attrs = Tags(out).attrs[1]
        name = next(name for name in attrs if name.startswith("data-v-"))
        self.assertRegex(name, r"^data-v-[a-f]{20}$")
        self.assertEqual(attrs["id"], "m-" + name[len("data-v-"):].upper())
        self.assertIn(f'<style>[data-v-{name[len("data-v-"):].upper()}]{{}}#{attrs["id"]}{{}}</style>', out)

    def test_svg_url_references_follow_renamed_ids(self):
        out = scrub('<svg><linearGradient id="g_123456789"></linearGradient><path fill="url(#g_123456789)"'
                    ' stroke="url(\'#g_123456789\')" clip-path="url(#g_123456789)" mask="url( #g_123456789 )"></path>'
                    '<rect fill="red" stroke="none"></rect></svg>')
        attrs = Tags(out).attrs
        new = attrs[1]["id"]
        self.assertRegex(new, r"^g_000\d{6}$")
        self.assertEqual(attrs[2], {"fill": f"url(#{new})", "stroke": f"url('#{new}')", "clip-path": f"url(#{new})",
                                    "mask": f"url( #{new} )"})
        self.assertEqual(attrs[3], {"fill": "red", "stroke": "none"})
        self.assertEqual(find_leaks(out, []), [])

    def test_digit_ids_joined_to_other_characters_are_replaced(self):
        out = scrub('<div id="user_919876543210" class="c919876543210 x" data-testid="12345678abcdef0123456789"'
                    ' data-row="row-919876543210abc"></div>')
        attrs = Tags(out).attrs[0]
        self.assertRegex(attrs["data-row"], r"^row-000\d{9}abc$")
        self.assertRegex(attrs["id"], r"^user_000\d{9}$")
        self.assertRegex(attrs["class"], r"^c000\d{9} x$")
        self.assertRegex(attrs["data-testid"], r"^[a-f]{24}$")
        self.assertEqual(find_leaks(out, []), [])

    def test_ids_inside_kept_attributes_are_replaced(self):
        out = scrub('<div class="row u-447700900123" data-testid="msg-3EB0C767D26A1A4C2F"></div>')
        attrs = Tags(out).attrs[0]
        self.assertRegex(attrs["class"], r"^row u-000\d{9}$")
        self.assertRegex(attrs["data-testid"], r"^msg-[0-9A-F]{18}$")
        self.assertNotIn("3EB0C767D26A1A4C2F", out)

    def test_meta_keeps_only_charset_and_viewport(self):
        out = scrub('<meta charset="windows-1252"><meta name="viewport" content="width=device-width">'
                    '<meta property="og:title" content="Asha Verma"><meta http-equiv="refresh" content="0;url=x">')
        self.assertEqual(out, '<meta charset="utf-8"><meta name="viewport" content="width=device-width">')


class KeepListTest(unittest.TestCase):
    def test_load_keep(self):
        self.assertEqual(load_keep("# ui words\n\n Send \nSearch or start a new chat\n"),
                         frozenset({"Send", "Search or start a new chat"}))


# Characters that appear in markup or in the fixed parts of stand-ins; personal strings are built without them so
# that a match can only mean copied content.
LATIN = "abcdefghijklmnopqrstuvwxyz"
DEVA_CONS = [chr(c) for c in range(0x915, 0x93A)]
DEVA_MATRA = [chr(c) for c in range(0x93E, 0x94D)]


def latin_word(rng):
    return "".join(rng.choice(LATIN) for _ in range(rng.randint(2, 9))).capitalize()


def deva_word(rng):
    return "".join(rng.choice(DEVA_CONS) + rng.choice(["", *DEVA_MATRA]) for _ in range(rng.randint(1, 4)))


def personal_set(rng):
    names = [f"{latin_word(rng)} {latin_word(rng)}" for _ in range(3)] + [deva_word(rng) + " " + deva_word(rng)]
    words = [rng.choice([latin_word, deva_word])(rng) for _ in range(rng.randint(3, 10))]
    message = " ".join(words)
    email = f"{latin_word(rng).lower()}.{latin_word(rng).lower()}@{latin_word(rng).lower()}.acme"
    phone = "+44 7700 9" + "".join(rng.choice("123456789") for _ in range(5))
    return names, message, email, phone


def page_for(names, message, email, phone):
    digits = re.sub(r"\D", "", phone)
    a, b, c, d = names
    handle, surname = a.split(" ")[0].lower(), c.split(" ")[-1].lower()  # as a site puts them in ids and data-*
    return f"""<!DOCTYPE html><html><head><title>{a}</title></head><body>
<div role="listbox" aria-label="Chat list"><div role="option" id="c-{digits}" data-id="{digits}@c.us">
<img alt="{a}" src="x.jpg"><span title="{a}">{a}</span><span>{b}</span><span>{d}</span></div>
<div role="option"><span>{c}</span><span aria-label="{a}, {message}">{message}</span></div></div>
<div class="msg" data-pre-plain-text="[10:30] {b}: " data-user="{handle}" id="u-{surname}">
<span>{message} {email} {phone}</span>
<a href="mailto:{email}">m</a><a href="tel:{phone}">t</a><a href="/u/{a}?q={b}&id={digits}">p</a>
<a href="#u-{surname}">j</a></div>
<input placeholder="{c}" value="{d}"><button aria-label="Send">Send</button></body></html>"""


def grams(text, n=4):
    folded = text.lower()
    return {folded[i:i + n] for i in range(len(folded) - n + 1)}


class NoCopiedContentProperty(unittest.TestCase):
    """For random personal content, no 4-character substring of a personal token survives in the fixture.

    Tokens are the words of names and messages, the email address and the phone number. Substrings spanning two
    words (`a Ve` in `Asha Verma`) are not checked: they identify no one, and on a real page they cannot all be
    avoided.
    """

    CASES = 300

    def test_no_personal_substring_survives(self):
        fixed = grams(page_for(["", "", "", ""], "", "", "") + PLACEHOLDER_IMAGE + "mailto:tel:.example%20Send")
        rng = random.Random(20261101)
        checked = 0
        while checked < self.CASES:
            seed = rng.getrandbits(32)
            names, message, email, phone = personal_set(random.Random(seed))
            tokens = [*" ".join(names).split(), *message.split(), email, phone]
            if any(grams(t) & fixed for t in tokens):
                continue
            checked += 1
            out = scrub(page_for(names, message, email, phone), KEEP)
            with self.subTest(seed=seed):
                leaked = set().union(*(grams(t) for t in tokens)) & grams(out)
                self.assertEqual(leaked, set())
                self.assertEqual(find_leaks(out, load_deny("\n".join([*names, message, email, phone]))), [])


class CliTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        self.addCleanup(self.tmp.cleanup)
        self.page = self.dir / "in.html"
        self.page.write_text(PAGE, encoding="utf-8")
        self.keep = self.dir / "keep.txt"
        self.keep.write_text("\n".join(sorted(KEEP)), encoding="utf-8")
        self.deny = self.dir / "deny.txt"
        self.deny.write_text("Asha\nVerma\n", encoding="utf-8")
        self.out = self.dir / "pages" / "chat" / "open.html"

    def run_main(self, *extra):
        with contextlib.redirect_stderr(io.StringIO()):
            return main([str(self.page), str(self.out), "--site", "chat", "--keep-selectors", str(self.keep), *extra])

    def test_writes_the_fixture(self):
        self.assertEqual(self.run_main("--deny", str(self.deny)), 0)
        self.assertEqual(self.out.read_text(encoding="utf-8"), scrub(PAGE, KEEP))

    def test_leak_writes_nothing_and_fails(self):
        self.keep.write_text("Asha Verma\n", encoding="utf-8")
        self.assertEqual(self.run_main("--deny", str(self.deny)), 1)
        self.assertFalse(self.out.exists())

    def test_deny_list_is_required(self):
        with self.assertRaises(SystemExit) as caught:
            self.run_main("--deny", str(self.dir / "missing.txt"))
        self.assertEqual(caught.exception.code, 2)
        self.assertEqual(self.run_main("--no-deny"), 0)

    def test_bad_site_name_and_same_file_are_refused(self):
        for args in (["--site", "../x"], []):
            with self.subTest(args=args), self.assertRaises(SystemExit):
                out = self.page if not args else self.out
                with contextlib.redirect_stderr(io.StringIO()):
                    main([str(self.page), str(out), "--site", "chat", *args, "--no-deny"])


if __name__ == "__main__":
    unittest.main()
