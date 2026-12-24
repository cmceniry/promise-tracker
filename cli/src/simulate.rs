use clap::Parser;
use promise_tracker::Tracker;

#[derive(Parser)]
pub struct Parameters {
    /// The file(s) or dir(s) to check
    #[clap(short, long = "file")]
    files: Vec<String>,

    /// Leave out offers that are not kept, and everything they rest on,
    /// where another offer already keeps the same behavior; a behavior
    /// nobody keeps still shows every offer
    #[clap(long)]
    fold_alternatives: bool,

    /// The behavior to validate
    behavior: String,
}

pub fn command(parameters: &Parameters) {
    let mut tracker = Tracker::new();
    let todo = match cli::ManifestList::new(&parameters.files) {
        Ok(todo) => todo,
        Err(e) => cli::abort(e),
    };
    for file in todo.sorted() {
        match cli::process_file(&file, &mut tracker) {
            Ok(_) => {}
            Err(e) => cli::abort(e),
        }
    }
    cli::require_concrete(&parameters.behavior);
    println!("{}", line(&tracker, parameters));
}

/// What the command prints: the behavior's resolution.
fn line(tracker: &Tracker, parameters: &Parameters) -> String {
    let mut resolution = tracker.resolved().goal(&parameters.behavior);
    if parameters.fold_alternatives {
        resolution = resolution.without_unneeded_alternatives();
    }
    format!("{:?}", resolution)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unneeded_alternatives_are_printed_unless_folded() {
        let printed = |flags: &[&str]| -> String {
            let args = ["simulate", "-f", crate::DISPLAY_OPTIONS].into_iter();
            let args = args.chain(flags.iter().copied());
            let parameters = Parameters::parse_from(args.chain(["templates"]));
            line(&cli::load_tracker(&parameters.files, false), &parameters)
        };
        assert_eq!(
            printed(&[]),
            "\
            Resolution { behavior_name: \"templates\", satisfying_offers: [Offer { \
            agent_name: \"web\", resolved_conditions: [Resolution { behavior_name: \"file \
            disk\", satisfying_offers: [Offer { agent_name: \"data\", resolved_conditions: \
            [], behavior: None }], unsatisfying_offers: [] }], behavior: None }], \
            unsatisfying_offers: [Offer { agent_name: \"mirror\", resolved_conditions: \
            [Resolution { behavior_name: \"tape\", satisfying_offers: [], \
            unsatisfying_offers: [] }], behavior: None }] }"
        );
        assert_eq!(
            printed(&["--fold-alternatives"]),
            "\
            Resolution { behavior_name: \"templates\", satisfying_offers: [Offer { \
            agent_name: \"web\", resolved_conditions: [Resolution { behavior_name: \"file \
            disk\", satisfying_offers: [Offer { agent_name: \"data\", resolved_conditions: \
            [], behavior: None }], unsatisfying_offers: [] }], behavior: None }], \
            unsatisfying_offers: [] }"
        );
    }
}
