# Cloud speech

Cay hears you with a model on your own PC. If you would rather have fewer mistakes, it can send your spoken
commands to OpenAI instead, on your own API key. It is off until you turn it on.

## What goes out

- **Sent to OpenAI:** what the microphone hears from the hotkey until you finish, and a short fixed note
  about what to expect. It goes while you speak, so a command you take back has usually been sent already.
- **While Cay keeps listening** after a command, each thing it hears someone say is sent when they pause, and
  that can be another person or a video. Silence is not sent. The island says "Mic on" all along, and Settings,
  Voice, "Keep listening after a command" turns it off.
- **Never sent:** your screen, files, typed commands, contacts, or anything Cay remembers. A planner, if you
  pick one, is separate and does get some of these ([below](#a-planner-of-your-choice)).
- **Cost:** OpenAI bills your key $0.0045 a minute (December 2026). Cay sends what you have said so far about
  once a second, so that it can start before you finish, and each time is billed. A hundred five-second
  commands a day is about $3 a month.

What OpenAI does with the audio is covered by its own terms. Cay doesn't keep the words that come back, and
they are never used to train Cay's own speech model.

A ChatGPT or Claude subscription doesn't work here: it has to be an API key from
[platform.openai.com](https://platform.openai.com/api-keys), from an account with credit.

## Setting it up

1. Open Settings from Cay's tray menu, or with Ctrl+, in the island, and go to Voice.
2. Paste your key and click Save. It goes into Windows Credential Manager on this PC, never into a file.
3. Turn on "Send what I say to OpenAI". It stays on until you turn it off.

Remove, beside the key, deletes it from this PC and turns cloud speech off.

From PowerShell, in Cay's folder, with the variable gone when you close the window:

```powershell
$env:OPENAI_API_KEY = (New-Object PSCredential 'key', (Read-Host 'OpenAI API key' -AsSecureString)).GetNetworkCredential().Password
.\cay.exe key save openai
```

`cay key remove openai` deletes it, and `--cloud-speech on` or `off` counts for that run only.

## When it can't

If OpenAI doesn't answer, Cay uses the PC's own speech for that command and says so. If the key is refused or
the account has no credit, it does the same and turns cloud speech off.

## A planner of your choice

Some goals need more than one command, such as "tell me the top story on this page". A model you pick can work
those out, one step at a time. It is off until you pick one. Then it gets every command Cay's own rules don't
know, and Cay's own model no longer tries those first.

- **Sent to that model:** your words; the title, controls, filled boxes and text of the window being worked in,
  with the part of a web page you would have to scroll to; what it was shown of the window before that, and the
  start of what the five before said; and the steps done so far.
- **Sent while you still speak:** once you have said about four words that are not yet a command Cay knows, those
  words, so that the app or site you need can open early. This happens before you finish, so it can include the
  start of a command that Cay then handles itself, or that you cancel. Typed commands are sent only when you press
  Enter.
- **Sent while Cay keeps listening:** what it hears that no rule of its own knows, with the goal it is working on,
  to find out whether it was meant for Cay.
- **Never sent:** a window that shows a password box. Cay stops there and asks you. Numbers of 12 digits or more
  are masked. The last three requests it planned in the past ten minutes go with the next one, so that "continue" means
  something. If a request points back at a command Cay did itself, such as "no, the blue one", its words go too. Cay adds
  nothing from your files, your contacts or its memory, with two exceptions. What you added to a request, such as an
  answer to its question, goes with that same request the next time. And if the request
  uses a name you gave someone or something, such as "mummy", what you said it means goes with it. What the
  window shows of any of these is part of its text.
- **Still yours to decide:** sends wait for "send it". Deleting, posting, accepting and submitting wait for "yes". Cay
  never pays, buys or logs in for you. Searching, opening, plain buttons and typing into a box run without asking.

To pick one, open Settings and go to Planner. Add your API key from OpenAI, Anthropic, Gemini or OpenRouter, then
press Use. "Turn off" stops it, and so does removing that key. Each company starts with its small model: in our
own test tasks a step with OpenAI's cost about a tenth of a US cent or less (est.), which your account there pays.

For another model, or a server of your own, use the box under "Another model". The choice is one line in
`settings.toml`, in Cay's data folder, which you can also write yourself before Cay starts. It takes one of these;
in Settings, type only what is between the quotes:

```toml
planner = "anthropic:<model>"                  # or openai:, gemini:, openrouter:, on your own key
planner = "http://127.0.0.1:1234/v1#<model>"   # a server with the chat completions format, without a key
```

- **For one run:** `--planner` takes the same forms, or `off`.
- **Keys:** add and remove them on the same page. Or `cay key save anthropic` takes the key from the variable
  `ANTHROPIC_API_KEY`. Either way it is kept in Windows Credential Manager.
  `openai`, `gemini` and `openrouter` work the same way, and `cay key remove` deletes one. The OpenAI key is the
  one cloud speech uses. Your account pays for each step.
- **Servers:** one on another PC has to use `https://`. One on this PC keeps everything here, but needs a strong
  model: a 4B one finished only 10 of our 37 test goals ([ADR-0027](adr/0027-planner.md)).
