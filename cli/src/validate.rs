use clap::Parser;
use promise_tracker::validate::check_items;
use promise_tracker::Tracker;
use std::process;

#[derive(Parser)]
pub struct Parameters {
    /// File(s) to validate
    #[clap(short, long = "file")]
    files: Vec<String>,
}

pub fn command(parameters: &Parameters) {
    let todo = match cli::ManifestList::new(&parameters.files) {
        Ok(todo) => todo,
        Err(e) => cli::abort(e),
    };
    let mut problems = 0;
    let mut tracker = Tracker::new();
    for file in todo.sorted() {
        match cli::check_file(&file) {
            Ok(items) => {
                for item in items.iter() {
                    println!("Found: {}", item.get_name());
                }
                for problem in check_items(&items) {
                    problems += 1;
                    eprintln!("{}: {}", file, problem);
                }
                tracker.add_items(items);
            }
            Err(e) => cli::abort(e),
        }
    }

    // These need every file in play, so they wait until all of them are in: a
    // base may perfectly well live in a different document than its instance.
    for cycle in tracker.membership_cycles() {
        problems += 1;
        let mut ring: Vec<&str> = cycle.iter().map(|n| n.as_str()).collect();
        if let Some(first) = cycle.first() {
            ring.push(first);
        }
        eprintln!(
            "SuperAgent/{}: collectives contain each other ({}); each makes a template of the next, so none of them stands as an agent",
            cycle[0],
            ring.join(" -> ")
        );
    }
    for (instance, base) in tracker.dangling_instance_bases() {
        problems += 1;
        eprintln!(
            "Instance/{}: base `{}` names nothing loaded here",
            instance, base
        );
    }
    for (agent, want) in tracker.non_ground_wants() {
        problems += 1;
        eprintln!(
            "{} wants `{}`, which names no one behavior; bind it from an Instance or write it out",
            agent, want
        );
    }

    for unnamable in tracker.unnamable_variables() {
        problems += 1;
        eprintln!(
            "{} provides `{}`: {}",
            unnamable.agent, unnamable.promise, unnamable
        );
    }

    for problem in work_limit_problems(&tracker) {
        problems += 1;
        eprintln!("{}", problem);
    }

    if problems > 0 {
        process::exit(1);
    }
}

/// One problem per goal resolution could not get through
/// (`Resolved::over_work_limit`).
fn work_limit_problems(tracker: &Tracker) -> Vec<String> {
    tracker
        .resolved()
        .over_work_limit()
        .iter()
        .map(|goal| {
            format!(
                "`{}` is not resolved in full: its promises lead back to themselves, or on to ever longer names, along too many paths; resolution stopped after {} descents it could not reuse",
                goal,
                promise_tracker::MAX_QUESTION_WORK
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use promise_tracker::components::{Agent, Behavior};

    #[test]
    fn a_goal_not_resolved_in_full_is_a_problem() {
        let conditional = |name: &str, conditions: &[&str]| {
            Behavior::build(name).with_conditions(conditions.iter().map(|c| c.to_string()).collect())
        };
        // An ordinary loop is resolved in full.
        let mut t = Tracker::new();
        t.add_agent(Agent::build("p").with_provides(vec![
            conditional("b1", &["b2"]),
            conditional("b2", &["b1"]),
        ]));
        assert!(work_limit_problems(&t).is_empty());

        // Every name needs two longer ones: `a` is never resolved in full.
        let mut t = Tracker::new();
        t.add_agent(
            Agent::build("grower")
                .with_provides(vec![conditional("{{x}}", &["{{x}}x", "{{x}}y"])])
                .with_wants(vec![Behavior::build("a")]),
        );
        assert_eq!(
            work_limit_problems(&t),
            vec![
                "`a` is not resolved in full: its promises lead back to themselves, or on to ever longer names, along too many paths; resolution stopped after 256 descents it could not reuse".to_string(),
            ]
        );
    }
}
