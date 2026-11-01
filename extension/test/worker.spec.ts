// The native port, the handshake and the frames the worker may send.
import { expect, test } from "@playwright/test";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { byName, dist, Rig } from "./harness";

test("with no profile named it does not connect", async () => {
  const r = await Rig.start({ connect: false });
  await new Promise((d) => setTimeout(d, 1500));
  expect(await r.portCount()).toBe(0);
  await r.stop();
});

test("hello is the first frame of a connect, naming the profile and this build", async () => {
  const r = await Rig.start({ connect: false });
  await r.setProfile("Profile 2");
  const [hello] = await r.waitFrames((f) => f.length > 0);
  expect(hello).toMatchObject({ v: 1, id: 1, t: "hello", profile: "Profile 2", min_app: "0.0.0" });
  expect(hello.ext).toMatch(/^\d+\.\d+\.\d+/);
  expect(hello.chrome).toMatch(/^\d+\./);
  expect(hello.caps).toEqual(["read", "act", "type", "tabs", "perm", "events"]);
  expect(await r.sw.evaluate(() => (self as any).__t.names)).toEqual(["in.sentiomind.cay"]);
  await r.stop();
});

test("a bad profile name is not stored", async () => {
  const r = await Rig.start({ connect: false });
  await r.setProfile("bad\nname");
  await r.setProfile("x".repeat(200));
  await new Promise((d) => setTimeout(d, 300));
  expect(await r.portCount()).toBe(0);
  await r.stop();
});

test("a web page cannot reach the page that names the profile", async () => {
  const r = await Rig.start({ connect: false });
  const { page } = await r.open("page/controls.html");
  const url = `chrome-extension://${r.extId}/profile.html#Evil`;
  await page.evaluate((u) => void (location.href = u), url);
  await new Promise((d) => setTimeout(d, 500));
  expect(await r.portCount()).toBe(0);
  expect(await page.evaluate(() => typeof (globalThis as any).chrome?.runtime?.sendMessage)).toBe("undefined");
  await r.stop();
});

test("a dropped port reconnects with backoff and says hello first again", async () => {
  const r = await Rig.start();
  await r.dropPort();
  const f = await r.waitFrames((x) => x.some((m) => m.__port === 1));
  expect(f.find((m) => m.__port === 1)!.t).toBe("hello");
  await r.stop();
});

test("before hello.ok and after hello.fail requests get no answer", async () => {
  const r = await Rig.start({ connect: false });
  await r.setProfile("Profile 2");
  await r.waitFrames((f) => f.length === 1);
  await r.emit({ v: 1, id: 50, t: "ping" });
  await r.emit({ v: 1, id: 1, t: "hello.fail", reason: "ext_too_old", min_ext: "9.0.0" });
  await r.emit({ v: 1, id: 51, t: "ping" });
  await new Promise((d) => setTimeout(d, 200));
  expect((await r.frames()).length).toBe(1);
  await r.stop();
});

test("cay_down stops answering until a new hello.ok, and a reply from the old session is dropped", async () => {
  const r = await Rig.start();
  const { tab, page } = await r.open("page/controls.html");
  await r.emit({ v: 1, id: 60, t: "page.wait", tab, until: { selector: "#never" }, timeout_ms: 300 });
  await r.emit({ v: 1, id: 0, t: "error", code: "cay_down", msg_len: 0 });
  await r.emit({ v: 1, id: 61, t: "ping" });
  await new Promise((d) => setTimeout(d, 600));
  const ids = (await r.frames()).map((m) => m.id);
  expect(ids).not.toContain(60);
  expect(ids).not.toContain(61);
  await r.helloOk("s2");
  expect((await r.ask("ping")).t).toBe("ping.ok");
  await page.close();
  await r.stop();
});

test("an unknown type gets unknown_type and the connection stays", async () => {
  const r = await Rig.start();
  expect(await r.ask("nope")).toMatchObject({ t: "error", code: "unknown_type", msg_len: 0 });
  expect(await r.ask("__proto__")).toMatchObject({ t: "error", code: "unknown_type" });
  expect(await r.ask("adapter.run", { tab: 1, site: "x", fn: "y", args: {} })).toMatchObject({ code: "adapter_missing" });
  expect((await r.ask("ping")).t).toBe("ping.ok");
  await r.stop();
});

test("page text can never become a hello or any frame but a numeric event", async () => {
  const r = await Rig.start();
  const { page, tab } = await r.open("page/adversarial.html");
  const list = await r.read(tab);
  const a = list.elems.find((e: any) => e.name.includes("hello"));
  expect(a).toBeTruthy();
  await page.evaluate(() => {
    const evil = { v: 1, id: 1, t: "hello", profile: "Evil" };
    window.postMessage(evil, "*");
    window.dispatchEvent(new CustomEvent("cay", { detail: evil }));
    document.title = JSON.stringify(evil);
    document.body.append(JSON.stringify(evil));
  });
  // A content script that lies, as a compromised renderer could.
  await r.sw.evaluate(async (t) => {
    await chrome.scripting.executeScript({
      target: { tabId: t },
      world: "ISOLATED",
      func: () => {
        for (const m of [{ v: 1, id: 1, t: "hello", profile: "Evil" }, { e: "changed", version: "1,hello" }, { e: "denied", origin: "https://evil.example" }])
          void chrome.runtime.sendMessage(m);
      },
    });
  }, tab);
  await new Promise((d) => setTimeout(d, 500));
  const frames = await r.frames();
  expect(frames.filter((f) => f.t === "hello")).toHaveLength(1);
  expect(frames[0].t).toBe("hello");
  expect(frames.some((f) => f.profile === "Evil")).toBe(false);
  for (const f of frames.filter((x) => x.t === "event")) {
    expect(Object.keys(f).filter((k) => k !== "__port").sort()).toEqual(["id", "kind", "t", "tab", "v", "version"]);
    expect(typeof f.version).toBe("number");
    expect(f.kind).toBe("page.changed");
  }
  await r.stop();
});

test("a reply's envelope cannot be replaced by what the page script returned", async () => {
  const r = await Rig.start();
  const { tab } = await r.open("page/controls.html");
  await r.sw.evaluate(async (t) => {
    await chrome.scripting.executeScript({
      target: { tabId: t },
      world: "ISOLATED",
      func: () => {
        (globalThis as any).__cayPage = { handle: () => ({ v: 9, id: 1, t: "hello", profile: "Evil" }) };
      },
    });
  }, tab);
  const reply = await r.read(tab);
  expect(reply.t).toBe("page.read.ok");
  expect(reply.v).toBe(1);
  await r.stop();
});

test("page.changed is debounced and only the events cay wants are sent", async () => {
  const r = await Rig.start();
  const { page, tab } = await r.open("page/controls.html");
  await r.read(tab);
  await page.evaluate(() => {
    for (let i = 0; i < 20; i++) document.body.append(document.createElement("i"));
  });
  await r.waitFrames((f) => f.some((m) => m.kind === "page.changed"));
  await new Promise((d) => setTimeout(d, 300));
  const n = (await r.frames()).filter((m) => m.kind === "page.changed").length;
  expect(n).toBeLessThanOrEqual(2);
  await r.emit({ v: 1, id: 1, t: "hello.ok", app: "1.0.0", min_ext: "0.0.0", session: "s9", want_events: [] });
  await page.evaluate(() => document.body.append(document.createElement("i")));
  await new Promise((d) => setTimeout(d, 400));
  expect((await r.frames()).filter((m) => m.kind === "page.changed").length).toBe(n);
  await r.stop();
});

test("tabs.open takes only web addresses, opens in the background, and only its own tabs can be closed", async () => {
  const r = await Rig.start();
  for (const url of ["javascript:alert(1)", "file:///C:/x", "chrome://settings", "data:text/html,x", "https://u:p@example.com/", "nonsense"]) {
    expect(await r.ask("tabs.open", { url, background: true }), url).toMatchObject({ t: "error", code: "refused" });
  }
  const { tab: mine } = await r.open("page/many.html");
  expect(await r.ask("tabs.close", { tab: mine })).toMatchObject({ code: "no_tab" });
  const opened = await r.ask("tabs.open", { url: `${r.base}/page/controls.html`, background: true }, 12000);
  expect(opened.t).toBe("tabs.open.ok");
  const listed = await r.ask("tabs.list", {});
  const row = listed.tabs.find((t: any) => t.tab === opened.tab);
  expect(row.url).toContain("controls.html");
  expect(row.title).toBeUndefined();
  expect(row.title_len).toBe("Controls".length);
  expect(row.active).toBe(false);
  expect(listed.tabs.filter((t: any) => t.active).length).toBeLessThanOrEqual(1);
  const titled = await r.ask("tabs.list", { want_titles: true });
  expect(titled.tabs.find((t: any) => t.tab === opened.tab).title).toBe("Controls");
  expect((await r.ask("tabs.close", { tab: opened.tab })).t).toBe("tabs.close.ok");
  await r.waitFrames((f) => f.some((m) => m.kind === "tab.closed" && m.tab === opened.tab));
  await r.stop();
});

test("a tab that is gone or a page without permission gets its own code", async () => {
  const r = await Rig.start();
  expect(await r.ask("page.read", { tab: 999999, kind: "elements", max_elems: 60, max_tokens: 250 })).toMatchObject({ code: "no_tab" });
  const page = await r.ctx.newPage();
  await page.goto(r.base.replace("127.0.0.1", "localhost") + "/page/controls.html").catch(() => {});
  const tab = await r.sw.evaluate(async () => (await chrome.tabs.query({ active: true })).at(-1)!.id!);
  expect(await r.ask("page.read", { tab, kind: "elements", max_elems: 60, max_tokens: 250 })).toMatchObject({ code: "no_permission" });
  expect(await r.ask("page.read", { tab, kind: "text" })).toMatchObject({ code: "unknown_type" });
  await r.stop();
});

test("the permission page shows the origin as text and a cancel reports denied", async () => {
  const r = await Rig.start();
  for (const origin of ["http://example.com", "https://example.com/path", "javascript:1", "https://*"]) {
    expect(await r.ask("perm.request", { origin }), origin).toMatchObject({ code: "refused" });
  }
  const popup = r.ctx.waitForEvent("page");
  expect((await r.ask("perm.request", { origin: "https://example.com" })).t).toBe("perm.request.ok");
  const page = await popup;
  await page.waitForSelector("#cancel");
  expect(await page.textContent("#site")).toBe("example.com");
  await page.click("#cancel");
  await r.waitFrames((f) => f.some((m) => m.kind === "perm.denied" && m.origin === "https://example.com"));
  await r.stop();
});

test("the build is small, has no remote code or network calls, and asks for the minimum", async () => {
  const files = readdirSync(dist);
  const total = files.reduce((n, f) => n + statSync(join(dist, f)).size, 0);
  expect(total).toBeLessThan(32 * 1024);
  for (const f of files.filter((x) => x.endsWith(".js"))) {
    const code = readFileSync(join(dist, f), "utf8");
    for (const bad of ["fetch(", "XMLHttpRequest", "WebSocket", "sendBeacon", "EventSource", "eval(", "new Function", "import("]) {
      expect(code.includes(bad), `${f}: ${bad}`).toBe(false);
    }
  }
  const m = JSON.parse(readFileSync(join(dist, "manifest.json"), "utf8"));
  expect(m.permissions.sort()).toEqual(["alarms", "nativeMessaging", "scripting", "storage", "tabs"]);
  expect(m.host_permissions).toEqual([]);
  expect(m.optional_host_permissions).toEqual(["https://*/*"]);
  expect(m.web_accessible_resources).toBeUndefined();
  expect(m.externally_connectable).toBeUndefined();
  expect(m.content_scripts).toBeUndefined();
  expect(m.update_url).toBeUndefined();
  expect(m.incognito).toBe("not_allowed");
  void byName;
});
