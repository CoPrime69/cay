// Runs the built extension in Playwright's own Chromium with a temporary profile, against local pages.
// The native port is faked inside the real service worker, so nothing here needs a registry key or a bridge.
import { cpSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer, type Server } from "node:http";
import { tmpdir } from "node:os";
import { extname, join, normalize, resolve } from "node:path";
import { chromium, type BrowserContext, type Page, type Worker } from "@playwright/test";

const root = resolve(import.meta.dirname, "..");
export const pages = resolve(root, "..", "evals", "pages");
export const dist = join(root, "dist");

export type Frame = Record<string, any>;

export class Rig {
  ctx!: BrowserContext;
  sw!: Worker;
  extId!: string;
  base!: string;
  private dir!: string;
  private server!: Server;
  private nextId = 100;

  /** Uses a copy of dist/ that may also run on 127.0.0.1; the real manifest grants no local host. */
  static async start(opts: { connect?: boolean; profile?: string } = {}): Promise<Rig> {
    const r = new Rig();
    r.dir = mkdtempSync(join(tmpdir(), "cay-ext-"));
    const ext = join(r.dir, "ext");
    cpSync(dist, ext, { recursive: true });
    const mf = JSON.parse(readFileSync(join(ext, "manifest.json"), "utf8"));
    mf.host_permissions.push("http://127.0.0.1/*");
    writeFileSync(join(ext, "manifest.json"), JSON.stringify(mf));
    r.server = createServer((req, res) => {
      const path = normalize(decodeURIComponent(new URL(req.url!, "http://x").pathname));
      const file = join(pages, path);
      if (!file.startsWith(pages) || extname(file) !== ".html" || !existsSync(file)) {
        res.writeHead(404).end();
        return;
      }
      res.writeHead(200, { "content-type": "text/html; charset=utf-8" }).end(readFileSync(file));
    });
    await new Promise<void>((ok) => r.server.listen(0, "127.0.0.1", ok));
    r.base = `http://127.0.0.1:${(r.server.address() as { port: number }).port}`;
    r.ctx = await chromium.launchPersistentContext(join(r.dir, "profile"), {
      channel: "chromium",
      headless: true,
      args: [`--disable-extensions-except=${ext}`, `--load-extension=${ext}`],
    });
    // Nothing leaves the machine, whatever a page or the extension asks for.
    await r.ctx.route(
      (u) => u.hostname !== "127.0.0.1" && u.protocol.startsWith("http"),
      (route) => route.abort(),
    );
    r.sw = r.ctx.serviceWorkers()[0] ?? (await r.ctx.waitForEvent("serviceworker"));
    r.extId = new URL(r.sw.url()).host;
    await r.installFakePort();
    if (opts.connect !== false) {
      await r.setProfile(opts.profile ?? "Profile 2");
      await r.waitFrames((f) => f.some((x) => x.t === "hello"));
      await r.helloOk();
    }
    return r;
  }

  async stop(): Promise<void> {
    await this.ctx.close();
    this.server.close();
    rmSync(this.dir, { recursive: true, force: true });
  }

  /** Replaces connectNative in the worker; every port opened and frame posted is recorded. */
  async installFakePort(): Promise<void> {
    await this.sw.evaluate(() => {
      const t: any = ((self as any).__t = { ports: [], frames: [], names: [] });
      (chrome.runtime as any).connectNative = (name: string) => {
        t.names.push(name);
        const listen = () => {
          const fns: any[] = [];
          return { addListener: (f: any) => fns.push(f), fns };
        };
        const port: any = {
          onMessage: listen(),
          onDisconnect: listen(),
          postMessage: (m: any) => t.frames.push(JSON.parse(JSON.stringify({ ...m, __port: t.ports.indexOf(port) }))),
          disconnect: () => {},
        };
        t.ports.push(port);
        return port;
      };
    });
  }

  async setProfile(name: string): Promise<void> {
    const p = await this.ctx.newPage();
    await p.goto(`chrome-extension://${this.extId}/profile.html#${encodeURIComponent(name)}`).catch(() => {});
    await p.waitForEvent("close", { timeout: 3000 }).catch(() => {});
    if (!p.isClosed()) await p.close();
  }

  frames(): Promise<Frame[]> {
    return this.sw.evaluate(() => (self as any).__t.frames);
  }

  portCount(): Promise<number> {
    return this.sw.evaluate(() => (self as any).__t.ports.length);
  }

  async waitFrames(pred: (f: Frame[]) => boolean, ms = 8000): Promise<Frame[]> {
    const end = Date.now() + ms;
    for (;;) {
      const f = await this.frames();
      if (pred(f)) return f;
      if (Date.now() > end) throw new Error(`frames never matched: ${JSON.stringify(f).slice(0, 800)}`);
      await new Promise((r) => setTimeout(r, 25));
    }
  }

  /** Delivers a frame from "the bridge" to the newest port. */
  emit(frame: Frame): Promise<void> {
    return this.sw.evaluate((m) => {
      const t = (self as any).__t;
      for (const f of t.ports.at(-1).onMessage.fns) f(m);
    }, frame);
  }

  /** Ends the newest port, as Chrome does when the host exits. */
  dropPort(): Promise<void> {
    return this.sw.evaluate(() => {
      const t = (self as any).__t;
      for (const f of t.ports.at(-1).onDisconnect.fns) f();
    });
  }

  async helloOk(session = "s1"): Promise<void> {
    await this.emit({
      v: 1,
      id: 1,
      t: "hello.ok",
      app: "1.0.0",
      min_ext: "0.0.0",
      session,
      want_events: ["page.changed", "tab.closed", "perm.granted", "perm.denied"],
    });
  }

  /** Sends a request as cay.exe would and returns its reply frame. */
  async ask(t: string, fields: Frame = {}, ms = 8000): Promise<Frame> {
    const id = this.nextId++;
    await this.emit({ v: 1, id, t, ...fields });
    const all = await this.waitFrames((f) => f.some((x) => x.id === id), ms);
    return all.find((x) => x.id === id)!;
  }

  /** Opens a fixture in a page and returns it with its tab id. */
  async open(path: string): Promise<{ page: Page; tab: number }> {
    const page = await this.ctx.newPage();
    await page.setViewportSize({ width: 1000, height: 700 });
    const url = `${this.base}/${path}`;
    await page.goto(url);
    const tab = await this.sw.evaluate(async (u) => (await chrome.tabs.query({ url: u + "*" })).at(-1)!.id!, url);
    return { page, tab };
  }

  async read(tab: number, extra: Frame = {}): Promise<Frame> {
    const r = await this.ask("page.read", { tab, kind: "elements", max_elems: 60, max_tokens: 250, ...extra });
    if (r.t !== "page.read.ok") throw new Error(`read failed: ${JSON.stringify(r)}`);
    return r;
  }
}

export function byName(list: Frame, name: string): Frame {
  const e = list.elems.find((x: Frame) => x.name === name);
  if (!e) throw new Error(`no element ${name} in ${JSON.stringify(list.elems.map((x: Frame) => x.name))}`);
  return e;
}
