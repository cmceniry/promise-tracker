use promise_tracker::contract::{self, Problem, ProblemKind};
use promise_tracker::contract_path::{ContractPath, NameMode};

/// What the name rule says against a filename, in the server's name mode:
/// its own sentence, or nothing for a name it accepts. The name is asked as
/// it is kept, trimmed. No rule is held here: this is
/// `ContractPath::parse` (`promise_tracker::contract_path`), the rule the
/// server asks, and the sentence is the reason's `Display`.
pub fn validate_filename(filename: &str, mode: NameMode) -> Option<String> {
    ContractPath::parse(filename.trim(), mode)
        .err()
        .map(|reason| reason.to_string())
}

/// The line shown where a name is typed: which names the server takes.
pub fn name_mode_hint(mode: NameMode) -> &'static str {
    match mode {
        NameMode::Lowercase => "This server takes lowercase names.",
        NameMode::AsWritten => "This server takes names as written.",
    }
}

/// One problem as the editor writes it (`docs/design/contract-reading.md`
/// decision 9): `Line N, column M: MESSAGE` where there is a place, else
/// `Document N: DETAIL`. A semantic problem has no place and names its item
/// itself, so it is written as `check_items` wrote it.
fn sentence(problem: &Problem) -> String {
    match (problem.line, problem.column) {
        (Some(line), Some(column)) => {
            format!("Line {}, column {}: {}", line, column, problem.message)
        }
        _ if problem.kind == ProblemKind::Semantic => problem.detail.clone(),
        _ => format!("Document {}: {}", problem.document, problem.detail),
    }
}

/// The problems of a contract the editor shows (`Reading::reported`), one
/// sentence per line; empty when the contract is valid. The card, its badge
/// and the modal's summary show this.
pub fn validate_contract_content(content: &str) -> String {
    contract::read(content)
        .reported()
        .into_iter()
        .map(sentence)
        .collect::<Vec<String>>()
        .join("\n")
}

/// The same problems with the pointer under each located one, for the
/// modal's expanded error and the invalid server copy.
pub fn contract_error_detail(content: &str) -> String {
    contract::read(content)
        .reported()
        .into_iter()
        .map(|p| match (&p.snippet, p.line, p.column) {
            (Some(snippet), Some(_), Some(_)) => format!("{}\n{}", sentence(p), snippet),
            _ => sentence(p),
        })
        .collect::<Vec<String>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_filename_is_asked_the_name_rule_trimmed_and_the_sentence_is_the_rules() {
        // One name for each reason the rule has, and two it accepts.
        let names = [
            "controller-manager.yaml",
            "sub/a_b.1.yml",
            "",
            "a//b.yaml",
            ".hidden.yaml",
            "my notes.yaml",
            "notes.txt",
            "Sub/A.yaml",
        ];
        for mode in [NameMode::Lowercase, NameMode::AsWritten] {
            for name in names {
                let rule = ContractPath::parse(name, mode)
                    .err()
                    .map(|reason| reason.to_string());
                assert_eq!(validate_filename(name, mode), rule, "{name:?} in {mode:?}");
                // The spaces round a name are not part of it.
                let typed = format!("  {name}\n");
                assert_eq!(validate_filename(&typed, mode), rule, "{typed:?} in {mode:?}");
            }
        }
        // The two modes differ, in the words the server uses.
        assert_eq!(validate_filename("Sub/A.yaml", NameMode::AsWritten), None);
        assert_eq!(
            validate_filename("Sub/A.yaml", NameMode::Lowercase).as_deref(),
            Some("'Sub/A.yaml' has a capital letter, and this server takes lowercase names")
        );
    }

    /// Every file under `dir` that ends as a contract does, by its path from
    /// `root` with `/` between the segments.
    fn contract_names(root: &std::path::Path, dir: &std::path::Path, names: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                contract_names(root, &path, names);
                continue;
            }
            let name: Vec<&str> = path
                .strip_prefix(root)
                .unwrap()
                .iter()
                .map(|segment| segment.to_str().unwrap())
                .collect();
            let name = name.join("/");
            if name.ends_with(".yaml") || name.ends_with(".yml") {
                names.push(name);
            }
        }
    }

    #[test]
    fn every_contract_name_under_examples_is_accepted_in_both_modes() {
        let examples = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples");
        let mut names = Vec::new();
        contract_names(&examples, &examples, &mut names);
        assert!(
            names.contains(&"kubernetes/controller-manager.yaml".to_string()),
            "{names:?}"
        );
        for mode in [NameMode::Lowercase, NameMode::AsWritten] {
            for name in &names {
                assert_eq!(validate_filename(name, mode), None, "{name:?} in {mode:?}");
            }
        }
    }

    #[test]
    fn the_hint_says_which_names_the_server_takes() {
        assert_eq!(
            name_mode_hint(NameMode::Lowercase),
            "This server takes lowercase names."
        );
        assert_eq!(
            name_mode_hint(NameMode::AsWritten),
            "This server takes names as written."
        );
    }

    /// Two documents that are not items; the reader reports the first.
    const BOGUS: &str =
        "kind: Agent\nname: a\nprovides:\n  - name: http\n    bogus: 1\n---\n- a list\n";

    #[test]
    fn a_located_problem_names_its_line_and_column() {
        let text = "kind: Agent\nname: [x]\n---\n- a list\n";
        let problem = contract::read(text).problems[0].clone();
        let (line, column) = (problem.line.unwrap(), problem.column.unwrap());
        // Unequal, so that the two cannot change places unnoticed.
        assert_ne!(line, column);
        assert_eq!(
            validate_contract_content(text),
            format!("Line {}, column {}: {}", line, column, problem.message)
        );
    }

    #[test]
    fn a_problem_with_no_line_names_its_document() {
        let problem = Problem {
            kind: ProblemKind::NotAnItem,
            document: 2,
            line: None,
            column: None,
            message: "recursion limit exceeded".to_string(),
            detail: "recursion limit exceeded".to_string(),
            snippet: None,
        };
        assert_eq!(sentence(&problem), "Document 2: recursion limit exceeded");
        let semantic = Problem {
            kind: ProblemKind::Semantic,
            message: "Agent/a provides[0]: bad".to_string(),
            detail: "Agent/a provides[0]: bad".to_string(),
            ..problem
        };
        assert_eq!(sentence(&semantic), "Agent/a provides[0]: bad");
    }

    #[test]
    fn check_items_problems_are_one_per_line() {
        let text = "kind: Agent\nname: a\nprovides:\n  - name: \"{{x\"\n  - name: \"{{y\"\n";
        let details: Vec<String> = contract::read(text)
            .problems
            .into_iter()
            .map(|p| p.detail)
            .collect();
        assert_eq!(details.len(), 2, "{:?}", details);
        let expected = details.join("\n");
        assert_eq!(validate_contract_content(text), expected);
        assert_eq!(contract_error_detail(text), expected);
    }

    #[test]
    fn the_detail_carries_the_pointer_and_the_sentence_does_not() {
        let sentence = validate_contract_content(BOGUS);
        assert_eq!(sentence.lines().count(), 1, "{}", sentence);
        let snippet = contract::read(BOGUS).problems[0].snippet.clone().unwrap();
        assert_eq!(
            contract_error_detail(BOGUS),
            format!("{}\n{}", sentence, snippet)
        );
    }
}
