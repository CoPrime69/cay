# ADR-0028: A small store for donated recordings

- Status: accepted, switched off
- Date: 2026-12-17
- Deciders: CoPrime69 (sign-off)

## Context

Voice donation keeps recordings on the user's own PC. To train Cay's speech model they have to reach the
maintainer, at no cost, without a password in the app, and the user has to be able to take them back.

## Decision

- A Cloudflare Worker (`tools/voice-store`) puts each recording in a private R2 bucket. It can add and delete.
  It has no way to read one back out.
- The donor's random id is the only credential. It is made on the PC, and can do nothing but add or delete that
  donor's recordings.
- A recording goes a day after it was made, and only if it was made after the user agreed to sending. The time
  it was made stays on the PC.
- What the user deletes is written down on the PC first, and asked for until the store confirms it. Turning
  donation off deletes everything under the id, and the store then refuses that id.
- The store closes at 9 GB, before R2 costs money. Recordings expire after 12 months by a rule on the bucket.
- It is off in two places: `STORE` in `donate/send.rs` has no address, and `OPEN` in `wrangler.toml` is "no".

## Rejected

- **A password in the app.** Anyone could take it out and read or delete every recording.
- **Uploading to Hugging Face.** It needs such a password. A second copy there would also be one more place to
  delete from, so training reads from the bucket.
- **Sending at once.** The user would have no time to listen first.

## Consequences

- Anyone can make up an id and send noise. The store takes only short 16 kHz WAV files and limits each network
  address, and training has to check what it uses.
- Someone who loses the id, by removing Cay first, can't delete what they sent. It goes after 12 months.
- Turning it on is one change: publish [the privacy policy](../voice-donation-privacy.md), set both switches,
  and Cay asks everyone who donates to agree to the new text.
