# Changelog

All notable changes to Cay are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and Cay uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). Before 1.0.0, a minor
release may change behaviour when its entry says so.

## [Unreleased]

The first release of Cay, for Windows 10 (1809 or later) and 11, 64-bit.

### Added

#### Getting started

- An installer that needs no admin rights, and a zip to run from any folder. Neither is code-signed yet.
- A guided setup on the first start. It finds your graphics card and downloads the models that suit your PC, and carries on
  after a break. You pick your hotkeys and microphone meanwhile.
- A settings window (the tray, or Ctrl+, in the island): start with Windows, hotkeys, microphone, speech, OpenAI key and models.
- The island: a black shape at the top of the screen that shows what Cay is doing, with each step under the pointer. It follows
  Windows' animation and high-contrast settings.
- A message you don't answer for 10 minutes folds to "1 message waiting". Click it, or pick it in the tray, to see it again.
- When Cay needs to ask you something mid-task, it shows a question and waits, with numbered choices when there are some.
  Pick one, or answer in your own words, typed or spoken, and the same task goes on. After 10 minutes
  it folds to "1 question waiting".
- An answer goes by itself once there was time to read it, and a click on it closes it sooner.
- A card shows the real icon of the app it is about, read from the app on your PC.
- A small line on the island says why Cay is slower or can't do something, such as "no mic", "planner signed out" or
  "GPU busy: slower mode". Point at it to read what to do, and click it to open the right page of Settings.
  "Graphics card trouble" means the card itself failed to start a model. Cay then goes on without it after 45 seconds at most.
- While a card or the text box is open, a line under it says how many other tasks are running. Click it to list them, each
  with its own Stop, and press Esc or click the list to go back.
- The text box has a microphone button, also Alt+M: it lists your microphones, and the one you pick is used from the next
  command on.
- The island works from the keyboard: Tab and Shift+Tab move a focus ring, Space presses what it is on, and a screen reader
  follows. A failed step's card has "Show details", with the error code and the step, and
  "Show the last error" in the tray brings it back.

#### Voice and typing

- Talk to Cay like a call. Press the shortcut once and it keeps listening, also while it works: give the next command, add to
  or correct the one it is on, say "stop", or pick an option by its name or number. It tells you results aloud in one short
  line. The island says "Mic on" all along; press again, or say "that's all", to end it. Both can be turned off in Settings, Voice.
- Cay has a natural voice of its own for those results, in English, Hindi and Hinglish: bright when something is done, softer
  when something went wrong. It works offline, and makes way for games. It comes with setup on a PC with a graphics card, or from
  Settings, Models. Without it, Windows' own voice speaks.
- Cay asks less. It saves, archives or closes things in a goal you gave. It
  still asks before it sends, deletes, posts or agrees to anything.
- Cay answers short lines sooner: it no longer reads the list of your apps again for each one. An app you installed a moment ago is
  still found when you ask for it.
- An app, page or file you just asked for opens at once, also while you move the mouse or type. Clicks and typing still wait until
  you stop.
- What you add or correct while Cay works on a goal counts at once. Cay no longer thinks its last question through first.
- Common Hindi words in what you say are spelt the usual way, so "band karo" no longer turns into "baind karo".
- Cay takes the microphone's sound before the driver's noise removal, so the first word isn't lost while that warms up.
- Say "hello", "thanks" or "what can you do" and Cay answers. "That's all", "go away" or "close yourself" ends the talk.
- Say it as you would to a person: "hi, could you start up ..." is the command after the greeting. When what a command names
  isn't on this PC, the planner works out what you meant, if you picked one.
- An app's name said alone opens it, and a misheard one ("pannotepad") opens the app it is nearest to.
- Press Ctrl+Space once and speak, in English or in Hindi and English mixed. Cay stops listening when you do. Press Esc while it listens to type instead.
- Cay starts while you are still speaking: in "open Chrome and go to ...", Chrome opens as soon as you go on to the next part.
  Only opening an app or an address starts early. Anything else waits until you finish.
- While Cay listens, 12 bars beside its face move with your voice, and soft sounds say it is listening, heard you, finished, needs
  you or stopped. Settings can keep only the last two, or mute them all.
- What Cay does at a set time, such as folding a message or going on with a chain, no longer waits while the island moves.
- Cay works out a command while you pause, so it acts about 0.6 s sooner on the test laptop. Nothing happens until you have
  finished ([benchmarks](docs/benchmarks.md)).
- Speech works without a graphics card, or while something else is using it, only slower.
- "I speak only English to Cay", a switch in the tray: fewer mistakes if you never mix in Hindi.
- Voice donation, off by default: keep recordings of your commands, or read sentences aloud, to help train Cay's own speech.
  You can play and delete them. They stay on your PC; sending them isn't built yet.
- Many commands follow fixed rules and need no model. Others go to a small model on your PC, which loads when you press the hotkey and unloads when idle.
- A planner, off by default: a model you pick works out goals no single command fits, step by step, such as "tell me the top story
  on this page". It can carry text from one window to another, and leaves what Cay does itself, such as files or the volume, to Cay. It gets your words, the first of them while you are still speaking, and what the window shows, but never a window with a password box
  ([how](docs/cloud-speech.md#a-planner-of-your-choice)). Add your own API key in Settings and press Use.
  It says several steps at once when they are certain, so a form or a search takes fewer waits.
  It searches, clicks and types on the way without asking, and still waits for "send it" before a send and "yes" before a delete or a post.
- A planner that picks a "Subscribe", "Like" or "Delete" button your request didn't ask for is told so first, so you are not asked about its slip.
- A link such as "How to buy a house" opens in a goal. "Buy now", "Pay 499" and anything that can't be told from an offer are still never pressed.
- The planner keeps your last three requests in mind for ten minutes. After a video, "something math related" is a video too,
  "no, the blue one" puts the last one right, and "continue" takes up what failed or was stopped.
- A goal counts as done only when a second look agrees. When it can't be reached, Cay says how far it came.
- "Actually make that 7" changes what a box holds instead of adding to it. A long text in a box always stays.
- The planner reads a long page to its end, a part at a time, and sees longer names, so that titles which differ only at
  their end can be told apart.
- When another window comes over the one a goal is working in, Cay brings that one back and goes on, once you aren't typing or
  clicking.
- The model picks the right action for 90.6% of English and 84.8% of Hinglish commands in our own test set, with the larger of its two sizes.
- Scroll, volume and brightness by a step, a page or a number, then "again", "ek baar aur" or "a little more" for 15 seconds after.
- "Type" puts your words where the cursor is, checks that they arrived and puts your clipboard back. "Press" presses a key, but never Enter.
- Click, double click or right click where the pointer is. "Where is the Export button" outlines it and clicks nothing.
- Cay's own pointer glides to what it is about to click or is pointing out. It never takes a click.
- Cay asks its planner about a page only once it has loaded, and moves on as soon as the answer says enough, so a goal takes
  fewer and shorter steps.
- Cay waits for the page a search leads to, for a search box that loads late and for a browser that is slow to start, so it
  no longer clicks on what the page before showed.
- Cay sees the links in a page's headings, such as the titles in a list of videos. When it is led back to a place it was at
  before, it tries another way, and stops when there is none.
- A click goes to the thing that was picked, even when the page moved meanwhile: a list that gained a row, a menu still
  sliding in, or a bar over part of a button.
- "Undo" right after Cay did something takes that back. Otherwise it is the app's own undo.
- Routines: "save the last three commands as my morning routine", then "run my morning routine".

#### Files

- Find, open, create, move, copy, rename, zip and delete files and folders in your own words, such as "the venv in alpha" or "all the pdfs in downloads".
  A folder you give no name is called "new folder".
- Find a file by what you remember: "the zip I downloaded on 2 November", "the second zip in downloads", "the latest pdf on my desktop".
- Several steps in one sentence, with "it" and "its".
- A delete shows each path and size first, then goes to the Recycle Bin. Nothing is ever replaced.
- "Undo your last change" works after a restart too.

#### Apps and games

- Open anything installed, including games from Steam, Epic, GOG and Ubisoft Connect. Cay asks when more than one fits.
- Open a Steam game on another of your accounts. "Not the work one" is an answer.
- Several commands in one sentence: "open Word and Excel", "set the volume to 30 and turn Bluetooth off".
  "Play" and "start" open an installed game.
- Undoing a delete moves everything back at once, however large it is. Windows' own progress window no longer opens, which could crash Cay.
- When one of several commands fails, the others still run if they don't depend on it, as in "start a maths video and close the calculator".
  After "then", with an "it", or when something would be deleted or sent, the rest stops as before, and Cay names what it left out.
- "Close Spotify" and "Notepad band karo" close an app's windows as their X does, so an app with unsaved work still asks.
- Joined commands: "open Word and as soon as it opens put it on the left", "turn Wi-Fi off for now and back on after 2 hours".
- Opening apps, windows, display, sound, Wi-Fi and Bluetooth can wait for an app to open or close, or for a time. Quitting Cay drops what is waiting.
- Cay unloads its models while a game runs, so the game has the memory.
- The island stays out of sight while a game has the whole screen. What needs you waits, with one soft sound, until you leave the game.
  If Cay takes an app for a game by mistake, the tray menu has "isn't a game" for it.
- With several tasks at once, point at the island to see each one and stop it by itself. One that still runs no longer
  goes out of sight when another starts or ends.
- A task that is paused says what it waits for, such as "waiting: you're typing".

#### Windows and display

- Arrange any number of apps in halves, thirds, quarters or full, on any screen. Undo puts them back.
- Extend or mirror the display, or use one screen. The change goes back by itself after 15 seconds unless you keep it.
- Switch the sound output, set the volume, and turn Wi-Fi and Bluetooth on and off.

#### Websites

- Open an address or a web search, in the browser or profile you name. A name such as "notes.draft" is a file, not a site.
- On any page, press something by its name, search with the site's own box, find words or copy the text.
- Play, pause and full screen. Tabs, back, reload and zoom.

#### Memory

- "Remember that ...", "my thesis folder is ..." and "when I say editor I mean ..." are kept for later commands.
- Give a person your own name: "when I say mummy I mean Mata Z on WhatsApp". What it means goes to a planner only with a
  request that uses the name.
- Cay learns how a request was done and goes that way the next time, also for another song or product on the same site. A
  correction or an answer you gave counts the next time too. What failed or was undone is forgotten, and a send, a delete or a purchase asks as always.
- Settings, Memory shows everything Cay remembers. Add, change or delete any of it there.
- "What do you know about me", "forget my ...", "forget everything" and "stop learning" keep you in charge of it.
- The first project you put in a folder of your own choosing sets where projects go, and Cay says so.

#### Privacy and safety

- Commands, speech and memory are handled on your PC unless you turn on cloud speech or a cloud planner. There is no account and no telemetry.
- Memory is sealed on this PC, under keys kept apart from it in Windows Credential Manager. Cay refuses to remember passwords and codes.
- Cloud speech, off by default: your spoken commands can go to OpenAI on your own key, with fewer mistakes. The PC's own
  speech takes over when OpenAI can't ([cloud speech](docs/cloud-speech.md)).
- A "Send" button needs "send it". A like, a delete, a call, "Turn in", "Restart" or a button Cay doesn't know waits for "yes". Pay, buy and log in are never pressed.
  Adding to a shop's cart and putting your own words in a box need no answer, since nothing is bought or sent yet.
- Cay won't type a command that could delete or change things, or turn the virus scanner off, into a terminal. That holds behind
  `start`, in a batch line, and when quotes or marks a terminal ignores split the command.
- Ctrl+Alt+Shift+Backspace stops everything.
- Preview only, a switch in the tray: Cay says what it would do, shows where, and does nothing.
- Every model file is checked against a known hash when it is downloaded and before it is used.

#### For contributors and developers

- Coding agents on this PC can ask Cay for tasks through `cay.exe mcp`, once you allow it. Only you answer what Cay asks, and
  they see program names but nothing on the screen ([how to set it up](docs/coding-agents.md)).
- `cay doctor` lists what the models need, and `cay doctor --fetch-models` downloads it from named hosts only.
- `debug_log = true` in `settings.toml` writes what Cay heard, chose and did to a file on this PC, to find out why a command went wrong. It
  is off by default, holds your words, and is never sent.
- `--timings on` writes how long each step took to a file on this PC, with none of your words in it. `cay timings` shows it as a table.
- The workspace, its tests and the [release steps](docs/release.md). Messaging in any app by name and composite skills are in the
  code with tests, but `cay.exe` can't use them yet.
