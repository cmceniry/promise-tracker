use clap::Parser;
use promise_tracker::marks::Marks;
use promise_tracker::query::{self, AgentProvides, ConditionStatus, QueryOptions};
use std::process;

#[derive(Parser)]
pub struct Parameters {
    /// The file(s) and dir(s) to check
    #[clap(short, long = "file")]
    files: Vec<String>,

    /// Show SuperAgent members as agents of their own
    #[clap(long)]
    unfold: bool,

    /// Leave out promises the agent makes only to itself
    #[clap(long)]
    fold_self: bool,

    /// Show each conditional provide's conditions, held or broken
    #[clap(short, long)]
    conditions: bool,

    /// Wrap values a variable was replaced with in `<>`: the agent's own
    /// name where it wrote `{{!self}}`, an Instance binding, a value a
    /// condition found for a variable its promise declares (`forSome`)
    #[clap(long)]
    mark_bound: bool,

    /// Leave out the agent's promises that are not kept, where something
    /// else keeps the same behavior; one nobody keeps is still listed
    #[clap(long)]
    fold_alternatives: bool,

    /// The agent name to show actions for
    agent: String,
}

pub fn command(parameters: &Parameters) {
    let tracker = cli::load_tracker(&parameters.files, parameters.unfold);
    let Some(provides) = query::agent_provides(&tracker, &parameters.agent, options(parameters))
    else {
        println!("Agent {} not found", parameters.agent);
        process::exit(1);
    };
    // Display only: the rows keep the plain names.
    let marks = parameters.mark_bound.then(|| Marks::new(&tracker));
    for line in lines(provides, marks.as_ref(), parameters.conditions) {
        println!("{}", line);
    }
}

/// The flags that shape the list.
fn options(parameters: &Parameters) -> QueryOptions {
    QueryOptions {
        fold_self: parameters.fold_self,
        bundle: false,
        fold_alternatives: parameters.fold_alternatives,
    }
}

/// What the command prints for an agent's provides, a line each.
///
/// With `marks`, names are shown as this agent has them: a promise as that
/// one promise is written, a condition as that promise has it — so a
/// condition one promise writes out is not marked because another promise
/// of the agent reaches the same text through a variable.
fn lines(provides: AgentProvides, marks: Option<&Marks>, with_conditions: bool) -> Vec<String> {
    let agent = provides.agent.as_str();
    let shown = |name: &String| -> String {
        match marks {
            Some(marks) => marks.made(agent, name, name),
            None => name.clone(),
        }
    };
    let needed = |promise: &String, name: &String| -> String {
        match marks {
            Some(marks) => marks.condition(agent, promise, name),
            None => name.clone(),
        }
    };
    let mut out: Vec<String> = vec![];
    if !with_conditions {
        // One line per behavior and per pattern, as the CLI always printed.
        let mut behaviors: Vec<&String> = provides.provides.iter().map(|r| &r.behavior).collect();
        behaviors.dedup();
        for behavior in behaviors {
            out.push(shown(behavior));
        }
        let mut patterns: Vec<&String> = provides.patterns.iter().map(|r| &r.pattern).collect();
        patterns.dedup();
        for pattern in patterns {
            out.push(format!("{}\t(pattern)", shown(pattern)));
        }
        return out;
    }
    for row in &provides.provides {
        if row.conditions.is_empty() {
            out.push(shown(&row.behavior));
        } else {
            let marked: Vec<ConditionStatus> = row
                .conditions
                .iter()
                .map(|c| ConditionStatus {
                    behavior: needed(&row.behavior, &c.behavior),
                    held: c.held,
                })
                .collect();
            out.push(format!(
                "{}\tif {}",
                shown(&row.behavior),
                conditions(&marked)
            ));
        }
    }
    for row in &provides.patterns {
        if row.conditions.is_empty() {
            out.push(format!("{}\t(pattern)", shown(&row.pattern)));
        } else {
            out.push(format!(
                "{}\t(pattern) if {}",
                shown(&row.pattern),
                row.conditions
                    .iter()
                    .map(|c| needed(&row.pattern, c))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    out
}

/// `c1 (held), c2 (broken)`
pub fn conditions(conditions: &[ConditionStatus]) -> String {
    conditions
        .iter()
        .map(|c| {
            format!(
                "{} ({})",
                c.behavior,
                if c.held { "held" } else { "broken" }
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use promise_tracker::contract::{self, ProblemKind};
    use promise_tracker::Tracker;

    fn tracker(yaml: &str) -> Tracker {
        let reading = contract::read(yaml);
        if let Some(p) = reading
            .problems
            .iter()
            .find(|p| p.kind != ProblemKind::Semantic)
        {
            panic!("test contract should read: {}", p.detail);
        }
        let mut t = Tracker::new();
        for item in reading.items {
            t.add_item(item);
        }
        t
    }

    fn printed(t: &Tracker, agent: &str, mark: bool, with_conditions: bool) -> Vec<String> {
        let provides = query::agent_provides(t, agent, QueryOptions::default()).unwrap();
        let marks = mark.then(|| Marks::new(t));
        lines(provides, marks.as_ref(), with_conditions)
    }

    /// x keeps p1 on a condition written out and p2 on one holding a
    /// declared variable that matches the same behavior; p3 names x itself.
    const TWO_WAYS: &str = r#"
kind: Agent
name: x
provides:
- name: p1
  conditions: ["é1 is up"]
- name: p2
  forSome: [w]
  conditions: ["{{w}} is up"]
- name: p3
  conditions: ["{{!self}} is fed"]
- name: "{{who}} is ready"
  conditions: ["{{!self}} serves {{who}}"]
---
kind: Agent
name: "é1"
provides:
- name: "é1 is up"
"#;

    #[test]
    fn a_condition_written_out_stays_plain_beside_one_that_matched_it() {
        let t = tracker(TWO_WAYS);
        assert_eq!(
            printed(&t, "x", true, true),
            vec![
                "p1\tif \u{e9}1 is up (held)",
                "p2\tif {{w}} is up (held)",
                "p3\tif <x> is fed (broken)",
                "{{who}} is ready\t(pattern) if <x> serves {{who}}",
            ]
        );
        assert_eq!(
            printed(&t, "x", false, true),
            vec![
                "p1\tif \u{e9}1 is up (held)",
                "p2\tif {{w}} is up (held)",
                "p3\tif x is fed (broken)",
                "{{who}} is ready\t(pattern) if x serves {{who}}",
            ]
        );
        // What p2's gathered row matched is still marked, as p2's.
        let marks = Marks::new(&t);
        assert_eq!(marks.condition("x", "p2", "\u{e9}1 is up"), "<\u{e9}1> is up");
    }

    #[test]
    fn without_conditions_it_is_a_line_per_name() {
        let t = tracker(TWO_WAYS);
        for mark in [false, true] {
            assert_eq!(
                printed(&t, "x", mark, false),
                vec!["p1", "p2", "p3", "{{who}} is ready\t(pattern)"]
            );
        }
        // Its promise is written out: x finding it through `{{w}}` is x's
        // doing, and does not mark the provider's own list.
        assert_eq!(printed(&t, "\u{e9}1", true, false), vec!["\u{e9}1 is up"]);
        assert_eq!(printed(&t, "\u{e9}1", false, false), vec!["\u{e9}1 is up"]);
    }

    /// What the command prints for `flags`, on the display options' contract.
    fn with_flags(flags: &[&str]) -> Vec<String> {
        let args = ["provides", "-f", crate::DISPLAY_OPTIONS].into_iter();
        let parameters = Parameters::parse_from(args.chain(flags.iter().copied()));
        let tracker = cli::load_tracker(&parameters.files, parameters.unfold);
        let marks = parameters.mark_bound.then(|| Marks::new(&tracker));
        let provides = query::agent_provides(&tracker, &parameters.agent, options(&parameters));
        lines(provides.unwrap(), marks.as_ref(), parameters.conditions)
    }

    #[test]
    fn each_flag_says_what_is_listed() {
        let mirror = |flags: &[&str]| with_flags(&[flags, &["-c", "mirror"]].concat()).join("\n");
        let web = |flags: &[&str]| with_flags(&[flags, &["-c", "web"]].concat()).join("\n");
        assert_eq!(
            mirror(&[]),
            "\
            mirror copy\n\
            status\n\
            templates\tif tape (broken)"
        );
        assert_eq!(
            mirror(&["--fold-alternatives"]),
            "\
            mirror copy\n\
            status"
        );
        assert_eq!(
            web(&[]),
            "\
            templates\tif file disk (held)\n\
            {{who}} page\t(pattern) if {{who}} table, templates, web disk"
        );
        assert_eq!(
            web(&["--fold-self"]),
            "\
            {{who}} page\t(pattern) if {{who}} table, templates, web disk"
        );
        let all = [
            "--unfold",
            "--fold-self",
            "--fold-alternatives",
            "--mark-bound",
        ];
        assert_eq!(
            web(&all),
            "\
            {{who}} page\t(pattern) if {{who}} table, templates, <web> disk"
        );
        assert_eq!(
            mirror(&all),
            "\
            <mirror> copy\n\
            status"
        );
        assert_eq!(
            with_flags(&[&all[..], &["-c", "db"]].concat()).join("\n"),
            "\
            file disk\n\
            status\n\
            web disk\n\
            {{name}} table\t(pattern)"
        );
    }
}
