//! Turns a plan into the steps the loop runs: a plain line is one step, and a composite line is its
//! manifest's `[[steps]]` (docs/architecture.md, "Executor"). Each step then gets its class and gate
//! from its own manifest, as if it ran alone; a composite has none of its own.

use std::collections::BTreeMap;

use cay_skill_api::args::{Arg, ArgProvenance, ArgValue, Args};
use cay_skill_api::manifest::{ArgKind, ArgName, ArgSpec, CompositeStep, Manifest, ManifestSet};
use cay_skill_api::plan::{Plan, PlanLine};
use cay_skill_api::skill::MemoryView;
use cay_skill_api::text::UserText;

/// One step to run. Every index in its `Ref` arguments counts steps of the whole expanded plan.
#[derive(Clone, Debug)]
pub struct Step {
    pub line: PlanLine,
    /// For a `$n.field` argument: the field of step `n`'s output it takes.
    pub fields: BTreeMap<ArgName, String>,
}

#[derive(Debug)]
pub struct Expanded {
    pub steps: Vec<Step>,
    /// Alias rows the manifests themselves name (`alias:me`): as much part of the plan as one the
    /// user named.
    pub named_aliases: Vec<i64>,
}

/// A card's id is its task's times 256 plus its step, so a longer plan would share one with another
/// task's card.
const MAX_STEPS: usize = 256;

/// Expands every line. Refuses, with what to tell the user, rather than run a chain with a part of
/// it missing.
pub fn expand_plan(
    plan: &Plan,
    set: &ManifestSet,
    memory: &dyn MemoryView,
) -> Result<Expanded, UserText> {
    let mut out = Expanded {
        steps: Vec::new(),
        named_aliases: Vec::new(),
    };
    // The step that gives each plan line's output.
    let mut line_output: Vec<Option<usize>> = Vec::new();
    for line in &plan.lines {
        let line = plain_line(line, &line_output)?;
        let output = match set.get(&line.skill.0).filter(|m| m.is_composite()) {
            Some(m) => expand_composite(&line, m, set, memory, &mut out)?,
            None => {
                out.steps.push(Step {
                    line,
                    fields: BTreeMap::new(),
                });
                Some(out.steps.len() - 1)
            }
        };
        line_output.push(output);
    }
    if out.steps.len() > MAX_STEPS {
        return Err(cannot());
    }
    Ok(out)
}

/// A plan line's references name plan lines; a step's name steps. A composite's line goes through here
/// too, since `$arg` copies its arguments into its steps.
fn plain_line(line: &PlanLine, line_output: &[Option<usize>]) -> Result<PlanLine, UserText> {
    let step_of = |l: usize| line_output.get(l).copied().flatten().ok_or_else(no_output);
    let mut new = line.clone();
    for arg in new.args.0.values_mut() {
        if let ArgValue::Ref(l) = arg.value() {
            *arg = ref_arg(step_of(*l)?)?;
        }
    }
    for (_, l) in &mut new.refs {
        *l = step_of(*l)?;
    }
    Ok(new)
}

/// Returns the step that gives the line's output: its last, unless that one is skipped.
fn expand_composite(
    line: &PlanLine,
    m: &Manifest,
    set: &ManifestSet,
    memory: &dyn MemoryView,
    out: &mut Expanded,
) -> Result<Option<usize>, UserText> {
    // The flag forms (a negated account, a trigger pair) are not built, and no step takes a line's
    // `refs`: acting without them would quietly do something other than what was asked.
    if !line.refs.is_empty()
        || line
            .args
            .0
            .values()
            .any(|a| matches!(a.value(), ArgValue::Flag(_)))
    {
        return Err(cannot());
    }
    let mut step_at: Vec<Option<usize>> = Vec::with_capacity(m.steps.len());
    for step in &m.steps {
        let inner = set.get(&step.skill.0).ok_or_else(cannot)?;
        let built = build_step(step, inner, line, m, memory, &step_at, out)?;
        step_at.push(built.map(|s| {
            out.steps.push(s);
            out.steps.len() - 1
        }));
    }
    Ok(step_at.last().copied().flatten())
}

/// `None`: the step's required input comes only from an optional argument that is absent, so it is
/// skipped.
fn build_step(
    step: &CompositeStep,
    inner: &Manifest,
    line: &PlanLine,
    m: &Manifest,
    memory: &dyn MemoryView,
    step_at: &[Option<usize>],
    out: &mut Expanded,
) -> Result<Option<Step>, UserText> {
    let mut args = Args::default();
    let mut fields = BTreeMap::new();
    for (name, value) in &step.args {
        let spec = inner.arg(name).ok_or_else(cannot)?;
        let arg = if let Some(rest) = value.strip_prefix('$') {
            if rest.starts_with(|c: char| c.is_ascii_digit()) {
                let (n, field) = rest
                    .split_once('.')
                    .map_or((rest, None), |(n, f)| (n, Some(f)));
                let n: usize = n.parse().map_err(|_| cannot())?;
                let at = step_at.get(n).copied().flatten().ok_or_else(no_output)?;
                if let Some(f) = field {
                    fields.insert(name.clone(), f.to_string());
                }
                ref_arg(at)?
            } else if let Some(given) = line.args.get(rest) {
                given.clone()
            } else if spec.optional {
                continue;
            } else if m.arg(rest).is_some_and(|a| a.optional) {
                return Ok(None);
            } else {
                return Err(cannot());
            }
        } else if let Some(spoken) = value.strip_prefix("alias:") {
            let (arg, id) = named_alias(spoken, spec, memory)?;
            out.named_aliases.push(id);
            arg
        } else {
            literal(value, spec)?
        };
        args.0.insert(name.clone(), arg);
    }
    Ok(Some(Step {
        line: PlanLine {
            skill: step.skill.clone(),
            args,
            refs: Vec::new(),
        },
        fields,
    }))
}

fn ref_arg(line: usize) -> Result<Arg, UserText> {
    Arg::new(ArgValue::Ref(line), ArgProvenance::Ref { line }).ok_or_else(cannot)
}

/// The one live alias with this spoken form, in the table the argument snaps to.
fn named_alias(
    spoken: &str,
    spec: &ArgSpec,
    memory: &dyn MemoryView,
) -> Result<(Arg, i64), UserText> {
    let table = spec.snap.as_deref().ok_or_else(cannot)?;
    let rows = memory.aliases(table);
    let mut found = rows
        .iter()
        .filter(|(_, s, _, negative)| s == spoken && !negative);
    let (Some((id, _, target, _)), None) = (found.next(), found.next()) else {
        return Err(UserText(format!(
            "I need to know who \"{spoken}\" is for this. Tell me and I'll remember."
        )));
    };
    Arg::new(
        ArgValue::Alias(*id, target.clone()),
        ArgProvenance::Alias(*id),
    )
    .map(|a| (a, id.0))
    .ok_or_else(cannot)
}

fn literal(value: &str, spec: &ArgSpec) -> Result<Arg, UserText> {
    let v = match spec.kind {
        ArgKind::Enum => ArgValue::Enum(value.to_string()),
        ArgKind::Int => ArgValue::Int(value.parse().map_err(|_| cannot())?),
        ArgKind::Span | ArgKind::Name => ArgValue::Text(value.to_string()),
        ArgKind::Elem | ArgKind::Dur | ArgKind::Ref | ArgKind::Flag => return Err(cannot()),
    };
    Arg::new(v, ArgProvenance::Manifest).ok_or_else(cannot)
}

/// What a `$n.field` reference takes from a step's output, which is a JSON object: a string, or a list
/// holding exactly one. Any other shape is `None`: the step would otherwise have to choose.
pub fn output_field(output: &str, field: &str) -> Option<String> {
    let doc: serde_json::Value = serde_json::from_str(output).ok()?;
    match doc.get(field)? {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Array(items) => match items.as_slice() {
            [serde_json::Value::String(s)] => Some(s.clone()),
            _ => None,
        },
        _ => None,
    }
}

fn cannot() -> UserText {
    UserText("I can't do that yet.".into())
}

fn no_output() -> UserText {
    UserText("An earlier step gave me nothing to use.".into())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use cay_skill_api::ids::AliasId;
    use cay_skill_api::plan::PlanSource;
    use proptest::prelude::*;

    use super::super::testkit::*;
    use super::*;

    struct Mem(Vec<(i64, &'static str, bool)>);
    impl MemoryView for Mem {
        fn fact(&self, _: &str) -> Option<String> {
            None
        }
        fn aliases(&self, kind: &str) -> Vec<(AliasId, String, String, bool)> {
            assert_eq!(kind, "instagram_thread");
            self.0
                .iter()
                .map(|(id, s, neg)| (AliasId(*id), s.to_string(), "My own".to_string(), *neg))
                .collect()
        }
        fn place(&self, _: &str, _: Option<&str>) -> Option<String> {
            None
        }
    }

    fn none() -> Mem {
        Mem(Vec::new())
    }

    fn skills_of(e: &Expanded) -> Vec<&str> {
        e.steps.iter().map(|s| &*s.line.skill.0).collect()
    }

    fn plan_of(words: &str, lines: Vec<PlanLine>) -> Plan {
        plan(PlanSource::L0, &transcript(words), lines)
    }

    fn clean_zip(words: &str, from: u16, to: u16) -> PlanLine {
        let a = args(vec![("project", said(&transcript(words), from, to))]);
        line("project.clean_zip", a)
    }

    #[test]
    fn a_plan_with_no_composite_is_its_own_lines() {
        let p = good_plan();
        let e = expand_plan(&p, set(), &none()).unwrap();
        assert_eq!(e.steps.len(), 1);
        assert_eq!(e.steps[0].line, p.lines[0]);
        assert!(e.steps[0].fields.is_empty() && e.named_aliases.is_empty());
    }

    fn good_plan() -> Plan {
        let t = transcript("whatsapp Mom late");
        let a = args(vec![("chat", said(&t, 2, 2)), ("text", said(&t, 3, 3))]);
        plan(PlanSource::L0, &t, vec![line("whatsapp.send", a)])
    }

    #[test]
    fn a_composite_becomes_its_steps_in_order_with_their_references() {
        let words = "zip project A without the venv";
        let line = clean_zip(words, 3, 3);
        let e = expand_plan(&plan_of(words, vec![line.clone()]), set(), &none()).unwrap();
        assert_eq!(
            skills_of(&e),
            ["fs.find_project", "py.find_venvs", "fs.recycle", "fs.zip"]
        );
        assert_eq!(
            e.steps[0].line.args.get("project"),
            line.args.get("project")
        );
        let refd = |i: usize, name: &str, n: usize, field: &str| {
            let a = e.steps[i].line.args.get(name).unwrap();
            assert_eq!(a.value(), &ArgValue::Ref(n));
            assert_eq!(a.prov(), &ArgProvenance::Ref { line: n });
            assert_eq!(e.steps[i].fields.get(name).unwrap(), field);
        };
        refd(1, "dir", 0, "path");
        refd(2, "target", 1, "paths");
        refd(3, "dir", 0, "path");
    }

    #[test]
    fn step_numbers_count_the_whole_plan_when_a_line_comes_first() {
        let words = "status and zip project A";
        let t = transcript(words);
        let first = line("git.status", args(vec![("dir", said(&t, 1, 1))]));
        let e = expand_plan(
            &plan_of(words, vec![first, clean_zip(words, 5, 5)]),
            set(),
            &none(),
        );
        let e = e.unwrap();
        assert_eq!(e.steps.len(), 5);
        assert_eq!(
            e.steps[3].line.args.get("target").unwrap().value(),
            &ArgValue::Ref(2)
        );
        assert_eq!(
            e.steps[2].line.args.get("dir").unwrap().value(),
            &ArgValue::Ref(1)
        );
    }

    #[test]
    fn a_later_lines_reference_takes_the_composites_last_step() {
        let words = "zip project A then send it";
        let refd = Arg::new(ArgValue::Ref(0), ArgProvenance::Ref { line: 0 }).unwrap();
        let next = PlanLine {
            refs: vec![("text".into(), 0)],
            ..line("web.search", args(vec![("query", refd)]))
        };
        let p = plan_of(words, vec![clean_zip(words, 3, 3), next]);
        let e = expand_plan(&p, set(), &none()).unwrap();
        let last = &e.steps[4].line;
        assert_eq!(last.args.get("query").unwrap().value(), &ArgValue::Ref(3));
        assert_eq!(last.refs, vec![("text".into(), 3)]);
    }

    #[test]
    fn a_reference_in_a_composites_argument_counts_steps_like_any_other() {
        let words = "zip project A then zip that";
        let refd = Arg::new(ArgValue::Ref(0), ArgProvenance::Ref { line: 0 }).unwrap();
        let second = line("project.clean_zip", args(vec![("project", refd)]));
        let p = plan_of(words, vec![clean_zip(words, 3, 3), second]);
        let e = expand_plan(&p, set(), &none()).unwrap();
        // Plan line 0 ends at step 3: step 0 of the chain must not stand in for it.
        let a = e.steps[4].line.args.get("project").unwrap();
        assert_eq!(a.value(), &ArgValue::Ref(3));
        assert_eq!(a.prov(), &ArgProvenance::Ref { line: 3 });
    }

    #[test]
    fn a_forward_reference_in_a_composites_argument_stops_the_plan() {
        let words = "zip that";
        let refd = Arg::new(ArgValue::Ref(0), ArgProvenance::Ref { line: 0 }).unwrap();
        let only = line("project.clean_zip", args(vec![("project", refd)]));
        assert!(expand_plan(&plan_of(words, vec![only]), set(), &none()).is_err());
    }

    #[test]
    fn a_reference_on_a_composite_line_is_not_dropped() {
        let words = "git status then zip project A";
        let t = transcript(words);
        let first = line("git.status", args(vec![("dir", said(&t, 2, 2))]));
        let second = PlanLine {
            refs: vec![("project".into(), 0)],
            ..clean_zip(words, 6, 6)
        };
        assert!(expand_plan(&plan_of(words, vec![first, second]), set(), &none()).is_err());
    }

    #[test]
    fn a_later_reference_never_takes_a_step_of_an_earlier_line() {
        // Every step of this chain is skipped, so a line after it has nothing to refer to.
        let dir = std::env::temp_dir().join(format!("cay-empty-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let src = concat!(env!("CARGO_MANIFEST_DIR"), "/../../skills");
        for f in ["git.status", "web.search"] {
            fs::copy(format!("{src}/{f}.toml"), dir.join(format!("{f}.toml"))).unwrap();
        }
        fs::write(
            dir.join("c.none.toml"),
            "id = \"c.none\"\nshort = \"A\"\nsummary = \"Test\"\nexamples = [\"x\"]\n\
             route = \"composite\"\n[args]\nd = { kind = \"name\", optional = true }\n\
             [[steps]]\nskill = \"git.status\"\nargs = { dir = \"$d\" }\n",
        )
        .unwrap();
        let chains = ManifestSet::load_dir(&dir).unwrap();
        let words = "status and go";
        let t = transcript(words);
        let first = line("git.status", args(vec![("dir", said(&t, 1, 1))]));
        let refd = Arg::new(ArgValue::Ref(1), ArgProvenance::Ref { line: 1 }).unwrap();
        let third = line("web.search", args(vec![("query", refd)]));
        let p = plan_of(words, vec![first, line("c.none", Args::default()), third]);
        assert!(expand_plan(&p, &chains, &none()).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn more_steps_than_a_card_id_can_tell_apart_stop_the_plan() {
        let words = "status";
        let t = transcript(words);
        let one = line("git.status", args(vec![("dir", said(&t, 1, 1))]));
        let many = vec![one; 257];
        assert!(expand_plan(&plan_of(words, many), set(), &none()).is_err());
    }

    #[test]
    fn a_literal_takes_its_arguments_kind_and_says_it_came_from_the_manifest() {
        let e = {
            let words = "pull latest on intern app";
            let a = args(vec![("project", said(&transcript(words), 4, 5))]);
            expand_plan(
                &plan_of(words, vec![line("project.open_latest", a)]),
                set(),
                &none(),
            )
            .unwrap()
        };
        let branch = e.steps[3].line.args.get("branch").unwrap();
        assert_eq!(branch.value(), &ArgValue::Text("dev".into()));
        assert_eq!(branch.prov(), &ArgProvenance::Manifest);
        let words = "send Manan the reel";
        let to = args(vec![("to", said(&transcript(words), 2, 2))]);
        let mem = Mem(vec![(7, "me", false)]);
        let e = expand_plan(
            &plan_of(words, vec![line("reel_to_whatsapp", to)]),
            set(),
            &mem,
        );
        let e = e.unwrap();
        let kind = e.steps[1].line.args.get("kind").unwrap();
        assert_eq!(kind.value(), &ArgValue::Enum("reel".into()));
    }

    fn reel(mem: &Mem) -> Result<Expanded, UserText> {
        let words = "send Manan the reel";
        let to = args(vec![("to", said(&transcript(words), 2, 2))]);
        expand_plan(
            &plan_of(words, vec![line("reel_to_whatsapp", to)]),
            set(),
            mem,
        )
    }

    #[test]
    fn an_alias_constant_is_the_row_of_that_name_and_counts_as_named() {
        let e = reel(&Mem(vec![
            (9, "mom", false),
            (7, "me", true),
            (8, "me", false),
        ]))
        .unwrap();
        assert_eq!(e.named_aliases, [8]);
        let thread = e.steps[0].line.args.get("thread").unwrap();
        assert_eq!(
            thread.value(),
            &ArgValue::Alias(AliasId(8), "My own".into())
        );
        assert_eq!(thread.prov(), &ArgProvenance::Alias(AliasId(8)));
    }

    #[test]
    fn an_alias_constant_with_no_row_or_two_stops_the_chain() {
        assert!(reel(&none()).is_err());
        assert!(reel(&Mem(vec![(7, "me", true)])).is_err());
        assert!(reel(&Mem(vec![(7, "me", false), (8, "me", false)])).is_err());
    }

    fn game(extra: Vec<(&'static str, Arg)>) -> Result<Expanded, UserText> {
        let words = "launch 007 now";
        let mut a = vec![("game", said(&transcript(words), 2, 2))];
        a.extend(extra);
        expand_plan(
            &plan_of(words, vec![line("game.launch", args(a))]),
            set(),
            &none(),
        )
    }

    #[test]
    fn a_step_fed_only_by_an_absent_optional_argument_is_skipped() {
        let e = game(Vec::new()).unwrap();
        assert_eq!(
            skills_of(&e),
            ["steam.find_game", "steam.accounts", "steam.launch"]
        );
    }

    #[test]
    fn a_flag_form_not_built_yet_stops_the_chain_instead_of_being_ignored() {
        let t = transcript("launch 007 now");
        let flag = text("x", ArgProvenance::Transcript(t.span(3, 3).unwrap()));
        assert!(game(vec![("account", flag)]).is_ok());
        let span = t.span(3, 3).unwrap();
        let wifi = arg(
            ArgValue::Flag("wifi".into()),
            ArgProvenance::Transcript(span),
        );
        assert!(game(vec![("wifi", wifi)]).is_err());
    }

    #[test]
    fn numbering_survives_a_skip_and_a_reference_to_a_skipped_step_stops_the_chain() {
        let dir = std::env::temp_dir().join(format!("cay-composite-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let src = concat!(env!("CARGO_MANIFEST_DIR"), "/../../skills");
        for f in ["git.status", "git.fetch", "fs.find_project"] {
            fs::copy(format!("{src}/{f}.toml"), dir.join(format!("{f}.toml"))).unwrap();
        }
        let chain = |id: &str, short: &str, r: &str| {
            format!(
                "id = \"{id}\"\nshort = \"{short}\"\nsummary = \"Test\"\nexamples = [\"x\"]\n\
                 route = \"composite\"\n[args]\nd = {{ kind = \"name\", optional = true }}\n\
                 p = {{ kind = \"name\" }}\n\
                 [[steps]]\nskill = \"fs.find_project\"\nargs = {{ project = \"$p\" }}\n\
                 [[steps]]\nskill = \"git.status\"\nargs = {{ dir = \"$d\" }}\n\
                 [[steps]]\nskill = \"git.fetch\"\nargs = {{ dir = \"{r}\" }}\n"
            )
        };
        fs::write(dir.join("c.good.toml"), chain("c.good", "A", "$0.path")).unwrap();
        fs::write(dir.join("c.bad.toml"), chain("c.bad", "B", "$1.path")).unwrap();
        let chains = ManifestSet::load_dir(&dir).unwrap();
        let words = "go intern";
        let p = |id: &str| {
            let a = args(vec![("p", said(&transcript(words), 2, 2))]);
            plan_of(words, vec![line(id, a)])
        };
        let e = expand_plan(&p("c.good"), &chains, &none()).unwrap();
        assert_eq!(skills_of(&e), ["fs.find_project", "git.fetch"]);
        assert!(expand_plan(&p("c.bad"), &chains, &none()).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_field_is_a_string_or_a_list_of_exactly_one() {
        assert_eq!(
            output_field(r#"{"path":"C:/a"}"#, "path").as_deref(),
            Some("C:/a")
        );
        assert_eq!(
            output_field(r#"{"paths":["C:/a"]}"#, "paths").as_deref(),
            Some("C:/a")
        );
        for bad in [
            r#"{"paths":["C:/a","C:/b"]}"#,
            r#"{"paths":[]}"#,
            r#"{"paths":[1]}"#,
            r#"{"paths":3}"#,
            r#"{"other":"x"}"#,
            "not json",
        ] {
            assert_eq!(output_field(bad, "paths"), None, "{bad}");
        }
    }

    proptest! {
        #[test]
        fn output_field_never_panics(s in "\\PC{0,40}", f in "[a-z]{0,5}") {
            let _ = output_field(&s, &f);
        }

        /// Every reference in every shipped chain points at an earlier step, with or without its
        /// optional arguments.
        #[test]
        fn references_only_point_backwards(lead in 0usize..3) {
            let words = "a b c d e f g";
            let t = transcript(words);
            for m in set().iter().filter(|m| m.is_composite()) {
                let filled: Vec<_> = m.args.iter()
                    .filter(|(_, s)| !s.optional)
                    .map(|(n, _)| (&**n, said(&t, 1, 1)))
                    .collect();
                let mut lines: Vec<PlanLine> = (0..lead)
                    .map(|_| line("git.status", args(vec![("dir", said(&t, 1, 1))])))
                    .collect();
                lines.push(line(&m.id.0, args(filled)));
                let p = plan(PlanSource::L0, &t, lines);
                let Ok(e) = expand_plan(&p, set(), &Mem2) else { panic!("{}", m.id.0) };
                for (i, s) in e.steps.iter().enumerate() {
                    for a in s.line.args.0.values() {
                        if let ArgValue::Ref(n) = a.value() {
                            prop_assert!(*n < i);
                        }
                    }
                }
            }
        }
    }

    struct Mem2;
    impl MemoryView for Mem2 {
        fn fact(&self, _: &str) -> Option<String> {
            None
        }
        fn aliases(&self, _: &str) -> Vec<(AliasId, String, String, bool)> {
            vec![(AliasId(1), "me".into(), "Me".into(), false)]
        }
        fn place(&self, _: &str, _: Option<&str>) -> Option<String> {
            None
        }
    }
}
