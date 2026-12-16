// node --test tools/voice-store/worker.test.mjs
import assert from "node:assert/strict";
import { test } from "node:test";

import worker from "./worker.mjs";

const ANU = "11111111-1111-4111-8111-111111111111";
const RAVI = "22222222-2222-4222-8222-222222222222";
const ONE = "command_33333333-3333-4333-8333-333333333333";
const TWO = "read7_44444444-4444-4444-8444-444444444444";

// As much of R2 as the worker uses. It lists two at a time, so paging is tried.
class Bucket {
  kept = new Map();
  async put(key, body) {
    this.kept.set(key, body.byteLength ?? body.length);
    await this.afterPut?.(key);
  }
  async head(key) {
    return this.kept.has(key) ? {} : null;
  }
  async delete(keys) {
    for (const k of [keys].flat()) this.kept.delete(k);
  }
  async list({ prefix, cursor = "" }) {
    const keys = [...this.kept.keys()].filter((k) => k.startsWith(prefix) && k > cursor).sort();
    const page = keys.slice(0, 2);
    return {
      objects: page.map((key) => ({ key, size: this.kept.get(key) })),
      truncated: keys.length > 2,
      cursor: page.at(-1),
    };
  }
}

function store(changes = {}) {
  const PER_ADDRESS = { limit: async () => ({ success: true }) };
  return { OPEN: "yes", CLIPS: new Bucket(), PER_ADDRESS, ...changes };
}

function wav(samples, rate = 16000) {
  const b = Buffer.alloc(44 + samples * 2);
  b.write("RIFF", 0);
  b.writeUInt32LE(36 + samples * 2, 4);
  b.write("WAVEfmt ", 8);
  b.writeUInt32LE(16, 16);
  b.writeUInt16LE(1, 20);
  b.writeUInt16LE(1, 22);
  b.writeUInt32LE(rate, 24);
  b.writeUInt32LE(rate * 2, 28);
  b.writeUInt16LE(2, 32);
  b.writeUInt16LE(16, 34);
  b.write("data", 36);
  b.writeUInt32LE(samples * 2, 40);
  return b;
}

async function ask(env, method, path, donor, body) {
  const headers = donor ? { Authorization: `Bearer ${donor}` } : {};
  if (body) headers["Content-Length"] = String(body.length);
  const request = new Request(`https://store.test${path}`, { method, headers, body });
  return (await worker.fetch(request, env)).status;
}

const keys = (env) => [...env.CLIPS.kept.keys()].sort();

test("a recording is kept under its donor, and one donor can't touch another's", async () => {
  const env = store();
  assert.equal(await ask(env, "PUT", `/clips/${ONE}`, ANU, wav(320)), 204);
  assert.equal(await ask(env, "PUT", `/clips/${TWO}`, RAVI, wav(320)), 204);
  assert.equal(await ask(env, "DELETE", `/clips/${ONE}`, RAVI), 204);
  assert.deepEqual(keys(env), [`clips/${ANU}/${ONE}`, `clips/${RAVI}/${TWO}`]);
  assert.equal(await ask(env, "DELETE", `/clips/${ONE}`, ANU), 204);
  assert.deepEqual(keys(env), [`clips/${RAVI}/${TWO}`]);
});

test("deleting everything clears every page and refuses more from that donor", async () => {
  const env = store();
  for (let i = 0; i < 5; i++) {
    const clip = `read${i}_44444444-4444-4444-8444-444444444444`;
    assert.equal(await ask(env, "PUT", `/clips/${clip}`, ANU, wav(320)), 204);
  }
  await ask(env, "PUT", `/clips/${ONE}`, RAVI, wav(320));
  assert.equal(await ask(env, "DELETE", "/clips", ANU), 204);
  assert.deepEqual(keys(env), [`clips/${RAVI}/${ONE}`, `gone/${ANU}`]);
  assert.equal(await ask(env, "PUT", `/clips/${ONE}`, ANU, wav(320)), 410);
});

test("a recording that lands while everything is being deleted is deleted too", async () => {
  const env = store();
  env.CLIPS.afterPut = async (key) => {
    if (key.startsWith("clips/")) env.CLIPS.kept.set(`gone/${ANU}`, 0);
  };
  assert.equal(await ask(env, "PUT", `/clips/${ONE}`, ANU, wav(320)), 410);
  assert.deepEqual(keys(env), [`gone/${ANU}`]);
});

test("only the app's own kind of recording is kept", async () => {
  const env = store();
  const broken = wav(320);
  broken.write("OggS", 0);
  const cases = [
    [400, wav(0)],
    [400, wav(320, 44100)],
    [400, broken],
    [400, Buffer.from("not a recording")],
    [413, wav(30 * 16000 + 1)],
  ];
  for (const [status, body] of cases) {
    assert.equal(await ask(env, "PUT", `/clips/${ONE}`, ANU, body), status);
  }
  assert.equal(await ask(env, "PUT", `/clips/${ONE}`, ANU, wav(30 * 16000)), 204);
});

test("names and donors have to be the app's own kind", async () => {
  const env = store();
  for (const path of ["/", "/clips/", "/clips/x", `/clips/${ONE}/..`, `/clips/..%2F${ONE}`]) {
    assert.equal(await ask(env, "PUT", path, ANU, wav(320)), 404);
  }
  for (const donor of [null, "", "x", `${ANU}/..`]) {
    assert.equal(await ask(env, "DELETE", "/clips", donor), 401);
  }
  assert.equal(await ask(env, "GET", `/clips/${ONE}`, ANU), 405);
  assert.deepEqual(keys(env), []);
});

test("closed, hurried or full, it takes nothing but still deletes", async () => {
  const hurried = { limit: async () => ({ success: false }) };
  for (const [status, env] of [
    [503, store({ OPEN: "no" })],
    [429, store({ PER_ADDRESS: hurried })],
    [507, store()],
  ]) {
    await env.CLIPS.put(`clips/${ANU}/${TWO}`, "x");
    if (status === 507) await env.CLIPS.put("full", "");
    assert.equal(await ask(env, "PUT", `/clips/${ONE}`, ANU, wav(320)), status);
    assert.equal(await ask(env, "DELETE", `/clips/${TWO}`, ANU), 204);
    assert.ok(!keys(env).some((k) => k.startsWith("clips/")));
  }
});

test("it closes before it costs money, and opens again", async () => {
  const env = store();
  for (const n of [1, 2, 3]) env.CLIPS.kept.set(`clips/${ANU}/${n}`, 3e9);
  await worker.scheduled({}, env);
  assert.ok(keys(env).includes("full"));
  env.CLIPS.kept.delete(`clips/${ANU}/3`);
  await worker.scheduled({}, env);
  assert.ok(!keys(env).includes("full"));
});
