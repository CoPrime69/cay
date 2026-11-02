"""The data of the Srota fine-tune: public train splits only, Latin-script targets, nothing that matches a test set.

Sources and their licences are in docs/training.md. Everything is downloaded where the run happens. The text functions
here use the standard library, so the tests run without torch; numpy and soundfile are imported only by the audio steps.

The metrics are the ones crates/cay-bench/src/metrics.rs defines, with both sides romanised first (docs/evals.md).
"""

import concurrent.futures
import hashlib
import json
import random
import re
import shutil
import string
import subprocess
import tarfile
import time
import urllib.request
import zipfile
from pathlib import Path

import indicxlit_torch

SAMPLE_RATE = 16000
SPAN = re.compile("[\u0900-\u0963\u0971-\u097f\ua8e0-\ua8ff\u200c\u200d]+")
DEVANAGARI_DIGITS = {ord("\u0966") + d: str(d) for d in range(10)}
DANDA = {ord("\u0964"): ".", ord("\u0965"): ".", ord("\u0970"): "."}
PROMPT_HEAD = "Transcribe the command exactly as spoken, in Hinglish or English. Names that may occur: "
RARE_MAX = 20  # a word seen at most this often in the targets can stand in for a name


class DataError(Exception):
    """A source is not what the run expects."""


# --- Text ------------------------------------------------------------------------------------------------------


def read_table(path):
    """Two tab-separated columns per line; a line starting with # is a comment."""
    table = {}
    for line in Path(path).read_text(encoding="utf-8").splitlines():
        if line.strip() and not line.startswith("#"):
            left, right = line.split("\t")
            table[indicxlit_torch.clean_word(left.strip())] = right.strip()
    return table


def devanagari_words(text):
    return [indicxlit_torch.clean_word(span) for span in SPAN.findall(text) if indicxlit_torch.clean_word(span)]


def romanise_text(text, table):
    """Replaces only the Devanagari spans. `table` must hold every span; digits and dandas become ASCII."""
    text = text.translate(DEVANAGARI_DIGITS).translate(DANDA)
    replaced = SPAN.sub(lambda m: table.get(indicxlit_torch.clean_word(m.group()), ""), text)
    return " ".join(replaced.split())


def romanise_all(texts, romaniser, overrides):
    """A table for every Devanagari word in `texts`: the hand-set spelling if it has one, else the model's."""
    words = {word for text in texts for word in devanagari_words(text)}
    table = {word: overrides[word] for word in words if word in overrides}
    missing = sorted(words - table.keys())
    if missing:
        table.update(romaniser.romanise(missing))
    return table


def is_punctuation(c):
    code = ord(c)
    return (
        c in string.punctuation
        or 0x2010 <= code <= 0x2027
        or 0x2030 <= code <= 0x205e
        or c in "\xa1\xa7\xab\xb6\xb7\xbb\xbf\u0964\u0965"
    )


def strip_punctuation(text):
    kept = (c for c in text if c not in "'\u2019\ufeff")
    return "".join(" " if is_punctuation(c) else c for c in kept)


def normalise(text, lexicon):
    return [lexicon.get(word, word) for word in strip_punctuation(text.lower()).split()]


def edit_distance(a, b):
    previous = list(range(len(b) + 1))
    for i, x in enumerate(a, 1):
        current = [i]
        for j, y in enumerate(b, 1):
            current.append(min(previous[j] + 1, current[j - 1] + 1, previous[j - 1] + (x != y)))
        previous = current
    return previous[-1]


def is_devanagari(c):
    code = ord(c)
    return 0x0900 <= code <= 0x097f or 0xa8e0 <= code <= 0xa8ff or 0x11b00 <= code <= 0x11b5f


class Tally:
    """Summed counts over a corpus, so a long line weighs more than a short one."""

    def __init__(self):
        self.word_edits = self.words = self.char_edits = self.chars = self.latin = self.tokens = self.clips = 0

    def add(self, reference, hypothesis, raw_hypothesis, lexicon):
        """`reference` and `hypothesis` are romanised; `raw_hypothesis` is what the model wrote."""
        r, h = normalise(reference, lexicon), normalise(hypothesis, lexicon)
        self.word_edits += edit_distance(r, h)
        self.words += len(r)
        rc, hc = " ".join(r), " ".join(h)
        self.char_edits += edit_distance(rc, hc)
        self.chars += len(rc)
        raw = strip_punctuation(raw_hypothesis).split()
        self.latin += sum(not any(is_devanagari(c) for c in word) for word in raw)
        self.tokens += len(raw)
        self.clips += 1

    def report(self):
        return {
            "wer": self.word_edits / max(1, self.words),
            "cer": self.char_edits / max(1, self.chars),
            "latin_share": self.latin / max(1, self.tokens),
            "clips": self.clips,
            "words": self.words,
        }


# --- Splits and exclusions -------------------------------------------------------------------------------------


def transcript_key(text, lexicon):
    return " ".join(normalise(text, lexicon))


def held_out_speakers(speakers, share):
    """A stable choice per cohort (the first two letters of the id), by hash, so every run holds out the same people."""
    chosen = set()
    cohorts = {}
    for speaker in sorted(set(speakers)):
        cohorts.setdefault(speaker[:2], []).append(speaker)
    for members in cohorts.values():
        members.sort(key=lambda s: hashlib.sha256(s.encode()).hexdigest())
        chosen.update(members[: max(1, round(len(members) * share))])
    return chosen


def filter_train(clips, test_clips, blocked_speakers, lexicon):
    """Drops any clip that matches a test clip by audio hash or normalised transcript, or whose speaker is blocked.
    Returns what is kept and how many went for each reason."""
    hashes = {clip["sha256"] for clip in test_clips}
    transcripts = {transcript_key(clip["text"], lexicon) for clip in test_clips}
    kept, dropped = [], {"audio_hash": 0, "transcript": 0, "speaker": 0}
    for clip in clips:
        if clip["sha256"] in hashes:
            dropped["audio_hash"] += 1
        elif transcript_key(clip["text"], lexicon) in transcripts:
            dropped["transcript"] += 1
        elif clip["speaker"] in blocked_speakers:
            dropped["speaker"] += 1
        else:
            kept.append(clip)
    return kept, dropped


def add_prompts(clips, share, seed):
    """Puts an entity list on about `share` of the clips: rare words of the clip's own text among rare words of others."""
    counts = {}
    for clip in clips:
        for word in set(clip["text"].split()):
            counts[word] = counts.get(word, 0) + 1
    is_rare = lambda word: word.isascii() and word.isalpha() and len(word) >= 4 and counts.get(word, 0) <= RARE_MAX
    pool = sorted(word for word in counts if is_rare(word))
    for clip in clips:
        rng = random.Random(f"{seed}/{clip['id']}")
        clip["prompt"] = ""
        if pool and rng.random() < share:
            own = sorted({word for word in clip["text"].split() if is_rare(word)})
            names = rng.sample(own, min(3, len(own))) + rng.sample(pool, min(rng.randint(2, 6), len(pool)))
            rng.shuffle(names)
            clip["prompt"] = PROMPT_HEAD + ", ".join(dict.fromkeys(names)) + "."
    return clips


def repeats_of(clip, mix):
    """How many times a clip is seen per epoch: the small code-switched set and short clips come more often."""
    times = mix["hiacc_repeat"] if clip["source"] == "hiacc" else 1
    return times * (mix["short_repeat"] if clip["seconds"] <= mix["short_seconds"] else 1)


def batches_of_epoch(seconds, batch, seed, epoch, pool=64):
    """Batches of row indexes. Rows are shuffled, then grouped by length within pools, which cuts padding and memory."""
    order = list(range(len(seconds)))
    rng = random.Random(f"{seed}/{epoch}")
    rng.shuffle(order)
    batches = []
    for start in range(0, len(order), batch * pool):
        part = sorted(order[start : start + batch * pool], key=lambda i: seconds[i])
        batches.extend(part[i : i + batch] for i in range(0, len(part), batch))
    rng.shuffle(batches)
    return batches


# --- Downloads -------------------------------------------------------------------------------------------------


def download(urls, dest, size, md5=None):
    """Tries each mirror in turn. The file must have the published size and, where one is published, the md5."""
    dest = Path(dest)
    if dest.is_file() and dest.stat().st_size == size:
        return dest
    dest.parent.mkdir(parents=True, exist_ok=True)
    errors = []
    for url in urls:
        part = dest.with_name(dest.name + ".part")
        try:
            digest = hashlib.md5()
            with urllib.request.urlopen(url, timeout=120) as response, part.open("wb") as out:
                while chunk := response.read(1 << 22):
                    digest.update(chunk)
                    out.write(chunk)
            if part.stat().st_size != size or (md5 and digest.hexdigest() != md5):
                raise DataError(f"got {part.stat().st_size} bytes, md5 {digest.hexdigest()}")
            part.replace(dest)
            return dest
        except (OSError, DataError) as error:
            errors.append(f"{url}: {error}")
            part.unlink(missing_ok=True)
    raise DataError("; ".join(errors))


def write_clip(samples, rate, path):
    """16 kHz mono PCM16 at `path`. Returns the hash of the samples and the length, or None for an empty clip."""
    import numpy
    import soundfile

    if samples.ndim > 1:
        samples = samples.mean(axis=1)
    if rate != SAMPLE_RATE:
        import librosa

        samples = librosa.resample(samples.astype("float32"), orig_sr=rate, target_sr=SAMPLE_RATE)
    pcm = (numpy.clip(samples, -1.0, 1.0) * 32767).astype("int16")
    if pcm.size == 0:
        return None
    path.parent.mkdir(parents=True, exist_ok=True)
    soundfile.write(path, pcm, SAMPLE_RATE, subtype="PCM_16")
    return hashlib.sha256(pcm.tobytes()).hexdigest(), pcm.size / SAMPLE_RATE


def read_hiacc_transcripts(path):
    """Lines of `AD26028.wav, the text`."""
    found = {}
    for line in Path(path).read_text(encoding="utf-8").splitlines():
        name, separator, text = line.partition(",")
        if separator and text.strip():
            found[name.strip()] = text.strip()
    return found


def hiacc_clips(config, work):
    """Clips by split. A speaker's id is the first four letters of the file name."""
    source = config["sources"]["hiacc"]
    archive = download([source["url"]], work / "downloads" / "hiacc.zip", source["size"], source["md5"])
    root = work / "hiacc"
    if not (root / "Corpus").is_dir():
        with zipfile.ZipFile(archive) as z:
            z.extractall(root)
    import soundfile

    by_split = {"train": [], "val": [], "test": []}
    transcripts = {
        "adult": ("adult/transcription", "combined_output_changed_{}_output.txt"),
        "children": ("children/transcript", "{}_output.txt"),
    }
    for cohort, (folder, pattern) in transcripts.items():
        for split, clips in by_split.items():
            texts = read_hiacc_transcripts(root / "Corpus" / folder / pattern.format(split))
            audio = root / "Corpus" / cohort / "audio" / f"{split}_split"
            for wav in sorted(audio.glob("*.wav")):
                text = texts.get(wav.name)
                if not text:
                    continue
                relative = f"clips/hiacc/{split}/{wav.name}"
                samples, rate = soundfile.read(wav, dtype="float32")
                written = write_clip(samples, rate, work / relative)
                if written:
                    clips.append(make_clip(f"hiacc-{wav.stem}", "hiacc", relative, text, wav.name[:4], written))
    shutil.rmtree(root)
    return by_split


def make_clip(clip_id, source, relative, text, speaker, written):
    return {
        "id": clip_id,
        "source": source,
        "audio": relative,
        "text": text,
        "speaker": speaker,
        "sha256": written[0],
        "seconds": round(written[1], 3),
    }


def read_kaldi(path):
    """{first column: the rest of the line}."""
    table = {}
    for line in Path(path).read_text(encoding="utf-8").splitlines():
        head, _, rest = line.strip().partition(" ")
        if rest:
            table[head] = rest.strip()
    return table


def openslr_clips(config, work, split):
    """Cuts one Kaldi-style split of OpenSLR-104 into clips."""
    source = config["sources"]["openslr"]
    name = f"Hindi-English_{split}.tar.gz"
    urls = [f"{mirror}/{name}" for mirror in source["mirrors"]]
    archive = download(urls, work / "downloads" / name, source[f"{split}_size"])
    root = work / f"openslr-{split}"
    if not root.is_dir():
        with tarfile.open(archive) as tar:
            tar.extractall(root, filter="data")
    archive.unlink()
    import soundfile

    folder = next(root.rglob("segments")).parent
    texts, segments, speakers = (read_kaldi(folder / f) for f in ("text", "segments", "utt2spk"))
    by_recording = {}
    for utterance, line in segments.items():
        recording, start, end = line.split()
        by_recording.setdefault(recording, []).append((utterance, float(start), float(end)))
    clips = []
    audio_files = {path.stem: path for path in root.rglob("*.wav")}
    for recording, parts in sorted(by_recording.items()):
        if recording not in audio_files:
            continue
        samples, rate = soundfile.read(audio_files[recording], dtype="float32")
        for utterance, start, end in parts:
            text = texts.get(utterance)
            if not text:
                continue
            relative = f"clips/openslr-{split}/{utterance}.wav"
            written = write_clip(samples[int(start * rate) : int(end * rate)], rate, work / relative)
            if written:
                clips.append(make_clip(f"openslr-{utterance}", "openslr", relative, text, speakers[utterance], written))
    shutil.rmtree(root)
    return clips


def kathbath_clips(config, work, count, minutes, wanted=None):
    """The first `count` Hindi train clips of Kathbath's clean archive, read as a stream, because the archive holds
    all twelve languages in 85 GB and only this part is needed. Stops at the time limit with what it has. `wanted`
    names the clips of an earlier session of the same run."""
    source = config["sources"]["kathbath"]
    with urllib.request.urlopen(source["transcripts_url"], timeout=120) as response:
        with tarfile.open(fileobj=response, mode="r|") as tar:
            for member in tar:
                if member.name.endswith(source["transcripts_member"]):
                    texts = dict(
                        line.split("\t", 1) for line in tar.extractfile(member).read().decode("utf-8").splitlines() if "\t" in line
                    )
                    break
            else:
                raise DataError("Kathbath's transcripts have no Hindi train list")
    raw = work / "kathbath-raw"
    raw.mkdir(parents=True, exist_ok=True)
    started, names, seen = time.monotonic(), [], 0
    with urllib.request.urlopen(source["audio_url"], timeout=120) as response:
        with tarfile.open(fileobj=response, mode="r|") as tar:
            for member in tar:
                seen += member.size
                name = member.name.rsplit("/", 1)[-1]
                if source["audio_folder"] in member.name and member.isfile() and name in texts:
                    if wanted is None or f"kathbath-{Path(name).stem}" in wanted:
                        (raw / name).write_bytes(tar.extractfile(member).read())
                        names.append(name)
                goal = len(wanted) if wanted is not None else count
                if len(names) >= goal or time.monotonic() - started > minutes * 60:
                    break
    print(f"kathbath: {len(names)} clips, {seen / 2**30:.1f} GiB read in {time.monotonic() - started:.0f} s", flush=True)
    return decode_kathbath(names, texts, raw, work)


def decode_kathbath(names, texts, raw, work):
    import imageio_ffmpeg
    import soundfile

    ffmpeg = imageio_ffmpeg.get_ffmpeg_exe()

    def one(name):
        relative = f"clips/kathbath/{Path(name).stem}.wav"
        target = work / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        command = [ffmpeg, "-y", "-loglevel", "error", "-i", raw / name, "-ac", "1", "-ar", str(SAMPLE_RATE), target]
        if subprocess.run([str(c) for c in command], check=False).returncode:
            return None
        samples, rate = soundfile.read(target, dtype="float32")
        written = write_clip(samples, rate, target)
        return make_clip(f"kathbath-{Path(name).stem}", "kathbath", relative, texts[name].strip(), Path(name).stem, written) if written else None

    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        clips = [clip for clip in pool.map(one, names) if clip]
    shutil.rmtree(raw)
    return clips


# --- The whole data step ---------------------------------------------------------------------------------------


def write_jsonl(path, rows):
    with Path(path).open("w", encoding="utf-8", newline="\n") as out:
        for row in rows:
            out.write(json.dumps(row, ensure_ascii=False) + "\n")


def read_jsonl(path):
    with Path(path).open(encoding="utf-8") as lines:
        return [json.loads(line) for line in lines]


def in_length(clips, mix):
    return [clip for clip in clips if mix["min_seconds"] <= clip["seconds"] <= mix["max_seconds"]]


def fetch_romaniser(config, work, device):
    from router_lora import fetch

    source = config["sources"]["indicxlit"]
    archive = fetch(source["url"], work / "downloads" / "indicxlit.zip", source["sha256"])
    indicxlit_torch.unpack(archive, work / "indicxlit")
    return indicxlit_torch.Romaniser(work / "indicxlit", device=device)


def prepare(config, profile, run_dir, work, device, lexicon_path, overrides_path):
    """Writes train, dev and the test sets to `run_dir` and the audio to `work`. A session that resumes a run makes the
    same audio again and keeps the run's lists."""
    run_dir, work = Path(run_dir), Path(work)
    run_dir.mkdir(parents=True, exist_ok=True)
    work.mkdir(parents=True, exist_ok=True)
    mix, cfg = config["mix"], config["profile"][profile]
    lexicon, overrides = read_table(lexicon_path), read_table(overrides_path)

    hiacc = hiacc_clips(config, work)
    openslr_test = openslr_clips(config, work, "test")
    openslr_train = openslr_clips(config, work, "train") if cfg.get("openslr_train", True) else []
    resuming = (run_dir / "train.jsonl").is_file()
    wanted = None
    if resuming:
        wanted = {row["id"] for row in read_jsonl(run_dir / "train.jsonl") if row["source"] == "kathbath"}
    kathbath = []
    if wanted or (wanted is None and cfg.get("kathbath_clips", 0)):
        try:
            kathbath = kathbath_clips(config, work, cfg.get("kathbath_clips", 0), cfg.get("kathbath_minutes", 0), wanted)
        except (OSError, DataError) as error:
            if wanted:
                raise
            print(f"kathbath is left out of this run: {error}", flush=True)
    if resuming:
        missing = {row["audio"] for row in read_jsonl(run_dir / "train.jsonl") if not (work / row["audio"]).is_file()}
        if missing:
            raise DataError(f"{len(missing)} clips of this run could not be made again")
        return json.loads((run_dir / "data_report.json").read_text(encoding="utf-8"))

    everything = hiacc["train"] + hiacc["val"] + hiacc["test"] + openslr_train + openslr_test + kathbath
    romaniser = fetch_romaniser(config, work, device)
    table = romanise_all([clip["text"] for clip in everything], romaniser, overrides)
    (run_dir / "romanised_words.json").write_text(json.dumps(table, ensure_ascii=False, sort_keys=True), encoding="utf-8")
    for clip in everything:
        clip["reference"] = clip["text"]
        clip["text"] = romanise_text(clip["text"], table)

    # HiACC's own split shares every speaker between train and test, so a share of its speakers leaves training here.
    held_out = held_out_speakers([clip["speaker"] for clip in hiacc["test"]], mix["held_out_share"])
    for clip in hiacc["test"]:
        clip["held_out"] = clip["speaker"] in held_out
    openslr_speakers = {clip["speaker"] for clip in openslr_test}
    for clip in openslr_test:
        clip["held_out"] = True
    tests = hiacc["test"] + openslr_test
    dev = in_length([clip for clip in hiacc["val"] if clip["speaker"] not in held_out], mix)
    train_input = hiacc["train"] + openslr_train + kathbath
    train, dropped = filter_train(train_input, tests + hiacc["val"], held_out | openslr_speakers, lexicon)
    before = len(train)
    train = in_length(train, mix)
    add_prompts(train, mix["prompted_share"], config["train"]["seed"])

    write_jsonl(run_dir / "train.jsonl", train)
    write_jsonl(run_dir / "dev.jsonl", dev)
    write_jsonl(run_dir / "test_hiacc.jsonl", hiacc["test"])
    write_jsonl(run_dir / "test_openslr.jsonl", openslr_test)
    report = {
        "input": {name: sum(c["source"] == name for c in train_input) for name in ("hiacc", "openslr", "kathbath")},
        "dropped": {**dropped, "length": before - len(train)},
        "train": {name: sum(c["source"] == name for c in train) for name in ("hiacc", "openslr", "kathbath")},
        "train_hours": round(sum(c["seconds"] for c in train) / 3600, 1),
        "prompted": sum(bool(c["prompt"]) for c in train),
        "dev": len(dev),
        "test": {"hiacc": len(hiacc["test"]), "openslr": len(openslr_test)},
        "held_out_hiacc_speakers": sorted(held_out),
        "openslr_train_speakers_also_in_test": len(openslr_speakers & {c["speaker"] for c in openslr_train}),
        "romanised_words": len(table),
        "words_set_by_hand": sum(word in overrides for word in table),
    }
    (run_dir / "data_report.json").write_text(json.dumps(report, indent=1), encoding="utf-8")
    return report
