use clap::Parser;
use promise_tracker::display::{folded, marks_for, walked};
use promise_tracker::marks::Marks;
use promise_tracker::query::{self, Cause, CauseKind, UnsatisfiedRow};
use promise_tracker::resolve::Resolution;
use promise_tracker::text::Tree;
use promise_tracker::{HoldsForAny, Tracker};
use std::collections::BTreeMap;

#[derive(Parser)]
#[command(
    after_help = "--bundle implies --summary: it collapses unsatisfied wants that differ only by \
                  agent. --fold-self leaves out each offer that comes from the agent that needs \
                  it; what the offer rests on is shown as that agent's own need. --fold-self and \
                  --fold-alternatives change nothing with --summary: a want its own agent keeps \
                  is not unsatisfied, and nothing keeps one that is."
)]
pub struct Parameters {
    /// The file(s) or dir(s) to check
    #[clap(short, long = "file")]
    files: Vec<String>,

    /// Show single line outputs per provides/conditions
    #[clap(short, long)]
    compressed: bool,

    /// One line per unsatisfied want with its leaf causes, instead of every
    /// want's resolution
    #[clap(short, long)]
    summary: bool,

    #[clap(flatten)]
    display: cli::DisplayFlags,
}

pub fn command(parameters: &Parameters) {
    for line in loaded_lines(parameters) {
        println!("{}", line);
    }
}

/// What the command prints for the files it is given.
fn loaded_lines(parameters: &Parameters) -> Vec<String> {
    let tracker = cli::load_tracker(&parameters.files, parameters.display.unfold);
    lines(&tracker, parameters)
}

/// What the command prints for `tracker`: a line per unsatisfied want, or every want's tree.
fn lines(tracker: &Tracker, parameters: &Parameters) -> Vec<String> {
    let options = parameters.display.options();
    // Display only: the rows keep the plain names.
    let marks = marks_for(tracker, options);
    if parameters.summary || options.bundle {
        return query::unsatisfied(tracker, options)
            .iter()
            .map(|row| summary(row, marks.as_ref()))
            .collect();
    }
    resolutions(tracker)
        .iter()
        .flat_map(|resolution| {
            // One tree stands for every agent with the want.
            let tree: Tree = folded(walked(None, resolution, options), options);
            tree.colorized(parameters.compressed, marks.as_ref())
        })
        .collect()
}

/// Every want's resolution, one per distinct want, by want.
fn resolutions(tracker: &Tracker) -> Vec<Resolution> {
    let every_want = tracker.resolved().wants();
    let mut wants: BTreeMap<&str, &Resolution> = BTreeMap::new();
    for want in every_want.iter() {
        wants.entry(want.want()).or_insert(want.resolution());
    }
    wants.into_values().cloned().collect()
}

/// `x wants b1: c2 is not provided`. With `marks`, the want is shown as the
/// row's agents wrote it.
fn summary(row: &UnsatisfiedRow, marks: Option<&Marks>) -> String {
    format!(
        "{} {} {}: {}",
        cli::agent_list(&row.agents),
        if row.agents.len() > 1 {
            "want"
        } else {
            "wants"
        },
        match marks {
            Some(marks) => marks.want_by(&row.agents, &row.behavior),
            None => row.behavior.clone(),
        },
        causes(&row.causes, &row.agents, marks)
    )
}

/// Each cause as `c2 is not provided (condition of c1 by q, r)`: causes that
/// differ only by the agent making the promise share a line.
///
/// With `marks`, a cause is shown as whoever needs it has it: the promise it
/// is a condition of, or `wanters` themselves. That promise is shown as its
/// agents make it.
fn causes(causes: &[Cause], wanters: &[String], marks: Option<&Marks>) -> String {
    let mut grouped: Vec<(&str, CauseKind, Option<&str>, Vec<&str>)> = vec![];
    for cause in causes {
        let provide = cause.needed_by.as_ref().map(|s| s.provide.as_str());
        let agent = cause.needed_by.as_ref().map(|s| s.agent.as_str());
        match grouped
            .iter_mut()
            .find(|(b, k, p, _)| *b == cause.behavior && *k == cause.kind && *p == provide)
        {
            Some((_, _, _, agents)) => agents.extend(agent),
            None => grouped.push((
                &cause.behavior,
                cause.kind.clone(),
                provide,
                agent.into_iter().collect(),
            )),
        }
    }
    grouped
        .into_iter()
        .map(|(behavior, kind, provide, agents)| {
            let what = match kind {
                CauseKind::Unprovided => String::from("is not provided"),
                CauseKind::Cycle => String::from("is only provided through a dependency loop"),
                CauseKind::CutShort => format!(
                    "was cut short: a promise for it has more readings than the cap of {}, and not every one was tried",
                    promise_tracker::MAX_CONDITION_READINGS
                ),
                CauseKind::WorkLimit => String::from(
                    "was not resolved in full: resolution, or a search for values it needed, stopped before it finished",
                ),
                CauseKind::Unfound {
                    variables,
                    holds_for_any,
                } => unfound(&variables, &holds_for_any),
            };
            let shown = match (marks, provide) {
                (Some(marks), Some(provide)) => marks.condition_by(&agents, provide, behavior),
                (Some(marks), None) => marks.want_by(wanters, behavior),
                (None, _) => behavior.to_string(),
            };
            match provide {
                None => format!("{} {}", shown, what),
                Some(provide) => format!(
                    "{} {} (condition of {} by {})",
                    shown,
                    what,
                    match marks {
                        Some(marks) => marks.promise_by(&agents, provide),
                        None => provide.to_string(),
                    },
                    agents.join(", ")
                ),
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// `finds no value for `kc``, and when only promises holding for any value
/// answered, which ones.
fn unfound(variables: &[String], holds_for_any: &[HoldsForAny]) -> String {
    let variables: Vec<String> = variables.iter().map(|v| format!("`{}`", v)).collect();
    let mut what = format!("finds no value for {}", variables.join(", "));
    if !holds_for_any.is_empty() {
        let holders: Vec<String> = holds_for_any
            .iter()
            .map(|h| format!("{}'s `{}`", h.agent, h.promise))
            .collect();
        what.push_str(&format!(
            ": only {} answered, holding for any value",
            holders.join(" and ")
        ));
    }
    what
}

#[cfg(test)]
mod tests {
    use super::*;
    use promise_tracker::components::{Agent, Behavior};
    use promise_tracker::display::{displayed, ViewOptions};
    use promise_tracker::resolve::Offer;

    fn bc(name: &str, conditions: &[&str]) -> Behavior {
        Behavior::build(name).with_conditions(conditions.iter().map(|c| c.to_string()).collect())
    }

    /// `x` and `y` both want `b1`, kept by `good` and offered brokenly by
    /// `alt`; `x` also wants `b2`, which only `alt` keeps, and `a0`, which
    /// nobody keeps and two agents offer.
    fn tracker() -> Tracker {
        let mut t = Tracker::new();
        t.add_agent(Agent::build("x").with_wants(vec![
            Behavior::build("b2"),
            Behavior::build("b1"),
            Behavior::build("a0"),
        ]));
        t.add_agent(Agent::build("y").with_wants(vec![Behavior::build("b1")]));
        t.add_agent(Agent::build("good").with_provides(vec![Behavior::build("b1")]));
        t.add_agent(
            Agent::build("alt").with_provides(vec![bc("b1", &["c", "d"]), bc("b2", &["c"])]),
        );
        t.add_agent(Agent::build("cprov").with_provides(vec![Behavior::build("c")]));
        t.add_agent(Agent::build("p1").with_provides(vec![bc("a0", &["c", "d"])]));
        t.add_agent(Agent::build("p2").with_provides(vec![bc("a0", &["d"])]));
        t
    }

    fn c() -> Resolution {
        Resolution::new("c").add_satisfying_offer(Offer::new("cprov"))
    }

    #[test]
    fn a_cause_names_the_variable_and_what_held_for_any_value() {
        let site = |agent: &str| {
            Some(query::CauseSite {
                agent: agent.into(),
                provide: "web is served".into(),
            })
        };
        let found = [
            Cause {
                behavior: "web runs on {{node}}".into(),
                kind: CauseKind::Unfound {
                    variables: vec!["node".into()],
                    holds_for_any: vec![HoldsForAny {
                        variable: "node".into(),
                        agent: "host".into(),
                        promise: "{{app}} runs on {{node}}".into(),
                    }],
                },
                needed_by: site("op"),
            },
            Cause {
                behavior: "{{node}} serves web".into(),
                kind: CauseKind::Unfound {
                    variables: vec!["node".into()],
                    holds_for_any: vec![],
                },
                needed_by: site("op"),
            },
        ];
        let line = causes(&found, &[], None);
        assert_eq!(
            line,
            "web runs on {{node}} finds no value for `node`: only host's `{{app}} runs on {{node}}` answered, holding for any value (condition of web is served by op); \
             {{node}} serves web finds no value for `node` (condition of web is served by op)"
        );
    }

    #[test]
    fn a_want_not_resolved_in_full_says_what_stopped_it() {
        // Every name needs two longer ones: more paths than the work limit
        // lets one want walk.
        let mut t = Tracker::new();
        t.add_agent(
            Agent::build("grower")
                .with_provides(vec![bc("{{x}}", &["{{x}}x", "{{x}}y"])])
                .with_wants(vec![Behavior::build("a")]),
        );
        let rows = query::unsatisfied(&t, ViewOptions::PLAIN);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].causes[0].kind, CauseKind::WorkLimit);
        assert_eq!(
            causes(&rows[0].causes[..1], &[], None),
            "a was not resolved in full: resolution, or a search for values it needed, stopped before it finished"
        );
        assert!(causes(&rows[0].causes, &[], None).starts_with("a was not resolved in full: "));
    }

    #[test]
    fn resolutions_are_one_per_want_in_order() {
        let got = resolutions(&tracker());
        assert_eq!(
            got,
            vec![
                Resolution::new("a0")
                    .add_unsatisfying_offer(Offer::new_conditional(
                        "p1",
                        vec![c(), Resolution::new("d")]
                    ))
                    .add_unsatisfying_offer(Offer::new_conditional(
                        "p2",
                        vec![Resolution::new("d")]
                    )),
                Resolution::new("b1")
                    .add_satisfying_offer(Offer::new("good"))
                    .add_unsatisfying_offer(Offer::new_conditional(
                        "alt",
                        vec![c(), Resolution::new("d")]
                    )),
                Resolution::new("b2")
                    .add_satisfying_offer(Offer::new_conditional("alt", vec![c()])),
            ]
        );
    }

    #[test]
    fn resolutions_fold_unneeded_alternatives_when_asked() {
        let alternatives = ViewOptions {
            fold_alternatives: true,
            ..ViewOptions::PLAIN
        };
        let got: Vec<Resolution> = resolutions(&tracker())
            .iter()
            .map(|r| displayed(r, alternatives).into_owned())
            .collect();
        assert_eq!(
            got,
            vec![
                // nobody keeps it: every offer stays
                Resolution::new("a0")
                    .add_unsatisfying_offer(Offer::new_conditional(
                        "p1",
                        vec![c(), Resolution::new("d")]
                    ))
                    .add_unsatisfying_offer(Offer::new_conditional(
                        "p2",
                        vec![Resolution::new("d")]
                    )),
                Resolution::new("b1").add_satisfying_offer(Offer::new("good")),
                Resolution::new("b2")
                    .add_satisfying_offer(Offer::new_conditional("alt", vec![c()])),
            ]
        );
        let lines: Vec<String> = got
            .iter()
            .flat_map(|r| r.to_strings_compressed(false))
            .collect();
        assert_eq!(
            lines,
            vec![
                "a0 |-> p1 &-> c |-> cprov",
                "          &-> d |-> ?",
                "   |-> p2 &-> d |-> ?",
                "b1 |-> good",
                "b2 |-> alt &-> c |-> cprov",
            ]
        );
    }

    /// The lines without the codes that color them, which are only there on a
    /// terminal.
    fn uncolored(lines: Vec<String>) -> Vec<String> {
        lines
            .into_iter()
            .map(|line| {
                let mut out = String::new();
                for (i, part) in line.split('\u{1b}').enumerate() {
                    out.push_str(if i == 0 {
                        part
                    } else {
                        part.split_once('m').unwrap().1
                    });
                }
                out.trim_end().to_string()
            })
            .collect()
    }

    /// What the command prints for `flags`, on the display options' contract.
    fn printed(flags: &[&str]) -> String {
        let args = ["check-unsatisfied", "-f", crate::DISPLAY_OPTIONS].into_iter();
        let parameters = Parameters::parse_from(args.chain(flags.iter().copied()));
        uncolored(loaded_lines(&parameters)).join("\n")
    }

    #[test]
    fn each_flag_says_what_the_trees_show() {
        assert_eq!(
            printed(&["-c"]),
            "\
            ann page |-> web &-> ann table |-> data\n\
            \x20                &-> templates |-> web &-> file disk |-> data\n\
            \x20                              |-> mirror &-> tape |-> ?\n\
            \x20                &-> web disk |-> data\n\
            tape |-> ?"
        );
        // What web's own `templates` rests on is what its page rests on.
        assert_eq!(
            printed(&["-c", "--fold-self"]),
            "\
            ann page |-> web &-> ann table |-> data\n\
            \x20                &-> templates |-> mirror &-> tape |-> ?\n\
            \x20                &-> file disk |-> data\n\
            \x20                &-> web disk |-> data\n\
            tape |-> ?"
        );
        assert_eq!(
            printed(&["-c", "--mark-bound"]),
            "\
            <ann> page |-> web &-> <ann> table |-> data\n\
            \x20                  &-> templates |-> web &-> file disk |-> data\n\
            \x20                                |-> mirror &-> tape |-> ?\n\
            \x20                  &-> <web> disk |-> data\n\
            tape |-> ?"
        );
        let all = ["--unfold", "--fold-self", "--fold-alternatives", "--mark-bound"];
        assert_eq!(
            printed(&[&all[..], &["-c"]].concat()),
            "\
            <ann> page |-> web &-> <ann> table |-> db\n\
            \x20                  &-> file disk |-> db\n\
            \x20                  &-> <web> disk |-> db\n\
            tape |-> ?"
        );
        assert_eq!(
            printed(&all),
            "\
            <ann> page\n\
            \x20 |-> web\n\
            \x20   &-> <ann> table\n\
            \x20     |-> db\n\
            \x20   &-> file disk\n\
            \x20     |-> db\n\
            \x20   &-> <web> disk\n\
            \x20     |-> db\n\
            tape\n\
            \x20 |-> ?"
        );
    }

    /// `a` keeps `x` for itself, on `y` which nobody offers and `z`.
    #[test]
    fn a_want_its_own_agent_keeps_stands_at_the_top_whoever_wants_it() {
        let mut t = Tracker::new();
        t.add_agent(
            Agent::build("a")
                .with_wants(vec![Behavior::build("x")])
                .with_provides(vec![bc("x", &["y", "z"]), Behavior::build("z")]),
        );
        let tree = |flags: &[&str]| {
            let args = ["check-unsatisfied", "-c"].into_iter();
            let parameters = Parameters::parse_from(args.chain(flags.iter().copied()));
            uncolored(lines(&t, &parameters))
        };
        assert_eq!(tree(&[]), vec!["x |-> a &-> y |-> ?", "        &-> z |-> a"]);
        assert_eq!(tree(&["--fold-self"]), vec!["x |-> a &-> y |-> ?"]);
    }

    #[test]
    fn the_summary_reads_the_flags_that_say_something_there() {
        for flags in [&["--summary"][..], &["--bundle"], &["--summary", "--unfold"]] {
            let plain = printed(flags);
            assert_eq!(plain, "ann wants tape: tape is not provided");
            for other in ["--fold-self", "--fold-alternatives"] {
                assert_eq!(printed(&[flags, &[other]].concat()), plain, "{}", other);
            }
        }
    }

    #[test]
    fn the_summary_marks_what_was_substituted() {
        // w and v want the same, one of them written out. Two agents keep it
        // on `core is fed`, p finding it through its own name's variable.
        let mut t = Tracker::new();
        let wants = |name: &str, wants: &[&str]| {
            Agent::build(name).with_wants(wants.iter().map(|w| Behavior::build(w)).collect())
        };
        t.add_agent(wants("w", &["{{!self}} is up", "core is up"]));
        t.add_agent(wants("v", &["core is up"]));
        t.add_agent(Agent::build("p").with_provides(vec![bc("{{x}} is up", &["{{x}} is fed"])]));
        t.add_agent(Agent::build("q").with_provides(vec![bc("core is up", &["core is fed"])]));
        let said = |flags: &[&str]| {
            let args = ["check-unsatisfied"].into_iter();
            let parameters = Parameters::parse_from(args.chain(flags.iter().copied()));
            lines(&t, &parameters)
        };
        assert_eq!(
            said(&["--bundle"]),
            vec![
                "v, w (\u{d7}2) want core is up: core is fed is not provided (condition of core is up by p, q)",
                "w wants w is up: w is fed is not provided (condition of w is up by p)",
            ]
        );
        assert_eq!(
            said(&["--bundle", "--mark-bound"]),
            vec![
                "v, w (\u{d7}2) want core is up: <core> is fed is not provided (condition of <core> is up by p, q)",
                "w wants <w> is up: <w> is fed is not provided (condition of <w> is up by p)",
            ]
        );
        assert_eq!(
            said(&["--summary", "--mark-bound"]).len(),
            3,
            "one line per agent and want"
        );
        // A want nobody offers is its own cause, as its agent wrote it.
        t.add_agent(wants("lone", &["{{!self}} is alone"]));
        let args = ["check-unsatisfied", "-s", "--mark-bound"];
        assert!(lines(&t, &Parameters::parse_from(args))
            .contains(&"lone wants <lone> is alone: <lone> is alone is not provided".to_string()));
    }

    #[test]
    fn the_summary_marks_a_want_and_a_condition_as_they_are_written() {
        // w and p each write a name out in what fails, and reach the same
        // text through `{{!self}}` in a promise that has no part in it.
        let mut t = Tracker::new();
        t.add_agent(
            Agent::build("w")
                .with_wants(vec![Behavior::build("job"), Behavior::build("w is up")])
                .with_provides(vec![bc("spare", &["{{!self}} is up"])]),
        );
        t.add_agent(Agent::build("p").with_provides(vec![
            bc("job", &["p is fed"]),
            bc("other", &["{{!self}} is fed"]),
        ]));
        let marks = Marks::new(&t);
        assert_eq!(marks.need("w", "w is up"), "<w> is up");
        assert_eq!(marks.need("p", "p is fed"), "<p> is fed");
        let args = ["check-unsatisfied", "--summary", "--mark-bound"];
        assert_eq!(
            lines(&t, &Parameters::parse_from(args)),
            vec![
                "w wants job: p is fed is not provided (condition of job by p)",
                "w wants w is up: w is up is not provided",
            ]
        );
    }

    /// A copy of the local `samples/kube.yaml`, which is not tracked.
    const SAMPLE: &str = "\
kind: Agent
name: a1
wants:
  - name: b1
---
kind: Agent
name: a2
provides:
  - name: b1
    conditions:
      - b2
---
kind: Agent
name: a3
provides:
  - name: b2
    conditions:
      - b3
---
kind: Agent
name: a4
provides:
  - name: b3

---
kind: SuperAgent
name: sa1
agents:
  - a1
  - a2
  - a3

---
kind: Instance
name: i1
base: SuperAgent/sa1

---
kind: Agent
name: other
wants:
  - name: other behavior

---
kind: Agent
name: aforb1
provides:
  - name: b1

---
kind: Agent
name: aforb1-2
provides:
  - name: b1
    conditions:
      - z1
      - z2

---
kind: Agent
name: az1
provides:
  - name: z1

---
kind: Agent
name: ay1
provides:
  - name: z1
    conditions:
      - y1

---
kind: Agent
name: self
provides:
  - name: foo
wants:
  - name: bleh
  - name: foo
  - name: meh
  - name: bar
";

    /// The sample contract: the agents the option leaves with no promise
    /// drawn are off the Overview graph, and on it with the option off.
    #[test]
    fn samples_lose_the_agents_only_an_unneeded_alternative_reached() {
        use promise_tracker::promise_graph::promise_graph_with;

        let dir = std::env::temp_dir().join(format!("pt-sample-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("kube.yaml"), SAMPLE).unwrap();
        let tracker = cli::load_tracker(&vec![dir.to_str().unwrap().to_string()], false);
        std::fs::remove_dir_all(&dir).unwrap();
        let plain = promise_graph_with(&tracker, ViewOptions::PLAIN);
        let alternatives = ViewOptions {
            fold_alternatives: true,
            ..ViewOptions::PLAIN
        };
        let folded = promise_graph_with(&tracker, alternatives);
        let ids = |g: &promise_tracker::promise_graph::PromiseGraphData| -> Vec<String> {
            g.nodes.iter().map(|n| n.id.clone()).collect()
        };
        let gone: Vec<String> = ids(&plain)
            .into_iter()
            .filter(|id| !ids(&folded).contains(id))
            .collect();
        assert_eq!(gone, vec!["aforb1-2", "ay1", "az1", "missing:y1", "missing:z2"]);
        assert_eq!(folded.unsatisfied, plain.unsatisfied);
    }
}
