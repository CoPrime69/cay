"""Fail on personal data or active content in a fixture page.

Usage: leakcheck.py <page.html> [--deny FILE]

Findings, one per line on stderr as `<line>:<col> <where>: <kind>`:
- email: an address outside the reserved example domains (`.example`, `.invalid`, `.test`, `.localhost`,
  `example.com`, `example.net`, `example.org`);
- phone: 8 or more digits in a phone-like run, also one joined to letters (`user_919876543210`), whose digits
  do not start with `000` (scrub's stand-ins do);
  CSS and SVG geometry attributes are not checked for phones, since their numbers are layout;
- url: an absolute URL on a non-reserved host whose path or query holds an id (5+ digits, a 16+ character hex
  string, or an `@`);
- deny: a term from the deny list (one term per line, `#` comments), matched case-insensitively after Unicode
  compatibility folding and whitespace collapsing, in any text, attribute, comment, tag or attribute name.
  Reported by its line in the deny list, never by the term;
- active: a script, frame, object, embed, link or base element, an `on*` handler, a `javascript:` URL, a
  resource (`src`, `srcset`, CSS `url()` or `@import`) that is not a `data:` URI, or a `//` host in CSS
  (`image-set()`, or a `url()` written with escapes), or a `<` in a `<style>` inside `<svg>` or `<math>`, where
  the browser reads it as a tag.
Exit code 1 when anything is found.
"""

import argparse
import html
import re
import sys
import unicodedata
from dataclasses import dataclass
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import urlsplit

EMAIL = re.compile(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+")
PHONE = re.compile(r"(?<![\d.+])\+?\d(?:[ ().-]{0,2}\d){7,}(?!\d)")
URL = re.compile(r"(?:https?:)?//[^\s\"'<>()]+", re.IGNORECASE)
URL_ID = re.compile(r"\d{5,}|(?=[0-9a-f]*\d)[0-9a-f]{16,}|@", re.IGNORECASE)
RESERVED_TLDS = frozenset({"example", "invalid", "test", "localhost"})
RESERVED_DOMAINS = ("example.com", "example.net", "example.org")
# SVG geometry and sizes: numbers that are layout, never phone numbers.
GEOMETRY_ATTRS = frozenset({
    "d", "points", "viewbox", "transform", "x", "y", "x1", "y1", "x2", "y2", "cx", "cy", "r", "rx", "ry",
    "width", "height", "stroke-width", "stroke-dasharray", "offset", "opacity", "fill-opacity",
})
# Inside these a <style> holds markup, not raw text: `<svg><style><img onerror=...>` builds an img element, and
# character references in it are decoded.
FOREIGN = frozenset({"svg", "math"})
ACTIVE_TAGS = frozenset({"script", "iframe", "frame", "frameset", "object", "embed", "applet", "link", "base"})
CSS_RESOURCE = re.compile(r"@import|url\(\s*[\"']?(?!data:)|//", re.IGNORECASE)


@dataclass(frozen=True)
class Leak:
    kind: str
    line: int
    col: int
    where: str
    detail: str = ""

    def __str__(self):
        detail = f" ({self.detail})" if self.detail else ""
        return f"{self.line}:{self.col} {self.where}: {self.kind}{detail}"


def fold(text):
    return " ".join(unicodedata.normalize("NFKC", text).casefold().split())


def load_deny(text):
    """[(line number, folded term)] for each non-blank, non-comment line."""
    terms = []
    for number, line in enumerate(text.splitlines(), 1):
        if line.strip() and not line.lstrip().startswith("#"):
            terms.append((number, fold(line)))
    return terms


def reserved(host):
    host = host.lower().rstrip(".")
    return host.rpartition(".")[2] in RESERVED_TLDS or any(host == d or host.endswith("." + d) for d in RESERVED_DOMAINS)


def synthetic_phone(number):
    return "".join(str(unicodedata.digit(c)) for c in number if c.isdigit()).startswith("000")


class _Fields(HTMLParser):
    """Every string of a page with its position: text, attribute values, names, comments, declarations."""

    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.fields = []  # (line, col, where, value, numbers_are_layout)
        self.active = []
        self._css = False
        self._foreign = 0  # depth of open svg and math elements

    def _field(self, where, value, layout=False):
        line, col = self.getpos()
        self.fields.append((line, col, where, value, layout))

    def _active(self, where):
        line, col = self.getpos()
        self.active.append(Leak("active", line, col, where))

    def handle_starttag(self, tag, attrs):
        self._field(f"<{tag}>", tag)
        if tag in ACTIVE_TAGS:
            self._active(f"<{tag}>")
        for name, value in attrs:
            where = f"<{tag} {name}>"
            self._field(where, name)
            if name.startswith("on"):
                self._active(where)
            if value is None:
                continue
            self._field(where, value, layout=name == "style" or name in GEOMETRY_ATTRS)
            lowered = value.strip().lower()
            if (name in ("src", "srcset", "poster") and not lowered.startswith("data:")) \
                    or lowered.startswith("javascript:") \
                    or (name == "style" and CSS_RESOURCE.search(value)):
                self._active(where)
        self._css = tag == "style"
        self._foreign += tag in FOREIGN

    def handle_startendtag(self, tag, attrs):
        self.handle_starttag(tag, attrs)
        self._css = False
        self._foreign -= tag in FOREIGN

    def handle_endtag(self, tag):
        self._css = False
        if tag in FOREIGN:
            self._foreign = max(0, self._foreign - 1)

    def handle_data(self, data):
        if self._css:
            css = html.unescape(data) if self._foreign else data
            self._field("<style>", css, layout=True)
            if CSS_RESOURCE.search(css) or (self._foreign and "<" in data):
                self._active("<style>")
        else:
            self._field("text", data)

    def handle_comment(self, data):
        self._field("comment", data)

    def handle_decl(self, decl):
        self._field("declaration", decl)

    def unknown_decl(self, data):
        self._field("declaration", data)

    def handle_pi(self, data):
        self._field("processing instruction", data)


def _url_with_id(url):
    try:
        parts = urlsplit(url)
        host, rest = parts.hostname or "", f"{parts.path}?{parts.query}#{parts.fragment}"
    except ValueError:  # a malformed host, such as an unclosed IPv6 bracket
        host, rest = "", url
    return not reserved(host) and bool(URL_ID.search(rest))


def find_leaks(page, deny):
    """Every finding in `page`; `deny` is load_deny's list."""
    parser = _Fields()
    parser.feed(page)
    parser.close()
    leaks = list(parser.active)
    for line, col, where, value, layout in parser.fields:
        folded = fold(value)
        leaks += [Leak("deny", line, col, where, f"deny-list line {n}") for n, term in deny if term in folded]

        hits = [("email", m) for m in EMAIL.finditer(value) if not reserved(m.group().rpartition("@")[2])]
        if not layout:
            hits += [("phone", m) for m in PHONE.finditer(value) if not synthetic_phone(m.group())]
        hits += [("url", m) for m in URL.finditer(value) if _url_with_id(m.group())]
        for kind, match in hits:
            before = value[:match.start()]
            newline = before.rfind("\n")
            at_col = col + len(before) if newline < 0 else len(before) - newline - 1
            leaks.append(Leak(kind, line + before.count("\n"), at_col, where))
    found = {leak.detail for leak in leaks if leak.kind == "deny"}
    whole = fold(page)
    for n, term in deny:
        if f"deny-list line {n}" not in found and term in whole:
            leaks.append(Leak("deny", 0, 0, "page", f"deny-list line {n}"))
    return leaks


def main(argv=None):
    parser = argparse.ArgumentParser(description="Fail on personal data or active content in a fixture page.")
    parser.add_argument("page", type=Path)
    parser.add_argument("--deny", type=Path, help="deny list: one private term per line")
    args = parser.parse_args(argv)
    deny = load_deny(args.deny.read_text(encoding="utf-8")) if args.deny else []
    leaks = find_leaks(args.page.read_text(encoding="utf-8-sig"), deny)
    for leak in leaks:
        print(f"{args.page}:{leak}", file=sys.stderr)
    return 1 if leaks else 0


if __name__ == "__main__":
    sys.exit(main())
