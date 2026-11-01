# Page fixtures

The extension's tests run its reader and site adapters against saved pages. Those pages come from real
sessions, so they hold names, messages, email addresses, phone numbers, photos and account ids. A real
snapshot never enters the repository: `tools/scrub` turns it into a synthetic fixture that keeps what the
selectors match on and replaces everything personal.

`tools/scrub` is Python 3.12 with the standard library only (`html.parser`), like `tools/ci`: nothing new to
install, and the extension's own toolchain does not exist yet. `html.parser` changed in 2025, also inside 3.12
on builds that took the security fixes (Ubuntu's 3.12.3 has them, python.org's 3.12.10 does not). Its reading of
where a style ends is settled in the tools, so that gives one result on either; CI runs on the newer one. Its other
changes (`</ style>` is an end tag only to the older parser; `<title>` and `<textarea>` hold no tags only for the
newer) can change the output, not its safety, since all but CSS is written back escaped.

## Where files live

| Path | In git | What |
| --- | --- | --- |
| `fixtures-private/<site>/<state>.html` | no (ignored) | real snapshots, on the maintainer's laptop only |
| `fixtures-private/deny.txt` | no (ignored) | private terms that must never appear in a fixture |
| `tools/scrub/keep/<site>.txt` | yes | UI strings of a site to keep verbatim |
| `evals/pages/<site>/<state>.html` | yes | the fixtures; `<state>` names what the page shows, such as `chat-open` |

## 1. Take a snapshot

Open the page in Chrome in the state the adapter needs (a chat open, the compose box focused, an empty
inbox). Saving with Ctrl+S stores the HTML the server sent, which for most of these sites is an empty shell,
so copy the live DOM instead: open DevTools, right-click the `<html>` element in Elements, choose
Copy > Copy outerHTML, and paste it into `fixtures-private/<site>/<state>.html` as UTF-8.

## 2. Keep the deny list current

`fixtures-private/deny.txt` holds one term per line (`#` starts a comment): every name and name part of the
account owner and of the people on the page you can think of, email addresses, phone numbers with and
without spaces, user names and account ids. Matching ignores case, letter width and runs of spaces, and
finds a term inside longer words, so a very short term (two letters) matches almost everywhere. The file is
never committed and never printed: a hit is reported by its line number in the deny list.

## 3. Run scrub

```
python tools/scrub/scrub.py fixtures-private/<site>/<state>.html evals/pages/<site>/<state>.html --site <site>
```

Options: `--keep-selectors FILE` (default `tools/scrub/keep/<site>.txt`), `--deny FILE` (default
`fixtures-private/deny.txt`) or `--no-deny`. The deny list is required unless `--no-deny` is given. Exit
codes: 0 written, 1 a leak was found and nothing was written, 2 a usage or input error.

What happens to the page:

| Part | Result |
| --- | --- |
| Tags and their nesting | kept |
| `role`, `type`, `tabindex`, `dir`, `lang`, `contenteditable` and other enumerated attributes, SVG geometry | kept verbatim |
| `class`, `id`, `data-testid` and id references (`for`, `aria-labelledby`, `aria-controls` and the like) | kept, with emails, phone numbers (also when joined to letters, as in `user_919876543210`) and long hex or UUID ids inside replaced; references still point at their ids |
| An attribute value `url(#id)` (`fill`, `stroke`, `clip-path`, `mask`) | the id renamed as in its `id`, so the reference still points at it |
| Attribute names and selectors in an inline `<style>` (`#u-447700900123`, `[_ngcontent-ng-c2711393557]`) | kept, with emails, phone numbers and long hex or UUID ids inside replaced as in the attributes, so the page's CSS still matches; a hex id gets the same stand-in in any case, in capitals where it was written in capitals |
| ARIA state (`aria-selected`, `aria-expanded`) | kept |
| Any other attribute holding one lowercase token (`data-icon="send"`) | kept, like `class` |
| A word of 4 or more characters in any of the kept attributes above, except ARIA state, that the page shows as text or in a text attribute (`data-user="asha"` next to the text `@asha`) | replaced with that word's stand-in, unless it is a word of the keep list or of a selector in an inline `<style>` (`.hidden`, `[data-state="open"]`, `#chat-asha`): those are UI words, kept so the page's own CSS still applies; ids, emails and phone numbers inside are still replaced, and a styled word in the deny list fails the leak check |
| Text nodes, `alt`, `title`, `placeholder`, `aria-label`, `value`, and any other attribute with free text | replaced, unless the whole value is in the keep list |
| Links | scheme and host dropped; path segments, query keys and values and the fragment replaced unless in the keep list; `mailto:` and `tel:` get synthetic addresses and numbers; `javascript:` and other schemes become `#` |
| Images and CSS | `src` becomes a 1x1 inline GIF; `srcset` is dropped; CSS `url()` becomes `none`; `@import`, CSS comments and any `//host` left in CSS (`image-set()`) are removed; CSS escapes are decoded first when they hide one of these or an id (`\75 rl(`, `https:\2f\2f`, `#\31 23e4567-...`), and kept otherwise, since selectors such as `.md\:flex` need them |
| Scripts, `noscript`, frames, objects, embeds, `link`, `base`, `on*` handlers, comments, form actions | removed |
| A `<style>` inside `<svg>` or `<math>` | read and escaped like text (`>` becomes `&gt;`), since there the browser reads tags and character references in it; the CSS is unchanged, and CSS wrapped in `<![CDATA[ ... ]]>` is unwrapped with its character references left as written, as the browser reads it |
| A `<style>` end tag holding more than its name (`</style x>`, `</style/>`) | written `</style>`, and the style ends there as it does in the browser; what follows is markup and text like any other |
| A `<style>` still open at the end of the page | its CSS is kept, as the browser reads it |
| A `<` before a letter, `/`, `!` or `?` in any `<style>` (`content:'<b>'`, a `</stylex>`) | in a CSS string the escape `\3c `, elsewhere followed by a space (`400px< width`), so no tag opens wherever the browser places the style and the CSS still applies; `<` in a media range (`width < 600px`) is kept, and the `<!--` old pages wrap their CSS in becomes a space |
| `meta` | only the charset (rewritten to UTF-8) and the viewport are kept |

Stand-ins keep the shape of what they replace: the same length, letter case and position of digits, and
Devanagari stays Devanagari. They are numbered in order of first appearance and drawn from a hash of that
number, so they reveal nothing of the original but its shape. The same original gets the same stand-in
everywhere in one page, so a contact's name in the header, the chat list and an `aria-label` stays
consistent. Phone numbers become numbers starting with `000`, and email and URL hosts end in `.example`,
which the leak check knows are synthetic. No stand-in equals its original, and none shares a run of 4
characters (ignoring case) with any word, address, number or id replaced on the page; for words only runs
holding a letter count, since short numbers such as times have too few stand-ins to avoid each other.
Scrubbing the same snapshot twice gives the
same fixture; the same name on two different pages may get two different stand-ins.

## 4. The leak check

Before anything is written, the result goes through `tools/scrub/leakcheck.py`. It fails on an email
outside the reserved example domains, 8 or more digits in a phone-like run that does not start with `000`
(CSS and SVG geometry are not checked for this), an absolute URL whose path or query holds an id, any term
of the deny list, and any script, handler, frame or external resource left in the page, including a `<` that opens a
tag in a `<style>`; it reads every `<style>` with character references decoded, as the browser does inside
`<svg>` or `<math>`, since a stray `</math>` can keep the browser there, and all CSS with its escapes decoded.
It reads a `<style/>` as opening a style up to `</style>` (or the end of the page), as the browser does
outside `<svg>` and `<math>`, so a page with one fails when markup or a resource follows it; inside `<svg>`,
where `<style/>` is empty, write `<style></style>` in the snapshot instead. It ends a style at `</style x>`
as the browser does and checks what that end tag holds; the junk in other end tags (`</p x>`) is not read. On a
page that did not come from `scrub`, `html.parser` can hide a tag the browser reads: the newer parser takes
`<svg><title><img onerror=...>` as text, and the older one misses a tag after `--!>`. Scrub's output holds neither.
Re-check a fixture on its own with:

```
python tools/scrub/leakcheck.py evals/pages/<site>/<state>.html --deny fixtures-private/deny.txt
```

## 5. Review the fixture

The checks are a floor, not a proof. Before committing:

- Open the fixture in Chrome with the network off: it loads nothing. Inline `<style>` blocks and `style`
  attributes are kept, but external stylesheets are dropped, so layout that comes only from them is lost; a
  test that depends on what is hidden or off screen needs that CSS inlined in the snapshot first.
- Skim the text: the only readable words should be the site's UI strings from the keep list.
- Look at what the scrubber keeps by design: class names, ids and single lowercase tokens in `data-*` and
  unknown attributes, except words the page shows as text (a user name such as `data-user="asha"` that
  appears only there, or a name of 3 letters, survives unless it is in the deny list), words of inline CSS
  selectors even when the page shows them as text (`#chat-asha`), a name joined to other letters or digits
  in a kept attribute (`profileAsha`: a word is a whole run of letters and digits, so it does not match the
  shown word `Asha`), tag and attribute names, and CSS other than selectors: strings (`content: "..."`) and
  custom property values.
- If a selector stops matching because a class or `data-testid` word also appears in a message (`send`,
  `header`), add that word to the keep list.
- Run the adapter's tests against it.

## Keep lists

`tools/scrub/keep/<site>.txt` lists the UI strings the adapter's selectors match on: button labels, ARIA
names and placeholders (`Send`, `Search`, `Type a message`), and URL path segments such as `direct`. One
string per line, `#` comments. A value is kept only when it equals an entry after trimming spaces, so
`Send` keeps the button but not a message that says "Send it". Never add a person's name: a keep-list
entry that is also in the deny list fails the leak check. Without a keep list every text is replaced, which
is safe but leaves the selectors nothing to match.

## Hand-written pages

`evals/pages/page/` holds synthetic pages written by hand for the extension's reader and actions, with no real
snapshot behind them, so they skip `scrub` and still pass the leak check, which CI runs on all of `evals/pages`.
The tests add iframes and shadow roots at run time, since a fixture may hold none.

## Tests

```
python -m unittest discover -s tools/scrub -p "test_*.py"
```

The tests use small synthetic pages written in the test files: structure kept, text replaced, determinism,
consistent names, Devanagari, names and phone numbers inside ids, classes and `data-*`, words kept for
inline CSS, ids in CSS selectors and attribute names, `url(#id)` references, removal of active content (also markup in a `<style>` inside SVG or MathML or after a stray end tag), where a `<style>` ends on any Python, resources and ids hidden by CSS escapes, CSS in an SVG `<![CDATA[`, the leak check's findings, and a property test over 300 random pages that no 4-character
substring of a personal token survives.
