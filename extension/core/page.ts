// The content script, injected on demand into the isolated world of the tab's top frame. It reads visible
// controls into the element list and acts on them by id. The id map lives here in memory, never in the DOM, so a
// page cannot forge or move an id. What it reads is data: nothing in this file acts on page text except to refuse.

type Elem = Element & HTMLElement;
type Msg = Record<string, any>;
interface Item {
  el: Elem;
  role: string;
  name: string;
  state?: string;
  hint?: string;
  rect: [number, number, number, number];
  at: number;
}

const ALPHABET = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
const MAX_ELEMS = 60;
const MAX_TOKENS = 250;
const NAME_MAX = 40;
const MAX_NODES = 50_000;
const MAX_WAIT_MS = 30_000;
const CANDIDATE =
  'a[href],button,input,select,textarea,summary,[role=button],[role=link],[role=tab],[role=menuitem],[role=checkbox],[role=switch],[role=textbox],[role=combobox],[role=option],[role=searchbox],[contenteditable=""],[contenteditable=true],[tabindex]:not([tabindex="-1"])';
const ROLES = new Set(["button", "link", "tab", "menuitem", "checkbox", "switch", "radio", "textbox", "combobox", "option", "searchbox", "frame", "generic"]);
const PAY = /\b(pay|buy|checkout|check out|purchase|place order|khareedo|kharido)\b/i;
const PAY_FORM = /\b(pay|payment|buy|checkout|card|billing|purchase)\b/i;
const LOGIN_FORM = /\b(log ?in|sign ?in|password)\b/i;
const SECRET_AUTOCOMPLETE = /(^|\s)(one-time-code|cc-[a-z-]+|new-password|current-password)(\s|$)/i;

function install(): void {
  // Starts at a random number, so another tab's list or this page before a reload never matches.
  let version = crypto.getRandomValues(new Uint32Array(1))[0] * 65536 + 1;
  let list: { version: number; items: Item[] } | null = null;
  let debounce: ReturnType<typeof setTimeout> | undefined;

  const observer = new MutationObserver(() => {
    version++;
    clearTimeout(debounce);
    debounce = setTimeout(() => void chrome.runtime.sendMessage({ e: "changed", version }).catch(() => {}), 150);
  });
  observer.observe(document.documentElement, { childList: true, subtree: true, attributes: true, characterData: true });

  /** Counts changes the observer has not delivered yet, so an act never runs on a list just made stale. */
  const flush = () => {
    if (observer.takeRecords().length > 0) version++;
  };

  function read(q: Msg): Msg {
    flush();
    const items = walk();
    const anchor = Math.max(0, deepActive(items));
    const a = items[anchor];
    const distance = (i: Item) => Math.hypot(i.rect[0] - (a?.rect[0] ?? 0), i.rect[1] - (a?.rect[1] ?? 0));
    items.sort((x, y) => Math.abs(x.at - anchor) - Math.abs(y.at - anchor) || distance(x) - distance(y));
    const maxElems = Math.min(num(q.max_elems, MAX_ELEMS), MAX_ELEMS);
    const kept = items.slice(0, maxElems);
    const maxTokens = Math.min(num(q.max_tokens, MAX_TOKENS), MAX_TOKENS);
    while (kept.length > 0 && tokens(kept) > maxTokens) kept.pop();
    // Same version, same ids: if this list differs from the last, it gets a version of its own.
    if (list && list.version === version && !same(list.items, kept)) version++;
    list = { version, items: kept };
    return {
      version,
      url: location.href,
      elems: kept.map((i, n) => ({
        id: ALPHABET[n],
        role: i.role,
        name: i.name,
        ...(i.state ? { state: i.state } : {}),
        ...(i.hint ? { hint: i.hint } : {}),
        rect: i.rect,
      })),
    };
  }

  /** The element behind an id, or a refusal code. */
  function resolve(reqVersion: unknown, id: unknown): Item | string {
    flush();
    if (!list || reqVersion !== version || list.version !== version || typeof id !== "string") return "stale_version";
    const item = list.items[ALPHABET.indexOf(id)];
    if (id.length !== 1 || !item || !item.el.isConnected) return "stale_version";
    return item.hint === "password" ? "redacted" : item;
  }

  function act(q: Msg): Msg {
    if (!Array.isArray(q.actions)) return { err: "refused" };
    let done = 0;
    for (const a of q.actions) {
      const item = resolve(q.version, a?.id);
      if (typeof item === "string") {
        if (done === 0) return { err: item };
        break; // an earlier action changed the page; report how far it got
      }
      const refused = one(item, a);
      if (refused) return done === 0 ? { err: refused } : { done, version };
      done++;
    }
    flush();
    return { done, version };
  }

  function type(q: Msg): Msg {
    const item = resolve(q.version, q.id);
    if (typeof item === "string") return { err: item };
    const el = item.el as HTMLInputElement;
    if (typeof q.text !== "string" || !isEditable(el)) return { err: "refused" };
    if (q.mode === "insert") {
      el.focus();
      if (!el.ownerDocument.execCommand("insertText", false, q.text)) return { err: "adapter_failed" };
    } else if (q.mode === "value" && (el.tagName === "INPUT" || el.tagName === "TEXTAREA")) {
      // The prototype's setter, so a framework's own override of `value` sees a change on the input event.
      const proto = el.tagName === "INPUT" ? HTMLInputElement.prototype : HTMLTextAreaElement.prototype;
      Object.getOwnPropertyDescriptor(proto, "value")!.set!.call(el, q.text);
      el.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
    } else {
      return { err: "refused" };
    }
    flush();
    if (list) list.version = version;
    return { version };
  }

  function wait(q: Msg): Promise<Msg> | Msg {
    const until: Msg = q.until ?? {};
    const met = () => {
      try {
        return (
          (typeof until.selector !== "string" || document.querySelector(until.selector) !== null) &&
          (typeof until.url_prefix !== "string" || location.href.startsWith(until.url_prefix)) &&
          (typeof until.text !== "string" || document.body.innerText.includes(until.text))
        );
      } catch {
        return false;
      }
    };
    const answer = (matched: boolean) => {
      flush();
      return { matched, version };
    };
    if (met()) return answer(true);
    return new Promise((done) => {
      const end = (matched: boolean) => {
        watcher.disconnect();
        clearTimeout(timer);
        done(answer(matched));
      };
      const watcher = new MutationObserver(() => {
        if (met()) end(true);
      });
      watcher.observe(document.documentElement, { childList: true, subtree: true, attributes: true, characterData: true });
      const timer = setTimeout(() => end(false), Math.min(num(q.timeout_ms, 0), MAX_WAIT_MS));
    });
  }

  (globalThis as any).__cayPage = {
    handle(q: Msg): Msg | Promise<Msg> {
      switch (q.t) {
        case "page.read":
          return read(q);
        case "page.act":
          return act(q);
        case "page.type":
          return type(q);
        case "page.wait":
          return wait(q);
        default:
          return { err: "unknown_type" };
      }
    },
  };
}

function num(v: unknown, fallback: number): number {
  return typeof v === "number" && v >= 0 ? v : fallback;
}

/** The one estimate of a list's size: bytes over three, as `ElementList::render`'s reader assumes. */
function tokens(items: Item[]): number {
  const enc = new TextEncoder();
  return items.reduce((n, i) => n + enc.encode(`0 ${i.role} "${i.name}" [${i.state ?? ""}] @${i.hint ?? ""}\n`).length, 0) / 3;
}

function same(a: Item[], b: Item[]): boolean {
  return a.length === b.length && a.every((x, n) => x.el === b[n].el && x.name === b[n].name && x.state === b[n].state && x.hint === b[n].hint && x.role === b[n].role);
}

/** One action. Never a submit or Enter: those are real input from Cay. Returns a refusal code. */
function one(item: Item, a: Msg): string | null {
  const el = item.el;
  switch (a.op) {
    case "click":
      if (item.hint === "pay" || wouldSubmit(el)) return "refused";
      el.scrollIntoView({ block: "center" });
      el.click();
      return null;
    case "focus":
      el.focus();
      return null;
    case "scroll":
      if (a.arg === "down" || a.arg === "up") {
        const box = scrollerOf(el);
        box.scrollBy({ top: (a.arg === "down" ? 0.9 : -0.9) * box.clientHeight, behavior: "instant" });
      } else {
        el.scrollIntoView({ block: "center" });
      }
      return null;
    case "select": {
      if (el.tagName !== "SELECT") return "refused";
      const option = [...(el as unknown as HTMLSelectElement).options].find((o) => o.value === a.arg || o.text === a.arg);
      if (!option) return "refused";
      (el as unknown as HTMLSelectElement).value = option.value;
      el.dispatchEvent(new Event("input", { bubbles: true }));
      el.dispatchEvent(new Event("change", { bubbles: true }));
      return null;
    }
    default:
      return "refused";
  }
}

function scrollerOf(el: Elem): Element {
  for (let p = el.parentElement; p; p = p.parentElement) {
    if (p.scrollHeight > p.clientHeight && /auto|scroll/.test(getComputedStyle(p).overflowY)) return p;
  }
  return el.ownerDocument.scrollingElement ?? el.ownerDocument.documentElement;
}

function wouldSubmit(el: Elem): boolean {
  const c = el.closest("button,input") as HTMLButtonElement | HTMLInputElement | null;
  return !!c && !!c.form && (c.type === "submit" || c.type === "image");
}

function isEditable(el: Elem): boolean {
  if (el.tagName === "TEXTAREA") return true;
  if (el.tagName === "INPUT") return !["button", "submit", "image", "reset", "checkbox", "radio", "file", "range", "color", "hidden"].includes((el as HTMLInputElement).type);
  return el.isContentEditable;
}

function walk(): Item[] {
  const out: Item[] = [];
  let nodes = 0;
  const visit = (root: Document | ShadowRoot | Element, dx: number, dy: number) => {
    for (const el of root.children as unknown as Iterable<Elem>) {
      if (++nodes > MAX_NODES) return;
      if (el.tagName === "IFRAME") {
        const doc = sameOriginDoc(el as unknown as HTMLIFrameElement);
        const r = el.getBoundingClientRect();
        if (doc?.body) visit(doc.body, dx + r.x, dy + r.y);
        else if (doc === null) add(el, dx, dy, "frame");
        continue;
      }
      const closed = !el.shadowRoot && (chrome as any).dom?.openOrClosedShadowRoot?.(el);
      if (closed) {
        add(el, dx, dy, "opaque");
        continue;
      }
      if (el.matches(CANDIDATE)) add(el, dx, dy);
      if (el.shadowRoot) visit(el.shadowRoot, dx, dy);
      visit(el, dx, dy);
    }
  };
  const add = (el: Elem, dx: number, dy: number, kind?: "frame" | "opaque") => {
    const item = describe(el, dx, dy, kind, out.length);
    if (item) out.push(item);
  };
  if (document.body) visit(document.body, 0, 0);
  return out;
}

function sameOriginDoc(f: HTMLIFrameElement): Document | null {
  try {
    return f.contentDocument;
  } catch {
    return null;
  }
}

function describe(el: Elem, dx: number, dy: number, kind: "frame" | "opaque" | undefined, at: number): Item | null {
  const r = el.getBoundingClientRect();
  const view = el.ownerDocument.defaultView!;
  const onScreen = r.width > 0 && r.height > 0 && r.right > 0 && r.bottom > 0 && r.left < view.innerWidth && r.top < view.innerHeight;
  if (!onScreen || !el.checkVisibility({ opacityProperty: true, visibilityProperty: true, contentVisibilityAuto: true } as CheckVisibilityOptions)) return null;
  const rect: Item["rect"] = [Math.round(r.x + dx), Math.round(r.y + dy), Math.round(r.width), Math.round(r.height)];
  if (kind === "frame") return { el, role: "frame", name: clip(el.title), rect, at };
  const role = kind === "opaque" ? roleOf(el, "generic") : roleOf(el);
  if (isSecret(el)) return { el, role, name: "<redacted>", hint: "password", rect, at };
  const words = nameParts(el);
  const name = clip(words.join(" / "));
  return { el, role, name, state: stateOf(el), hint: hintOf(el, words.join(" ")), rect, at };
}

function clip(s: string | null | undefined): string {
  const t = (s ?? "").replace(/[\p{Cc}\p{Zl}\p{Zp}]/gu, " ").replace(/\s+/g, " ").trim();
  return [...t].slice(0, NAME_MAX).join("");
}

function roleOf(el: Elem, fallback?: string): string {
  const given = el.getAttribute("role")?.trim().toLowerCase();
  if (given && ROLES.has(given)) return given;
  if (fallback) return fallback;
  switch (el.tagName) {
    case "A":
      return "link";
    case "BUTTON":
    case "SUMMARY":
      return "button";
    case "SELECT":
      return "combobox";
    case "TEXTAREA":
      return "textbox";
    case "INPUT": {
      const t = (el as HTMLInputElement).type;
      if (t === "checkbox" || t === "radio") return t;
      if (t === "search") return "searchbox";
      return ["button", "submit", "image", "reset"].includes(t) ? "button" : "textbox";
    }
  }
  return el.isContentEditable ? "textbox" : "generic";
}

/** A label, then the rest in the plan's order. An editor's contents are never read. When visible text and an
 * aria-label disagree both are kept, so a label cannot hide what the button says. */
function nameParts(el: Elem): string[] {
  const doc = el.ownerDocument;
  const labels = [...((el as HTMLInputElement).labels ?? [])].map((l) => l.innerText).join(" ");
  const aria = el.getAttribute("aria-label");
  const by = (el.getAttribute("aria-labelledby") ?? "")
    .split(/\s+/)
    .map((id) => (id ? doc.getElementById(id)?.innerText ?? "" : ""))
    .join(" ");
  const text = isEditable(el) || el.tagName === "SELECT" ? "" : clip(el.innerText);
  const value = el.tagName === "INPUT" && !isEditable(el) ? (el as HTMLInputElement).value : "";
  const label = clip(labels) || clip(aria) || clip(by);
  if (label && text && !label.includes(text) && !text.includes(label)) return [text, label];
  return [label || text || clip(value) || clip(el.title) || clip(el.getAttribute("placeholder"))];
}

function stateOf(el: Elem): string | undefined {
  if ((el as HTMLButtonElement).disabled || el.getAttribute("aria-disabled") === "true") return "disabled";
  const checked = el.getAttribute("aria-checked") ?? el.getAttribute("aria-pressed");
  if (checked === "true") return "on";
  if (checked === "false") return "off";
  const t = (el as HTMLInputElement).type;
  if (el.tagName === "INPUT" && (t === "checkbox" || t === "radio")) return (el as HTMLInputElement).checked ? "on" : "off";
  if (el.getAttribute("aria-expanded") === "true") return "expanded";
  if (el.getAttribute("aria-selected") === "true") return "selected";
  return undefined;
}

/** One hint on the wire, the one that matters most for safety. */
function hintOf(el: Elem, words: string): string | undefined {
  if (!isEditable(el) && PAY.test(words)) return "pay";
  if (wouldSubmit(el)) return "submit";
  if (isEditable(el)) {
    const t = (el as HTMLInputElement).type;
    if (t === "search" || el.getAttribute("role") === "searchbox" || el.closest('[role=search],form[role=search]')) return "search";
    if (el.isContentEditable) return "compose";
  }
  return deepActiveElement(el.ownerDocument) === el ? "focused" : undefined;
}

function isSecret(el: Elem): boolean {
  const field = isEditable(el) || el.tagName === "SELECT";
  if (!field) return false;
  if ((el as HTMLInputElement).type === "password" || SECRET_AUTOCOMPLETE.test(el.getAttribute("autocomplete") ?? "")) return true;
  const form = el.closest("form");
  if (!form) return false;
  const about = [form.getAttribute("action"), form.getAttribute("aria-label"), form.querySelector("legend,h1,h2,h3")?.textContent].join(" ");
  return PAY_FORM.test(about) || LOGIN_FORM.test(about);
}

function deepActiveElement(doc: Document): Element | null {
  let a = doc.activeElement;
  while (a?.shadowRoot?.activeElement) a = a.shadowRoot.activeElement;
  return a;
}

function deepActive(items: Item[]): number {
  const a = deepActiveElement(document);
  return items.findIndex((i) => i.el === a);
}

if (!(globalThis as any).__cayPage) install();

export {};
