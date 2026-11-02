"""Tests for the Srota fine-tune's tools, standard library only. The steps that need torch run in the smoke kernel."""

import json
import tarfile
import tempfile
import tomllib
import unittest
from pathlib import Path

import indicxlit_torch as ix
import srota_data as sd
import srota_finetune as sf

ROOT = Path(__file__).resolve().parent.parent


def clip(clip_id="a", text="turn wifi off", sha="s1", speaker="p1", source="openslr", seconds=5.0):
    return {"id": clip_id, "text": text, "sha256": sha, "speaker": speaker, "source": source, "seconds": seconds}


class Romanising(unittest.TestCase):
    def test_only_devanagari_spans_change(self):
        table = {"मेरी": "meri", "को": "ko"}
        self.assertEqual(sd.romanise_text("मेरी file को open", table), "meri file ko open")

    def test_a_mixed_token_keeps_its_latin_part(self):
        self.assertEqual(sd.romanise_text("fileको", {"को": "ko"}), "fileko")

    def test_digits_and_dandas_become_ascii(self):
        self.assertEqual(sd.romanise_text("२० है।", {"है": "hai"}), "20 hai.")

    def test_the_hand_set_spelling_wins_and_only_the_rest_reach_the_model(self):
        class Model:
            def romanise(self, words):
                self.asked = words
                return {word: "model" for word in words}

        model = Model()
        table = sd.romanise_all(["के घर"], model, {"के": "ke"})
        self.assertEqual(table, {"के": "ke", "घर": "model"})
        self.assertEqual(model.asked, ["घर"])

    def test_nukta_letters_are_decomposed_for_the_model(self):
        self.assertEqual(ix.clean_word("ज़"), "ज़")
        self.assertEqual(sd.romanise_text("ज़रा", {ix.clean_word("ज़रा"): "zara"}), "zara")

    def test_a_word_is_encoded_with_its_language_first_and_the_end_last(self):
        symbols = {"__hi__": 9, "क": 5}
        self.assertEqual(ix.encode_word("कक?", symbols, "hi"), [9, 5, 5, ix.UNK, ix.EOS])

    def test_the_dictionary_keeps_fairseqs_order(self):
        self.assertEqual(ix.read_dictionary(["a 10", "b 2", ""]), ["<s>", "<pad>", "</s>", "<unk>", "a", "b"])

    def test_languages_are_sorted_from_the_pairs(self):
        self.assertEqual(ix.language_list({"lang_pairs": ["hi-en", "as-en"]}), ["as", "en", "hi"])

    def test_the_hand_set_table_parses_and_holds_the_command_words(self):
        table = sd.read_table(sf.OVERRIDES)
        self.assertEqual(table["करो"], "karo")
        self.assertEqual(table["बंद"], "band")
        self.assertEqual(len(table), len(set(table)))


class Metrics(unittest.TestCase):
    """The same cases as crates/cay-bench/src/metrics.rs."""

    def test_punctuation_and_case_are_ignored_and_the_lexicon_applies(self):
        lexicon = {"kro": "karo"}
        self.assertEqual(sd.normalise("Wifi band KRO, don't!", lexicon), ["wifi", "band", "karo", "dont"])

    def test_rates_are_summed_over_a_corpus(self):
        tally = sd.Tally()
        tally.add("a b c d", "a x c d", "a x c d", {})
        tally.add("e f", "e f", "e f", {})
        report = tally.report()
        self.assertAlmostEqual(report["wer"], 1 / 6)
        self.assertEqual(report["clips"], 2)

    def test_latin_share_counts_what_the_model_wrote(self):
        tally = sd.Tally()
        tally.add("meri file", "meri file", "मेरी file", {})
        self.assertAlmostEqual(tally.report()["latin_share"], 0.5)
        self.assertEqual(tally.report()["wer"], 0)

    def test_a_mixed_token_counts_as_devanagari(self):
        tally = sd.Tally()
        tally.add("x", "x", "fileको", {})
        self.assertEqual(tally.report()["latin_share"], 0)

    def test_edit_distance(self):
        self.assertEqual(sd.edit_distance(list("kitten"), list("sitting")), 3)
        self.assertEqual(sd.edit_distance([], list("ab")), 2)


class Exclusions(unittest.TestCase):
    def test_a_clip_with_a_test_clips_audio_goes(self):
        kept, dropped = sd.filter_train([clip(sha="same")], [clip(text="other", sha="same")], set(), {})
        self.assertEqual((kept, dropped["audio_hash"]), ([], 1))

    def test_a_clip_with_a_test_clips_transcript_goes_after_normalising(self):
        kept, dropped = sd.filter_train([clip(text="Wifi, band kro")], [clip(text="wifi band karo", sha="t")], set(), {"kro": "karo"})
        self.assertEqual((kept, dropped["transcript"]), ([], 1))

    def test_a_clip_of_a_blocked_speaker_goes(self):
        kept, dropped = sd.filter_train([clip(speaker="AD09")], [clip(text="x", sha="t")], {"AD09"}, {})
        self.assertEqual((kept, dropped["speaker"]), ([], 1))

    def test_other_clips_stay(self):
        kept, dropped = sd.filter_train([clip()], [clip(text="x", sha="t")], {"AD09"}, {})
        self.assertEqual(len(kept), 1)
        self.assertEqual(sum(dropped.values()), 0)

    def test_held_out_speakers_are_stable_and_per_cohort(self):
        speakers = [f"AD{i:02}" for i in range(24)] + [f"CH{i:02}" for i in range(20)]
        chosen = sd.held_out_speakers(speakers, 0.2)
        self.assertEqual(chosen, sd.held_out_speakers(list(reversed(speakers)), 0.2))
        self.assertEqual(sum(s.startswith("AD") for s in chosen), 5)
        self.assertEqual(sum(s.startswith("CH") for s in chosen), 4)


class Mix(unittest.TestCase):
    MIX = {"hiacc_repeat": 3, "short_seconds": 4.0, "short_repeat": 2}

    def test_repeats(self):
        self.assertEqual(sd.repeats_of(clip(source="hiacc"), self.MIX), 3)
        self.assertEqual(sd.repeats_of(clip(seconds=2.0), self.MIX), 2)
        self.assertEqual(sd.repeats_of(clip(source="hiacc", seconds=2.0), self.MIX), 6)
        self.assertEqual(len(sf.expand_rows([clip(), clip(source="hiacc")], self.MIX)), 4)

    def test_prompts_land_on_the_given_share_with_rare_words_only(self):
        clips = [clip(clip_id=str(i), text=f"common word{chr(97 + i % 26)}{chr(97 + i // 26)}") for i in range(400)]
        sd.add_prompts(clips, 0.25, 1)
        prompted = [c for c in clips if c["prompt"]]
        self.assertTrue(70 < len(prompted) < 130)
        self.assertTrue(all(c["prompt"].startswith(sd.PROMPT_HEAD) for c in prompted))
        self.assertTrue(all("common" not in c["prompt"] for c in prompted))

    def test_prompts_do_not_depend_on_the_order_of_a_later_session(self):
        one = sd.add_prompts([clip(clip_id=str(i), text=f"word{i}") for i in range(30)], 0.5, 7)
        two = sd.add_prompts([clip(clip_id=str(i), text=f"word{i}") for i in range(30)], 0.5, 7)
        self.assertEqual(one, two)


class Schedule(unittest.TestCase):
    def test_every_row_is_seen_once_per_epoch(self):
        seconds = [float(i % 25) for i in range(103)]
        schedule = sf.Schedule(seconds, 4, 1)
        seen = [i for step in range(schedule.per_epoch) for i in schedule.at(step)]
        self.assertEqual(sorted(seen), list(range(103)))

    def test_a_resumed_run_gets_the_same_batches(self):
        seconds = [float(i % 25) for i in range(50)]
        first, second = sf.Schedule(seconds, 4, 1), sf.Schedule(seconds, 4, 1)
        self.assertEqual([first.at(s) for s in range(30)], [first.at(s) for s in range(30)])
        self.assertEqual(first.at(17), second.at(17))

    def test_batches_group_by_length(self):
        seconds = [float(i) for i in range(4 * 64)]
        spreads = [max(seconds[i] for i in b) - min(seconds[i] for i in b) for b in sd.batches_of_epoch(seconds, 4, 1, 0)]
        self.assertLessEqual(max(spreads), 3)

    def test_a_new_epoch_is_a_new_order(self):
        seconds = [float(i) for i in range(400)]
        self.assertNotEqual(sd.batches_of_epoch(seconds, 4, 1, 0), sd.batches_of_epoch(seconds, 4, 1, 1))

    def test_total_steps(self):
        self.assertEqual(sf.total_steps(100, 2), 200)
        self.assertEqual(sf.total_steps(100, 2, 12), 12)


class Decoding(unittest.TestCase):
    def test_the_language_tag_is_dropped(self):
        self.assertEqual(sf.spoken_text("language None<asr_text>wifi band karo"), "wifi band karo")
        self.assertEqual(sf.spoken_text("wifi band"), "wifi band")

    def test_targets_carry_the_tag_srota_writes(self):
        self.assertEqual(sf.target_of({"text": "wifi"}), "language None<asr_text>wifi")

    def test_labels_are_the_last_tokens_of_each_row(self):
        self.assertEqual(sf.label_positions([10, 7], [3, 2]), [(7, 10), (5, 7)])

    def test_a_target_that_fills_the_row_is_refused(self):
        with self.assertRaises(sf.FineTuneError):
            sf.label_positions([3], [3])


class Bars(unittest.TestCase):
    def scores(self, wer, share):
        return {"tuned": {"hiacc_held_out": {"wer": wer}, "hiacc_all": {"latin_share": share}}}

    def test_both_bars_pass(self):
        bars = sf.judge(self.scores(0.14, 0.98))
        self.assertTrue(bars["hiacc_held_out_wer_at_most_14_percent"])
        self.assertTrue(bars["latin_share_at_least_98_percent_on_hiacc"])

    def test_a_miss_is_reported(self):
        bars = sf.judge(self.scores(0.15, 0.97))
        self.assertFalse(bars["hiacc_held_out_wer_at_most_14_percent"])
        self.assertFalse(bars["latin_share_at_least_98_percent_on_hiacc"])

    def test_what_the_kernel_cannot_measure_stays_open(self):
        self.assertIn("contact-name recall with the alias prompt", sf.judge(self.scores(0.1, 0.99))["open"])

    def test_no_scores_no_verdict(self):
        self.assertEqual(sf.judge({}), {})


class Sources(unittest.TestCase):
    def test_hiacc_transcripts_keep_commas_in_the_text(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "t.txt"
            path.write_text("AD26028.wav, dish, spoon\nbad line\nAD09.wav, \n", encoding="utf-8")
            self.assertEqual(sd.read_hiacc_transcripts(path), {"AD26028.wav": "dish, spoon"})

    def test_kaldi_lists(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "text"
            path.write_text("utt1 मेरी file\nutt2\n", encoding="utf-8")
            self.assertEqual(sd.read_kaldi(path), {"utt1": "मेरी file"})

    def test_length_limits(self):
        limits = {"min_seconds": 0.3, "max_seconds": 25.0}
        clips = [clip(seconds=0.2), clip(seconds=25.0), clip(seconds=25.1)]
        self.assertEqual(len(sd.in_length(clips, limits)), 1)

    def test_settings_use_cleared_sources_only(self):
        with sf.CONFIG.open("rb") as f:
            config = tomllib.load(f)
        self.assertEqual(sorted(config["sources"]), ["hiacc", "indicxlit", "kathbath", "openslr"])
        self.assertEqual(config["base"]["repo"], "moorlee/qwen3-asr-0.6b-hinglish")
        text = sf.CONFIG.read_text(encoding="utf-8")
        for dropped in ("agarwalayushi", "ujs/", "kaggle.com"):
            self.assertNotIn(dropped, text)


class Package(unittest.TestCase):
    def test_kernels_are_private_on_the_free_t4(self):
        metadata = sf.kernel_metadata("me", "slug", "run", False)
        self.assertTrue(metadata["is_private"])
        self.assertEqual(metadata["machine_shape"], "NvidiaTeslaT4")
        self.assertEqual(metadata["kernel_sources"], [])

    def test_a_resumed_run_reads_its_own_output(self):
        self.assertEqual(sf.kernel_metadata("me", "slug", "run", True)["kernel_sources"], ["me/slug-run"])

    def test_package_holds_the_tools_and_two_kernels(self):
        with tempfile.TemporaryDirectory() as folder:
            sf.package(folder, "me", "slug")
            with tarfile.open(Path(folder) / "dataset" / "cay-training.tgz") as tar:
                names = tar.getnames()
            self.assertIn("training/srota_finetune.py", names)
            self.assertIn("training/romanise_overrides.tsv", names)
            self.assertIn("evals/lexicon.tsv", names)
            smoke = (Path(folder) / "kernel-smoke" / "srota_kaggle_kernel.py").read_text(encoding="utf-8")
            full = (Path(folder) / "kernel-run" / "srota_kaggle_kernel.py").read_text(encoding="utf-8")
            self.assertIn('PROFILE = "smoke"', smoke)
            self.assertIn('PROFILE = "kaggle"', full)
            metadata = json.loads((Path(folder) / "kernel-run" / "kernel-metadata.json").read_text(encoding="utf-8"))
            self.assertEqual(metadata["id"], "me/slug-run")

    def test_the_kernel_script_holds_no_key(self):
        text = sf.KERNEL_SCRIPT.read_text(encoding="utf-8").lower()
        for word in ("token", "secret", "password", "kaggle.json"):
            self.assertNotIn(word, text)


if __name__ == "__main__":
    unittest.main()
