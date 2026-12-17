# Cay

Cay is an open-source, local-first voice-and-text agent for Windows with a "dynamic island" UI.
Press a hotkey, say or type a task, and Cay does it on your PC: files, apps, display, audio,
Wi-Fi, Steam and your own Chrome profiles. Routing and speech run on your machine;
what you say, type or see goes only to the services you ask Cay to use.

Speech can be sent to OpenAI instead, on your own API key, if you turn that on
([cloud speech](docs/cloud-speech.md)). A model you pick can work out bigger goals step by step, and then
it gets your words, some while you still speak, and what the window shows ([planner](docs/cloud-speech.md#a-planner-of-your-choice)). Both are off by
default.

**Status:** the first release, v0.1.0, is being prepared. Cay opens apps and games, handles files, arranges
windows, changes display and sound, and works on web pages. It can't message someone by name or write
email yet. [CHANGELOG.md](CHANGELOG.md) lists what it does.

## Install

For Windows 10 (1809 or later) and 11, 64-bit.

1. Once v0.1.0 is out, get the installer or the zip from the [Releases page](https://github.com/CoPrime69/cay/releases).
   Both are about 10 MB, and neither needs admin rights. With the zip, unzip it anywhere and start `cay.exe`.
2. Cay is not code-signed yet, so SmartScreen warns. Choose **More info**, then **Run anyway**.
3. The first start opens a setup that downloads the models: about 3.0 GB with an NVIDIA graphics card, 2.4 GB with
   another separate card, or 0.4 GB with none. With none, Cay is typing only unless you add speech, about 0.9 GB more.

Then press Ctrl+Space and speak, or press Esc while it listens to type.
[What to try](tools/ci/portable/WHAT-TO-TRY.txt) has examples, the known limits and how to remove Cay.

## Principles

- The goal is under 1 second per step on the baseline laptop, and at most 2 GB of system RAM in every state.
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
