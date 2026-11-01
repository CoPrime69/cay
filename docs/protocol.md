# Extension protocol

The extension's service worker talks to `cay-bridge` over Chrome native messaging, and the bridge forwards each
message unchanged to `cay.exe` over the named pipe (docs/architecture.md, "Bridge"). Every message is one JSON
object with `v` (wire version, 1), `id` (set by the requester, echoed in the reply) and `t` (type). `cay.exe` is the
requester for every action; the extension is the requester only for `hello` and events. No message can make `cay.exe`
run a skill.

The extension is an optional, faster path: Chrome also works through UI Automation without it. It is generic: it
reads and acts on any page the same way, with nothing keyed to a site.

## Handshake

On every connect the extension's first frame is:

```json
{"v":1,"id":1,"t":"hello","ext":"1.0.2","min_app":"1.0.0","profile":"Profile 2","chrome":"142.0.0.0","caps":["read","act","type","tabs","perm","events"]}
```

`cay.exe` admits the connection (docs/architecture.md, "Bridge"), then answers:

```json
{"v":1,"id":1,"t":"hello.ok","app":"1.0.1","min_ext":"1.0.0","session":"<uuid>","want_events":["page.changed","tab.closed","perm.granted","perm.denied"]}
{"v":1,"id":1,"t":"hello.fail","reason":"ext_too_old","min_ext":"1.0.0"}
```

- **Version rule.** Each side names the oldest version of the other it supports. `reason` is `ext_too_old` or
  `app_too_old`. Versions are `X.Y.Z` compared as numbers (an unreleased build's manifest says `0.0.0.1`, since Chrome
  refuses an all-zero version); one that does not parse fails the check.
- **After `hello.fail`** the connection stays open for a `hello` only; anything else on it is ignored. Requests from
  `cay.exe` for that profile fail at once with `VersionMismatch` or `AppTooOld`.
- **A `hello` on a live session** ends that connection and changes nothing. A hello belongs to a new connection, and
  the bridge replays the real one on it.
- **A new session replaces the profile's old one**, whose pending requests fail as `Disconnected`.

### Where the profile comes from

Chrome has no API that names a profile's folder, so Cay opens the extension's own page once per profile:

```
chrome.exe --profile-directory="Profile 2" chrome-extension://<id>/profile.html#Profile%202
```

The page stores the name and closes. It is not web accessible, so no web page can navigate to it. Until a profile is
named the worker does not connect, since a hello could only be refused.

### A page can never write a frame

The worker builds every frame from fixed fields. The only thing a content script can cause is `page.changed`, whose
tab comes from Chrome and whose version must be an integer. A reply's envelope is written after what the content script
returned, so that cannot replace `v`, `id` or `t`.

## Requests

A reply is `<t>.ok` or `error`.

| `t` | Fields | `.ok` fields | Deadline |
| --- | --- | --- | --- |
| `tabs.list` | `site?`, `want_titles?` | `tabs: [{tab, url, title_len, title?, active}]` | 2 s |
| `tabs.open` | `url`, `background` | `tab` (after the load, or after 8 s) | 10 s |
| `tabs.focus` | `tab` | | 2 s |
| `tabs.close` | `tab` (only tabs Cay opened; another is `no_tab`) | | 2 s |
| `page.read` | `tab`, `kind: "elements"`, `max_elems`, `max_tokens` | `version`, `url`, `elems` | 2 s |
| `page.act` | `tab`, `version`, `actions: [{op, id, arg?}]` | `done`, `version` | 2 s |
| `page.type` | `tab`, `version`, `elem`, `text`, `mode: "insert" \| "value"` | `version` | 2 s |
| `page.wait` | `tab`, `until: {selector?, url_prefix?, text?}`, `timeout_ms` (30 s at most) | `matched`, `version` | its timeout |
| `perm.request` | `origin` (`https://host`) | | 2 s |
| `ping` | | `rss_kb` | 2 s |

`active` is true for at most one tab: the one in front in the window last in front. `tabs.open` takes only `http` and
`https` addresses with no user name or password.

`page.type` names its element `elem`, because `id` is the envelope's. `page.read` kinds `text` and `state`, and
its `near` and `selector` fields, come with their first user; `kind` other than `elements` gets `unknown_type`.
`page.verify` and `adapter.run` get `adapter_missing`: nothing here is keyed to a site.

`cay.exe` has at most one `page.act` or `page.type` out per tab; a second fails with `TabBusy` and is not sent. A read
(`tabs.list`, `page.read`, `page.verify`) is sent once more if the session comes back within its deadline; an action never is.

## Elements

```json
{"id":"a","role":"button","name":"Send","state":"disabled","hint":"submit","rect":[10,20,80,24]}
```

- `id`: one symbol of `0-9a-zA-Z`, nearest the focus first.
- `role`: a closed list (`button`, `link`, `tab`, `menuitem`, `checkbox`, `switch`, `radio`, `textbox`, `combobox`, `option`,
  `searchbox`, `frame`, `generic`). A role the page wrote outside it is `generic`.
- `name`: at most 40 characters, control characters gone. An editor's contents are never read. When a visible text and
  an `aria-label` disagree both are kept (`Buy now / safe`), so a label cannot hide what a button says.
- `state`: `on`, `off`, `disabled`, `expanded` or `selected`.
- `hint`, the one that matters most: `password` (with the name `<redacted>`: password, one-time-code and card fields,
  and fields of a form about logging in or paying), `pay`, `submit`, `search`, `compose`, `focused`.

Caps: 60 elements and 250 tokens at three bytes to a token (est.), kept by the reader and again by `cay.exe`, which also
re-applies the role list, the name length and the redaction, and refuses a reply with a repeated or malformed id.

**Provenance.** An element is `AppList` of the element list (`ArgValue::Elem`), so it never names a recipient. A name is
written by the page: it is data, and reaches the model only inside this list, with `| > $ "` and control characters
replaced. A read's output reaches a later line as that line's `Ref`, never as the user's words.

### Versions and ids

An id means one element for one version. The map from id to element lives in the content script's memory and never in
the page's DOM, so a page cannot forge or move an id. `version`:

- starts at a random number, so another tab's list, or this page's before a reload, never matches;
- moves on every DOM change, and those still queued are counted before an act;
- moves when a read of the same DOM gives a different list (the focus moved, the page scrolled).

An old version, an unknown id or an element gone from the page is `stale_version`, and nothing happens.

### Actions

`op` is `click`, `focus`, `scroll` (`arg` `up` or `down` moves its container by most of a screen; no `arg` brings the
element into view) or `select` (`arg` is the option's value or text). Never a submit or Enter: those are real input from
`cay.exe`. A click on a form's submit button or a `pay` element is `refused`, and every action on a redacted one is
`redacted`. `page.type` works only on an editable element, and `value` only on a plain field. `done` says how many ran
before the page changed under them.

## Events

`{"v":1,"id":0,"t":"event","kind":…}`, sent only when named in `want_events`: `page.changed {tab, version}` (debounced
150 ms), `tab.closed {tab}`, `perm.granted {origin}`, `perm.denied {origin}`.

## Errors

`{"v":1,"id":<echo>,"t":"error","code":"…","msg_len":n}`. Messages carry lengths, never page text. Codes:
`stale_version`, `redacted`, `no_permission`, `no_tab`, `timeout`, `unknown_type`, `adapter_missing`, `adapter_failed`,
`too_large` (a reply over 16 KB, refused rather than cut), `refused`, and `cay_down`. A code `cay.exe` does not know reads as `refused`.

An unknown `t`, in either direction, gets `unknown_type` and the connection stays.

**`cay_down`** has id 0 and comes from the bridge when it has lost `cay.exe`. The worker stops answering and drops any
reply still being built, because it belongs to the old session; the bridge's next connection replays the hello, and that
`hello.ok` starts it again. On `cay.exe`'s side no request has id 0, so one arriving there changes nothing.

## Timing

The port reconnects after 1, 2, 4, 8, 16, then every 30 s, and a one-minute alarm catches a restarted worker. Each
request's deadline runs on the task's worker; a reply after it is dropped, and an action that timed out is never sent again.

## New sites

The extension holds no site by default; each is granted once. `perm.request` opens the extension's page ("Let Cay read and
click on example.com?"). Its Allow button calls `permissions.request`, which shows Chrome's own dialog; the answer
arrives as `perm.granted` or `perm.denied`. A page with no grant gets `no_permission`.

## Permissions

`nativeMessaging`, `scripting`, `tabs`, `storage` (the profile's name; the tabs Cay opened, for the browser session), `alarms`,
and `optional_host_permissions: ["https://*/*"]`. No content scripts by manifest, no web-accessible resources, no
external connections, no incognito, no network call of its own, no remote code.
