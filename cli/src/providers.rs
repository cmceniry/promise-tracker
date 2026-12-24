use clap::Parser;
use promise_tracker::marks::Marks;
use promise_tracker::query::ConditionStatus;
use promise_tracker::query::{self, BehaviorUse, ConsumerKind, QueryOptions};
use std::process;

#[derive(Parser)]
pub struct Parameters {
    /// The file(s) and dir(s) to check
    #[clap(short, long = "file")]
    files: Vec<String>,

    /// Show SuperAgent members as agents of their own
    #[clap(long)]
    unfold: bool,

    /// Leave out promises an agent makes only to itself
    #[clap(long)]
    fold_self: bool,

    /// Collapse rows that differ only by agent
    #[clap(long)]
    bundle: bool,

    /// Wrap values a variable was replaced with in `<>`, as each row's
    /// agents have them
    #[clap(long)]
    mark_bound: bool,

    /// Leave out providers whose promise is not kept, where another
    /// provider keeps the behavior; one nobody keeps still shows them all
    #[clap(long)]
    fold_alternatives: bool,

    /// The behavior to show providers and consumers for
    behavior: String,
}

pub fn command(parameters: &Parameters) {
    let tracker = cli::load_tracker(&parameters.files, parameters.unfold);
    cli::require_concrete(&parameters.behavior);
    let Some(found) = query::behavior_use(&tracker, &parameters.behavior, options(parameters))
    else {
        println!("Behavior {} not found", parameters.behavior);
        process::exit(1);
    };
    // Display only: the rows keep the plain names.
    let marks = parameters.mark_bound.then(|| Marks::new(&tracker));
    for line in lines(&found, marks.as_ref()) {
        println!("{}", line);
    }
}

/// The flags that shape the lists.
fn options(parameters: &Parameters) -> QueryOptions {
    QueryOptions {
        fold_self: parameters.fold_self,
        bundle: parameters.bundle,
        fold_alternatives: parameters.fold_alternatives,
    }
}

/// What the command prints for a behavior, a line each.
fn lines(found: &BehaviorUse, marks: Option<&Marks>) -> Vec<String> {
    // A promise as the row's agents wrote that one promise.
    let promised = |agents: &[String], name: &String| -> String {
        match marks {
            Some(marks) => marks.made_by(agents, name, name),
            None => name.clone(),
        }
    };
    let mut out = vec!["providers:".to_string()];
    for row in &found.providers {
        let mut line = format!("  {}", cli::agent_list(&row.agents));
        if let Some(pattern) = &row.pattern {
            line.push_str(&format!(
                "\tvia {} (pattern)",
                promised(&row.agents, pattern)
            ));
        }
        if !row.conditions.is_empty() {
            let conditions: Vec<ConditionStatus> = row
                .conditions
                .iter()
                .map(|c| ConditionStatus {
                    behavior: match marks {
                        // as the promise keeping this behavior has it
                        Some(marks) => {
                            marks.condition_by(&row.agents, &found.behavior, &c.behavior)
                        }
                        None => c.behavior.clone(),
                    },
                    held: c.held,
                })
                .collect();
            line.push_str(&format!(
                "\tif {}",
                crate::provides::conditions(&conditions)
            ));
        }
        out.push(line);
    }
    out.push("consumers:".to_string());
    for row in &found.consumers {
        let how = match &row.kind {
            ConsumerKind::Want => "wants".to_string(),
            ConsumerKind::Condition { provide } => {
                format!("condition of {}", promised(&row.agents, provide))
            }
        };
        out.push(format!("  {}\t{}", cli::agent_list(&row.agents), how));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the command prints for `flags`, on the display options' contract.
    fn printed(flags: &[&str]) -> Vec<String> {
        let args = ["providers", "-f", crate::DISPLAY_OPTIONS].into_iter();
        let parameters = Parameters::parse_from(args.chain(flags.iter().copied()));
        let tracker = cli::load_tracker(&parameters.files, parameters.unfold);
        let marks = parameters.mark_bound.then(|| Marks::new(&tracker));
        let found = query::behavior_use(&tracker, &parameters.behavior, options(&parameters));
        lines(&found.unwrap(), marks.as_ref())
    }

    #[test]
    fn each_flag_says_what_is_listed() {
        let templates = |flags: &[&str]| printed(&[flags, &["templates"]].concat()).join("\n");
        assert_eq!(
            templates(&[]),
            "\
            providers:\n\
            \x20 mirror\tif tape (broken)\n\
            \x20 web\tif file disk (held)\n\
            consumers:\n\
            \x20 web\tcondition of {{who}} page"
        );
        assert_eq!(
            templates(&["--fold-self"]),
            "\
            providers:\n\
            consumers:"
        );
        assert_eq!(
            templates(&["--fold-alternatives"]),
            "\
            providers:\n\
            \x20 web\tif file disk (held)\n\
            consumers:\n\
            \x20 web\tcondition of {{who}} page"
        );
        assert_eq!(
            printed(&["--bundle", "status"]).join("\n"),
            "\
            providers:\n\
            \x20 data, mirror (\u{d7}2)\n\
            consumers:"
        );
    }

    #[test]
    fn every_flag_at_once() {
        let all = |behavior: &str| {
            let folds = ["--unfold", "--fold-self", "--fold-alternatives", "--bundle"];
            printed(&[&folds[..], &["--mark-bound", behavior]].concat()).join("\n")
        };
        assert_eq!(
            all("ann page"),
            "\
            providers:\n\
            \x20 web\tvia {{who}} page (pattern)\tif <ann> table (held), templates (held), <web> disk (held)\n\
            consumers:\n\
            \x20 ann\twants"
        );
        assert_eq!(
            all("templates"),
            "\
            providers:\n\
            consumers:"
        );
        assert_eq!(
            all("status"),
            "\
            providers:\n\
            \x20 db, mirror (\u{d7}2)\n\
            consumers:"
        );
    }
}
