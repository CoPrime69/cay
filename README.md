# Cay

Cay is an open-source, local-first voice-and-text agent for Windows with a "dynamic island" UI.
Press a hotkey, say or type a task, and Cay does it on your PC: files, apps, display, audio,
Wi-Fi, Steam and your own Chrome profiles. Routing, speech and drafting run on your machine;
what you say, type or see goes only to the services you ask Cay to use.

Speech can be sent to OpenAI instead, on your own API key, if you turn that on
([cloud speech](docs/cloud-speech.md)). A model you pick can work out bigger goals step by step, and then
it gets what the window shows ([planner](docs/cloud-speech.md#a-planner-of-your-choice)). Both are off by
default.

**Status:** early development (milestone M0). Nothing here is usable yet.

## Principles

- Under 1 second per step on the baseline laptop; at most 2 GB of system RAM in every state.
- No cloud model unless you turn on cloud speech or pick a planner, no account, no telemetry.
- Anything that leaves as you (a message, an email, a post) is shown in full and sent only when
  you say "send it". Deletes go to the Recycle Bin, with undo.

## Building

Cay needs Rust (the version in `rust-toolchain.toml`) and the Visual Studio C++ build tools on Windows.

```
cargo build --workspace
cargo test --workspace
```

## Licence

Apache-2.0. See [LICENSE](LICENSE) and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
