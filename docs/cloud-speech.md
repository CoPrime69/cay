# Cloud speech

Cay hears you with a model on your own PC. If you would rather have fewer mistakes, it can send your spoken
commands to OpenAI instead, on your own API key. It is off until you turn it on.

## What goes out

- **Sent to OpenAI:** what the microphone hears from the hotkey until you finish, and a short fixed note
  about what to expect. It goes at your first pause, so a command you take back may already have been sent.
- **Never sent:** your screen, files, typed commands, contacts, or anything Cay remembers.
- **Cost:** OpenAI bills your key $0.0045 a minute (December 2026). A hundred five-second commands a day is
  about $1.10 a month. A pause in the middle of a command sends it again, which adds to that.

What OpenAI does with the audio is covered by its own terms. Cay doesn't keep the words that come back, and
they are never used to train Cay's own speech model.

A ChatGPT or Claude subscription doesn't work here: it has to be an API key from
[platform.openai.com](https://platform.openai.com/api-keys), from an account with credit.

## Setting it up

1. Save your key. It goes into Windows Credential Manager, and the variable is gone when you close the
   window. In PowerShell, in Cay's folder:

   ```powershell
   $env:OPENAI_API_KEY = (New-Object PSCredential 'key', (Read-Host 'OpenAI API key' -AsSecureString)).GetNetworkCredential().Password
   .\cay.exe openai-key save
   ```

2. Click "Cloud speech: send what I say to OpenAI, billed to my key" in Cay's tray menu, or start Cay with
   `--cloud-speech on`. It is off each time Cay starts unless you pass the flag.

`cay openai-key remove` deletes the key from this PC.

## When it can't

If OpenAI doesn't answer, Cay uses the PC's own speech for that command and says so. If the key is refused or
the account has no credit, it does the same and turns cloud speech off.
