"""Tests for gen_commands.py. From the repository root: python -m unittest discover -s training

The route-line parser below exists only for these tests: it reads a line back with no help from the generator,
so a line the generator gets wrong (a wrong arity, a span off by one, two readings) fails here.
"""

import contextlib
import copy
import io
import itertools
import json
import re
import tempfile
import tomllib
import unittest
from pathlib import Path

import gen_commands as gen

SMALL = {"train": 150, "dev": 60, "test": 60}
SEEDS = range(8)

SPAN = re.compile(r"([1-9][0-9]*)(?:-([1-9][0-9]*))?")
INT = re.compile(r"[0-9]{1,3}")
DUR = re.compile(r"[1-9][0-9]*[mhd]|at [0-2][0-9]:[0-5][0-9]")
REF = re.compile(r"\$([0-2])(?:\.[a-z]+)?")


class Unparsable(Exception):
    pass


def parse_plan(text, skills, switches, n_words, elem_ids):
    """Read a route plan (1-3 lines) into [(skill id, {arg: value}, draft)].

    A span is (from, to), a switch flag True, a negated flag the span of its name, an int an int; other kinds
    keep their text. Raises Unparsable for anything the grammar does not allow. Where leaving out different
    optional arguments fits the same fields, the earliest argument that can take a field takes it.
    """
    by_short = {s.short: s for s in skills.values()}
    lines = text.split("\n")
    if not 1 <= len(lines) <= 3 or "" in lines:
        raise Unparsable(f"{text!r}: a plan has 1-3 non-empty lines")
    plan = []
    for index, line in enumerate(lines):
        last = index == len(lines) - 1
        draft = line.endswith(">")
        body = line[:-1] if draft else line
        if body == "-":
            if len(lines) > 1 or draft:
                raise Unparsable(f"{text!r}: '-' stands alone")
            plan.append(("-", {}, False))
            continue
        short, *fields = body.split("|")
        skill = by_short.get(short)
        if skill is None:
            raise Unparsable(f"{line!r}: no skill has short id {short!r}")
        if skill.id == "t16.step":
            args = parse_acts(line, fields, n_words, elem_ids)
        else:
            # assign() tries taking a field before skipping an optional argument, so the first reading is the
            # one that gives each field to the earliest argument.
            args = next(assign(skill, fields, 0, 0, {}, n_words, index, elem_ids, switches), None)
            if args is None:
                raise Unparsable(f"{line!r}: does not fit {skill.id}'s arguments")
        if draft and not (last and skill.drafts and any(a.name == "text" and a.kind == "span" for a in skill.args)):
            raise Unparsable(f"{line!r}: '>' only ends the last line of a drafting skill")
        if not last and not skill.chainable:
            raise Unparsable(f"{line!r}: {skill.id} cannot be followed by another line")
        plan.append((skill.id, args, draft))
    return plan


def assign(skill, fields, i, j, acc, n_words, index, elem_ids, switches):
    """Every way to give fields[j:] to skill.args[i:] in order, skipping only optional arguments."""
    if i == len(skill.args):
        if j == len(fields):
            yield dict(acc)
        return
    arg = skill.args[i]
    if j < len(fields):
        value = field_value(skill, arg, fields[j], n_words, index, elem_ids, switches)
        if value is not None:
            yield from assign(skill, fields, i + 1, j + 1, {**acc, arg.name: value}, n_words, index, elem_ids,
                              switches)
    if arg.optional:
        yield from assign(skill, fields, i + 1, j, acc, n_words, index, elem_ids, switches)


def field_value(skill, arg, field, n_words, index, elem_ids, switches):
    if arg.kind in ("name", "span"):
        return span(field, n_words)
    if arg.kind == "flag":
        if f"{skill.id}.{arg.name}" in switches:
            return True if field == arg.name else None
        return span(field[1:], n_words) if field.startswith("-") else None
    if arg.kind == "enum":
        return field if field in arg.values else None
    if arg.kind == "int":
        if not INT.fullmatch(field):
            return None
        n = int(field)
        low = arg.lo if arg.lo is not None else 0
        high = arg.hi if arg.hi is not None else 999
        return n if low <= n <= high else None
    if arg.kind == "dur":
        return field if DUR.fullmatch(field) else None
    if arg.kind == "ref":
        m = REF.fullmatch(field)
        return field if m and int(m[1]) < index else None
    if arg.kind == "elem":
        return field if field in elem_ids else None
    raise AssertionError(f"unknown kind {arg.kind}")


def span(field, n_words):
    m = SPAN.fullmatch(field)
    if not m:
        return None
    a, b = int(m[1]), int(m[2] or m[1])
    return (a, b) if 1 <= a <= b <= n_words else None


def parse_acts(line, fields, n_words, elem_ids):
    acts, k = [], 0
    while k < len(fields):
        f = fields[k]
        if f in ("e", "su", "sd"):
            acts.append((f,))
        elif f[:1] == "k" and f[1:] in elem_ids:
            acts.append(("k", f[1:]))
        elif f[:1] == "t" and f[1:] in elem_ids and k + 1 < len(fields) and span(fields[k + 1], n_words):
            acts.append(("t", f[1:], span(fields[k + 1], n_words)))
            k += 1
        else:
            raise Unparsable(f"{line!r}: {f!r} is not an action")
        k += 1
    if not 1 <= len(acts) <= 2:
        raise Unparsable(f"{line!r}: a step has 1-2 actions")
    return {"acts": acts}


def setUpModule():
    global INPUTS, FULL, CANON
    INPUTS = gen.load_inputs()
    FULL = gen.generate(INPUTS)
    CANON = {v: c for c, variants in INPUTS.lexicon.items() for v in variants}


def norm(words):
    return [CANON.get(w.lower(), w.lower()) for w in words]


def rows_of(splits):
    return [row for rows in splits.values() for row in rows]


def parse_row(row):
    return parse_plan(row["expected_line"], INPUTS.skills, INPUTS.switches, len(row["words"]),
                      {e["id"] for e in row["elements"]})


class ParserTest(unittest.TestCase):
    """The parser accepts the documented line forms and rejects malformed ones, so the checks below mean something."""

    def parse(self, line, n_words=9, elems=("a", "b", "c")):
        return parse_plan(line, INPUTS.skills, INPUTS.switches, n_words, set(elems))

    def test_documented_lines(self):
        self.assertEqual(self.parse("m|2|4-6>", 6), [("gmail.send", {"to": (2, 2), "text": (4, 6)}, True)])
        self.assertEqual(self.parse("7|2|3-6", 6), [("whatsapp.send", {"chat": (2, 2), "text": (3, 6)}, False)])
        self.assertEqual(self.parse("R|2", 7), [("reel_to_whatsapp", {"to": (2, 2)}, False)])
        self.assertEqual(self.parse("g|2|-6|wifi", 11)[0][1], {"game": (2, 2), "account": (6, 6), "wifi": True})
        self.assertEqual(self.parse("g|2|wifi", 6)[0][1], {"game": (2, 2), "wifi": True})
        self.assertEqual(self.parse("c|b"), [("click", {"target": "b"}, False)])
        self.assertEqual([p[0] for p in self.parse("1|1h\nw|on")], ["trigger.after", "net.wifi"])
        self.assertEqual(self.parse("2|at 18:30\nw|on")[0][1], {"time": "at 18:30"})
        self.assertEqual([p[1] for p in self.parse("L|2\n4|$0\nw|on")][1], {"process": "$0"})
        self.assertEqual(self.parse("T|tb|4-5|e")[0][1], {"acts": [("t", "b", (4, 5)), ("e",)]})
        self.assertEqual(self.parse("V|30")[0][1], {"level": 30})
        self.assertEqual(self.parse("A"), [("steam.accounts", {}, False)])
        self.assertEqual(self.parse("M|5-7")[0][1], {"text": (5, 7)})
        self.assertEqual(self.parse("M|2|5-7")[0][1], {"dir": (2, 2), "text": (5, 7)})
        self.assertEqual(self.parse("q|2")[0][1], {"course": (2, 2)})
        self.assertEqual(self.parse("q|2|4")[0][1], {"course": (2, 2), "assignment": (4, 4)})

    def test_rejects_malformed_lines(self):
        for line, why in [
            ("7|2", "missing required argument"),
            ("7|2|3-9", "span past the last word"),
            ("7|3-2|4", "span runs backwards"),
            ("w|on>", "draft on a skill that does not draft"),
            ("7|2|3-4\nw|on", "a send followed by another line"),
            ("c|z", "element not in the list"),
            ("?|2", "unknown short id"),
            ("4|$0", "reference to a line that is not earlier"),
            ("q|1|2|3|4", "more fields than arguments"),
            ("V|101", "int above the manifest's max"),
            ("w|maybe", "value not in the enum"),
            ("T|e|e|e", "more than two actions"),
            ("n|2\n\nw|on", "empty line"),
        ]:
            with self.subTest(why=why), self.assertRaises(Unparsable):
                self.parse(line, 6)


class GeneratedRowsTest(unittest.TestCase):
    def test_every_skill_in_every_split_and_language(self):
        for split, rows in FULL.items():
            for lang in INPUTS.languages:
                with self.subTest(split=split, lang=lang):
                    seen = {r["skill"] for r in rows if r["lang"] == lang}
                    self.assertEqual(seen, set(INPUTS.skills))

    def test_row_counts_and_test_floor(self):
        rows = INPUTS.settings.rows
        self.assertGreaterEqual(rows["test"], 1000)
        for split, split_rows in FULL.items():
            for lang in INPUTS.languages:
                self.assertEqual(sum(r["lang"] == lang for r in split_rows), rows[split], (split, lang))

    def test_row_shape(self):
        keys = ["utterance", "words", "expected_line", "skill", "lang", "template_id", "entity_ids", "elements",
                "split"]
        for split, rows in FULL.items():
            for row in rows:
                self.assertEqual(list(row), keys)
                self.assertEqual(row["split"], split)
                self.assertEqual(row["utterance"].split(), row["words"])
                self.assertEqual(" ".join(row["words"]), row["utterance"])

    def test_lines_parse_back_to_the_template_plan_and_spans_point_at_the_words(self):
        for row in rows_of(FULL):
            with self.subTest(utterance=row["utterance"], line=row["expected_line"]):
                self.check_row(row)

    def check_row(self, row):
        t = INPUTS.templates[row["template_id"]]
        self.assertEqual((row["skill"], row["lang"]), (t.skill, t.lang))
        plan = parse_row(row)
        self.assertEqual([p[0] for p in plan], [s.skill for s in t.steps])
        self.assertEqual([p[2] for p in plan], [False] * (len(plan) - 1) + [t.draft])
        self.assertEqual(set(row["entity_ids"]), {s for s, slot in t.slots.items() if slot.pool in INPUTS.pools})
        for (skill_id, args, _), step in zip(plan, t.steps):
            if skill_id == "t16.step":
                self.check_acts(row, t, args["acts"])
                continue
            self.assertEqual(set(args), {a for a, _ in step.args} | set(t.switches))
            for name in t.switches:
                self.assertIs(args[name], True)
            for name, value in step.args:
                if value.startswith("{"):
                    self.check_slot(row, t, value[1:-1], args[name])
                else:
                    self.assertEqual(args[name], value)

    def check_acts(self, row, t, acts):
        self.assertEqual(len(acts), len(t.acts))
        for got, want in zip(acts, t.acts):
            self.assertEqual(got[0], want[0])
            for value, slot in zip(got[1:], want[1:]):
                self.check_slot(row, t, slot, value)

    def check_slot(self, row, t, slot, value):
        s = t.slots[slot]
        words = row["words"]
        if s.kind == "elem":
            (element,) = [e for e in row["elements"] if e["id"] == value]
            self.assertEqual(element["name"], gen.entity_text(INPUTS, row["entity_ids"][slot]))
        elif s.kind in ("name", "span", "flag"):
            a, b = value
            text = gen.entity_text(INPUTS, row["entity_ids"][slot])
            self.assertEqual(norm(words[a - 1:b]), norm(text.split()))
        elif s.kind == "enum":
            surfaces = [x.split() for x in INPUTS.enum_surfaces(s.skill, s.arg, value, row["lang"])]
            windows = [words[i:i + len(x)] for x in surfaces for i in range(len(words))]
            self.assertTrue(any(w == x for w in windows for x in surfaces), (value, words))
        elif s.kind == "int":
            self.assertIn(str(value), words)
        elif s.kind == "dur":
            self.assertRegex(value, DUR)
        else:
            self.fail(f"unchecked kind {s.kind}")

    def test_elements_have_unique_ids_and_names(self):
        for row in rows_of(FULL):
            ids = [e["id"] for e in row["elements"]]
            names = [e["name"].lower() for e in row["elements"]]
            self.assertEqual(len(set(ids)), len(ids))
            self.assertEqual(len(set(names)), len(names))

    def test_hinglish_rows_use_lexicon_variants(self):
        variants = set(CANON)
        hi = [r for r in FULL["train"] if r["lang"] == "hi-Latn"]
        with_variant = sum(any(w in variants for w in r["words"]) for r in hi)
        self.assertGreater(with_variant / len(hi), 0.3)
        en = [r for r in FULL["train"] if r["lang"] == "en"]
        self.assertFalse([r["utterance"] for r in en if any(w in variants for w in r["words"])])

    def test_entities_hold_no_addresses_or_numbers_of_people(self):
        for pool, by_lang in INPUTS.pools.items():
            for values in by_lang.values():
                for value in values:
                    self.assertNotIn("@", value, pool)
                    self.assertIsNone(re.search(r"\d{6,}", value), pool)


class SplitTest(unittest.TestCase):
    """No template, entity or utterance is shared between splits, for any seed."""

    def test_disjoint_over_seeds(self):
        for seed in SEEDS:
            splits = gen.generate(INPUTS, seed=seed, rows=SMALL)
            for (a, rows_a), (b, rows_b) in itertools.combinations(splits.items(), 2):
                with self.subTest(seed=seed, pair=(a, b)):
                    self.assertFalse(self.templates(rows_a) & self.templates(rows_b))
                    self.assertFalse(self.entity_ids(rows_a) & self.entity_ids(rows_b))
                    self.assertFalse(self.entity_strings(rows_a) & self.entity_strings(rows_b))
                    self.assertFalse(self.utterances(rows_a) & self.utterances(rows_b))

    def test_every_skill_in_train_over_seeds(self):
        for seed in SEEDS:
            train = gen.generate(INPUTS, seed=seed, rows=SMALL)["train"]
            for lang in INPUTS.languages:
                self.assertEqual({r["skill"] for r in train if r["lang"] == lang}, set(INPUTS.skills), (seed, lang))

    def test_template_split_has_one_test_and_one_dev_template_per_group(self):
        # A group is a skill, a language and a form (the line ends with ">" or not), so every split has both
        # forms of a skill that has both and train never lacks the form test measures.
        for seed in SEEDS:
            assigned = gen.split_templates(INPUTS.templates, seed)
            groups = {}
            for tid, split in assigned.items():
                t = INPUTS.templates[tid]
                groups.setdefault((t.skill, t.lang, t.draft), []).append(split)
            for key, splits in groups.items():
                self.assertEqual((splits.count("test"), splits.count("dev")), (1, 1), (seed, key))

    def test_every_split_has_every_draft_form_of_a_skill(self):
        forms = {(t.skill, t.lang, t.draft) for t in INPUTS.templates.values()}
        for split, rows in FULL.items():
            with self.subTest(split=split):
                got = {(r["skill"], r["lang"], r["expected_line"].endswith(">")) for r in rows}
                self.assertEqual(got, forms)

    def test_no_utterance_in_two_splits_even_when_templates_repeat(self):
        # Templates in different splits can still say the same words; the generator drops the later split's copy.
        # Five copies of one template and no carrier words leave net.wifi two utterances, which train takes. In
        # Hinglish "karo" and its variant "kro" spell one utterance two ways, which count as the same.
        doc = tomllib.loads(gen.TEMPLATES.read_text(encoding="utf-8"))
        doc["templates"]["net.wifi"]["en"] = ["wifi {state}"] * 5
        doc["templates"]["net.wifi"]["hi-Latn"] = ["wifi {state} karo"] * 5
        for lang in INPUTS.languages:
            doc["carriers"][lang] = {"prefix": [""], "suffix": [""]}
        config = tomllib.loads(gen.CONFIG.read_text(encoding="utf-8"))
        inputs = gen.make_inputs(INPUTS.skills, doc, config, INPUTS.lexicon)
        for seed in range(3):
            splits = gen.generate(inputs, seed=seed, rows=SMALL)
            for (a, rows_a), (b, rows_b) in itertools.combinations(splits.items(), 2):
                with self.subTest(seed=seed, pair=(a, b)):
                    self.assertFalse(self.utterances(rows_a) & self.utterances(rows_b))

    def test_no_held_out_entity_is_a_template_word(self):
        # A test entity said as a template's own words would reach train anyway. Button labels, text boxes and
        # account nicknames are everyday words ("send", "search", "work") and are left out of this check.
        everyday = {"label", "textbox", "steam_account"}
        runs = set()
        for t in INPUTS.templates.values():
            text = " ".join("|" if w.startswith("{") else w.lower() for w in t.tokens)
            runs |= {f" {run.strip()} " for run in text.split("|")}
        for pool, by_key in INPUTS.pools.items():
            if pool in everyday:
                continue
            for values in by_key.values():
                for value in values:
                    hits = [run for run in runs if f" {value.lower()} " in run]
                    self.assertFalse(hits, (pool, value))

    def test_no_held_out_entity_is_said_in_another_split(self):
        # A named entity's words can also sit inside another entity or a free-text pool ("college" in "college
        # assignments"); a dev or test one must not reach another split that way. Free text (messages, prompts) is
        # not checked, nor everyday words as above, nor assignments, which are numbers like durations and times.
        everyday = {"label", "textbox", "steam_account", "assignment"}
        named = {s.pool for t in INPUTS.templates.values() for s in t.slots.values() if s.kind in ("name", "flag") or s.pool == "branch"}
        entities = gen.split_entities(INPUTS.pools, INPUTS.settings.seed, INPUTS.settings.holdout)
        said = {split: [f" {' '.join(norm(r['words']))} " for r in rows] for split, rows in FULL.items()}
        for (pool, key), by_split in entities.items():
            if pool not in named or pool in everyday:
                continue
            for held in ("dev", "test"):
                for index in by_split[held]:
                    value = f" {' '.join(norm(INPUTS.pools[pool][key][index].split()))} "
                    for split in set(gen.SPLITS) - {held}:
                        hits = [u for u in said[split] if value in u]
                        self.assertFalse(hits[:1], (pool, value, held, split))

    @staticmethod
    def templates(rows):
        return {r["template_id"] for r in rows}

    @staticmethod
    def entity_ids(rows):
        return {e for r in rows for e in r["entity_ids"].values()}

    @staticmethod
    def entity_strings(rows):
        named = {gen.entity_text(INPUTS, e).lower() for r in rows for e in r["entity_ids"].values()}
        return named | {e["name"].lower() for r in rows for e in r["elements"]}

    @staticmethod
    def utterances(rows):
        return {" ".join(norm(r["words"])) for r in rows}


class DeterminismTest(unittest.TestCase):
    def test_same_seed_same_bytes(self):
        one = gen.generate(INPUTS, seed=3, rows=SMALL)
        two = gen.generate(gen.load_inputs(), seed=3, rows=SMALL)
        for split in gen.SPLITS:
            self.assertEqual(gen.serialise(one[split]), gen.serialise(two[split]))

    def test_another_seed_other_rows(self):
        one = gen.generate(INPUTS, seed=3, rows=SMALL)
        two = gen.generate(INPUTS, seed=4, rows=SMALL)
        self.assertNotEqual(gen.serialise(one["test"]), gen.serialise(two["test"]))

    def test_committed_lock_matches_the_inputs(self):
        committed = json.loads(gen.LOCK.read_text(encoding="utf-8"))
        self.assertEqual(gen.lock_for(FULL, INPUTS), committed,
                         "rerun python training/gen_commands.py and commit evals/router/commands.lock.json")


class CommandLineTest(unittest.TestCase):
    def test_lock_option_writes_there_and_leaves_the_committed_lock_alone(self):
        before = gen.LOCK.read_bytes()
        with tempfile.TemporaryDirectory() as folder:
            out, lock = Path(folder, "data"), Path(folder, "other.lock.json")
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(gen.main(["--out", str(out), "--lock", str(lock)]), 0)
            self.assertEqual(json.loads(lock.read_text(encoding="utf-8")), json.loads(before))
            self.assertTrue((out / "dev.jsonl").exists())
        self.assertEqual(gen.LOCK.read_bytes(), before)


class ValidationTest(unittest.TestCase):
    """Templates that would produce a wrong or unreadable line are refused when the inputs load."""

    def setUp(self):
        self.doc = tomllib.loads(gen.TEMPLATES.read_text(encoding="utf-8"))
        self.config = tomllib.loads(gen.CONFIG.read_text(encoding="utf-8"))

    def refused(self, skill, entry, lang="en", match=""):
        doc = copy.deepcopy(self.doc)
        doc["templates"][skill][lang].append(entry)
        with self.assertRaisesRegex(gen.GenError, match):
            gen.make_inputs(INPUTS.skills, doc, self.config, INPUTS.lexicon)

    def test_loads_as_committed(self):
        gen.make_inputs(INPUTS.skills, self.doc, self.config, INPUTS.lexicon)

    def test_missing_required_argument(self):
        self.refused("whatsapp.send", "whatsapp {chat:contact}", match="text")

    def test_optional_gap_with_two_readings(self):
        self.refused("classroom.read", "open assignment {assignment:assignment} in classroom", match="read as")

    def test_unknown_pool(self):
        self.refused("app.launch", "open {app:nowhere}", match="nowhere")

    def test_draft_on_a_skill_that_does_not_draft(self):
        self.refused("net.wifi", {"text": "turn wifi {state}", "draft": True}, match="draft")

    def test_send_followed_by_a_line(self):
        entry = {"text": "whatsapp {chat:contact} {text:message} and turn wifi off",
                 "plan": ["whatsapp.send chat={chat} text={text}", "net.wifi state=off"]}
        self.refused("whatsapp.send", entry, match="chainable")

    def test_trigger_wrapping_a_skill_triggers_cannot_run(self):
        entry = {"text": "delete {target:folder} in {dur:duration}",
                 "plan": ["trigger.after dur={dur}", "fs.recycle target={target}"]}
        self.refused("trigger.after", entry, match="trigger_ok")

    def test_enum_literal_outside_the_values(self):
        entry = {"text": "wifi please", "plan": ["net.wifi state=maybe"]}
        self.refused("net.wifi", entry, match="maybe")

    def test_reference_to_a_later_line(self):
        entry = {"text": "check {dir:folder} and ask Claude to {text:ask}",
                 "plan": ["claude_web.compose text={text} context=$1", "git.status dir={dir}"]}
        self.refused("claude_web.compose", entry, match="earlier line")

    def test_t16_step_inside_a_plan(self):
        self.refused("t16.step", {"text": "scroll down", "plan": ["t16.step"]}, match="acts")

    def test_slot_that_is_not_a_whole_word(self):
        self.refused("app.launch", "open {app:app}'s window", match="whole")

    def test_too_few_templates(self):
        doc = copy.deepcopy(self.doc)
        doc["templates"]["net.wifi"]["en"] = doc["templates"]["net.wifi"]["en"][:2]
        with self.assertRaisesRegex(gen.GenError, "at least 3"):
            gen.make_inputs(INPUTS.skills, doc, self.config, INPUTS.lexicon)

    def test_too_few_templates_of_one_form(self):
        doc = copy.deepcopy(self.doc)
        en = doc["templates"]["whatsapp.send"]["en"]
        doc["templates"]["whatsapp.send"]["en"] = [e for e in en if isinstance(e, str)] + [e for e in en if
                                                                                            not isinstance(e, str)][:2]
        with self.assertRaisesRegex(gen.GenError, "2 en templates with draft"):
            gen.make_inputs(INPUTS.skills, doc, self.config, INPUTS.lexicon)

    def test_too_few_templates_without_draft(self):
        doc = copy.deepcopy(self.doc)
        en = doc["templates"]["whatsapp.send"]["en"]
        doc["templates"]["whatsapp.send"]["en"] = [e for e in en if isinstance(e, str)][:2] + [e for e in en if
                                                                                                not isinstance(e, str)]
        with self.assertRaisesRegex(gen.GenError, "with draft and 2 without"):
            gen.make_inputs(INPUTS.skills, doc, self.config, INPUTS.lexicon)

    def test_entity_in_two_pools(self):
        doc = copy.deepcopy(self.doc)
        doc["pools"]["app"]["all"].append("weather bot")
        with self.assertRaisesRegex(gen.GenError, "weather bot"):
            gen.make_inputs(INPUTS.skills, doc, self.config, INPUTS.lexicon)



class ExtraTest(unittest.TestCase):
    def test_extra_rows_are_train_only_and_match_no_dev_or_test_row(self):
        inputs = gen.load_inputs()
        doc = tomllib.loads((Path(gen.__file__).with_name("templates_extra.toml")).read_text(encoding="utf-8"))
        rows = gen.generate_extra(inputs, 400, doc)
        self.assertEqual(len(rows), 800)
        self.assertEqual({row["split"] for row in rows}, {"train"})
        canonical = {v: c for c, variants in inputs.lexicon.items() for v in variants}
        splits = gen.generate(inputs)
        held = {gen.normalised(row["words"], canonical) for name in ("dev", "test") for row in splits[name]}
        self.assertFalse(held & {gen.normalised(row["words"], canonical) for row in rows})


if __name__ == "__main__":
    unittest.main()
