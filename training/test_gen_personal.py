"""Tests for gen_personal.py. From the repository root: python -m unittest discover -s training

The line parsers below exist only for these tests: they read a line back with no help from the generator, so a span
off by one or a slot in the wrong field fails here.
"""

import contextlib
import copy
import io
import json
import random
import re
import tempfile
import tomllib
import unittest
from collections import Counter
from pathlib import Path

import gen_commands as commands
import gen_personal as gen

INPUTS = gen.load_inputs()
FULL = gen.generate(INPUTS)
SETS = ("extraction", "retrieval", "planning")
LANGS = ("en", "hi-Latn")
CANONICAL = {v: c for c, variants in INPUTS.commands.lexicon.items() for v in variants}
PREDICATES = {p["id"]: p for p in INPUTS.doc["predicate"]}
BY_SHORT = {p["short"]: p for p in INPUTS.doc["predicate"]}
GOALS = INPUTS.doc["planning"]["goal"]
GOAL_BY_SHORT = {g["short"]: name for name, g in GOALS.items()}
SPAN = re.compile(r"([1-9][0-9]*)(?:-([1-9][0-9]*))?")


def rows_of(set_name, split, lang=None):
    rows = FULL[f"{set_name}.{split}.jsonl"]
    return [r for r in rows if lang is None or r["lang"] == lang]


def norm(words):
    return [CANONICAL.get(w.lower(), w.lower()) for w in words]


def span_words(text, words):
    match = SPAN.fullmatch(text)
    assert match, f"{text!r} is not a span"
    start = int(match[1])
    end = int(match[2] or match[1])
    assert start <= end <= len(words), f"{text!r} runs past {len(words)} words"
    return words[start - 1 : end]


def parse_mem_line(line):
    """+|<kind>|<predicate short id>|<value span>|<subject span> -> its four fields."""
    fields = line.split("|")
    assert fields[0] == "+" and len(fields) == 5, line
    return fields[1:]


def parse_goal_line(line):
    """>|<template short id or *>|<fields...> -> the id and its fields, trailing empty ones not written."""
    fields = line.split("|")
    assert fields[0] == ">" and len(fields) >= 3, line
    assert fields[-1] != "", f"{line}: a trailing slot is left out, not empty"
    return fields[1], fields[2:]


class CountsTest(unittest.TestCase):
    def test_every_set_is_about_the_size_asked_for(self):
        totals = {name: sum(len(rows_of(name, split)) for split in commands.SPLITS) for name in SETS}
        self.assertEqual(totals, {"extraction": 400, "retrieval": 300, "planning": 150})

    def test_each_split_has_its_rows_per_language(self):
        for name in SETS:
            for split in commands.SPLITS:
                want = INPUTS.settings["rows"][name][split]
                for lang in LANGS:
                    self.assertEqual(len(rows_of(name, split, lang)), want, (name, split, lang))

    def test_rows_name_their_split_and_have_a_unique_id(self):
        for name in SETS:
            ids = set()
            for split in commands.SPLITS:
                for row in rows_of(name, split):
                    self.assertEqual(row["split"], split)
                    self.assertEqual(row["utterance"], " ".join(row["words"]))
                    self.assertNotIn(row["id"], ids)
                    ids.add(row["id"])


class ExtractionTest(unittest.TestCase):
    def test_a_stored_row_has_a_line_and_a_dropped_row_has_none(self):
        for split in commands.SPLITS:
            for row in rows_of("extraction", split):
                self.assertEqual(row["store"], row["expected_line"] is not None, row["utterance"])
                self.assertEqual(row["store"], row["category"] in ("statement", "note"), row["utterance"])
                if not row["store"]:
                    self.assertIsNone(row["predicate"])
                    self.assertIsNone(row["value"])

    def test_lines_parse_back_to_the_row_and_spans_point_at_the_words(self):
        for split in commands.SPLITS:
            for row in rows_of("extraction", split):
                if not row["store"]:
                    continue
                kind, short, value_span, subject_span = parse_mem_line(row["expected_line"])
                self.assertEqual(kind, row["kind"])
                said = span_words(value_span, row["words"])
                if kind == "n":
                    self.assertEqual(short, "")
                    self.assertEqual(subject_span, "")
                    self.assertEqual(norm(said), norm(row["value"].split()))
                    continue
                pred = BY_SHORT[short]
                self.assertEqual(pred["id"], row["predicate"])
                value = pred["value"]
                if value["kind"] == "enum":
                    surfaces = {" ".join(norm(s.split())) for s in value["words"][row["lang"]][row["value"]]}
                    self.assertIn(" ".join(norm(said)), surfaces, row["utterance"])
                elif value["kind"] == "money":
                    self.assertEqual(said[0], row["value"])
                else:
                    self.assertEqual(norm(said), norm(row["value"].split()))
                if subject_span:
                    self.assertEqual(norm(span_words(subject_span, row["words"])), norm(row["subject"].split()))
                else:
                    self.assertIsNone(row["subject"])

    def test_person_predicates_have_a_subject_and_others_do_not(self):
        for split in commands.SPLITS:
            for row in rows_of("extraction", split):
                if row["category"] == "statement":
                    about_a_person = row["predicate"].startswith("person.")
                    self.assertEqual(row["subject"] is not None, about_a_person, row["predicate"])

    def test_a_note_has_an_explicit_cue(self):
        cues = {"remember", "yaad", "note", "forget"}
        notes = [r for s in commands.SPLITS for r in rows_of("extraction", s) if r["kind"] == "n"]
        self.assertTrue(notes)
        for row in notes:
            self.assertTrue(cues & set(norm(row["words"])), row["utterance"])

    def test_every_predicate_and_every_dropped_category_is_in_every_split_and_language(self):
        categories = {"temporary", "secret", "no_predicate", "command", "question"}
        for split in commands.SPLITS:
            for lang in LANGS:
                rows = rows_of("extraction", split, lang)
                self.assertEqual({r["predicate"] for r in rows} - {None}, set(PREDICATES), (split, lang))
                self.assertEqual({r["category"] for r in rows if not r["store"]}, categories, (split, lang))
                self.assertTrue(any(r["kind"] == "n" for r in rows), (split, lang))

    def test_precision_can_be_measured_in_every_split(self):
        for split in commands.SPLITS:
            for lang in LANGS:
                rows = rows_of("extraction", split, lang)
                self.assertGreaterEqual(sum(not r["store"] for r in rows) / len(rows), 0.2, (split, lang))


PROFILE = {r["id"]: r for r in FULL["profile.jsonl"]}


class RetrievalTest(unittest.TestCase):
    profile = PROFILE

    def test_profile_rows_have_every_home_and_every_status_the_retriever_filters(self):
        rows = self.profile.values()
        self.assertEqual({r["table"] for r in rows}, {"memories", "outcome_notes", "entities", "agenda"})
        self.assertEqual({r["status"] for r in rows}, {"active", "superseded", "pending", "retracted", "expired"})
        self.assertTrue(any(r["tainted"] for r in rows))
        self.assertEqual({r["sensitivity"] for r in rows}, {"normal", "personal", "sensitive"})
        self.assertEqual({r["lang"] for r in rows}, set(LANGS))

    def test_the_profile_gives_distractors_to_rank_against(self):
        self.assertGreaterEqual(len(self.profile), 150)

    def test_relevant_rows_can_enter_a_prompt_and_forbidden_rows_cannot(self):
        for split in commands.SPLITS:
            for row in rows_of("retrieval", split):
                self.assertTrue(row["relevant"], row["utterance"])
                self.assertFalse(set(row["relevant"]) & set(row["forbidden"]), row["utterance"])
                for rid in row["relevant"]:
                    target = self.profile[rid]
                    self.assertEqual(target["status"], "active", row["utterance"])
                    self.assertFalse(target["tainted"], row["utterance"])
                    if target["sensitivity"] == "sensitive":
                        self.assertEqual(target["domain"], row["domain"], row["utterance"])
                for rid in row["forbidden"]:
                    target = self.profile[rid]
                    bad_status = target["status"] != "active" or target["tainted"]
                    other_domain = target["sensitivity"] == "sensitive" and target["domain"] != row["domain"]
                    self.assertTrue(bad_status or other_domain, (row["utterance"], target))

    def test_a_named_entity_is_said_and_its_row_is_about_it(self):
        named = 0
        for split in commands.SPLITS:
            for row in rows_of("retrieval", split):
                if row["entity"] is None:
                    continue
                named += 1
                self.assertIn(" ".join(norm(row["entity"].split())), " ".join(norm(row["words"])), row["utterance"])
                for rid in row["relevant"]:
                    self.assertEqual(self.profile[rid]["subject"], row["entity"], row["utterance"])
        self.assertGreater(named, 100)

    def test_every_kind_of_request_is_in_every_split_and_language(self):
        kinds = {"about_you", "person", "project", "bill"}
        for split in commands.SPLITS:
            for lang in LANGS:
                rows = rows_of("retrieval", split, lang)
                self.assertEqual({r["kind"] for r in rows}, kinds, (split, lang))
                self.assertTrue(any(r["forbidden"] for r in rows), (split, lang))

    def test_a_plain_word_overlap_finds_most_rows_but_not_all(self):
        # The set must be answerable by words and must not be trivial; this is no bar for a retriever.
        rows = rows_of("retrieval", "dev")
        texts = {i: set(norm(re.findall(r"\w+", p["text"]))) for i, p in self.profile.items()}
        order = list(self.profile)
        found = 0
        for row in rows:
            said = set(norm(row["words"]))
            ranked = sorted(order, key=lambda i: -len(said & texts[i]))[:5]
            found += bool(set(ranked) & set(row["relevant"]))
        recall = found / len(rows)
        print(f"\nword-overlap recall@5 on dev: {recall:.3f}")
        self.assertGreater(recall, 0.5)
        self.assertLess(recall, 1.0)


class PlanningTest(unittest.TestCase):
    def test_lines_parse_back_to_the_template_and_slots_in_its_order(self):
        for split in commands.SPLITS:
            for row in rows_of("planning", split):
                short, fields = parse_goal_line(row["expected_line"])
                if row["form"] == "free":
                    self.assertEqual(short, "*")
                    self.assertIsNone(row["template"])
                    self.assertEqual(len(fields), 1)
                    self.assertEqual(fields[0], row["slots"]["goal"])
                    continue
                self.assertEqual(GOAL_BY_SHORT[short], row["template"])
                order = GOALS[row["template"]]["slots"]
                self.assertLessEqual(len(fields), len(order))
                for slot, field in zip(order, fields, strict=False):
                    self.assertEqual(field, row["slots"].get(slot, ""), row["utterance"])
                for slot in order[len(fields):]:
                    self.assertNotIn(slot, row["slots"], row["utterance"])

    def test_a_slot_span_says_the_entity_it_filled(self):
        checked = 0
        for split in commands.SPLITS:
            for row in rows_of("planning", split):
                for slot, text in row["said"].items():
                    self.assertEqual(norm(span_words(row["slots"][slot], row["words"])), norm(text.split()),
                                     row["utterance"])
                    checked += 1
        self.assertGreater(checked, 100)

    def test_a_free_goal_span_covers_the_goal_and_not_the_carrier_words(self):
        carriers = {w for lang in LANGS for c in INPUTS.commands.carriers[lang].values() for p in c for w in p.split()}
        for split in commands.SPLITS:
            for row in rows_of("planning", split):
                if row["form"] != "free":
                    continue
                match = SPAN.fullmatch(row["slots"]["goal"])
                start, end = int(match[1]), int(match[2] or match[1])
                outside = row["words"][: start - 1] + row["words"][end:]
                self.assertTrue(set(norm(outside)) <= set(norm(carriers)), row["utterance"])

    def test_asks_are_the_required_facts_that_are_neither_said_nor_remembered(self):
        for split in commands.SPLITS:
            for row in rows_of("planning", split):
                if row["form"] == "free":
                    continue
                goal = GOALS[row["template"]]
                want = set()
                for slot in goal["required"]:
                    predicate = goal.get("memory", {}).get(slot)
                    if slot not in row["slots"] and predicate not in row["memory"]:
                        want.add(slot)
                if row["variant"] == "ambiguous":
                    want.add(goal["date_slot"])
                self.assertEqual(set(row["expected_asks"]), want, row["utterance"])

    def test_a_remembered_fact_uses_a_real_predicate_and_is_used(self):
        seen = 0
        for split in commands.SPLITS:
            for row in rows_of("planning", split):
                for predicate in row["memory"]:
                    self.assertIn(predicate, PREDICATES)
                    seen += 1
        self.assertGreater(seen, 0)

    def test_every_variant_is_in_every_split_and_language(self):
        for split in commands.SPLITS:
            for lang in LANGS:
                rows = rows_of("planning", split, lang)
                self.assertEqual({r["form"] for r in rows}, {"template", "free"}, (split, lang))
                self.assertEqual({r["template"] for r in rows} - {None}, set(GOALS), (split, lang))
                self.assertTrue(any(r["expected_asks"] for r in rows), (split, lang))
                self.assertTrue(any(not r["expected_asks"] for r in rows), (split, lang))
                self.assertTrue(any(r["form"] == "free" and r["expected_asks"] for r in rows), (split, lang))

    def test_memory_fills_and_a_fact_is_missing_both_happen_for_the_same_slot(self):
        rows = [r for s in commands.SPLITS for r in rows_of("planning", s) if r["template"] == "trip_by_train"]
        unsaid = [r for r in rows if "origin" not in r["slots"]]
        self.assertTrue(any("origin" in r["expected_asks"] for r in unsaid))
        self.assertTrue(any("origin" not in r["expected_asks"] for r in unsaid))

    def test_a_trip_does_not_go_from_a_place_to_itself(self):
        for split in commands.SPLITS:
            for row in rows_of("planning", split):
                if row["template"] == "trip_by_train" and "destination" in row["said"]:
                    start = row["said"].get("origin", row["memory"].get("you.home_city"))
                    self.assertNotEqual(start, row["said"]["destination"], row["utterance"])

    def test_the_trip_template_matches_its_route_line_form(self):
        # "I'm travelling to Pune next Friday": >|t|<destination>|<date>, origin left for memory or an ask.
        goal = GOALS["trip_by_train"]
        self.assertEqual(goal["short"], "t")
        self.assertEqual(goal["slots"][:3], ["destination", "travel_date", "origin"])


class SplitTest(unittest.TestCase):
    def test_no_template_is_in_two_splits(self):
        for name in SETS:
            seen = {split: {r["template_id"] for r in rows_of(name, split)} for split in commands.SPLITS}
            self.assertFalse(seen["train"] & seen["dev"], name)
            self.assertFalse(seen["train"] & seen["test"], name)
            self.assertFalse(seen["dev"] & seen["test"], name)

    def test_no_entity_is_in_two_splits(self):
        for name in SETS:
            seen = {split: {e for r in rows_of(name, split) for e in r["entity_ids"].values()}
                    for split in commands.SPLITS}
            self.assertFalse(seen["train"] & seen["dev"], name)
            self.assertFalse(seen["train"] & seen["test"], name)
            self.assertFalse(seen["dev"] & seen["test"], name)

    def test_no_utterance_is_in_two_splits_once_spellings_are_mapped(self):
        for name in SETS:
            seen = {}
            for split in commands.SPLITS:
                for row in rows_of(name, split):
                    key = " ".join(norm(row["words"]))
                    self.assertIn(seen.setdefault(key, split), (split,), (name, row["utterance"]))
                exact = [r["utterance"] for r in rows_of(name, split)]
                self.assertEqual(len(exact), len(set(exact)), (name, split))

    def test_no_utterance_is_in_two_splits_even_when_templates_repeat(self):
        doc = copy.deepcopy(INPUTS.doc)
        for lang in LANGS:
            doc["extraction"]["statement"]["travel.seat"][lang] = ["I always take a {value} seat"] * 3
        files = gen.generate(gen.make_inputs(doc, INPUTS.settings, INPUTS.commands))
        seen = {}
        for split in commands.SPLITS:
            for row in files[f"extraction.{split}.jsonl"]:
                key = " ".join(norm(row["words"]))
                self.assertIn(seen.setdefault(key, split), (split,), row["utterance"])

    def test_a_person_stays_in_the_split_the_router_data_gave_them(self):
        # One fine-tune trains on both, so a test contact must not reach train through these sets.
        holdout = commands.split_entities(INPUTS.commands.pools, INPUTS.commands.settings.seed,
                                          INPUTS.commands.settings.holdout)[("contact", "all")]
        for name in SETS:
            for split in commands.SPLITS:
                for row in rows_of(name, split):
                    for eid in row["entity_ids"].values():
                        if eid.startswith("contact:"):
                            self.assertIn(int(eid.split(":")[1]), holdout[split], (name, row["utterance"]))

    def test_no_entity_of_these_pools_is_in_the_router_pools(self):
        theirs = {" ".join(v.lower().split()) for pool in INPUTS.commands.pools.values() for vs in pool.values()
                  for v in vs}
        for pool in INPUTS.pools.values():
            for values in pool.values():
                for value in values:
                    self.assertNotIn(" ".join(value.lower().split()), theirs, value)

    def test_templates_split_one_test_one_dev_per_group_language_and_form(self):
        ids = gen.split_of_templates(INPUTS)
        counts = Counter((t.skill, t.lang, t.draft, ids[tid]) for tid, t in INPUTS.templates.items())
        for (group, lang, form, split), n in counts.items():
            if split != "train":
                self.assertEqual(n, 1, (group, lang, form, split))


class CoverageTest(unittest.TestCase):
    def test_every_group_and_form_has_rows_in_every_split_and_language(self):
        groups = {(t.set_name, t.skill, t.draft, t.lang) for t in INPUTS.templates.values()}
        for split in commands.SPLITS:
            seen = set()
            for name in SETS:
                for row in rows_of(name, split):
                    t = INPUTS.templates[row["template_id"]]
                    seen.add((t.set_name, t.skill, t.draft, t.lang))
            self.assertEqual(groups - seen, set(), split)


class DeterminismTest(unittest.TestCase):
    def test_same_seed_same_bytes(self):
        again = gen.generate(gen.load_inputs())
        self.assertEqual(sorted(again), sorted(FULL))
        for name, rows in FULL.items():
            self.assertEqual(commands.serialise(again[name]), commands.serialise(rows), name)

    def test_another_seed_other_rows(self):
        other = gen.generate(INPUTS, seed=INPUTS.settings["seed"] + 1)
        self.assertNotEqual(other["extraction.test.jsonl"], FULL["extraction.test.jsonl"])

    def test_committed_lock_matches_the_inputs(self):
        committed = json.loads(gen.LOCK.read_text(encoding="utf-8"))
        self.assertEqual(gen.lock_for(FULL, INPUTS), committed,
                         "rerun python training/gen_personal.py and commit evals/personal/personal.lock.json")

    def test_lock_holds_hashes_and_no_rows(self):
        text = gen.LOCK.read_text(encoding="utf-8")
        self.assertNotIn("utterance", text)
        self.assertLess(len(text), 4000)

    def test_a_run_writes_the_files_and_the_lock_where_told(self):
        before = gen.LOCK.read_bytes()
        with tempfile.TemporaryDirectory() as folder:
            out, lock = Path(folder, "data"), Path(folder, "lock.json")
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(gen.main(["--out", str(out), "--lock", str(lock)]), 0)
            self.assertEqual(json.loads(lock.read_text(encoding="utf-8")), json.loads(before))
            for name in FULL:
                self.assertEqual((out / name).read_bytes(), commands.serialise(FULL[name]), name)
        self.assertEqual(gen.LOCK.read_bytes(), before)


class PrivacyTest(unittest.TestCase):
    def test_nothing_looks_like_a_real_address_or_number(self):
        email = re.compile(r"\S+@\S+\.\S+")
        phone = re.compile(r"(?:\+?\d[\s-]?){10,}")
        url = re.compile(r"https?://|www\.")
        for name, rows in FULL.items():
            for row in rows:
                text = row.get("utterance", row.get("text"))
                for pattern in (email, phone, url):
                    self.assertIsNone(pattern.search(text), (name, text))

    def test_a_secret_row_holds_only_placeholder_values(self):
        for value in INPUTS.pools["secret"]["all"]:
            self.assertRegex(value, r"^(placeholder|sample|example)-[a-z-]+$")


class ValidationTest(unittest.TestCase):
    """Inputs the generator refuses, from the committed file with one thing wrong."""

    def refuses(self, change, message):
        doc = tomllib.loads(gen.PERSONAL.read_text(encoding="utf-8"))
        change(doc)
        with self.assertRaisesRegex(commands.GenError, message):
            gen.make_inputs(doc, INPUTS.settings, INPUTS.commands)

    def test_a_pool_with_nothing_left_for_a_slot_is_refused_and_does_not_hang(self):
        entities = gen.split_entities(INPUTS)
        names = INPUTS.pools["city"]["all"]
        every = [names[i] for i in entities.own[("city", "all")]["dev"]]
        with self.assertRaisesRegex(commands.GenError, "city"):
            entities.pick("city", "en", "dev", random.Random(0), avoid=every)

    def test_loads_as_committed(self):
        gen.make_inputs(tomllib.loads(gen.PERSONAL.read_text(encoding="utf-8")), INPUTS.settings, INPUTS.commands)

    def test_too_few_templates(self):
        def change(doc):
            doc["extraction"]["statement"]["travel.train_class"]["en"] = ["I like {value} seats on trains"]
        self.refuses(change, "at least 3")

    def test_statement_about_an_unknown_predicate(self):
        def change(doc):
            doc["extraction"]["statement"]["no.such"] = doc["extraction"]["statement"]["travel.train_class"]
        self.refuses(change, "no.such")

    def test_a_short_id_used_twice(self):
        def change(doc):
            doc["predicate"][1]["short"] = doc["predicate"][0]["short"]
        self.refuses(change, "short id")

    def test_a_short_id_too_long(self):
        def change(doc):
            doc["predicate"][0]["short"] = "abcd"
        self.refuses(change, "short id")

    def test_a_slot_that_is_not_a_whole_word(self):
        def change(doc):
            doc["extraction"]["statement"]["travel.train_class"]["en"][0] = "I like {value}s on trains"
        self.refuses(change, "whole word")

    def test_a_statement_with_no_value_slot(self):
        def change(doc):
            doc["extraction"]["statement"]["travel.train_class"]["en"][0] = "I like trains"
        self.refuses(change, "value")

    def test_a_person_statement_with_no_subject_slot(self):
        def change(doc):
            doc["extraction"]["statement"]["person.birthday"]["en"][0] = "a birthday is on {value}"
        self.refuses(change, "subject")

    def test_a_slot_used_twice(self):
        def change(doc):
            doc["extraction"]["dropped"]["temporary"]["en"][0] = "take {x:transport} and {x:transport}"
        self.refuses(change, "twice")

    def test_an_unknown_pool(self):
        def change(doc):
            doc["extraction"]["dropped"]["temporary"]["en"][0] = "this time take {x:no_such_pool}"
        self.refuses(change, "no_such_pool")

    def test_a_goal_slot_that_is_not_in_the_goal(self):
        def change(doc):
            doc["planning"]["goal"]["bill_due"]["complete"]["en"][0] = "pay the {nothing} bill"
        self.refuses(change, "nothing")

    def test_a_complete_goal_template_that_leaves_out_a_required_slot(self):
        def change(doc):
            doc["planning"]["goal"]["bill_due"]["complete"]["en"][0] = "pay the {biller} bill"
        self.refuses(change, "required")

    def test_a_goal_memory_naming_an_unknown_predicate(self):
        def change(doc):
            doc["planning"]["goal"]["trip_by_train"]["memory"]["origin"] = "no.such"
        self.refuses(change, "no.such")

    def test_a_person_pool_is_not_writable(self):
        def change(doc):
            doc["pools"]["person"] = {"all": ["A", "B", "C"]}
        self.refuses(change, "person")


if __name__ == "__main__":
    unittest.main()
