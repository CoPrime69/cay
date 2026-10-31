"""Turn the router's generated rows into the TSV that crates/cay-core/tests/grammar.rs reads.

Each output line is: utterance, element ids (space-separated), the expected route line (newlines written as
\\n), and the reading of that line by the generator's own test parser (training/test_gen_commands.py), in the
form `reading()` below documents. The Rust parser must read every expected line the same way.

Usage, from a checkout that has training/gen_commands.py:
    python -I training/gen_commands.py --out <rows>
    python -I <this file> <checkout> <rows> <out.tsv>            # one row per skill, language and split (dev, test)
    python -I <this file> <checkout> <rows> <out.tsv> --all      # every row
Standard library only.
"""

import json
import sys
from pathlib import Path


def reading(plan, skills):
    """One plan as text: lines joined by " / "; a line is the skill id, then `name=value` per argument given in
    manifest order (a span `a-b`, a negated flag `-a-b`, a switch flag `on`, a duration in seconds `1800s`, a
    clock time `at HH:MM`, anything else as written), t16.step actions as `k:<id>`, `t:<id>:a-b`, `e`, `su`, `sd`,
    and ` >` when the line asks for a draft."""
    out = []
    for skill_id, args, draft in plan:
        if skill_id == "-":
            out.append("-")
            continue
        parts = [skill_id]
        if skill_id == "t16.step":
            for act in args["acts"]:
                if act[0] == "k":
                    parts.append(f"k:{act[1]}")
                elif act[0] == "t":
                    parts.append(f"t:{act[1]}:{act[2][0]}-{act[2][1]}")
                else:
                    parts.append(act[0])
        else:
            for arg in skills[skill_id].args:
                if arg.name in args:
                    parts.append(f"{arg.name}={value(arg, args[arg.name])}")
        if draft:
            parts.append(">")
        out.append(" ".join(parts))
    return " / ".join(out)


def value(arg, v):
    if v is True:
        return "on"
    if isinstance(v, tuple):
        return ("-" if arg.kind == "flag" else "") + f"{v[0]}-{v[1]}"
    if arg.kind == "dur" and not v.startswith("at "):
        return f"{int(v[:-1]) * {'m': 60, 'h': 3600, 'd': 86400}[v[-1]]}s"
    return str(v)


def main(argv):
    checkout, rows_dir, out = Path(argv[0]), Path(argv[1]), Path(argv[2])
    every = "--all" in argv[3:]
    sys.path.insert(0, str(checkout / "training"))
    import test_gen_commands as t  # the generator's test parser

    inputs = t.gen.load_inputs(checkout)
    lines, seen = [], set()
    for split in ("train", "dev", "test") if every else ("dev", "test"):
        for raw in (rows_dir / f"{split}.jsonl").read_text(encoding="utf-8").splitlines():
            row = json.loads(raw)
            key = (row["skill"], row["lang"], split)
            if not every and key in seen:
                continue
            seen.add(key)
            elems = [e["id"] for e in row["elements"]]
            plan = t.parse_plan(row["expected_line"], inputs.skills, inputs.switches, len(row["words"]), set(elems))
            fields = [row["utterance"], " ".join(elems), row["expected_line"].replace("\n", "\\n"),
                      reading(plan, inputs.skills)]
            assert not any("\t" in f for f in fields), row
            lines.append("\t".join(fields))
    out.write_text("".join(f"{line}\n" for line in lines), encoding="utf-8", newline="\n")
    print(f"wrote {len(lines)} rows to {out}")


if __name__ == "__main__":
    main(sys.argv[1:])
