"""Generate the personal layer's evaluation sets: memory extraction, memory retrieval and goal planning.

Reads the templates, pools and predicate list in training/personal.toml, the settings in evals/personal/generator.toml
and, for people's names, carrier words and spelling variants, the same inputs as gen_commands.py. Writes one .jsonl
file per set and split, plus profile.jsonl (the synthetic memories the retrieval requests run over), to an output
folder that git ignores, and records each file's rows and SHA-256 in evals/personal/personal.lock.json, which is
committed in place of the data. The same inputs and seed always give the same bytes. docs/training.md describes the
rows.

Usage: python training/gen_personal.py [--out DIR] [--lock FILE]
Standard library only (Python 3.12).
"""

import argparse
import hashlib
import json
import random
import re
import sys
import tomllib
from dataclasses import dataclass
from pathlib import Path

import gen_commands as commands
from gen_commands import SPLITS, GenError

# Bump when a code change alters the output for the same inputs.
GENERATOR_VERSION = "1"

ROOT = commands.ROOT
PERSONAL = ROOT / "training" / "personal.toml"
CONFIG = ROOT / "evals" / "personal" / "generator.toml"
LOCK = ROOT / "evals" / "personal" / "personal.lock.json"
DEFAULT_OUT = ROOT / "training" / "data" / "personal"

LANGUAGES = ("en", "hi-Latn")
SETS = ("extraction", "retrieval", "planning")
ATTEMPTS = 50  # draws per group before it counts as out of new rows for a split
SLOT = re.compile(r"\{([a-z_]+)(?::([a-z_]+))?\}")
MONEY_WORD = {"en": "rupees", "hi-Latn": "rupaye"}
VAGUE_CHANCE = 0.25  # a template goal's date said so vaguely that Cay must ask
PERSON_POOL = "person"  # the router data's contact pool, so one fine-tune never sees a test name in train


# --- Inputs ------------------------------------------------------------------------------------------------


@dataclass(frozen=True)
class Phrase:
    """One template. `skill` is its group and `draft` its form, the names gen_commands.split_templates reads."""

    id: str
    skill: str
    lang: str
    draft: bool
    text: str
    set_name: str
    spec: dict


@dataclass(frozen=True)
class Inputs:
    doc: dict
    settings: dict
    commands: commands.Inputs
    pools: dict
    predicates: dict
    templates: dict  # id -> Phrase


def slots_of(text):
    """The {slot} or {slot:pool} tokens of a template, in order. Each must be a whole word."""
    found = []
    for token in text.split():
        if "{" in token or "}" in token:
            match = SLOT.fullmatch(token)
            if not match:
                raise GenError(f"{text!r}: {token!r} must be a whole word")
            if any(match[1] == name for name, _ in found):
                raise GenError(f"{text!r}: the slot {match[1]} is used twice")
            found.append((match[1], match[2]))
    return found


def check_pool(pool, pools, where):
    if pool not in pools and pool != PERSON_POOL:
        raise GenError(f"{where}: no pool {pool}")


def add_phrases(out, set_name, group, by_lang, pools, draft=False, check=None, spec=None):
    """Adds a group's templates per language. A form needs three: one for test, one for dev, one for train."""
    for lang in LANGUAGES:
        entries = by_lang.get(lang, ())
        if len(entries) < 3:
            raise GenError(f"{set_name}.{group} has {len(entries)} {lang} templates; it needs at least 3")
        for i, entry in enumerate(entries):
            text = entry if isinstance(entry, str) else entry["text"]
            slots = slots_of(text)
            for _, pool in slots:
                if pool:
                    check_pool(pool, pools, f"{set_name}.{group}")
            if check:
                check(text, slots)
            tid = f"{set_name}/{group}/{'p' if draft else 'c'}/{lang}/{i:02d}"
            extra = {} if isinstance(entry, str) else entry
            out[tid] = Phrase(tid, f"{set_name}/{group}", lang, draft, text, set_name, {**(spec or {}), **extra})


def statement_check(pid):
    def check(text, slots):
        names = {name for name, _ in slots}
        if "value" not in names:
            raise GenError(f"{pid}: {text!r} has no {{value}}")
        if pid.startswith("person.") and "subject" not in names:
            raise GenError(f"{pid}: {text!r} has no {{subject}}")

    return check


def extraction_phrases(doc, predicates, pools, out):
    section = doc["extraction"]
    for pid, spec in section["statement"].items():
        if pid not in predicates:
            raise GenError(f"extraction.statement: no predicate {pid}")
        add_phrases(out, "extraction", pid, spec, pools, check=statement_check(pid),
                    spec={"category": "statement", "kind": spec["kind"], "predicate": pid})
    for pid in predicates:
        if pid not in section["statement"]:
            raise GenError(f"predicate {pid} has no extraction statements")
    add_phrases(out, "extraction", "note", section["note"], pools, spec={"category": "note", "kind": "n"})
    for category, spec in section["dropped"].items():
        add_phrases(out, "extraction", f"dropped.{category}", spec, pools, spec={"category": category})


def retrieval_phrases(doc, pools, out):
    section = doc["retrieval"]
    for kind, facts in section.items():
        for fact, spec in facts.items():
            add_phrases(out, "retrieval", f"{kind}.{fact}", spec, pools, spec={"kind": kind, "fact": fact})


def goal_check(goal, partial):
    required = set(goal["required"])
    known = set(goal["slots"]) & set(goal["pools"])

    def check(text, slots):
        names = {slot for slot, _ in slots}
        if names - known:
            raise GenError(f"{text!r}: not slots of its goal with a pool: {sorted(names - known)}")
        if partial == (required <= names):
            state = "must leave out a required slot" if partial else "must say every required slot"
            raise GenError(f"{text!r}: {state}")

    return check


def planning_phrases(doc, predicates, pools, out):
    section = doc["planning"]
    for name, goal in section["goal"].items():
        for slot, predicate in goal.get("memory", {}).items():
            if predicate not in predicates:
                raise GenError(f"planning.goal.{name}: {slot}'s memory names no predicate: {predicate}")
        spec = {"form": "template", "goal": name}
        add_phrases(out, "planning", name, goal["complete"], pools, check=goal_check(goal, False), spec=spec)
        add_phrases(out, "planning", name, goal["partial"], pools, draft=True, check=goal_check(goal, True), spec=spec)
    for group, spec in section["free"].items():
        for draft, key in ((False, "said"), (True, "asks")):
            add_phrases(out, "planning", f"free.{group}", spec[key], pools, draft=draft, spec={"form": "free"})


def make_inputs(doc, settings, router):
    raw_pools = doc["pools"]
    if PERSON_POOL in raw_pools:
        raise GenError(f"pools.{PERSON_POOL}: the name is taken by the router data's contacts")
    pools = commands.load_pools(raw_pools)
    predicates, shorts = {}, set()
    for p in doc["predicate"]:
        if p["short"] in shorts or not 1 <= len(p["short"]) <= 3:
            raise GenError(f"{p['id']}: a short id is unique and at most 3 characters: {p['short']!r}")
        shorts.add(p["short"])
        predicates[p["id"]] = p
        if p["value"]["kind"] == "pool":
            check_pool(p["value"]["pool"], pools, p["id"])
    templates = {}
    extraction_phrases(doc, predicates, pools, templates)
    retrieval_phrases(doc, pools, templates)
    planning_phrases(doc, predicates, pools, templates)
    return Inputs(doc, settings, router, pools, predicates, templates)


def load_inputs(root=ROOT):
    router = commands.load_inputs(root)
    doc = tomllib.loads((root / "training" / "personal.toml").read_text(encoding="utf-8"))
    settings = tomllib.loads((root / "evals" / "personal" / "generator.toml").read_text(encoding="utf-8"))
    return make_inputs(doc, settings, router)


# --- Splits ------------------------------------------------------------------------------------------------


def split_of_templates(inputs, seed=None):
    return commands.split_templates(inputs.templates, inputs.settings["seed"] if seed is None else seed)


@dataclass(frozen=True)
class Entities:
    """Who and what each split may name."""

    inputs: Inputs
    own: dict
    people: dict  # split -> indexes of single-word contacts, in the split the router data gave them

    def pick(self, pool, lang, split, rng, avoid=()):
        """(words, entity id) from a pool, for a slot in a row of this split, and not one of `avoid`."""
        for _ in range(ATTEMPTS):
            text, eid = self._pick(pool, lang, split, rng)
            if text not in avoid:
                return text, eid
        raise GenError(f"{split}: the pool {pool} has nothing but {sorted(avoid)}")

    def _pick(self, pool, lang, split, rng):
        if pool == PERSON_POOL:
            index = rng.choice(self.people[split])
            return self.inputs.commands.pools["contact"]["all"][index], f"contact:{index}"
        key = lang if lang in self.inputs.pools[pool] else "all"
        index = rng.choice(self.own[(pool, key)][split])
        return self.inputs.pools[pool][key][index], commands.entity_id(pool, key, index)


def split_entities(inputs, seed=None):
    router = inputs.commands
    held = commands.split_entities(router.pools, router.settings.seed, router.settings.holdout)[("contact", "all")]
    names = router.pools["contact"]["all"]
    people = {split: [i for i in held[split] if " " not in names[i]] for split in SPLITS}
    own = commands.split_entities(inputs.pools, inputs.settings["seed"] if seed is None else seed,
                                  inputs.settings["holdout"])
    return Entities(inputs, own, people)


# --- Rendering ---------------------------------------------------------------------------------------------


def money(lang, rng):
    amount = str(rng.randrange(500, 5001, 500))
    return f"{amount} {MONEY_WORD[lang]}", amount


def write_out(text, fills, lang, inputs, rng):
    """The words of a template with its slots filled and a carrier word around it.

    Returns (words, slot -> (first word, last word), span of the template's own words). Fills are words; the rate in
    the settings respells Hinglish words as lexicon variants, so spellings vary as speech-to-text writes them.
    """
    carriers = inputs.commands.carriers[lang]
    prefix = rng.choice(carriers["prefix"])
    suffix = "" if prefix else rng.choice(carriers["suffix"])
    words = prefix.split()
    start = len(words) + 1
    spans = {}
    for token in text.split():
        match = SLOT.fullmatch(token)
        if match:
            filled = fills[match[1]].split()
            spans[match[1]] = (len(words) + 1, len(words) + len(filled))
            words += filled
        else:
            words.append(token)
    goal = (start, len(words))
    words += suffix.split()
    rate = inputs.settings["variant_rate"].get(lang, 0)
    lexicon = inputs.commands.lexicon
    if rate:
        for i, word in enumerate(words):
            if word in lexicon and rng.random() < rate:
                words[i] = rng.choice(lexicon[word])
    return words, spans, goal


def base_row(phrase, words, split, entity_ids):
    return {
        "utterance": " ".join(words),
        "words": words,
        "lang": phrase.lang,
        "template_id": phrase.id,
        "entity_ids": entity_ids,
        "split": split,
    }


def fill_pools(phrase, split, entities, rng):
    """Fills every {slot:pool} of a template. Returns slot -> text, slot -> entity id."""
    fills, ids = {}, {}
    for name, pool in slots_of(phrase.text):
        if not pool:
            continue
        fills[name], ids[name] = entities.pick(pool, phrase.lang, split, rng)
    return fills, ids


def value_of(predicate, lang, split, entities, rng):
    """A predicate's value as said: (words, canonical value, entity id or None)."""
    spec = predicate["value"]
    if spec["kind"] == "enum":
        by_value = spec["words"][lang]
        value = rng.choice(sorted(by_value))
        return rng.choice(by_value[value]), value, None
    if spec["kind"] == "money":
        said, amount = money(lang, rng)
        return said, amount, None
    text, eid = entities.pick(spec["pool"], lang, split, rng)
    return text, text, eid


def render_extraction(phrase, split, inputs, entities, rng):
    fills, ids = fill_pools(phrase, split, entities, rng)
    category = phrase.spec["category"]
    kind, predicate_id, value, subject, line = None, None, None, None, None
    if category == "statement":
        predicate_id, kind = phrase.spec["predicate"], phrase.spec["kind"]
        predicate = inputs.predicates[predicate_id]
        fills["value"], value, eid = value_of(predicate, phrase.lang, split, entities, rng)
        if eid:
            ids["value"] = eid
        if predicate_id.startswith("person."):
            subject, ids["subject"] = entities.pick(PERSON_POOL, phrase.lang, split, rng)
            fills["subject"] = subject
    elif category == "note":
        kind = "n"
        fills["value"], ids["value"] = entities.pick("note_text", phrase.lang, split, rng)
        value = fills["value"]
    words, spans, _ = write_out(phrase.text, fills, phrase.lang, inputs, rng)
    if kind:
        short = inputs.predicates[predicate_id]["short"] if predicate_id else ""
        about = commands.span_text(*spans["subject"]) if subject else ""
        line = f"+|{kind}|{short}|{commands.span_text(*spans['value'])}|{about}"
    return {
        **base_row(phrase, words, split, ids),
        "expected_line": line,
        "store": line is not None,
        "category": category,
        "kind": kind,
        "predicate": predicate_id,
        "value": value,
        "subject": subject,
    }


def render_planning(phrase, split, inputs, entities, rng):
    if phrase.spec["form"] == "free":
        fills, ids = fill_pools(phrase, split, entities, rng)
        words, _, goal = write_out(phrase.text, fills, phrase.lang, inputs, rng)
        span = commands.span_text(*goal)
        asks = list(phrase.spec.get("asks", ()))
        variant = "missing_fact" if asks else "full"
        return {
            **base_row(phrase, words, split, ids),
            "expected_line": f">|*|{span}",
            "form": "free",
            "template": None,
            "variant": variant,
            "slots": {"goal": span},
            "said": {},
            "memory": {},
            "expected_asks": asks,
        }
    name = phrase.spec["goal"]
    goal = inputs.doc["planning"]["goal"][name]
    fills, ids = {}, {}
    said_slots = [slot for slot, _ in slots_of(phrase.text)]
    vague = False
    for slot in said_slots:
        pool = goal["pools"][slot]
        if slot == goal["date_slot"] and rng.random() < VAGUE_CHANCE:
            pool, vague = "vague_date", True
        if pool == "money":
            fills[slot] = money(phrase.lang, rng)[0]
        else:
            # A trip goes between two places, so no two slots say the same one.
            fills[slot], ids[slot] = entities.pick(pool, phrase.lang, split, rng, avoid=fills.values())
    memory = {}
    for slot, predicate_id in goal.get("memory", {}).items():
        if slot in goal["required"] and slot not in said_slots and rng.random() < 0.5:
            pool = inputs.predicates[predicate_id]["value"]["pool"]
            memory[predicate_id], _ = entities.pick(pool, phrase.lang, split, rng, avoid=fills.values())
    words, spans, _ = write_out(phrase.text, fills, phrase.lang, inputs, rng)
    fields = [commands.span_text(*spans[slot]) if slot in spans else "" for slot in goal["slots"]]
    while fields[-1] == "":
        fields.pop()
    asks = [slot for slot in goal["required"]
            if slot not in said_slots and goal.get("memory", {}).get(slot) not in memory]
    if vague:
        asks.append(goal["date_slot"])
    variant = "ambiguous" if vague else "missing_fact" if asks else "memory_fills" if memory else "full"
    return {
        **base_row(phrase, words, split, ids),
        "expected_line": "|".join([">", goal["short"], *fields]),
        "form": "template",
        "template": name,
        "variant": variant,
        "slots": {slot: commands.span_text(*spans[slot]) for slot in said_slots},
        "said": {slot: fills[slot] for slot in said_slots},
        "memory": memory,
        "expected_asks": asks,
    }


# --- The synthetic profile ---------------------------------------------------------------------------------


@dataclass(frozen=True)
class Profile:
    rows: list
    relevant: dict  # (kind, fact, entity text or None) -> row id
    blocked: dict  # (kind, fact) -> ids of rows no prompt may see


def build_profile(inputs, seed):
    """Every memory, note, agenda item and entity the retrieval requests run over, for one made-up person."""
    rng = random.Random(f"{seed}/profile")
    doc = inputs.doc["retrieval"]
    rows, relevant, blocked = [], {}, {}
    entities = split_entities(inputs, seed)

    def add(table, text_by_lang, fill, domain, status="active", **fields):
        lang = rng.choice(LANGUAGES)
        row = {
            "id": f"p{len(rows) + 1:04d}",
            "table": table,
            "kind": fields.get("kind"),
            "subject": fields.get("subject"),
            "domain": domain,
            "predicate": fields.get("predicate"),
            "text": text_by_lang[lang].format(**fill),
            "status": status,
            "tainted": fields.get("tainted", False),
            "sensitivity": fields.get("sensitivity", "normal"),
            "lang": lang,
        }
        rows.append(row)
        return row["id"]

    for fact, spec in doc["about_you"].items():
        predicate = inputs.predicates[fact]
        common = {"kind": spec["kind"], "predicate": fact, "sensitivity": predicate["sensitivity"]}
        values = []
        while len(values) < 2 + len(spec.get("also", ())):
            _, value, _ = value_of(predicate, "en", rng.choice(SPLITS), entities, rng)
            if value not in values:
                values.append(value)
        domain = predicate["domain"]
        relevant[("about_you", fact, None)] = add("memories", spec["text"], {"value": values[0]}, domain, **common)
        stale = [add("memories", spec["text"], {"value": values[1]}, domain, status="superseded", **common)]
        for state, value in zip(spec.get("also", ()), values[2:], strict=True):
            if state == "tainted":
                stale.append(add("memories", spec["text"], {"value": value}, domain, tainted=True, **common))
            else:
                stale.append(add("memories", spec["text"], {"value": value}, domain, status=state, **common))
        blocked[("about_you", fact)] = stale

    router_names = inputs.commands.pools["contact"]["all"]
    people = sorted({router_names[i] for ids in entities.people.values() for i in ids})
    groups = (("person", people), ("project", inputs.pools["project"]["all"]), ("bill", inputs.pools["biller"]["all"]))
    for kind, names in groups:
        for name in names:
            if kind != "bill":
                add("entities", {"en": "{name}", "hi-Latn": "{name}"}, {"name": name}, "general", subject=name)
            for fact, spec in doc[kind].items():
                # A profile fact's value is never a request's entity, so it may come from any split.
                values = inputs.pools[spec["value_pool"]]
                fill = {"entity": name, "value": rng.choice(values.get("en", values.get("all")))}
                row_id = add(spec.get("table", "memories"), spec["text"], fill, spec["domain"], subject=name,
                             kind=spec.get("kind"), predicate=spec.get("predicate"),
                             sensitivity=spec.get("sensitivity", "personal" if kind == "person" else "normal"))
                relevant[(kind, fact, name)] = row_id
    return Profile(rows, relevant, blocked)


def render_retrieval(phrase, split, inputs, entities, rng, profile):
    kind, fact = phrase.spec["kind"], phrase.spec["fact"]
    fills, ids = fill_pools(phrase, split, entities, rng)
    entity = None
    if kind != "about_you":
        pool = {"person": PERSON_POOL, "project": "project", "bill": "biller"}[kind]
        entity, ids["entity"] = entities.pick(pool, phrase.lang, split, rng)
        fills["entity"] = entity
    words, _, _ = write_out(phrase.text, fills, phrase.lang, inputs, rng)
    spec = inputs.doc["retrieval"][kind][fact]
    domain = inputs.predicates[fact]["domain"] if kind == "about_you" else spec["domain"]
    blocked = list(profile.blocked.get((kind, fact), ()))
    for other in spec.get("forbid", ()):
        blocked.append(profile.relevant[("about_you", other, None)])
    return {
        **base_row(phrase, words, split, ids),
        "kind": kind,
        "domain": domain,
        "entity": entity,
        "relevant": [profile.relevant[(kind, fact, entity)]],
        "forbidden": blocked,
    }


# --- Generation --------------------------------------------------------------------------------------------


def generate(inputs, seed=None):
    """File name -> rows: one file per set and split, and the profile. Rows are unique within a split, and no
    utterance, once spellings are mapped to their canonical form, is in two splits of a set."""
    seed = inputs.settings["seed"] if seed is None else seed
    template_split = split_of_templates(inputs, seed)
    entities = split_entities(inputs, seed)
    profile = build_profile(inputs, seed)
    canonical = {v: c for c, variants in inputs.commands.lexicon.items() for v in variants}
    renderers = {
        "extraction": render_extraction,
        "planning": render_planning,
        "retrieval": lambda *args: render_retrieval(*args, profile),
    }
    out = {}
    for set_name in SETS:
        taken = set()
        for split in SPLITS:
            rows = draw_split(inputs, set_name, split, seed, template_split, entities, renderers[set_name], canonical,
                              taken)
            for number, row in enumerate(rows, 1):
                row["id"] = f"{set_name[0]}-{split}-{number:04d}"
            out[f"{set_name}.{split}.jsonl"] = rows
    out["profile.jsonl"] = profile.rows
    return out


def draw_split(inputs, set_name, split, seed, template_split, entities, render, canonical, taken):
    """A split's rows, per language, round robin over its groups and forms, so each is represented."""
    target = inputs.settings["rows"][set_name][split]
    rows, mine = [], set()
    for lang in LANGUAGES:
        rng = random.Random(f"{seed}/{set_name}/{split}/{lang}")
        groups = {}
        for tid, phrase in inputs.templates.items():
            if phrase.set_name == set_name and phrase.lang == lang and template_split[tid] == split:
                groups.setdefault((phrase.skill, phrase.draft), []).append(phrase)
        active = sorted(groups)
        exact, made = set(), 0
        while made < target:
            if not active:
                raise GenError(f"{set_name} {split} {lang}: only {made} distinct rows; asked for {target}")
            for group in list(active):
                if made == target:
                    break
                for _ in range(ATTEMPTS):
                    row = render(rng.choice(groups[group]), split, inputs, entities, rng)
                    norm = commands.normalised(row["words"], canonical)
                    if row["utterance"] not in exact and norm not in taken:
                        exact.add(row["utterance"])
                        mine.add(norm)
                        rows.append(row)
                        made += 1
                        break
                else:
                    active.remove(group)
    taken |= mine
    return rows


def lock_for(files, inputs):
    """The committed record of a run: what made it and what it wrote, but none of the data."""
    return {
        "generator_version": GENERATOR_VERSION,
        "seed": inputs.settings["seed"],
        "files": {
            name: {
                "rows": {lang: sum(r["lang"] == lang for r in rows) for lang in LANGUAGES},
                "sha256": hashlib.sha256(commands.serialise(rows)).hexdigest(),
            }
            for name, rows in files.items()
        },
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT, help=f"output folder (default {DEFAULT_OUT})")
    parser.add_argument("--lock", type=Path, default=LOCK, help=f"lock file to write (default {LOCK})")
    args = parser.parse_args(argv)
    try:
        inputs = load_inputs()
        files = generate(inputs)
    except GenError as e:
        print(f"gen_personal: {e}", file=sys.stderr)
        return 2
    args.out.mkdir(parents=True, exist_ok=True)
    for name, rows in files.items():
        (args.out / name).write_bytes(commands.serialise(rows))
    lock = lock_for(files, inputs)
    args.lock.write_text(json.dumps(lock, indent=2) + "\n", encoding="utf-8", newline="\n")
    print(f"seed {inputs.settings['seed']}, generator {GENERATOR_VERSION}")
    for name, entry in lock["files"].items():
        print(f"{name:<24} {entry['rows']['en']:>4} {entry['rows']['hi-Latn']:>4}  {entry['sha256']}")
    print(f"wrote {args.out} and {args.lock}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
