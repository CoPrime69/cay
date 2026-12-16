# Changelog

All notable changes to Cay are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and Cay uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). Before 1.0.0, a minor
release may change behaviour when its entry says so.

## [Unreleased]

### Added

- A planner, off by default: a model you pick works out goals no single command fits, step by step, such as "tell me the top story
  on this page". It gets your words and what the window shows, but never a window with a password box. Pick one in Settings,
  with `--planner` or in `settings.toml` ([how](docs/cloud-speech.md#a-planner-of-your-choice)).
- Voice donation, off by default: keep recordings of your commands, or read sentences aloud, to help train Cay's own speech.
  You can play and delete them. They stay on your PC; sending them isn't built yet.
- While Cay listens, 12 bars beside its face move with your voice, and soft sounds say it is listening, heard you, finished, needs
  you or stopped. `sounds = "safety"` in `settings.toml` keeps only the last two, `"none"` mutes them all.
- Cay's own pointer glides to what it is about to click or is pointing out, and the outline around it is now teal with round corners,
  clear on light and on dark windows. Neither takes a click or slows Cay down.
- A guided setup the first time Cay starts: it finds your graphics card, downloads what suits your PC with progress you can
  watch, resumes after a break, and lets you pick your hotkeys and microphone meanwhile. Settings, Models fetches anything missing later.
- A settings window (Ctrl+, or the tray): start with Windows, change both hotkeys, pick the microphone, paste or remove
  the OpenAI key for cloud speech, and see which models are installed. Choices last between starts, in `settings.toml`.
- Files and folders in your own words: find, open, create, move, copy, rename, zip and delete anything you can name ("the venv in
  alpha", "all the pdfs in downloads"), several steps in one sentence with "it" and "its". A delete shows each path and size first
  and goes to the Recycle Bin, nothing is ever replaced, and "undo your last change" works after a restart too.
- Memory you can talk to: "remember that ...", "my thesis folder is ...", "when I say editor I mean ...", "what do you know about me", "forget my ...", "forget everything" and "stop learning". The first project you put somewhere of your own choosing becomes where projects go, and Cay says so. It is sealed on this PC and never sent.
- "Open" and "launch" find anything installed, games from Steam, Epic, GOG and Ubisoft Connect included. When more than one
  thing or account fits, Cay asks, and "not the work one" is an answer. It can switch Steam accounts.
- Joined commands: "open Spotify and mute when it closes", "turn Wi-Fi off in an hour", "back on later". Any command can wait
  for any app to open or close, for a time, or until a time of day. Quitting Cay drops what is still waiting.
- Arrange windows: any number of apps in halves, thirds, quarters or full, on any screen, "the laptop's" included. Undo
  puts them back.
- Wi-Fi and Bluetooth on and off.
- While a game runs, Cay unloads its models so the game has the memory.
- Cloud speech, off by default: your commands can go to OpenAI on your own key, with far fewer mistakes than the PC's own speech, which
  still takes over when OpenAI can't ([cloud speech](docs/cloud-speech.md)).
- "I speak only English to Cay", a switch in the tray or `--speech english`: fewer mistakes for someone who never mixes in Hindi.
- Cay works out a spoken command while you pause, so on the test laptop it acts about 0.6 s sooner. Nothing
  happens until you have finished, and if you go on speaking it starts over ([benchmarks](docs/benchmarks.md)).
- Press the hotkey and speak: the words run as a typed command would. `cay doctor --fetch-models` fetches Srota and IndicXlit on a usable GPU.
- `cay doctor` fetches the fine-tuned routers, with the 1.7B at 90.6% in English and 84.8% in Hinglish on the router test set.
- Cay remembers typed statements, people and projects, and outcome notes, asks before keeping what it learned or read or anything shaped like a code, refuses secrets, and finds them again for a request.
- Memory is sealed under keys kept outside the database; forgetting deletes the keys first, a lost key starts a new memory and keeps the old file, and a key that will not open right now changes nothing.
- Repository scaffold: workspace, crate skeletons, contributor files.
- A command the rules don't know goes to the router model, which loads on the hotkey and unloads when idle. With no models installed the island says so, and rule commands keep working.
- `cay doctor` lists what the models need, and `cay doctor --fetch-models` downloads it: resumable, hash-checked, from named hosts only.
- Cay starts a model or `llama-server` only if its files still pass their hashes, and `cay doctor` lists one that doesn't as missing and fetches it again.
- A script that builds the portable test-release zip with notes on what to try.
- The island: a black shape that hangs from the top edge of the screen and grows from one state into the
  next, with a companion whose face shows the state, text input, and question, confirm, progress, done
  and error views. A running task is one line that opens into its steps under the pointer. It follows
  Windows' animation and high-contrast settings. The tray icon is Cay's mark.
- Typed commands run end to end: "open notepad", "make a folder called X", display and audio switching, with the emergency stop hotkey. A display change goes back by itself after 15 seconds unless you keep it.
- Cay can read and use any app's screen: UI Automation on Windows, one action on one element at a time,
  read back after each. A message in any app goes to the chat the screen shows, only if that is who you
  named, only on "send it", and is checked in the chat afterwards.
- Composite skills run as their own gated steps, and a generic click takes its class from the element
  it acts on, so a "Send" button needs "send it", a "Pay" button is never clicked, and any other
  button or menu item waits for "yes" on every site.
- Instant commands with no model: scroll, volume and brightness by a step, a page or a number; "again", "ek baar aur" and
  "a little more" for 15 seconds after one; tabs, back, reload, find and zoom; "press" a key, "type" into the box with the
  cursor, and click, double click or right click where the pointer is. Enter is never pressed, and keys that delete or
  close ask first. "Type" pastes the words, puts your clipboard back, and checks that they arrived.
- "Undo", said or typed right after something Cay did, takes that back; otherwise it is the app's own undo.
- "Set volume to 30" sets the volume.
- Preview only, a switch in the tray or `--preview on`: Cay does nothing, says what it would do and whether it would ask
  first, and outlines the place on the screen.
- "Where is the Export button" outlines it and clicks nothing.
- Coding agents on this PC can ask Cay for tasks through `cay.exe mcp`, once you turn it on in the tray or with
  `--agents on`. Only you answer what Cay asks, and they get program names but nothing from the screen
  ([how to set it up](docs/coding-agents.md)).
- Routines: "save that as my morning routine", or "save the last three commands as my morning routine", then "run my
  morning routine". They are your own words in `routines.toml` in Cay's data folder, checked and asked about again
  each time.
- `--timings on` writes how long each step took to a file on this PC, with no words from you in it, and `cay timings`
  shows it as a table.
- On any website, with no model: open an address or a web search, in a browser or profile you name; press anything by its name; search with the
  site's own box; find words; copy the page; play, pause and full screen. Anything public, such as a like, waits for "yes".

### Changed

- Several plain commands in one sentence need no model: "open Word and Excel", "set the volume to 30 and turn Bluetooth off".
  "Play" and "start" open an installed game.
- "Make it fullscreen" fills the screen with the video, not only with the window. "Second screen only", "laptop only" and
  "set the volume to 30" work as said.
- Cay won't type a command that could delete or change things into a terminal; that is refused, with no card to confirm.
- The rules router leaves any double reading to the model instead of picking the pattern with more
  fixed words, and ignores carrier words such as "please" and "zara" around a command.
