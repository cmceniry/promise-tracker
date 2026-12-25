use clap::Parser;
use promise_tracker::display::displayed;

#[derive(Parser)]
#[command(
    after_help = "--fold-self, --bundle and --mark-bound change nothing here: the resolution is \
                  printed as a value, for no one agent."
)]
pub struct Parameters {
    /// The file(s) or dir(s) to check
    #[clap(short, long = "file")]
    files: Vec<String>,

    #[clap(flatten)]
    display: cli::DisplayFlags,

    /// The behavior to validate
    behavior: String,
}

pub fn command(parameters: &Parameters) {
    println!("{}", line(parameters));
}

/// What the command prints: the behavior's resolution.
fn line(parameters: &Parameters) -> String {
    let tracker = cli::load_tracker(&parameters.files, parameters.display.unfold);
    cli::require_concrete(&parameters.behavior);
    let resolution = tracker.resolved().goal(&parameters.behavior);
    format!("{:?}", displayed(&resolution, parameters.display.options()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the command prints for `flags`, on the display options' contract.
    fn with_flags(flags: &[&str], behavior: &str) -> String {
        let args = ["simulate", "-f", crate::DISPLAY_OPTIONS].into_iter();
        let args = args.chain(flags.iter().copied());
        line(&Parameters::parse_from(args.chain([behavior])))
    }

    #[test]
    fn members_are_agents_of_their_own_when_unfolded() {
        let by = |agent: &str| {
            format!(
                "Resolution {{ behavior_name: \"web disk\", satisfying_offers: [Offer {{ \
                 agent_name: \"{}\", resolved_conditions: [], behavior: None }}], \
                 unsatisfying_offers: [] }}",
                agent
            )
        };
        assert_eq!(with_flags(&[], "web disk"), by("data"));
        assert_eq!(with_flags(&["--unfold"], "web disk"), by("db"));
    }

    #[test]
    fn the_other_flags_change_nothing() {
        let others = ["--fold-self", "--bundle", "--mark-bound"];
        for behavior in ["ann page", "templates", "tape"] {
            for flags in [&[][..], &["--unfold"], &["--fold-alternatives"]] {
                let plain = with_flags(flags, behavior);
                for other in others {
                    assert_eq!(with_flags(&[flags, &[other]].concat(), behavior), plain);
                }
                assert_eq!(with_flags(&[flags, &others].concat(), behavior), plain);
            }
        }
    }

    #[test]
    fn unneeded_alternatives_are_printed_unless_folded() {
        let printed = |flags: &[&str]| with_flags(flags, "templates");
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
