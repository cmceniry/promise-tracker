use clap::Parser;
use promise_tracker::marks::Marks;
use promise_tracker::query::{self, QueryOptions, UnusedBehavior};

#[derive(Parser)]
pub struct Parameters {
    /// The file(s) and dir(s) to check
    #[clap(short, long = "file")]
    files: Vec<String>,

    /// Show SuperAgent members as agents of their own
    #[clap(long)]
    unfold: bool,

    /// Collapse providers that differ only by agent
    #[clap(long)]
    bundle: bool,

    /// Wrap values a variable was replaced with in `<>`, as the agents
    /// making each promise wrote it
    #[clap(long)]
    mark_bound: bool,
}

pub fn command(parameters: &Parameters) {
    let tracker = cli::load_tracker(&parameters.files, parameters.unfold);
    // Display only: the rows keep the plain names.
    let marks = parameters.mark_bound.then(|| Marks::new(&tracker));
    for line in lines(
        &query::unused(&tracker, options(parameters)),
        marks.as_ref(),
    ) {
        println!("{}", line);
    }
}

/// The flags that shape the list.
fn options(parameters: &Parameters) -> QueryOptions {
    // Self folding never changes this list: a self-promise is used by its
    // own provider, and folded away rather than unused.
    QueryOptions {
        fold_self: false,
        bundle: parameters.bundle,
        // An unused promise is nobody's alternative: nothing asks for it.
        fold_alternatives: false,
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
        let tracker = cli::load_tracker(&parameters.files, parameters.unfold);
        let marks = parameters.mark_bound.then(|| Marks::new(&tracker));
        lines(
            &query::unused(&tracker, options(&parameters)),
            marks.as_ref(),
        )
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
}
