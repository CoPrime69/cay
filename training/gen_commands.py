"""Generate the router's synthetic train, dev and test commands from the skill manifests.

Reads every manifest under skills/, the templates and entity pools in training/templates.toml, the spelling
variants in evals/lexicon.tsv and the settings in evals/router/generator.toml. Writes train.jsonl, dev.jsonl and
test.jsonl (one JSON object per line) to an output folder that git ignores, and records the generator version,
the seed, the row counts and each file's SHA-256 in evals/router/commands.lock.json, which is committed in place
of the data. The same inputs and seed always give the same bytes. docs/training.md describes the rows and the
split rule.

Usage: python training/gen_commands.py [--out DIR] [--lock FILE]
Standard library only (Python 3.12).
"""

import dataclasses
import argparse
import hashlib
import itertools
import json
import random
import re
import sys
import tomllib
from dataclasses import dataclass
from pathlib import Path

# Bump when a code change alters the output for the same inputs.
GENERATOR_VERSION = "2"

ROOT = Path(__file__).resolve().parent.parent
SKILLS_DIR = ROOT / "skills"
TEMPLATES = ROOT / "training" / "templates.toml"
CONFIG = ROOT / "evals" / "router" / "generator.toml"
LEXICON = ROOT / "evals" / "lexicon.tsv"
LOCK = ROOT / "evals" / "router" / "commands.lock.json"
DEFAULT_OUT = ROOT / "training" / "data"

SPLITS = ("train", "dev", "test")
ELEM_IDS = "abcdef"
ROLES = ("button", "link", "tab", "toggle")
ATTEMPTS = 50  # draws per skill before it counts as out of new commands for a split
SLOT = re.compile(r"\{([a-z][a-z0-9_]*)(?::([a-z][a-z0-9_]*))?\}")
STEP_ARG = re.compile(r"([a-z_]+)=(\S+)")
REF = re.compile(r"\$([0-2])(?:\.[a-z]+)?")

# Generated fillers, rendered per language: (words, the value the line carries).
GENERATED_POOLS = ("duration", "days", "clock")
UNIT_WORDS = {
    "en": {"m": ("minute", "minutes"), "h": ("hour", "hours"), "d": ("day", "days")},
    "hi-Latn": {"m": ("minute", "minute"), "h": ("ghante", "ghante"), "d": ("din", "din")},
}
HALF_HOUR = {"en": "half an hour", "hi-Latn": "aadhe ghante"}
WEEK = {"en": "week", "hi-Latn": "hafte"}
# Hinglish times of day: the word, its hours on a 12-hour clock, and whether they are after noon.
DAY_PARTS = (("subah", range(5, 12), False), ("dopahar", (12, 1, 2, 3), True), ("shaam", range(4, 9), True),
             ("raat", range(9, 12), True))


class GenError(Exception):
    """An input the generator cannot use: a manifest, template, pool or setting."""


# --- Manifests ---------------------------------------------------------------------------------------------


@dataclass(frozen=True)
class Arg:
    name: str
    kind: str
    optional: bool
    values: tuple[str, ...]
    lo: int | None
    hi: int | None


@dataclass(frozen=True)
class Skill:
    id: str
    short: str
    args: tuple[Arg, ...]
    languages: tuple[str, ...]
    drafts: bool
    chainable: bool
    trigger_ok: bool

    def arg(self, name):
        return next((a for a in self.args if a.name == name), None)


def load_skills(skills_dir=SKILLS_DIR):
    """Every manifest under skills_dir, by id, with its arguments in manifest (route-line) order."""
    skills = {}
    for path in sorted(skills_dir.rglob("*.toml")):
        if path.name == "predicates.toml":  # The memory vocabulary, not a skill.
            continue
        m = tomllib.loads(path.read_text(encoding="utf-8"))
        args = tuple(Arg(name, spec["kind"], spec.get("optional", False), tuple(spec.get("values", ())),
                         spec.get("min"), spec.get("max"))
                     for name, spec in m.get("args", {}).items())
        # A composite declares no class (it is computed from its steps); it is treated as not chainable, which
        # only matters if a template put one before another line.
        side_effect = m.get("side_effect")
        chainable = m.get("chainable", side_effect in ("read", "local_write"))
        skills[m["id"]] = Skill(m["id"], m["short"], args, tuple(m.get("languages", ())), m.get("drafts", False),
                                chainable, m.get("trigger_ok", False))
    if not skills:
        raise GenError(f"no manifests under {skills_dir}")
    return skills


def load_lexicon(path=LEXICON):
    """Canonical spelling -> its variants, from the variant<TAB>canonical lines of evals/lexicon.tsv."""
    variants = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.strip() and not line.startswith("#"):
            variant, canonical = line.split("\t")
            variants.setdefault(canonical, []).append(variant)
    return {canonical: tuple(sorted(v)) for canonical, v in variants.items()}


# --- Templates ---------------------------------------------------------------------------------------------


@dataclass(frozen=True)
class Slot:
    name: str
    pool: str | None  # an entity pool, a generated pool, or None for an enum or int
    kind: str  # the kind of the argument it fills
    skill: str
    arg: str | None  # None for a t16.step action's element or text


@dataclass(frozen=True)
class Step:
    skill: str
    args: tuple[tuple[str, str], ...]  # (argument, "{slot}" | "$n" | an enum literal), in plan order


@dataclass(frozen=True)
class Template:
    id: str
    skill: str
    lang: str
    tokens: tuple[str, ...]  # words and whole "{slot}" tokens, pools stripped
    slots: dict  # slot name -> Slot, in the order they are filled
    steps: tuple[Step, ...]
    acts: tuple[tuple[str, ...], ...]  # t16.step: ("k", slot), ("t", slot, slot), ("e",), ("su",), ("sd",)
    switches: tuple[str, ...]
    draft: bool


def parse_template(tid, skill_id, lang, spec, skills, pools, switch_flags):
    def fail(msg):
        raise GenError(f"{tid} {spec.get('text', '')!r}: {msg}")

    unknown = set(spec) - {"text", "plan", "acts", "set", "draft"}
    if unknown or "text" not in spec:
        fail(f"a template has text and optionally plan, acts, set and draft; got {sorted(spec)}")
    declared = {}  # slot -> pool
    tokens = []
    for tok in spec["text"].split():
        if "{" in tok or "}" in tok:
            m = SLOT.fullmatch(tok)
            if not m:
                fail(f"{tok!r} is not a whole {{slot}} or {{slot:pool}} word")
            if m[1] in declared:
                fail(f"slot {m[1]} appears twice")
            declared[m[1]] = m[2]
            tokens.append("{" + m[1] + "}")
        else:
            tokens.append(tok)
    in_text = set(declared)
    uses = []  # (slot, kind, skill, arg)

    acts = ()
    if skill_id == "t16.step":
        if "plan" in spec or "acts" not in spec:
            fail("t16.step templates give acts, not a plan")
        parsed = []
        for act in spec["acts"]:
            op, *refs = act.split()
            want = {"k": 1, "t": 2, "e": 0, "su": 0, "sd": 0}.get(op)
            if want is None or len(refs) != want:
                fail(f"act {act!r} is not 'k {{slot}}', 't {{slot}} {{slot}}', 'e', 'su' or 'sd'")
            names = []
            for ref, kind in zip(refs, ("elem", "span")):
                m = SLOT.fullmatch(ref)
                if not m:
                    fail(f"act {act!r}: {ref!r} is not a slot")
                if m[2]:
                    if m[1] in declared:
                        fail(f"slot {m[1]} has two pools")
                    declared[m[1]] = m[2]
                uses.append((m[1], kind, skill_id, None))
                names.append(m[1])
            parsed.append((op, *names))
        if not 1 <= len(parsed) <= 2:
            fail("a t16.step has one or two actions")
        acts = tuple(parsed)
        steps = (Step(skill_id, ()),)
    else:
        if "acts" in spec:
            fail("only t16.step templates give acts")
        plan = spec.get("plan") or [" ".join([skill_id] + [f"{s}={{{s}}}" for s in declared])]
        steps = []
        for index, line in enumerate(plan):
            sid, *pairs = line.split()
            if sid not in skills:
                fail(f"plan names {sid}, which has no manifest")
            if sid == "t16.step":
                fail("a t16.step line comes from a t16.step template's acts")
            args = []
            for pair in pairs:
                m = STEP_ARG.fullmatch(pair)
                if not m:
                    fail(f"plan entry {pair!r} is not arg=value")
                arg = skills[sid].arg(m[1])
                if arg is None:
                    fail(f"{sid} has no argument {m[1]}")
                value = m[2]
                slot = SLOT.fullmatch(value)
                if slot:
                    if slot[2]:
                        fail(f"{value}: a slot's pool goes in the text")
                    uses.append((slot[1], arg.kind, sid, arg.name))
                elif arg.kind == "ref":
                    ref = REF.fullmatch(value)
                    if not ref or int(ref[1]) >= index:
                        fail(f"{sid}.{arg.name}={value} must refer to an earlier line")
                elif arg.kind != "enum" or value not in arg.values:
                    fail(f"{sid}.{arg.name}={value}: only enum arguments take a literal, one of their values")
                args.append((arg.name, value))
            steps.append(Step(sid, tuple(args)))
        steps = tuple(steps)

    slots = {}
    for name, kind, sid, arg in uses:
        if name in slots:
            fail(f"slot {name} fills two arguments")
        if name not in declared:
            fail(f"slot {name} is not in the text")
        pool = declared[name]
        if kind == "flag" and f"{sid}.{arg}" in switch_flags:
            fail(f"{sid}.{arg} is a switch: list it in set, not as a slot")
        if kind in ("name", "span", "flag", "elem"):
            if pool not in pools:
                fail(f"slot {name} needs an entity pool, not {pool!r}")
        elif kind == "dur":
            if pool not in GENERATED_POOLS:
                fail(f"slot {name} needs one of the pools {GENERATED_POOLS}, not {pool!r}")
        elif kind in ("enum", "int"):
            if pool is not None:
                fail(f"slot {name} is an {kind}; it takes no pool")
        else:
            fail(f"slot {name} cannot fill a {kind} argument")
        slots[name] = Slot(name, pool, kind, sid, arg)
    unused = set(declared) - set(slots)
    if unused:
        fail(f"slots {sorted(unused)} fill no argument")
    for name, slot in slots.items():
        if slot.kind != "elem" and name not in in_text:
            fail(f"slot {name} must be in the text")
    slots = {name: slots[name] for name in declared}  # text order, then elements named only by an action

    switches = tuple(spec.get("set", ()))
    if switches and len(steps) != 1:
        fail("set is only for one-line templates")
    for name in switches:
        arg = skills[steps[0].skill].arg(name)
        if arg is None or f"{steps[0].skill}.{name}" not in switch_flags:
            fail(f"set names {name}, which is not a switch flag of {steps[0].skill}")

    draft = spec.get("draft", False)
    check_plan(steps, switches, draft, skills, switch_flags, fail)
    if skill_id not in [s.skill for s in steps]:
        fail(f"its plan never runs {skill_id}")
    return Template(tid, skill_id, lang, tuple(tokens), slots, steps, acts, switches, draft)


def shape(skill, arg, switch_flags):
    """What a field for this argument looks like in a line, so two arguments with one shape can be confused."""
    if arg.kind in ("name", "span", "int"):
        return "number"
    if arg.kind == "flag":
        return ("switch", arg.name) if f"{skill.id}.{arg.name}" in switch_flags else "negated"
    if arg.kind == "enum":
        return ("enum", arg.values)
    return arg.kind


def check_plan(steps, switches, draft, skills, switch_flags, fail):
    if not 1 <= len(steps) <= 3:
        fail("a plan has one to three lines")
    for index, step in enumerate(steps):
        skill = skills[step.skill]
        if step.skill == "t16.step":
            continue
        given = {a for a, _ in step.args} | set(switches)
        missing = [a.name for a in skill.args if not a.optional and a.name not in given]
        if missing:
            fail(f"{step.skill} needs {missing}")
        # A line names no arguments. When leaving out different optional arguments gives fields of the same
        # shapes, a reader gives each field to the earliest argument that can take it; the template must mean
        # that reading.
        def shapes(present):
            return tuple(shape(skill, a, switch_flags) for a in skill.args if a.name in present)

        def positions(present):
            return tuple(i for i, a in enumerate(skill.args) if a.name in present)

        required = {a.name for a in skill.args if not a.optional}
        optional = [a.name for a in skill.args if a.optional]
        subsets = (required | set(c) for n in range(len(optional) + 1) for c in itertools.combinations(optional, n))
        rivals = [present for present in subsets if shapes(present) == shapes(given)]
        first = min(rivals, key=positions)
        if positions(first) != positions(given):
            order = [a.name for a in skill.args if a.name in first]
            fail(f"{step.skill}'s line would read as {order}: give optional arguments in manifest order")
        last = index == len(steps) - 1
        if not last and not skill.chainable:
            fail(f"{step.skill} is not chainable, so no line may follow it")
        if step.skill.startswith("trigger.") and (last or not skills[steps[index + 1].skill].trigger_ok):
            fail(f"{step.skill} must be followed by the line it runs, a trigger_ok skill")
    if draft:
        skill = skills[steps[-1].skill]
        text = skill.arg("text")
        if not (skill.drafts and text is not None and text.kind == "span"):
            fail(f"draft needs a drafting skill with a text span; {skill.id} is not one")
        if "text" not in {a for a, _ in steps[-1].args}:
            fail("draft needs the text argument")


# --- Inputs ------------------------------------------------------------------------------------------------


@dataclass(frozen=True)
class Settings:
    seed: int
    rows: dict  # split -> rows per language
    holdout: dict  # "dev" and "test" -> share of each pool
    variant_rate: dict  # language -> chance a word with variants is written as one


@dataclass(frozen=True)
class Inputs:
    skills: dict
    templates: dict  # id -> Template, in file order
    pools: dict  # pool -> {"all" or language: tuple of entities}
    lexicon: dict
    enum_words: dict
    carriers: dict
    switches: frozenset
    settings: Settings
    languages: tuple[str, ...]

    def enum_surfaces(self, skill, arg, value, lang):
        return tuple(self.enum_words.get(f"{skill}.{arg}", {}).get(lang, {}).get(value, (value,)))


def make_inputs(skills, templates_doc, config_doc, lexicon):
    switches = frozenset(templates_doc.get("flags", {}).get("switch", ()))
    for flag in switches:
        sid, _, name = flag.rpartition(".")
        arg = skills.get(sid) and skills[sid].arg(name)
        if not arg or arg.kind != "flag":
            raise GenError(f"flags.switch: {flag} is not a flag argument")
    pools = load_pools(templates_doc.get("pools", {}))
    languages = tuple(sorted({lang for s in skills.values() for lang in s.languages}))

    templates = {}
    for skill_id, by_lang in templates_doc.get("templates", {}).items():
        if skill_id not in skills:
            raise GenError(f"templates.{skill_id}: no such manifest")
        for lang, entries in by_lang.items():
            if lang not in skills[skill_id].languages:
                raise GenError(f"templates.{skill_id}: {skill_id}'s manifest does not list {lang}")
            for i, entry in enumerate(entries):
                tid = f"{skill_id}/{lang}/{i:02d}"
                spec = {"text": entry} if isinstance(entry, str) else dict(entry)
                templates[tid] = parse_template(tid, skill_id, lang, spec, skills, pools, switches)
    for skill in skills.values():
        for lang in skill.languages:
            n = sum(t.skill == skill.id and t.lang == lang for t in templates.values())
            if n < 3:
                raise GenError(f"{skill.id} has {n} {lang} templates; it needs at least 3 (test, dev, train)")
            n_draft = sum(t.skill == skill.id and t.lang == lang and t.draft for t in templates.values())
            if 0 < n_draft < 3 or 0 < n - n_draft < 3:
                raise GenError(f"{skill.id} has {n_draft} {lang} templates with draft and {n - n_draft} without; "
                               "a form it has needs at least 3 (test, dev, train)")

    try:
        settings = Settings(int(config_doc["seed"]), {s: int(config_doc["rows"][s]) for s in SPLITS},
                            {s: float(config_doc["holdout"][s]) for s in ("dev", "test")},
                            dict(config_doc.get("variant_rate", {})))
    except (KeyError, TypeError, ValueError) as e:
        raise GenError(f"{CONFIG.name}: {e!r}") from e
    carriers = templates_doc.get("carriers", {})
    for lang in languages:
        if lang not in carriers:
            raise GenError(f"carriers: no entry for {lang}")
    enum_words = {key: {lang: {v: tuple(w) for v, w in by_value.items()} for lang, by_value in by_lang.items()}
                  for key, by_lang in templates_doc.get("enum_words", {}).items()}
    return Inputs(skills, templates, pools, lexicon, enum_words, carriers, switches, settings, languages)


def load_pools(raw):
    pools, owner = {}, {}
    for name, by_key in raw.items():
        if name in GENERATED_POOLS:
            raise GenError(f"pools.{name}: the name is taken by a generated pool")
        pools[name] = {}
        for key, values in by_key.items():
            if len(values) < 3:
                raise GenError(f"pools.{name}.{key}: needs at least 3 entities, one per split")
            for value in values:
                if not value.split() or any(c in value for c in "{}|>$\n"):
                    raise GenError(f"pools.{name}.{key}: {value!r} is not plain words")
                folded = " ".join(value.lower().split())
                if folded in owner:
                    raise GenError(f"{value!r} is in pools.{owner[folded]} and pools.{name}.{key}; an entity "
                                   "lives in one pool")
                owner[folded] = f"{name}.{key}"
            pools[name][key] = tuple(values)
    return pools


def load_inputs(root=ROOT):
    skills = load_skills(root / "skills")
    templates_doc = tomllib.loads((root / "training" / "templates.toml").read_text(encoding="utf-8"))
    config_doc = tomllib.loads((root / "evals" / "router" / "generator.toml").read_text(encoding="utf-8"))
    return make_inputs(skills, templates_doc, config_doc, load_lexicon(root / "evals" / "lexicon.tsv"))


def entity_id(pool, key, index):
    return f"{pool}:{index}" if key == "all" else f"{pool}.{key}:{index}"


def entity_text(inputs, eid):
    name, index = eid.rsplit(":", 1)
    pool, _, key = name.partition(".")
    return inputs.pools[pool][key or "all"][int(index)]


# --- Splits ------------------------------------------------------------------------------------------------


def split_templates(templates, seed):
    """Template id -> split: per skill, language and form (draft or not), one template for test, one for dev, the
    rest for train, so each split has every form a skill has."""
    rng = random.Random(f"{seed}/templates")
    groups = {}
    for tid, t in templates.items():
        groups.setdefault((t.skill, t.lang, t.draft), []).append(tid)
    assigned = {}
    for key in sorted(groups):
        ids = sorted(groups[key])
        rng.shuffle(ids)
        for i, tid in enumerate(ids):
            assigned[tid] = "test" if i == 0 else "dev" if i == 1 else "train"
    return assigned


def split_entities(pools, seed, holdout):
    """(pool, key) -> split -> entity indexes. Every split gets at least one entity of every pool."""
    rng = random.Random(f"{seed}/entities")
    out = {}
    for pool in sorted(pools):
        for key in sorted(pools[pool]):
            n = len(pools[pool][key])
            order = list(range(n))
            rng.shuffle(order)
            n_test = max(1, round(n * holdout["test"]))
            n_dev = max(1, round(n * holdout["dev"]))
            if n - n_test - n_dev < 1:
                raise GenError(f"pools.{pool}.{key}: {n} entities leave none for train")
            out[(pool, key)] = {"test": sorted(order[:n_test]), "dev": sorted(order[n_test:n_test + n_dev]),
                                "train": sorted(order[n_test + n_dev:])}
    return out


# --- Rendering ---------------------------------------------------------------------------------------------


def generated(pool, lang, rng):
    if lang not in UNIT_WORDS:
        raise GenError(f"no words for generated pool {pool} in {lang}")
    if pool == "duration":
        if rng.random() < 0.1:
            return HALF_HOUR[lang], "30m"
        unit = rng.choice("mh")
        n = rng.choice((5, 10, 15, 20, 30, 45) if unit == "m" else (1, 2, 3))
        return f"{n} {UNIT_WORDS[lang][unit][n != 1]}", f"{n}{unit}"
    if pool == "days":
        if rng.random() < 0.2:
            return WEEK[lang], "7d"
        n = rng.choice((2, 3, 5, 7, 10, 14, 30))
        return f"{n} {UNIT_WORDS[lang]['d'][1]}", f"{n}d"
    # clock
    minute = rng.choice((0, 0, 15, 30, 45))
    if lang == "en":
        hour12, pm = rng.randint(1, 12), rng.random() < 0.6
        hour = hour12 % 12 + 12 * pm
        if rng.random() < 0.3:
            words = f"{hour:02d}:{minute:02d}"
        else:
            words = f"{hour12}{'' if minute == 0 else f':{minute:02d}'} {'pm' if pm else 'am'}"
    else:
        part, hours, pm = rng.choice(DAY_PARTS)
        hour12 = rng.choice(tuple(hours))
        hour = hour12 % 12 + 12 * pm
        words = f"{part} {hour12}{'' if minute == 0 else f':{minute:02d}'} baje"
    return words, f"at {hour:02d}:{minute:02d}"


def span_text(a, b):
    return str(a) if a == b else f"{a}-{b}"


def render(t, split, inputs, entities, rng):
    """One row from template t, with entities drawn from split."""
    fills = {}  # slot -> (words, value, entity id or None)
    for name, slot in t.slots.items():
        if slot.pool in inputs.pools:
            key = t.lang if t.lang in inputs.pools[slot.pool] else "all"
            index = rng.choice(entities[(slot.pool, key)][split])
            text = inputs.pools[slot.pool][key][index]
            fills[name] = (text.split(), None, entity_id(slot.pool, key, index))
        elif slot.kind == "enum":
            value = rng.choice(inputs.skills[slot.skill].arg(slot.arg).values)
            surface = rng.choice(inputs.enum_surfaces(slot.skill, slot.arg, value, t.lang))
            fills[name] = (surface.split(), value, None)
        elif slot.kind == "int":
            arg = inputs.skills[slot.skill].arg(slot.arg)
            low, high = (0 if arg.lo is None else arg.lo), (100 if arg.hi is None else arg.hi)
            value = str(rng.randrange(low, high + 1, 5))  # round numbers, as people say them
            fills[name] = ([value], value, None)
        else:
            words, value = generated(slot.pool, t.lang, rng)
            fills[name] = (words.split(), value, None)

    carriers = inputs.carriers[t.lang]
    prefix = rng.choice(carriers["prefix"])
    ends_in_text = t.tokens[-1].startswith("{") and t.slots[t.tokens[-1][1:-1]].kind == "span"
    suffix = "" if prefix or len(t.steps) > 1 or ends_in_text else rng.choice(carriers["suffix"])

    words, spans = prefix.split(), {}
    for tok in t.tokens:
        if tok.startswith("{"):
            name = tok[1:-1]
            spans[name] = (len(words) + 1, len(words) + len(fills[name][0]))
            words += fills[name][0]
        else:
            words.append(tok)
    words += suffix.split()

    rate = inputs.settings.variant_rate.get(t.lang, 0)
    if rate:
        for i, w in enumerate(words):
            if w in inputs.lexicon and rng.random() < rate:
                words[i] = rng.choice(inputs.lexicon[w])

    elements, elem_ids = build_elements(t, split, inputs, entities, fills, rng)

    def value_of(value):
        if not value.startswith("{"):
            return value  # a $n reference or an enum literal
        name = value[1:-1]
        slot = t.slots[name]
        if slot.kind in ("name", "span"):
            return span_text(*spans[name])
        if slot.kind == "flag":
            return "-" + span_text(*spans[name])
        if slot.kind == "elem":
            return elem_ids[name]
        return fills[name][1]

    lines = []
    for step in t.steps:
        skill = inputs.skills[step.skill]
        if step.skill == "t16.step":
            parts = []
            for op, *names in t.acts:
                if op == "k":
                    parts.append("k" + elem_ids[names[0]])
                elif op == "t":
                    parts += ["t" + elem_ids[names[0]], span_text(*spans[names[1]])]
                else:
                    parts.append(op)
        else:
            given = dict(step.args)
            parts = [value_of(given[a.name]) if a.name in given else a.name
                     for a in skill.args if a.name in given or a.name in t.switches]
        lines.append("|".join([skill.short, *parts]))
    if t.draft:
        lines[-1] += ">"

    return {
        "utterance": " ".join(words),
        "words": words,
        "expected_line": "\n".join(lines),
        "skill": t.skill,
        "lang": t.lang,
        "template_id": t.id,
        "entity_ids": {name: fill[2] for name, fill in fills.items() if fill[2] is not None},
        "elements": elements,
        "split": split,
    }


def build_elements(t, split, inputs, entities, fills, rng):
    """The current element list for a template with element slots: its targets among 3-6 entries."""
    targets = [name for name, slot in t.slots.items() if slot.kind == "elem"]
    if not targets:
        return [], {}
    taken = {fills[name][2] for name in targets}
    candidates = [entity_id("label", "all", i) for i in entities[("label", "all")][split]]
    candidates = [c for c in candidates if c not in taken]
    total = rng.randint(3, min(len(ELEM_IDS), len(targets) + len(candidates)))
    chosen = [(name, fills[name][2]) for name in targets]
    chosen += [(None, c) for c in rng.sample(candidates, total - len(targets))]
    rng.shuffle(chosen)
    elements, ids = [], {}
    for symbol, (name, eid) in zip(ELEM_IDS, chosen):
        role = "textbox" if eid.startswith("textbox:") else rng.choice(ROLES)
        elements.append({"id": symbol, "role": role, "name": entity_text(inputs, eid)})
        if name is not None:
            ids[name] = symbol
    return elements, ids


# --- Generation --------------------------------------------------------------------------------------------


def normalised(words, canonical):
    return " ".join(canonical.get(w.lower(), w.lower()) for w in words)


def generate(inputs, seed=None, rows=None):
    """Split -> rows. Rows within a split are unique; no utterance, as normalised for scoring, is in two splits."""
    seed = inputs.settings.seed if seed is None else seed
    rows = inputs.settings.rows if rows is None else rows
    template_split = split_templates(inputs.templates, seed)
    entities = split_entities(inputs.pools, seed, inputs.settings.holdout)
    canonical = {v: c for c, variants in inputs.lexicon.items() for v in variants}
    taken = set()  # normalised utterances of earlier splits
    out = {}
    for split in SPLITS:
        out[split], mine = [], set()
        for lang in inputs.languages:
            rng = random.Random(f"{seed}/{split}/{lang}")
            groups = {}
            for tid, t in inputs.templates.items():
                if t.lang == lang and template_split[tid] == split:
                    groups.setdefault(t.skill, []).append(t)
            active = sorted(groups)
            exact, made = set(), 0
            while made < rows[split]:
                if not active:
                    raise GenError(f"{split} {lang}: only {made} distinct commands; asked for {rows[split]}")
                for skill in list(active):
                    if made == rows[split]:
                        break
                    for _ in range(ATTEMPTS):
                        row = render(rng.choice(groups[skill]), split, inputs, entities, rng)
                        norm = normalised(row["words"], canonical)
                        if row["utterance"] not in exact and norm not in taken:
                            exact.add(row["utterance"])
                            mine.add(norm)
                            out[split].append(row)
                            made += 1
                            break
                    else:
                        active.remove(skill)
        taken |= mine
    return out


def generate_extra(inputs, rows_per_language, doc):
    """Train-only rows from a file of more templates. Dev and test are generated as ever, and no row matches them."""
    splits = generate(inputs)
    entities = split_entities(inputs.pools, inputs.settings.seed, inputs.settings.holdout)
    canonical = {v: c for c, variants in inputs.lexicon.items() for v in variants}
    taken = {normalised(row["words"], canonical) for split in ("dev", "test") for row in splits[split]}
    pools = {name: dict(by_key) for name, by_key in inputs.pools.items()}
    for name, by_key in doc.get("pools", {}).items():
        for key, values in by_key.items():
            start = len(pools[name][key])
            pools[name][key] = pools[name][key] + tuple(values)
            entities[(name, key)]["train"] = entities[(name, key)]["train"] + list(range(start, start + len(values)))
    mine = dataclasses.replace(inputs, carriers=doc["carriers"], pools=pools)
    templates = {}
    for skill_id, by_lang in doc["templates"].items():
        for lang, entries in by_lang.items():
            for i, entry in enumerate(entries):
                tid = f"{skill_id}/{lang}/x{i:02d}"
                spec = {"text": entry} if isinstance(entry, str) else dict(entry)
                templates[tid] = parse_template(tid, skill_id, lang, spec, inputs.skills, pools, inputs.switches)
    out = []
    for lang in inputs.languages:
        rng = random.Random(f"{inputs.settings.seed}/extra/{lang}")
        groups = {}
        for t in templates.values():
            if t.lang == lang:
                groups.setdefault(t.skill, []).append(t)
        active, exact, made = sorted(groups), set(), 0
        while made < rows_per_language and active:
            for skill in list(active):
                if made == rows_per_language:
                    break
                for _ in range(ATTEMPTS):
                    row = render(rng.choice(groups[skill]), "train", mine, entities, rng)
                    if row["utterance"] not in exact and normalised(row["words"], canonical) not in taken:
                        exact.add(row["utterance"])
                        out.append(row)
                        made += 1
                        break
                else:
                    active.remove(skill)
    return out


def serialise(rows):
    return "".join(json.dumps(row, ensure_ascii=False) + "\n" for row in rows).encode("utf-8")


def lock_for(splits, inputs):
    """The committed record of a run: what made it and what it wrote, but none of the data."""
    return {
        "generator_version": GENERATOR_VERSION,
        "seed": inputs.settings.seed,
        "files": {
            f"{split}.jsonl": {
                "rows": {lang: sum(r["lang"] == lang for r in rows) for lang in inputs.languages},
                "sha256": hashlib.sha256(serialise(rows)).hexdigest(),
            }
            for split, rows in splits.items()
        },
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT, help=f"output folder (default {DEFAULT_OUT})")
    parser.add_argument("--lock", type=Path, default=LOCK, help=f"lock file to write (default {LOCK})")
    args = parser.parse_args(argv)
    try:
        inputs = load_inputs()
        splits = generate(inputs)
    except GenError as e:
        print(f"gen_commands: {e}", file=sys.stderr)
        return 2
    args.out.mkdir(parents=True, exist_ok=True)
    for split, rows in splits.items():
        (args.out / f"{split}.jsonl").write_bytes(serialise(rows))
    lock = lock_for(splits, inputs)
    args.lock.write_text(json.dumps(lock, indent=2) + "\n", encoding="utf-8", newline="\n")

    print(f"seed {inputs.settings.seed}, generator {GENERATOR_VERSION}")
    print("split  " + "  ".join(f"{lang:>7}" for lang in inputs.languages) + "  sha256")
    for name, entry in lock["files"].items():
        counts = "  ".join(f"{entry['rows'][lang]:>7}" for lang in inputs.languages)
        print(f"{name.removesuffix('.jsonl'):<5}  {counts}  {entry['sha256']}")
    print(f"wrote {args.out} and {args.lock}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
