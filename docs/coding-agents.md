# Coding agents

A coding agent on your PC can ask Cay to do things: open the app it just built, switch your display, turn
the volume down. It connects through the Model Context Protocol (MCP) to `cay.exe mcp`, which passes each
call over a local named pipe to the running Cay. Nothing listens on the network.

## Setting it up

1. Turn on "Let coding agents use Cay" in Cay's tray menu, or start Cay with `--agents on`. It is off
   until you do; the tray choice is kept between starts.
2. Tell the agent where `cay.exe` is, with the full path.

Claude Code:

```powershell
claude mcp add --scope user cay -- C:\path\to\cay.exe mcp
```

Codex, in `%USERPROFILE%\.codex\config.toml`:

```toml
[mcp_servers.cay]
command = 'C:\path\to\cay.exe'
args = ["mcp"]
```

Any other MCP client that starts a program works the same way: the program is `cay.exe`, its argument `mcp`.

## What an agent can do

| Tool | What it does |
| --- | --- |
| `run_task` | Runs one command in plain words, as if typed, and waits up to 20 seconds for it to end |
| `task_status` | Says how a task it started stands |
| `stop` | Stops every task agents started, and none of yours |
| `observe` | Program names that are open, which is in front, whether Cay waits for you, whether Preview only is on |
| `preview_only` | Turns Preview only on |

## What it can't do

- Answer Cay. Every card waits for you, and one an agent caused says "A coding agent asks". Text such as
  "yes" or "send it" from an agent is refused.
- Skip a check. Its commands pass the same confirmations, terminal rules and Preview only as yours.
- Read your screen. `observe` gives no window titles, no text and no picture, because an agent may send
  what it gets to a service on the internet. The line Cay shows when a task ends does go back to it.
- Turn Preview only off.
- Connect as another program: Cay answers only a `cay.exe` from its own folder. That keeps strangers off
  the pipe; it doesn't stop a program already running as you from starting `cay.exe mcp` itself, so turn the
  switch on only while you use it.

The server speaks the 2026-07-28 revision of the protocol and the earlier ones back to 2024-11-05.
