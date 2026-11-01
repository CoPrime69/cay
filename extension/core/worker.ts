// The service worker: keeps the native port open and answers cay.exe's requests. It builds every frame it
// sends from fixed fields, so nothing a page says can become a hello or choose what a frame is. It holds no
// page state. The wire format is docs/protocol.md.

const HOST = "in.sentiomind.cay";
const V = 1;
/** The oldest cay.exe this build works with. */
const MIN_APP = "0.0.0";
const CAPS = ["read", "act", "type", "tabs", "perm", "events"];
const MAX_REPLY = 16 * 1024;
const LOAD_WAIT_MS = 8000;

type Msg = Record<string, any>;

class Refusal extends Error {
  constructor(readonly code: string) {
    super(code);
  }
}

let port: chrome.runtime.Port | null = null;
let connecting = false;
let live = false; // hello.ok seen and nothing has ended it
let generation = 0; // a reply started before this changed belongs to a session that is over
let want = new Set<string>();
let attempt = 0;
let retry: ReturnType<typeof setTimeout> | undefined;

async function connect(): Promise<void> {
  if (port || connecting) return;
  connecting = true;
  try {
    const { profile } = await chrome.storage.local.get("profile");
    // With no profile named a hello could only be refused. Cay names it on first run (profile.ts).
    if (typeof profile !== "string" || port) return;
    const p = chrome.runtime.connectNative(HOST);
    port = p;
    p.onMessage.addListener(onFrame);
    p.onDisconnect.addListener(() => onLost(p));
    p.postMessage({
      v: V,
      id: 1,
      t: "hello",
      ext: chrome.runtime.getManifest().version,
      min_app: MIN_APP,
      profile,
      chrome: /Chrome\/([\d.]+)/.exec(navigator.userAgent)?.[1] ?? "0",
      caps: CAPS,
    });
  } finally {
    connecting = false;
  }
}

function onLost(p: chrome.runtime.Port): void {
  void chrome.runtime.lastError;
  if (port !== p) return;
  port = null;
  endSession();
  clearTimeout(retry);
  retry = setTimeout(() => void connect(), Math.min(2 ** attempt, 30) * 1000);
  attempt++;
}

function endSession(): void {
  live = false;
  generation++;
  want = new Set();
}

function onFrame(m: Msg): void {
  if (typeof m !== "object" || m === null || m.v !== V) return;
  switch (m.t) {
    case "hello.ok":
      if (m.id !== 1 || typeof m.session !== "string") return;
      endSession();
      live = true;
      attempt = 0;
      want = new Set(Array.isArray(m.want_events) ? m.want_events : []);
      return;
    case "hello.fail":
      if (m.id === 1) endSession();
      return;
    case "error":
      // The bridge lost cay.exe. It replays the hello on the next connection, whose hello.ok comes here.
      if (m.code === "cay_down") endSession();
      return;
  }
  if (live && Number.isSafeInteger(m.id) && m.id > 0 && typeof m.t === "string") void answer(m);
}

async function answer(m: Msg): Promise<void> {
  const started = generation;
  let reply: Msg;
  try {
    const handler = handlers.get(m.t);
    if (!handler) throw new Refusal("unknown_type");
    // The envelope comes last, so what a handler returned cannot replace it.
    reply = { ...(await handler(m)), v: V, id: m.id, t: `${m.t}.ok` };
    if (new TextEncoder().encode(JSON.stringify(reply)).length > MAX_REPLY) throw new Refusal("too_large");
  } catch (e) {
    const code = e instanceof Refusal ? e.code : "adapter_failed";
    reply = { v: V, id: m.id, t: "error", code, msg_len: e instanceof Refusal ? 0 : String(e).length };
  }
  if (started === generation) port?.postMessage(reply);
}

function event(kind: string, fields: Msg): void {
  if (live && want.has(kind)) port?.postMessage({ ...fields, v: V, id: 0, t: "event", kind });
}

/** Runs a request in the tab's content script, injecting it first if needed. */
async function inPage(tab: unknown, req: Msg): Promise<Msg> {
  if (!Number.isSafeInteger(tab)) throw new Refusal("no_tab");
  const target = { tabId: tab as number };
  const call = async () =>
    (
      await chrome.scripting.executeScript({
        target,
        world: "ISOLATED",
        func: (q: Msg) => (globalThis as any).__cayPage?.handle(q) ?? null,
        args: [req],
      })
    )[0]?.result as Msg | null;
  try {
    let out = await call();
    if (out === null || out === undefined) {
      await chrome.scripting.executeScript({ target, world: "ISOLATED", files: ["page.js"] });
      out = await call();
    }
    if (!out) throw new Refusal("adapter_failed");
    if (typeof out.err === "string") throw new Refusal(out.err);
    return out;
  } catch (e) {
    if (e instanceof Refusal) throw e;
    const text = String(e);
    if (/No tab with id/i.test(text)) throw new Refusal("no_tab");
    if (/Cannot access|permission/i.test(text)) throw new Refusal("no_permission");
    if (/frame.*(removed|closed)|showing error page/i.test(text)) throw new Refusal("stale_version");
    throw e;
  }
}

async function opened(): Promise<number[]> {
  return ((await chrome.storage.session.get("opened")).opened as number[] | undefined) ?? [];
}

async function setOpened(tabs: number[]): Promise<void> {
  await chrome.storage.session.set({ opened: tabs });
}

function tabErr<T>(p: Promise<T>): Promise<T> {
  return p.catch(() => {
    throw new Refusal("no_tab");
  });
}

/** Resolves once the tab has loaded, or after the wait; its id must reach cay.exe either way. */
function loaded(tab: number): Promise<void> {
  return new Promise((done) => {
    const finish = () => {
      clearTimeout(timer);
      chrome.tabs.onUpdated.removeListener(watch);
      chrome.tabs.onRemoved.removeListener(finish);
      done();
    };
    const watch = (id: number, info: { status?: string }) => {
      if (id === tab && info.status === "complete") finish();
    };
    const timer = setTimeout(finish, LOAD_WAIT_MS);
    chrome.tabs.onUpdated.addListener(watch);
    chrome.tabs.onRemoved.addListener(finish);
  });
}

const handlers = new Map<string, (m: Msg) => Promise<Msg>>([
  [
    "tabs.list",
    async (m) => {
      const focused = await chrome.windows.getLastFocused().catch(() => null);
      const tabs = (await chrome.tabs.query({})).filter((t) => {
        if (typeof m.site !== "string") return true;
        try {
          return new URL(t.url ?? "").hostname === m.site;
        } catch {
          return false;
        }
      });
      return {
        tabs: tabs.map((t) => ({
          tab: t.id,
          url: t.url ?? "",
          title_len: (t.title ?? "").length,
          ...(m.want_titles === true ? { title: t.title ?? "" } : {}),
          // At most one: the tab in front in the window last in front.
          active: t.active && t.windowId === focused?.id,
        })),
      };
    },
  ],
  [
    "tabs.open",
    async (m) => {
      let url: URL;
      try {
        url = new URL(m.url);
      } catch {
        throw new Refusal("refused");
      }
      if (!["https:", "http:"].includes(url.protocol) || url.username || url.password) throw new Refusal("refused");
      const tab = await chrome.tabs.create({ url: url.href, active: m.background !== true });
      await setOpened([...(await opened()), tab.id!]);
      await loaded(tab.id!);
      return { tab: tab.id };
    },
  ],
  [
    "tabs.focus",
    async (m) => {
      const tab = await tabErr(chrome.tabs.update(m.tab, { active: true }));
      await chrome.windows.update(tab!.windowId, { focused: true });
      return {};
    },
  ],
  [
    "tabs.close",
    async (m) => {
      const mine = await opened();
      if (!mine.includes(m.tab)) throw new Refusal("no_tab");
      await tabErr(chrome.tabs.remove(m.tab));
      return {};
    },
  ],
  [
    "page.read",
    async (m) => {
      // `text` and `state` come with their first user (docs/protocol.md).
      if (m.kind !== "elements") throw new Refusal("unknown_type");
      return inPage(m.tab, { t: m.t, max_elems: m.max_elems, max_tokens: m.max_tokens });
    },
  ],
  ["page.act", (m) => inPage(m.tab, { t: m.t, version: m.version, actions: m.actions })],
  ["page.type", (m) => inPage(m.tab, { t: m.t, version: m.version, id: m.elem, text: m.text, mode: m.mode })],
  ["page.wait", (m) => inPage(m.tab, { t: m.t, until: m.until, timeout_ms: m.timeout_ms })],
  [
    "page.verify",
    async () => {
      throw new Refusal("adapter_missing");
    },
  ],
  [
    "adapter.run",
    async () => {
      throw new Refusal("adapter_missing");
    },
  ],
  [
    "perm.request",
    async (m) => {
      if (!validOrigin(m.origin)) throw new Refusal("refused");
      await chrome.windows.create({
        url: chrome.runtime.getURL(`perm.html#${encodeURIComponent(m.origin)}`),
        type: "popup",
        width: 420,
        height: 240,
      });
      return {};
    },
  ],
  ["ping", async () => ({ rss_kb: Math.round(((performance as any).memory?.usedJSHeapSize ?? 0) / 1024) })],
]);

function validOrigin(o: unknown): o is string {
  return typeof o === "string" && /^https:\/\/[a-z0-9.-]+(:\d+)?$/.test(o);
}

chrome.runtime.onMessage.addListener((m: Msg, sender) => {
  if (sender.id !== chrome.runtime.id || typeof m !== "object" || m === null) return;
  if (m.e === "changed" && sender.tab?.id !== undefined && sender.frameId === 0 && Number.isSafeInteger(m.version)) {
    event("page.changed", { tab: sender.tab.id, version: m.version });
  } else if (m.e === "denied" && !sender.tab?.url?.startsWith("http") && sender.url?.startsWith(chrome.runtime.getURL("perm.html")) && validOrigin(m.origin)) {
    event("perm.denied", { origin: m.origin });
  }
});

chrome.tabs.onRemoved.addListener((tab) => {
  event("tab.closed", { tab });
  void opened().then((mine) => (mine.includes(tab) ? setOpened(mine.filter((t) => t !== tab)) : undefined));
});

chrome.permissions.onAdded.addListener((p) => {
  for (const o of p.origins ?? []) event("perm.granted", { origin: o.replace(/\/\*$/, "") });
});

chrome.storage.onChanged.addListener((changes, area) => {
  if (area === "local" && "profile" in changes) {
    const p = port;
    port = null;
    p?.disconnect();
    endSession();
    void connect();
  }
});

chrome.runtime.onStartup.addListener(() => void connect());
chrome.runtime.onInstalled.addListener(() => void connect());
// Catches a worker that was restarted with no port open.
void chrome.alarms.create("cay-connect", { periodInMinutes: 1 });
chrome.alarms.onAlarm.addListener(() => void connect());
void connect();

export {};
