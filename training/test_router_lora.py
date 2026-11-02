"""Tests for router_lora.py, standard library only. The steps that need torch run in the smoke run (docs/training.md)."""

import json
import tarfile
import tempfile
import tomllib
import unittest
from pathlib import Path

import kaggle_kernel
import router_lora as rl

ROOT = Path(__file__).resolve().parent.parent


def row(split="train", template="net.wifi/en/00", words=("turn", "wifi", "off"), line="w|off", elements=()):
    return {
        "split": split,
        "template_id": template,
        "words": list(words),
        "expected_line": line,
        "elements": list(elements),
    }


class Prompt(unittest.TestCase):
    def test_the_suffix_matches_the_cases_the_rust_side_reads_too(self):
        cases = json.loads((ROOT / "evals" / "router" / "suffix_cases.json").read_text(encoding="utf-8"))
        self.assertGreaterEqual(len(cases), 2)
        for case in cases:
            self.assertEqual(rl.suffix(case["words"], case["elements"]), case["suffix"])

    def test_head_rest_and_target_rebuild_the_servers_chat_template(self):
        # The pinned llama-server's /apply-template output with -rea off, and the line and its end token after it.
        whole = rl.head_text("S") + rl.rest_text(row()) + rl.target_text(row())
        self.assertEqual(
            whole,
            "<|im_start|>system\nS<|im_end|>\n<|im_start|>user\n"
            "context: app=- window=- list=0 | transcript: 1:turn 2:wifi 3:off<|im_end|>\n"
            "<|im_start|>assistant\n<think>\n\n</think>\n\nw|off<|im_end|>",
        )


class CacheCheck(unittest.TestCase):
    def test_rounding_passes_and_a_real_difference_stops_the_run(self):
        self.assertTrue(rl.cache_agrees(22.351, 22.439))
        self.assertFalse(rl.cache_agrees(22.0, 22.6))
        self.assertFalse(rl.cache_agrees(22.6, 22.0))


class Data(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.path = Path(self.dir.name)

    def lock_for(self, file):
        lock = self.path / "lock.json"
        lock.write_text(json.dumps({"files": {"train.jsonl": {"sha256": rl.sha256_file(file)}}}), encoding="utf-8")
        return lock

    def test_a_train_file_with_a_test_row_is_refused(self):
        file = self.path / "train.jsonl"
        file.write_text(json.dumps(row()) + "\n" + json.dumps(row(split="test")) + "\n", encoding="utf-8")
        with self.assertRaisesRegex(rl.LoraError, "test row"):
            rl.load_train(file, self.lock_for(file))

    def test_a_dev_row_is_refused(self):
        with self.assertRaisesRegex(rl.LoraError, "dev row"):
            rl.refuse_other_splits([row(), row(split="dev")])

    def test_a_file_the_lock_does_not_name_is_refused(self):
        file = self.path / "train.jsonl"
        file.write_text(json.dumps(row()) + "\n", encoding="utf-8")
        lock = self.lock_for(file)
        file.write_text(json.dumps(row(line="w|on")) + "\n", encoding="utf-8")
        with self.assertRaisesRegex(rl.LoraError, "not the locked"):
            rl.load_train(file, lock)

    def test_the_locked_file_loads(self):
        file = self.path / "train.jsonl"
        file.write_text(json.dumps(row()) + "\n", encoding="utf-8")
        self.assertEqual(rl.load_train(file, self.lock_for(file)), [row()])

    def test_generating_keeps_only_the_train_split_and_it_matches_the_real_lock(self):
        train = rl.generate_train(self.path / "data")
        kept = sorted(p.name for p in train.parent.iterdir())
        self.assertEqual(kept, ["commands.lock.json", "extra.jsonl", "train.jsonl"])
        rows = rl.load_train(train)
        self.assertEqual(len(rows), 30000)
        self.assertEqual({r["split"] for r in rows}, {"train"})

    def test_generating_stops_when_the_data_differs_from_the_lock(self):
        lock = self.path / "other.json"
        lock.write_text('{"files": {}}', encoding="utf-8")
        with self.assertRaisesRegex(rl.LoraError, "differs"):
            rl.generate_train(self.path / "data", lock)


class Order(unittest.TestCase):
    def test_an_epoch_uses_every_row_once(self):
        picked = [i for step in range(10) for i in rl.batch_at(7, step, 3, 30)]
        self.assertEqual(sorted(picked), list(range(30)))

    def test_the_same_step_gives_the_same_rows_so_a_resume_continues(self):
        self.assertEqual(rl.batch_at(7, 12, 8, 100), rl.batch_at(7, 12, 8, 100))
        self.assertNotEqual(rl.batch_at(7, 0, 8, 100), rl.batch_at(8, 0, 8, 100))

    def test_a_batch_across_an_epoch_boundary_stays_full(self):
        for step in range(40):
            self.assertEqual(len(rl.batch_at(1, step, 8, 30)), 8)

    def test_epochs_are_shuffled_differently(self):
        self.assertNotEqual(rl.order_of(1, 0, 50), rl.order_of(1, 1, 50))

    def test_total_steps_counts_epochs_and_the_cap(self):
        self.assertEqual(rl.total_steps(10, 2, 3), 7)
        self.assertEqual(rl.total_steps(10, 2, 3, 4), 4)

    def test_the_learning_rate_warms_up_then_falls_to_zero(self):
        self.assertAlmostEqual(rl.learning_rate(0, 100, 10, 1.0), 0.1)
        self.assertAlmostEqual(rl.learning_rate(9, 100, 10, 1.0), 1.0)
        self.assertAlmostEqual(rl.learning_rate(10, 100, 10, 1.0), 1.0)
        self.assertAlmostEqual(rl.learning_rate(100, 100, 10, 1.0), 0.0)
        self.assertLess(rl.learning_rate(60, 100, 10, 1.0), rl.learning_rate(20, 100, 10, 1.0))


class Checkpoints(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.path = Path(self.dir.name)

    def make(self, step, whole=True):
        folder = self.path / f"checkpoint-{step}"
        folder.mkdir()
        if whole:
            (folder / "state.json").write_text("{}", encoding="utf-8")

    def test_the_newest_whole_checkpoint_wins_numerically(self):
        self.make(9)
        self.make(100)
        self.make(200, whole=False)
        (self.path / "partial-300").mkdir()
        self.assertEqual(rl.latest_checkpoint(self.path).name, "checkpoint-100")

    def test_no_checkpoint_is_none(self):
        self.assertIsNone(rl.latest_checkpoint(self.path))

    def test_pruning_keeps_the_two_newest(self):
        for step in (2, 10, 30):
            self.make(step)
        rl.prune_checkpoints(self.path)
        self.assertEqual(sorted(p.name for p in self.path.iterdir()), ["checkpoint-10", "checkpoint-30"])

    def test_a_resume_with_other_data_or_settings_is_refused(self):
        same = rl.fingerprint({"a": 1}, "data", "prefix", "rev")
        for other in (
            rl.fingerprint({"a": 2}, "data", "prefix", "rev"),
            rl.fingerprint({"a": 1}, "other", "prefix", "rev"),
            rl.fingerprint({"a": 1}, "data", "other", "rev"),
            rl.fingerprint({"a": 1}, "data", "prefix", "other"),
        ):
            with self.assertRaisesRegex(rl.LoraError, "another run"):
                rl.check_resume({"fingerprint": other}, same)
        rl.check_resume({"fingerprint": same}, same)

    def test_a_checkpoint_moves_between_machines_that_see_as_many_rows_per_update(self):
        kaggle = {"batch": 4, "accumulate": 4, "log_every": 100}
        laptop = {"batch": 1, "accumulate": 16, "log_every": 400}
        self.assertEqual(rl.update_shape(kaggle), rl.update_shape(laptop))
        self.assertNotEqual(rl.update_shape(kaggle), rl.update_shape({"batch": 4, "accumulate": 2}))
        self.assertNotEqual(rl.update_shape(kaggle), rl.update_shape({**kaggle, "rows": 64}))

    def test_a_moved_checkpoint_carries_on_at_the_same_rows_on_a_whole_update(self):
        self.assertEqual(rl.step_here({"step": 1500, "batch": 4}, 1, 16), 6000)
        self.assertEqual(rl.step_here({"step": 1501, "batch": 4}, 1, 16), 6000)
        self.assertEqual(rl.step_here({"step": 6000, "batch": 1}, 4, 4), 1500)
        self.assertEqual(rl.step_here({"step": 6007, "batch": 1}, 4, 4), 1500)

    def test_the_same_machine_carries_on_at_its_own_step(self):
        self.assertEqual(rl.step_here({"step": 1501, "batch": 4}, 4, 4), 1501)
        self.assertEqual(rl.step_here({"step": 1501}, 4, 4), 1501)

    def test_a_stop_comes_from_a_signal_a_file_or_the_clock(self):
        now = rl.time.monotonic()
        self.assertFalse(rl.should_stop(self.path, now, 0, []))
        self.assertTrue(rl.should_stop(self.path, now, 0, [True]))
        self.assertTrue(rl.should_stop(self.path, now - 120, 1, []))
        self.assertFalse(rl.should_stop(self.path, now, 1, []))
        (self.path / "STOP").touch()
        self.assertTrue(rl.should_stop(self.path, now, 0, []))


class Fetch(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.path = Path(self.dir.name)
        self.source = self.path / "source.bin"
        self.source.write_bytes(b"weights")

    def test_a_wrong_hash_leaves_nothing_behind(self):
        dest = self.path / "out" / "file.bin"
        with self.assertRaisesRegex(rl.LoraError, "expected"):
            rl.fetch(self.source.as_uri(), dest, "0" * 64)
        self.assertEqual(list(dest.parent.iterdir()), [])

    def test_the_right_hash_lands_and_is_not_fetched_again(self):
        dest = self.path / "file.bin"
        sha = rl.sha256_file(self.source)
        rl.fetch(self.source.as_uri(), dest, sha)
        self.source.unlink()
        self.assertEqual(rl.fetch(self.source.as_uri(), dest, sha).read_bytes(), b"weights")

    def test_a_base_folder_without_the_pinned_files_is_refused(self):
        config = {"base": {"files": {"model.safetensors": "0" * 64}}}
        with self.assertRaisesRegex(rl.LoraError, "not the pinned"):
            rl.check_base(config, self.path)


class Config(unittest.TestCase):
    def setUp(self):
        with rl.CONFIG.open("rb") as f:
            self.config = tomllib.load(f)

    def test_every_profile_steps_with_the_same_effective_batch(self):
        sizes = {p["batch"] * p["accumulate"] for name, p in self.config["profile"].items() if name != "smoke"}
        self.assertEqual(sizes, {8})

    def test_the_large_files_and_build_are_pinned_by_hash(self):
        for sha in [
            *self.config["base"]["files"].values(),
            self.config["llama"]["linux_sha256"],
            self.config["llama"]["source_sha256"],
        ]:
            self.assertRegex(sha, r"^[0-9a-f]{64}$")
        self.assertRegex(self.config["base"]["revision"], r"^[0-9a-f]{40}$")
        self.assertIn(self.config["llama"]["build"], self.config["llama"]["linux_url"])

    def test_the_build_is_the_one_the_lock_needs_on_kaggle_and_laptop(self):
        self.assertEqual(self.config["profile"]["kaggle"]["device"], "cuda")
        self.assertEqual(self.config["profile"]["laptop"]["device"], "cuda")
        self.assertEqual(self.config["profile"]["smoke"]["device"], "cpu")


class Record(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.path = Path(self.dir.name)
        with rl.CONFIG.open("rb") as f:
            self.config = tomllib.load(f)

    def test_a_record_needs_the_gguf(self):
        with self.assertRaisesRegex(rl.LoraError, "gguf step"):
            rl.build_record(self.config, "smoke", self.path, "sha")

    def test_a_record_holds_hashes_and_metrics_and_no_data(self):
        (self.path / "router-Q4_K_M.gguf").write_bytes(b"gguf")
        (self.path / "adapter").mkdir()
        (self.path / "adapter" / "adapter_model.safetensors").write_bytes(b"lora")
        rows = [
            {"step": 2, "loss": 3.0, "seconds_per_step": 1.0, "peak_vram_mib": 900, "cache_gap": 0.1},
            {"step": 4, "loss": 1.5, "seconds_per_step": 0.9, "peak_vram_mib": 800, "cache_gap": 0.1},
        ]
        (self.path / "metrics.jsonl").write_text("\n".join(json.dumps(r) for r in rows), encoding="utf-8")
        report = self.path / "report.txt"
        report.write_text("verdict pass\n", encoding="utf-8")
        record = rl.build_record(self.config, "smoke", self.path, "trainsha", report)
        self.assertEqual(record["data"]["train_sha256"], "trainsha")
        self.assertEqual(record["base"]["revision"], self.config["base"]["revision"])
        self.assertEqual(record["gguf"]["sha256"], rl.sha256_file(self.path / "router-Q4_K_M.gguf"))
        self.assertEqual(record["metrics"]["last_loss"], 1.5)
        self.assertEqual(record["metrics"]["peak_vram_mib"], 900)
        self.assertEqual(record["eval_report"], ["verdict pass"])
        text = json.dumps(record)
        self.assertNotIn("utterance", text)
        self.assertNotIn("expected_line", text)


class Package(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.path = Path(self.dir.name)

    def test_the_package_holds_the_inputs_and_no_generated_data(self):
        files = rl.package_files()
        for needed in (
            "training/router_lora.py",
            "training/gen_commands.py",
            "evals/router/prefix.txt",
            "evals/lexicon.tsv",
            "skills/net.wifi.toml",
        ):
            self.assertIn(needed, files)
        self.assertFalse([f for f in files if f.startswith("training/data/") or f.endswith(".jsonl")])

    def test_a_jsonl_file_beside_the_inputs_stops_the_package(self):
        (self.path / "evals" / "router").mkdir(parents=True)
        (self.path / "evals" / "router" / "test.jsonl").write_text("{}", encoding="utf-8")
        with self.assertRaisesRegex(rl.LoraError, "must not be packaged"):
            orig, rl.PACKAGE = rl.PACKAGE, ("evals/router",)
            try:
                rl.package_files(self.path)
            finally:
                rl.PACKAGE = orig

    def test_the_kernel_is_private_on_a_gpu_with_the_dataset_attached(self):
        dataset, kernel = rl.package(self.path, "someone", "slug")
        meta = json.loads((kernel / "kernel-metadata.json").read_text(encoding="utf-8"))
        self.assertIs(meta["is_private"], True)
        self.assertIs(meta["enable_gpu"], True)
        self.assertEqual(meta["dataset_sources"], ["someone/slug"])
        self.assertEqual(meta["id"], "someone/slug-run")
        self.assertTrue((kernel / meta["code_file"]).is_file())
        with tarfile.open(dataset / "cay-training.tgz") as tar:
            names = tar.getnames()
        self.assertIn("training/router_lora.py", names)
        self.assertNotIn("docs", {n.split("/")[0] for n in names})

    def test_an_attached_earlier_runs_checkpoints_are_restored_and_a_partial_one_is_not(self):
        whole = self.path / "input" / "old" / "run" / "checkpoint-250"
        whole.mkdir(parents=True)
        (whole / "state.json").write_text("{}", encoding="utf-8")
        (self.path / "input" / "old" / "run" / "partial-500").mkdir()
        run = self.path / "run"
        kaggle_kernel.restore_checkpoints(self.path / "input", run)
        self.assertEqual(rl.latest_checkpoint(run).name, "checkpoint-250")
        self.assertEqual([p.name for p in run.iterdir()], ["checkpoint-250"])

    def test_no_file_that_goes_up_mentions_a_key(self):
        for name in ("training/kaggle_kernel.py", "training/router_lora.toml"):
            text = (ROOT / name).read_text(encoding="utf-8").lower()
            for word in ("kaggle_api_token", "access_token", "kgat", "hf_token"):
                self.assertNotIn(word, text, name)


if __name__ == "__main__":
    unittest.main()
