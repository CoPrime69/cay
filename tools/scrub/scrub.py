"""Turn a saved web page into a synthetic fixture page.

Usage: scrub.py <in.html> <out.html> --site <name> [--keep-selectors FILE] [--deny FILE | --no-deny]

Keeps the tag structure, roles, ARIA state, data-testid values, class names and layout attributes that the
extension's selectors and reader rely on. Replaces every text node and every attribute that can carry personal
data with synthetic text of the same shape: letters stay letters of the same case, digits stay digits, Devanagari
stays Devanagari. Drops scripts, event handlers, frames, comments and external resources; images get a 1x1
inline placeholder. In ids, classes and other kept attributes, a word of 4 or more characters that is replaced
in the page's text or text attributes (a name shown as text and used in `data-user`, a class or an id) is
replaced there too, unless it is a word of the keep list or of an inline CSS selector (`.hidden`, `[data-state=
"open"]`), which are UI words. An attribute value `url(#id)` (`fill`, `clip-path`) is renamed like the id, and so
are the ids, emails and phone numbers in attribute names and inline CSS selectors (`#u-447700900123`).

Stand-ins are numbered, not derived from the original: the n-th distinct word, email, phone number, URL or id of
the page gets a candidate from a hash of n, so nothing about the original leaks except its length and shape, and
the same original maps to the same stand-in everywhere in the page. A candidate is replaced by the next one when
it equals its own original, is already taken (stand-ins of 3 or more random characters only), or shares 4
consecutive characters (case-insensitive, at least one of them random) with any replaced original on the page;
for words, only 4-grams with a letter count, since short numbers (times, counts) identify no one.

The keep list (--keep-selectors, default keep/<site>.txt) names UI strings to keep verbatim, one per line; a value
is kept only when it equals an entry after trimming. The result passes leakcheck.find_leaks with the deny list
(default fixtures-private/deny.txt) before anything is written; on a finding nothing is written and the exit code
is 1. See docs/fixtures.md.
"""

import argparse
import hashlib
import html
import re
import sys
import unicodedata
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import quote, unquote, urlsplit

from leakcheck import CSS_RESOURCE, EMAIL, GEOMETRY_ATTRS, PHONE, TAG_OPEN, URL, css_unescape, find_leaks, load_deny

HERE = Path(__file__).resolve().parent
DEFAULT_DENY = HERE.parents[1] / "fixtures-private" / "deny.txt"
# Inside these a <style> holds markup, not raw text: `<svg><style><img onerror=...>` builds an img element, and
# character references in it are decoded.
FOREIGN = frozenset({"svg", "math"})
PLACEHOLDER_IMAGE = "data:image/gif;base64,R0lGODlhAQABAAAAACH5BAEKAAEALAAAAAABAAEAAAICTAEAOw=="
SITE = re.compile(r"[a-z0-9][a-z0-9_-]*")

DROP_SUBTREE = frozenset({"script", "noscript", "iframe", "object", "applet", "frameset", "noembed", "noframes"})
DROP_TAG = frozenset({"link", "base", "embed", "frame", "source", "track", "param"})
DROP_ATTRS = frozenset({
    "srcset", "imagesrcset", "ping", "integrity", "nonce", "srcdoc", "action", "formaction", "background", "poster",
    "manifest", "longdesc", "archive", "codebase", "classid", "lowsrc", "dynsrc", "data", "cite", "itemid",
    "xml:base", "attributionsrc",
})
TEXT_ATTRS = frozenset({
    "alt", "title", "placeholder", "label", "value", "summary", "abbr", "download", "aria-label", "aria-description",
    "aria-roledescription", "aria-placeholder", "aria-valuetext", "aria-braillelabel", "aria-brailleroledescription",
})
# Kept, with only ids, emails and phone numbers inside replaced; references stay linked because the same id maps
# to the same stand-in.
ID_ATTRS = frozenset({
    "id", "class", "data-testid", "for", "form", "list", "headers", "usemap", "itemref", "popovertarget", "anchor",
    "commandfor", "aria-labelledby", "aria-describedby", "aria-controls", "aria-owns", "aria-activedescendant",
    "aria-details", "aria-errormessage", "aria-flowto",
})
VERBATIM_ATTRS = GEOMETRY_ATTRS | {
    "role", "type", "tabindex", "dir", "lang", "contenteditable", "draggable", "spellcheck", "autocomplete",
    "inputmode", "enterkeyhint", "colspan", "rowspan", "maxlength", "minlength", "size", "rows", "cols", "target",
    "rel", "method", "enctype", "xmlns", "xmlns:xlink", "focusable", "fill", "stroke", "fill-rule", "clip-rule",
    "stroke-linecap", "stroke-linejoin", "preserveaspectratio",
}
# Any other attribute holding one lowercase token (`send`, `true`, `chat-list`, `3`) is treated like ID_ATTRS;
# anything else (spaces, capitals, other scripts, URLs) is replaced like text.
UI_TOKEN = re.compile(r"[a-z0-9]+(?:[-_:.][a-z0-9]+)*")
SCHEME = re.compile(r"[a-zA-Z][a-zA-Z0-9+.-]*:")
URL_SAFE = "-._~!$&'()*+,;=:@"
CSS_URL = re.compile(r"url\(\s*(?:\"[^\"]*\"|'[^']*'|[^)]*)\s*\)", re.IGNORECASE)
CSS_IMPORT = re.compile(r"@import[^;]*;?", re.IGNORECASE)
CSS_STRING = r"\"(?:[^\"\\\n]|\\.)*\"|'(?:[^'\\\n]|\\.)*'"
CSS_COMMENT = re.compile(rf"({CSS_STRING})|/\*.*?(?:\*/|$)", re.DOTALL)  # a string is matched to keep it whole
CSS_SELECTOR = re.compile(r"[^{}]*(?=\{)")  # selectors and at-rule preludes
CDATA = re.compile(r"<!\[CDATA\[(.*?)(?:]]>|$)", re.DOTALL)
# A < that could open a tag: in a string it becomes the escape \3c, elsewhere it gets a space after it, which keeps
# a range like `400px<width` valid; the <!-- old pages wrap their CSS in becomes a space, which CSS skips like it.
CSS_TAG_OPEN = re.compile(rf"({CSS_STRING})|<!--|{TAG_OPEN.pattern}", re.IGNORECASE)
LOCAL_REF = re.compile(r"(\s*url\(\s*([\"']?)#)([^\"'()\s]+)(\2\s*\)\s*)", re.IGNORECASE)
CSS_HOST = re.compile(r"(?:[a-z][a-z0-9+.-]*:)?//[^\s\"'()]*", re.IGNORECASE)  # image-set(), escaped url()
TEXT_IDS = re.compile(f"(?P<url>{URL.pattern})|(?P<email>{EMAIL.pattern})|(?P<phone>{PHONE.pattern})", re.IGNORECASE)
HEX = r"(?<![0-9A-Za-z])(?=[0-9A-Fa-f]*\d)[0-9A-Fa-f]{16,}(?![0-9A-Za-z])"
UUID = r"[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}"
ATTR_IDS = re.compile(f"(?P<email>{EMAIL.pattern})|(?P<hex>{UUID})|(?P<hex2>{HEX})|(?P<phone>{PHONE.pattern})")

LETTERS = "abcdefghijklmnopqrstuvwxyz"  # all 26: short words need every option to avoid the originals
DEVA_CONSONANTS = [chr(c) for c in range(0x915, 0x93A)]
DEVA_VOWELS = [chr(c) for c in range(0x905, 0x915)]
DEVA_SIGNS = [chr(c) for c in range(0x93E, 0x94D)]
DEVA_MARKS = [chr(c) for c in range(0x901, 0x904)]
DEVA_DIGITS = [chr(c) for c in range(0x966, 0x970)]
MAX_TRIES = 200


class ScrubError(Exception):
    pass


def load_keep(text):
    return frozenset(line.strip() for line in text.splitlines() if line.strip() and not line.lstrip().startswith("#"))


def neutralise_css(css):
    # Escapes are decoded only when they hide a resource or an id (`\75 rl(`, `#\31 23e4567-...`): other CSS
    # needs them (`.md\:flex`).
    plain = css_unescape(css)
    if CSS_RESOURCE.search(css_unescape(_strip_css(css))) or _id_list(plain) != _id_list(css):
        css = plain
    return _strip_css(css)


def _strip_css(css):
    css = CSS_COMMENT.sub(lambda m: m.group(1) or "", css)
    return CSS_HOST.sub("", CSS_URL.sub("none", CSS_IMPORT.sub("", css)))


def _id_list(text):
    return [match.group() for match in ATTR_IDS.finditer(text)]


def _markup_text(data):
    """The text the browser reads in markup: character references decoded, except in CDATA sections."""
    return "".join(part if i % 2 else html.unescape(part) for i, part in enumerate(CDATA.split(data)))


def _no_tag_open(match):
    if match.group(1):
        return TAG_OPEN.sub(r"\\3c ", match.group(1))
    return " " if match.group() == "<!--" else "< "


def _is_word(c):
    return unicodedata.category(c)[0] in "LMN"


def _runs(text):
    """`text` cut into runs that are all word characters or all other characters."""
    start = 0
    for i in range(1, len(text) + 1):
        if i == len(text) or _is_word(text[i]) != _is_word(text[start]):
            yield text[start:i]
            start = i


def _lower(c):
    low = c.lower()
    return low if len(low) == 1 else c


def _grams(text, letters_only=False):
    """The 4-grams of `text`, lowercased; with letters_only, only those holding a letter or mark."""
    low = "".join(map(_lower, text))
    grams = (low[i:i + 4] for i in range(len(low) - 3))
    if letters_only:
        return {g for g in grams if any(unicodedata.category(c)[0] in "LM" for c in g)}
    return set(grams)


class _Stream:
    """Deterministic choices for candidate `attempt` of stand-in number `index`."""

    def __init__(self, index, attempt):
        self.seed, self.block, self.buf = f"{index}:{attempt}".encode(), 0, b""

    def pick(self, options):
        if not self.buf:
            self.buf = hashlib.sha256(self.seed + b":%d" % self.block).digest()
            self.block += 1
        byte, self.buf = self.buf[0], self.buf[1:]
        return options[byte % len(options)]


def _shape(text, rand, digits=True):
    """[(char, random?)]: each letter, digit and mark replaced by one of its own kind; other characters kept."""
    out = []
    for c in text:
        o = ord(c)
        if not _is_word(c) or o in (0x94D, 0x93C):  # Devanagari virama and nukta are kept too
            out.append((c, False))
            continue
        if 0x900 <= o <= 0x97F:
            if 0x966 <= o <= 0x96F:
                pick = DEVA_DIGITS
            elif 0x93E <= o <= 0x94C:
                pick = DEVA_SIGNS
            elif 0x901 <= o <= 0x903:
                pick = DEVA_MARKS
            elif 0x904 <= o <= 0x914:
                pick = DEVA_VOWELS
            else:
                pick = DEVA_CONSONANTS
            out.append((rand.pick(pick), True))
        elif unicodedata.category(c)[0] == "N":
            out.append((rand.pick("0123456789" if digits else LETTERS), True))
        elif unicodedata.category(c)[0] == "M":
            pass  # a combining mark outside Devanagari: dropped with its base letter's change of script
        else:
            letter = rand.pick(LETTERS)
            out.append((letter.upper() if c.isupper() else letter, True))
    return out


def _fixed(text):
    return [(c, False) for c in text]


def _generate(kind, original, rand):
    if kind == "word":
        return _shape(original, rand)
    if kind == "phone":  # digits only; laid out on each occurrence's own shape
        return [("0", False)] * min(3, len(original)) + [(rand.pick("0123456789"), True) for _ in original[3:]]
    if kind == "email":
        local, _, domain = original.partition("@")
        return (_shape(local, rand, digits=False) + _fixed("@")
                + _shape(domain.split(".")[0] or "mail", rand, digits=False) + _fixed(".example"))
    if kind == "url":
        rest = re.sub(r"^(?:https?:)?//[^/?#]*", "", original, flags=re.IGNORECASE)
        return (_fixed("https://") + _shape("site", rand) + _fixed(".example")
                + _shape(rest, rand, digits=False))
    # hex: letters only, so no stand-in reads as a phone number; capitals per occurrence in _Names._layout
    return [(rand.pick("abcdef"), True) if c.isalnum() else (c, False) for c in original]


class _Ref:
    """A piece of output that is a stand-in for `shape`, the original text at this position."""

    __slots__ = ("key", "shape")

    def __init__(self, key, shape):
        self.key, self.shape = key, shape


class _Kept:
    """A word of an id-like attribute: kept, unless the page shows the same word as text (see resolve_kept)."""

    __slots__ = ("word",)

    def __init__(self, word):
        self.word = word


class _Names:
    """Stand-ins, assigned once every original on the page is known."""

    def __init__(self):
        self.index = {}  # key -> number of its first appearance
        self.shapes = {}  # key -> the original texts it stands for (one phone number in several layouts)
        self.value = {}  # key -> [(char, random?)]

    def add(self, key, shape):
        self.index.setdefault(key, len(self.index))
        self.shapes.setdefault(key, set()).add(shape)

    def assign(self, forbidden):
        """Give every key its first acceptable candidate (see the module docstring)."""
        taken = set()
        for key, index in self.index.items():
            kind, original = key
            for attempt in range(MAX_TRIES):
                value = _generate(kind, original, _Stream(index, attempt))
                text = "".join(c for c, _ in value)
                randoms = sum(random for _, random in value)
                # Short stand-ins (minutes, initials) run out, so only longer ones must be unused. One with no
                # random character (a lone virama) cannot differ from its original.
                if randoms >= 3 and (kind, text) in taken or randoms and text.casefold() == original.casefold():
                    continue
                if not any(_copies(self._layout(key, value, shape), forbidden) for shape in self.shapes[key]):
                    break
            else:
                raise ScrubError(f"no stand-in for a {kind} of {len(original)} characters after {MAX_TRIES} tries")
            taken.add((kind, text))
            self.value[key] = value

    @staticmethod
    def _layout(key, value, shape):
        """A phone stand-in's digits laid out on one occurrence's spacing and script, a hex id in capitals when
        the occurrence has one; other kinds as they are."""
        if key[0] == "hex" and any(c.isupper() for c in shape):
            return [(c.upper(), random) for c, random in value]
        if key[0] != "phone":
            return value
        digits, out = iter(value), []
        for c in shape:
            if c.isdigit():
                d, random = next(digits)
                out.append((chr(0x966 + int(d)) if 0x966 <= ord(c) <= 0x96F else d, random))
            else:
                out.append((c, False))
        return out

    def render(self, ref):
        return "".join(c for c, _ in self._layout(ref.key, self.value[ref.key], ref.shape))


def _copies(chars, forbidden):
    """True when a 4-character window holding a random character is a forbidden 4-gram."""
    low = "".join(_lower(c) for c, _ in chars)
    return any(low[i:i + 4] in forbidden and any(r for _, r in chars[i:i + 4]) for i in range(len(chars) - 3))


class _Collector(HTMLParser):
    def __init__(self, keep):
        super().__init__(convert_charrefs=True)
        self.keep, self.names = keep, _Names()
        self.keep_words = {w.casefold() for entry in keep for w in _runs(entry) if _is_word(w[0])}
        self.out = []  # str, or ("text" | "attr" | "css", pieces)
        self.forbidden = set()
        self.shown = set()  # casefolded words replaced in text and text attributes, not in URLs
        self.styled = set()  # casefolded words of inline CSS selectors
        self.drop, self.depth, self.css = None, 0, False
        self.foreign = 0  # depth of open svg and math elements, where a <style> holds markup

    # Pieces: lists of str (kept), _Ref (replaced) and, until resolve_kept, _Kept.

    def _ref(self, kind, original):
        if kind == "phone":
            key = (kind, "".join(str(unicodedata.digit(c)) for c in original if c.isdigit()))
        else:
            key = (kind, original.lower() if kind in ("email", "hex") else original)  # attribute names are lowercased
        if original not in self.names.shapes.get(key, ()):
            self.forbidden |= _grams(original, letters_only=kind == "word")
        self.names.add(key, original)
        return _Ref(key, original)

    def _words(self, text):
        return [self._ref("word", part) if _is_word(part[0]) else part for part in _runs(text)]

    def _text(self, value, shown=True):
        core = value.strip()
        if not core or core in self.keep or not any(map(_is_word, core)):
            return [value]
        pieces, pos = [], 0
        for match in TEXT_IDS.finditer(value):
            pieces += self._words(value[pos:match.start()])
            pieces.append(self._ref(match.lastgroup, match.group()))
            pos = match.end()
        pieces += self._words(value[pos:])
        if shown:
            self.shown.update(p.key[1].casefold() for p in pieces if isinstance(p, _Ref) and p.key[0] == "word")
        return pieces

    def _ids(self, value, names=True):
        """Ids, emails and phone numbers replaced; with names, the other words become _Kept (see resolve_kept)."""
        pieces, pos = [], 0
        for match in ATTR_IDS.finditer(value):
            pieces += self._kept(value[pos:match.start()], names)
            kind = match.lastgroup.rstrip("2")
            pieces.append(self._ref(kind, match.group()))
            pos = match.end()
        return pieces + self._kept(value[pos:], names)

    @staticmethod
    def _kept(text, names):
        return [_Kept(part) if names and _is_word(part[0]) else part for part in _runs(text)]

    def resolve_kept(self):
        """Replace each kept word of 4 or more characters that is replaced in the page's text."""
        replaced = self.shown - self.keep_words - self.styled
        for part in self.out:
            pieces = part[1] if isinstance(part, tuple) else []
            for i, piece in enumerate(pieces):
                if isinstance(piece, _Kept):
                    word = piece.word
                    pieces[i] = self._ref("word", word) if len(word) >= 4 and word.casefold() in replaced else word

    def _url_part(self, part):
        return [quote(p, safe=URL_SAFE) if isinstance(p, str) else p for p in self._text(unquote(part), shown=False)]

    def _href(self, value):
        v = value.strip()
        if v.startswith("#"):
            return ["#", *self._ids(v[1:])]
        scheme = SCHEME.match(v)
        if scheme:
            name = scheme.group().lower()
            if name in ("mailto:", "tel:", "sms:"):
                return [name, *self._url_part(v[len(name):].split("?")[0])]
            if name not in ("http:", "https:"):
                return ["#"]
        try:
            parts = urlsplit(v)
        except ValueError:
            return ["#"]
        pieces = []  # scheme and host are dropped: links in a fixture are root-relative
        for i, segment in enumerate((parts.path or ("/" if parts.netloc else "")).split("/")):
            pieces += (["/"] if i else []) + self._url_part(segment)
        if parts.query:
            pieces.append("?")
            for i, pair in enumerate(parts.query.split("&")):
                key, eq, val = pair.partition("=")
                pieces += (["&"] if i else []) + self._url_part(key) + ([eq, *self._url_part(val)] if eq else [])
        if parts.fragment:
            pieces += ["#", *self._url_part(parts.fragment)]
        return pieces

    def _attr(self, tag, name, value):
        """Pieces for one attribute value, None to drop the attribute."""
        if name.startswith("on") or name in DROP_ATTRS:
            return None
        if value is None:
            return []
        if name == "style":
            return [neutralise_css(value)]
        if name == "src":
            return [PLACEHOLDER_IMAGE] if tag in ("img", "input") else None
        if name in ("href", "xlink:href"):
            if tag == "image":
                return [PLACEHOLDER_IMAGE]
            if tag == "use" and not value.strip().startswith("#"):
                return None
            return self._href(value)
        if name in TEXT_ATTRS:
            return self._text(value)
        ref = LOCAL_REF.fullmatch(value)
        if ref:  # fill="url(#g1)", clip-path, mask: renamed like the id it points at
            return [ref.group(1), *self._ids(ref.group(3)), ref.group(4)]
        if name in ID_ATTRS:
            return self._ids(value)
        if name in VERBATIM_ATTRS:
            return [value]
        if UI_TOKEN.fullmatch(value):  # ARIA state values (`true`, `open`) are never names
            return self._ids(value, names=not name.startswith("aria-"))
        return self._text(value)

    def _open(self, tag, attrs, close):
        if tag in DROP_TAG:
            return
        if tag == "meta":
            found = dict(attrs)
            if "charset" in found or (found.get("http-equiv") or "").lower() == "content-type":
                self.out.append(f'<meta charset="utf-8"{close}>')
            elif (found.get("name") or "").lower() == "viewport":
                self.out.append(f'<meta name="viewport" content="{html.escape(found.get("content") or "")}"{close}>')
            return
        self.out.append(f"<{tag}")
        for name, value in attrs:
            pieces = self._attr(tag, name, value)
            if pieces is None:
                continue
            self.out.append(" ")
            self.out.append(("attr", self._ids(name, names=False)))  # `_ngcontent-ng-c2711393557`, as in the CSS
            if value is not None:
                self.out += ['="', ("attr", pieces), '"']
        self.out.append(f"{close}>")
        self.css = tag == "style" and not close
        self.foreign += tag in FOREIGN and not close

    def handle_starttag(self, tag, attrs):
        if self.drop:
            self.depth += tag == self.drop
            return
        if tag in DROP_SUBTREE:
            self.drop, self.depth = tag, 1
            return
        self._open(tag, attrs, "")

    def handle_startendtag(self, tag, attrs):
        if not self.drop and tag not in DROP_SUBTREE:
            self._open(tag, attrs, " /")

    def handle_endtag(self, tag):
        if self.drop:
            self.depth -= tag == self.drop
            if not self.depth:
                self.drop = None
            return
        self.css = False
        if tag in FOREIGN:
            self.foreign = max(0, self.foreign - 1)
        if tag not in DROP_SUBTREE | DROP_TAG and tag != "meta":
            self.out.append(f"</{tag}>")

    def handle_data(self, data):
        if self.drop:
            return
        if self.css:  # selectors get the stand-ins of the ids, emails and phone numbers they select
            css, pieces, pos = neutralise_css(_markup_text(data) if self.foreign else data), [], 0
            css = CSS_TAG_OPEN.sub(_no_tag_open, css)  # no tag opens where the parser misplaces svg or a </style x>
            for selector in CSS_SELECTOR.finditer(css):
                self.styled.update(w.casefold() for w in _runs(selector.group()) if _is_word(w[0]))
                pieces += [css[pos:selector.start()], *self._ids(selector.group(), names=False)]
                pos = selector.end()
            self.out.append(("text" if self.foreign else "css", [*pieces, css[pos:]]))  # escaped where it is markup
        else:
            self.out.append(("text", self._text(data)))

    def handle_decl(self, decl):
        if decl.lower().startswith("doctype"):
            self.out.append("<!DOCTYPE html>")

    # Comments, processing instructions and CDATA sections are dropped: the default handlers do nothing.


def scrub(page, keep=frozenset()):
    """The synthetic fixture for `page`; `keep` holds UI strings to keep verbatim (see load_keep)."""
    collector = _Collector(keep)
    collector.feed(page)
    collector.close()
    collector.resolve_kept()
    collector.names.assign(collector.forbidden)
    out = []
    for part in collector.out:
        if isinstance(part, str):
            out.append(part)
        else:
            kind, pieces = part
            text = "".join(p if isinstance(p, str) else collector.names.render(p) for p in pieces)
            out.append(text if kind == "css" else html.escape(text, quote=kind == "attr"))
    return "".join(out)


def main(argv=None):
    parser = argparse.ArgumentParser(description="Turn a saved web page into a synthetic fixture page.")
    parser.add_argument("input", type=Path, help="saved page, kept in fixtures-private/")
    parser.add_argument("output", type=Path, help="fixture, usually evals/pages/<site>/<state>.html")
    parser.add_argument("--site", required=True, help="adapter name: lowercase letters, digits, - and _")
    parser.add_argument("--keep-selectors", type=Path, help="UI strings to keep verbatim (default keep/<site>.txt)")
    deny = parser.add_mutually_exclusive_group()
    deny.add_argument("--deny", type=Path, default=DEFAULT_DENY, help=f"private terms (default {DEFAULT_DENY})")
    deny.add_argument("--no-deny", action="store_true", help="run the leak check without a deny list")
    args = parser.parse_args(argv)

    if not SITE.fullmatch(args.site):
        parser.error(f"--site must match {SITE.pattern}")
    if args.output.resolve() == args.input.resolve():
        parser.error("the output would overwrite the input")
    keep_path = args.keep_selectors or HERE / "keep" / f"{args.site}.txt"
    if args.keep_selectors and not keep_path.is_file():
        parser.error(f"no keep list at {keep_path}")
    if not args.no_deny and not args.deny.is_file():
        parser.error(f"no deny list at {args.deny}; pass --deny FILE, or --no-deny to check without one")
    keep = load_keep(keep_path.read_text(encoding="utf-8")) if keep_path.is_file() else frozenset()
    if not keep:
        print(f"note: no keep list for {args.site}; every text is replaced", file=sys.stderr)
    terms = [] if args.no_deny else load_deny(args.deny.read_text(encoding="utf-8"))

    try:
        result = scrub(args.input.read_text(encoding="utf-8-sig"), keep)
    except (OSError, UnicodeDecodeError, ScrubError) as err:
        print(f"error: {err}", file=sys.stderr)
        return 2
    leaks = find_leaks(result, terms)
    if leaks:
        for leak in leaks:
            print(f"{args.output}:{leak}", file=sys.stderr)
        print(f"{len(leaks)} finding(s); nothing written", file=sys.stderr)
        return 1
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(result, encoding="utf-8", newline="")
    return 0


if __name__ == "__main__":
    sys.exit(main())
