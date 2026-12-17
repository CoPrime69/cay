# ADR-0026: Optional cloud speech on the user's own OpenAI key

- Status: accepted
- Date: 2026-12-17
- Deciders: CoPrime69
- Spike: none; measured on 160 synthetic clips ([benchmarks](../benchmarks.md))

## Context

Cay promised no cloud model and no API key. Its own speech model, Srota, mishears too much: on synthetic
Indian voices it gets 17.6% of English words and 37.3% of Hinglish words wrong. Making it better takes
months of training data. People who accept sending their commands to a service should not have to wait.

## Options

1. **The user's own OpenAI API key, off by default** (recommended). Word errors fall to 1.4% and 9.2%. An
   answer takes about 0.6 s, where Srota takes about 0.1 s. $0.0045 a minute, billed to the user. No RAM.
   Breaks the "no cloud" promise for whoever turns it on. One module to take out.
2. **A ChatGPT or Claude subscription.** Not possible: OpenAI's route for open-source apps leaves out audio,
   and Anthropic does not let other apps use its plan logins.
3. **A key that ships with Cay.** Anyone could take it out of the program, and one person would pay.
4. **Srota only.** Keeps the promise as it was, and the errors.

## Decision

Option 1, and Srota stays the default for everyone. `crates/cay-app/src/cloud.rs` is the only code that
reaches a cloud model, and these hold:

- It is off until the user turns it on, in Settings, the tray or with `--cloud-speech on`, and the tray line says where the audio goes
  and who pays.
- Only the audio of a hotkey press goes out, with a fixed prompt and a fixed list of app names. Nothing from
  the screen, files, typed text, contacts or memory.
- The key is kept in Windows Credential Manager, never in a file, a log or a command line.
- With no key, no credit or no answer, Srota takes the same audio and the island says so.
- The words that come back pass the same rules and cards as any others. "Send it" is still needed.
- They are never stored, and never used to train, pick or check anything for Cay's own speech model. OpenAI's
  terms forbid using its output to build a competing model.

## Consequences

- The README and CONTRIBUTING now say "no cloud model unless you turn one on". The website has to say so
  before a release has this.
- Audio goes out while the user speaks, about once a second, so a command taken back has usually been heard
  by OpenAI already, and a command costs three to five times what one send at the end would.
- Routing and drafting still have no cloud option. Adding one needs its own ADR. Planning has had one since
  [ADR-0027](0027-planner.md), so `cloud.rs` is no longer the only code that can reach a cloud model.
