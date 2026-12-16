# Cloud speech

Cay hears you with a model on your own PC. If you would rather have fewer mistakes, it can send your spoken
commands to OpenAI instead, on your own API key. It is off until you turn it on.

## What goes out

- **Sent to OpenAI:** what the microphone hears from the hotkey until you finish, and a short fixed note
  about what to expect. It goes while you speak, so a command you take back has usually been sent already.
- **Never sent:** your screen, files, typed commands, contacts, or anything Cay remembers.
- **Cost:** OpenAI bills your key $0.0045 a minute (December 2026). Cay sends what
  you have said so far about once a second, so that it can start before you finish, and each time is billed.
  A hundred five-second commands a day is about $3 a month.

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
