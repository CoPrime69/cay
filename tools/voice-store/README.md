# Voice store

The Cloudflare Worker that takes donated recordings. It isn't deployed. [ADR-0028](../../docs/adr/0028-voice-store.md)
says how it works and why.

```
node --test tools/voice-store/worker.test.mjs
```

## Turning it on

1. Make sure anyone can open [the privacy policy](../../docs/voice-donation-privacy.md), and that it is still true.
2. In this folder, signed in to Cloudflare with `npx wrangler login`:

   ```
   npx wrangler r2 bucket create cay-voice
   npx wrangler r2 bucket lifecycle add cay-voice expire --expire-days 365
   npx wrangler deploy
   ```

   R2 may ask for a card. Whether the free plan allows the rate limit in `wrangler.toml` isn't confirmed.
3. Try a deletion against the real address, then set `OPEN = "yes"` and deploy again.
4. Set `STORE` in `crates/cay-app/src/donate/send.rs` to the address, and release.
