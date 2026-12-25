use clap::Parser;
use promise_tracker::display::marks_for;
use promise_tracker::marks::Marks;
use promise_tracker::query::{self, UnusedBehavior};

#[derive(Parser)]
#[command(
    after_help = "--fold-self and --fold-alternatives change nothing here: a promise its own \
                  agent uses is not unused, and an unused one is nobody's alternative."
)]
pub struct Parameters {
    /// The file(s) and dir(s) to check
    #[clap(short, long = "file")]
    files: Vec<String>,

    #[clap(flatten)]
    display: cli::DisplayFlags,
}

pub fn command(parameters: &Parameters) {
    let tracker = cli::load_tracker(&parameters.files, parameters.display.unfold);
    let options = parameters.display.options();
    // Display only: the rows keep the plain names.
    let marks = marks_for(&tracker, options);
    for line in lines(&query::unused(&tracker, options), marks.as_ref()) {
        println!("{}", line);
    }
}

/// What the command prints for the unused promises, a line each.
fn lines(unused: &[UnusedBehavior], marks: Option<&Marks>) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for group in unused {
        let behavior = match marks {
            Some(marks) => {
                let makers: Vec<&String> = group.providers.iter().flat_map(|p| &p.agents).collect();
                marks.made_by(&makers, &group.behavior, &group.behavior)
            }
            None => group.behavior.clone(),
        };
        if group.pattern {
            out.push(format!("{}\t(pattern)", behavior));
        } else {
            out.push(behavior);
        }
        for provider in &group.providers {
            if provider.conditions.is_empty() {
                out.push(format!("  {}", cli::agent_list(&provider.agents)));
            } else {
                out.push(format!(
                    "  {}\tif {}",
                    cli::agent_list(&provider.agents),
                    provider
                        .conditions
                        .iter()
                        .map(|c| match marks {
                            Some(marks) => {
                                marks.condition_by(&provider.agents, &group.behavior, c)
                            }
                            None => c.clone(),
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the command prints for `flags`, on the display options' contract.
    fn printed(flags: &[&str]) -> Vec<String> {
        let args = ["unused", "-f", crate::DISPLAY_OPTIONS].into_iter();
        let parameters = Parameters::parse_from(args.chain(flags.iter().copied()));
        let tracker = cli::load_tracker(&parameters.files, parameters.display.unfold);
        let options = parameters.display.options();
        let marks = options.mark_bound.then(|| Marks::new(&tracker));
        lines(&query::unused(&tracker, options), marks.as_ref())
    }

    #[test]
    fn each_flag_says_what_is_listed() {
        assert_eq!(
            printed(&[]).join("\n"),
            "\
            mirror copy\n\
            \x20 mirror\n\
            status\n\
            \x20 data\n\
            \x20 mirror"
        );
        assert_eq!(
            printed(&["--bundle"]).join("\n"),
            "\
            mirror copy\n\
            \x20 mirror\n\
            status\n\
            \x20 data, mirror (\u{d7}2)"
        );
        assert_eq!(
            printed(&["--unfold", "--bundle", "--mark-bound"]).join("\n"),
            "\
            <mirror> copy\n\
            \x20 mirror\n\
            status\n\
            \x20 db, mirror (\u{d7}2)"
        );
    }

    #[test]
    fn the_other_folds_change_nothing() {
        for flags in [&[][..], &["--bundle"], &["--unfold", "--mark-bound"]] {
            for folds in [
                &["--fold-self"][..],
                &["--fold-alternatives"],
                &["--fold-self", "--fold-alternatives"],
            ] {
                let folded = printed(&[folds, flags].concat());
                assert_eq!(folded, printed(flags), "{:?} {:?}", folds, flags);
            }
        }
    }
}
