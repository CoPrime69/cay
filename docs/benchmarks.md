# Benchmarks

Numbers measured on a real PC. Anything marked (est.) elsewhere in these docs has not been measured yet.
The metrics are defined in [evals.md](evals.md); percentiles are nearest-rank.

**The PC.** A laptop with a GeForce RTX 3060 Laptop GPU (6 GB), on Windows 11, with the pinned CUDA
build of `llama-server` and the models `cay doctor --fetch-models` fetches. No slower PC has been measured.

**The voices are synthetic.** Every clip below is a Windows text-to-speech voice, saying one short command in
a silent room. That is fair for comparing two versions of Cay, and for timing. It says little about how well
Cay hears a person, and nothing about noise.

## Last word to first action

From the last sound in the clip to the first step of the plan showing on the island, with the models
already loaded, on 17 December 2026. Sixteen commands, eleven in English and five in Hinglish, in one
Indian English voice, each played twice at the speed of speech into a fake microphone. The models are
real; the apps, files and displays are fakes, so nothing is opened.

| | p50 | p95 | Slowest |
| --- | --- | --- | --- |
| All work after the speaker has finished | 1574 ms | 1913 ms | 2138 ms |
| Work begun in the pause | 1001 ms | 1319 ms | 1540 ms |

One second of each figure is the quiet Cay waits for before it takes the command as finished. Loading the
models for a first command took about 9 to 10 s more than this, in either version.

These are times, not right answers: only a few skills are built, so a command such as "take a screenshot"
still gets a plan here, and a wrong one.

### Acting on a half-written plan

The router writes a plan a word at a time, so Cay could in principle begin its first step before the rest
is written. It doesn't. With the work begun in the pause, 28 of the 32 commands were fully planned within
50 ms of the second of quiet ending, so there was nothing left to save. Over all 32, everything still left
after that second, decoding and routing together, averaged 35 ms. This was worked out from the runs above;
no version that acts early was built.

## Speech language

Word error rate of Srota as it was first built, with instructions and a list of names to expect, and with those of "I speak only English to Cay".
Forty clips a row: twenty from each of two voices. No spelling lexicon is applied, so a Hindi word spelled
another way counts as an error.

| Clips | Usual | English only |
| --- | --- | --- |
| English, Indian voices | 17.6% | 8.1% |
| English, US voices | 16.2% | 14.2% |
| Hinglish, Indian voices | 37.3% | 40.1% |

Short commands make these rates jumpy: the first row is 30 of 40 commands heard exactly, against 33. The
setting is off unless the user turns it on, since Hinglish is no better with it.

## Speech with no instructions

Instructions and names made Srota hear worse. On a short command after some quiet it made a sentence up, went round
on one word, or answered with the instructions. The same 160 clips on 17 December 2026, with the instructions, and
with none and the quiet at both ends cut off, which is what Cay does now. Devanagari is written in Latin letters first, as Cay does.

| Clips | With instructions | Without |
| --- | --- | --- |
| English, Indian voices | 16.9% | 5.4% |
| English, US voices | 14.9% | 8.1% |
| Hinglish, Indian voices | 34.5% | 34.5% |
| Hinglish, US voices | 81.0% | 77.5% |

Exact commands went from 62 of 80 to 69 in English, and from 20 of 80 to 17 in Hinglish. Without the cut, one US
clip went round on one word and that row was 27.0%.

Part of the Hinglish was heard right and then spelt badly in Latin letters: of 271 everyday command words, 80 came out of
IndicXlit unlike the spelling Cay's phrases use, such as "baind" for "band". 81 more rows in
`training/romanise_overrides.tsv` leave 6. On the same transcripts, spelt again:

| Clips | Before | After |
| --- | --- | --- |
| Hinglish, Indian voices | 34.5%, 14 of 40 exact | 27.5%, 19 of 40 exact |
| Hinglish, US voices | 77.5%, 3 of 40 exact | 74.6%, 3 of 40 exact |

The words are common ones written down by hand, but a few, "baind" among them, were first seen in these clips.

## Cloud speech

The same 160 clips through OpenAI's `gpt-transcribe`, on 17 December 2026, against Srota with its usual
instructions. Forty clips a row, word error rate with no spelling lexicon.

| Clips | Srota | OpenAI |
| --- | --- | --- |
| English, Indian voices | 17.6% | 1.4% |
| English, US voices | 16.2% | 0.7% |
| Hinglish, Indian voices | 37.3% | 9.2% |
| Hinglish, US voices | 81.7% | 40.8% |

The Hinglish rows flatter OpenAI a little: Cay's list of app names and command words, which turns
Devanagari back into English, was written with these clips at hand. The US voices can't pronounce Hindi, so
the last row says little about either.

OpenAI answered in 0.63 s at the median and 1.46 s at worst. In the sixteen-command run above, with the
work begun in the pause, the first step came 1521 ms after the last word at p50, 2007 ms at p95 and
3448 ms at worst, so the PC's own speech is still about half a second quicker. The whole set is 5 minutes
of audio and cost about 2 cents.

## Words while they are spoken

Commands joined from the same synthetic clips, with 120 ms between the parts, on 17 December 2026, while
other builds ran on the PC. Each cell is how long after the press the first part's words were settled.

| Command | First part | Srota | OpenAI | Command over |
| --- | --- | --- | --- | --- |
| open notion, mute discord, turn the volume down | open notion | 1.6 s | 3.7 s | 4.0 s |
| switch to dark mode, launch steam, search for flights to goa, mute discord | switch to dark mode | 2.2 s | 3.3 s | 5.8 s |
| next song, open the downloads folder, take a screenshot, volume kam karo | next song | 2.2 s | 3.3 s | 5.9 s |

A command of one part gains less: its words mostly settle at the pause. Over 16 of those, in two runs each
way, the first step came 1011 and 1094 ms after the last word at p50 with this on, and 1050 and 1281 ms with
it off, so it does not hold the command up.

## Without a GPU

Eight commands as WAV clips, on 17 December 2026, on the test laptop's CPU alone (6 threads): Srota, then the small
router. The first step came 1.6 s to 3.5 s after the last word once the models were loaded. The first command after a load
took 7.3 s with the router's prefix saved on disk. Without that it took 56 s, and before the read had a
limit of its own it ended in "That took too long".

| The small router's prefix, 2,311 tokens | Time |
| --- | --- |
| Read | 37 s |
| Saved to disk, 141 MB | 0.13 s |
| Put back | 0.07 s |

## Memory

The speech worker and both model servers after nine spoken commands on the test laptop, on 17 December 2026, in MiB.
`cay.exe` is not in these figures and has yet to be measured.

| | On the GPU | On the CPU alone |
| --- | --- | --- |
| Committed, less graphics memory: what the 2 GB cap counts | 1,232 | 1,399 |
| Graphics memory | 3,324 | 0 |
| In RAM and theirs alone | 794 | 1,115 |
| In RAM, with the model files Windows has mapped | 2,740 | 2,127 |

Cay's voice came later and is not in these figures. In a session with it on, it adds about 590, and 690 at most
([architecture.md](architecture.md), "Voice session").

Both are under the cap. The last row is not: it counts pages of the model files, which Windows can drop when
something else needs the memory, and reads again from the disk.

## Running them again

The timing comes from an ignored test that runs the real models on WAV files you give it. The variables it
needs are listed at the top of `crates/cay-app/tests/voice_real.rs`. One of them sends the clips to OpenAI.

```
cargo test -p cay-app --test voice_real -- --ignored --nocapture
```
