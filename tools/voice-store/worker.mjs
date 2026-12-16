// Takes donated recordings from Cay and puts them in a private R2 bucket. docs/adr/0028-voice-store.md
// says why it is built this way. Nothing is logged, and no address or name is stored.
//
//   PUT    /clips/<clip>   keep one recording
//   DELETE /clips/<clip>   delete one
//   DELETE /clips          delete every one from this donor, and refuse more from them
//
// Each request carries "Authorization: Bearer <donor id>", a random id the app made up. Whoever has it can
// only add or delete that donor's recordings. Nothing here reads a recording back out.

const UUID = "[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}";
const DONOR = new RegExp(`^Bearer (${UUID})$`);
const CLIP = new RegExp(`^/clips/((?:command|read[0-9]{1,4})_${UUID})$`);

// 30 s of 16-bit mono at 16 kHz, the longest the app records, after the 44 bytes of a WAV header.
const MOST_BYTES = 44 + 30 * 16000 * 2;
// Under the 10 GB that R2 stores for free.
const FULL_BYTES = 9e9;
const FULL = "full";

const say = (status) => new Response(null, { status });

export default {
  async fetch(request, env) {
    const donor = DONOR.exec(request.headers.get("Authorization") ?? "")?.[1];
    if (!donor) return say(401);
    const path = new URL(request.url).pathname;
    const clip = CLIP.exec(path)?.[1];
    const folder = `clips/${donor}/`;
    const gone = `gone/${donor}`;

    if (request.method === "DELETE" && path === "/clips") {
      // First, so a recording on its way is refused or cleared up by its own request.
      await env.CLIPS.put(gone, "");
      let found;
      do {
        found = await env.CLIPS.list({ prefix: folder });
        if (found.objects.length) await env.CLIPS.delete(found.objects.map((o) => o.key));
      } while (found.truncated);
      return say(204);
    }
    if (!clip) return say(404);
    if (request.method === "DELETE") {
      await env.CLIPS.delete(folder + clip);
      return say(204);
    }
    if (request.method !== "PUT") return say(405);

    // Deleting always works. Only adding can be closed, full or too fast.
    if (env.OPEN !== "yes") return say(503);
    const from = request.headers.get("CF-Connecting-IP") ?? "";
    if (!(await env.PER_ADDRESS.limit({ key: from })).success) return say(429);
    if (!(Number(request.headers.get("Content-Length")) <= MOST_BYTES)) return say(413);
    if (await env.CLIPS.head(gone)) return say(410);
    if (await env.CLIPS.head(FULL)) return say(507);
    const wav = await request.arrayBuffer();
    if (!isSpeech(wav)) return say(400);
    await env.CLIPS.put(folder + clip, wav);
    if (await env.CLIPS.head(gone)) {
      await env.CLIPS.delete(folder + clip);
      return say(410);
    }
    return say(204);
  },

  // Every hour: close the store before it costs money, and open it again once there is room.
  async scheduled(_event, env) {
    let bytes = 0;
    let cursor;
    do {
      const found = await env.CLIPS.list({ prefix: "clips/", cursor });
      for (const o of found.objects) bytes += o.size;
      cursor = found.truncated ? found.cursor : undefined;
    } while (cursor);
    if (bytes >= FULL_BYTES) await env.CLIPS.put(FULL, "");
    else await env.CLIPS.delete(FULL);
  },
};

// The one kind of WAV file the app writes.
function isSpeech(buffer) {
  if (buffer.byteLength <= 44 || buffer.byteLength > MOST_BYTES) return false;
  const v = new DataView(buffer);
  const tag = (at) => String.fromCharCode(...new Uint8Array(buffer, at, 4));
  return (
    tag(0) === "RIFF" &&
    tag(8) === "WAVE" &&
    tag(12) === "fmt " &&
    tag(36) === "data" &&
    v.getUint16(20, true) === 1 && // PCM
    v.getUint16(22, true) === 1 && // mono
    v.getUint32(24, true) === 16000 &&
    v.getUint16(34, true) === 16 &&
    v.getUint32(40, true) === buffer.byteLength - 44
  );
}
