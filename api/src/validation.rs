use promise_tracker::components::Item;
use promise_tracker::contract::{self, Problem, ProblemKind};
use serde::Serialize;

/// Why a contract was refused: the problems the reader reports
/// (`Reading::reported`), the first reading problem alone or every
/// `check_items` problem. Never empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    problems: Vec<Problem>,
}

/// One problem of a [`Rejection`], as the JSON form of a response gives it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReportedProblem {
    /// `syntax`, `not-an-item` or `semantic`.
    pub kind: &'static str,
    pub document: usize,
    pub line: Option<usize>,
    pub column: Option<usize>,
    pub message: String,
}

impl Rejection {
    /// The problems, for the JSON form, in the order the reader reports them.
    pub fn problems(&self) -> Vec<ReportedProblem> {
        self.problems
            .iter()
            .map(|p| ReportedProblem {
                kind: match p.kind {
                    ProblemKind::Syntax => "syntax",
                    ProblemKind::NotAnItem => "not-an-item",
                    ProblemKind::Semantic => "semantic",
                },
                document: p.document,
                line: p.line,
                column: p.column,
                message: p.message.clone(),
            })
            .collect()
    }
}

/// The sentence: `YAML parsing error: DETAIL` for a reading problem,
/// `Invalid content: DETAIL` with one line per `check_items` problem.
impl std::fmt::Display for Rejection {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let details = self
            .problems
            .iter()
            .map(|p| p.detail.as_str())
            .collect::<Vec<&str>>()
            .join("\n");
        match self.problems.first().map(|p| p.kind) {
            Some(ProblemKind::Semantic) => write!(f, "Invalid content: {}", details),
            _ => write!(f, "YAML parsing error: {}", details),
        }
    }
}

impl std::error::Error for Rejection {}

/// Read a contract (multidoc YAML) with the core's reader.
/// Returns its items, or why it is refused.
pub fn validate_contract(content: &str) -> Result<Vec<Item>, Rejection> {
    let reading = contract::read(content);
    if reading.is_valid() {
        return Ok(reading.items);
    }
    Err(Rejection {
        problems: reading.reported().into_iter().cloned().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rejected(content: &str) -> Rejection {
        validate_contract(content).expect_err("the contract should be refused")
    }

    #[test]
    fn a_syntax_error_is_a_yaml_parsing_error_with_serde_yamls_text() {
        let content = "kind: Agent\nname: [x\n";
        let detail = contract::read(content).problems[0].detail.clone();
        assert!(detail.contains(" at line "), "{}", detail);

        let rejection = rejected(content);
        assert_eq!(
            rejection.to_string(),
            format!("YAML parsing error: {}", detail)
        );
    }

    #[test]
    fn only_the_first_reading_problem_is_given() {
        let content =
            "kind: Agent\nname: a\nbogus: 1\n---\n- a list\n---\nkind: Component\nname: c\n";
        let reading = contract::read(content);
        assert_eq!(reading.problems.len(), 3);

        let rejection = rejected(content);
        assert_eq!(
            rejection.to_string(),
            format!("YAML parsing error: {}", reading.problems[0].detail)
        );
        assert_eq!(rejection.problems().len(), 1);
        assert_eq!(rejection.problems()[0].kind, "not-an-item");
        assert_eq!(rejection.problems()[0].document, 1);
    }

    #[test]
    fn a_document_that_is_not_an_item_is_a_yaml_parsing_error() {
        let content = "kind: Agent\nname: a\n---\n- a list\n";
        let detail = contract::read(content).problems[0].detail.clone();
        assert_eq!(
            rejected(content).to_string(),
            format!("YAML parsing error: {}", detail)
        );
    }

    #[test]
    fn check_items_problems_are_invalid_content_one_per_line() {
        let content = "kind: Agent\nname: a\nprovides:\n  - name: \"{{?svc}} is up\"\n---\nkind: Agent\nname: b\nprovides:\n  - name: \"{{?x}} works\"\n";
        let reading = contract::read(content);
        assert!(reading.problems.len() >= 2, "{:?}", reading.problems);
        assert!(reading
            .problems
            .iter()
            .all(|p| p.kind == ProblemKind::Semantic));
        let details: Vec<String> = reading.problems.iter().map(|p| p.detail.clone()).collect();

        let rejection = rejected(content);
        assert_eq!(
            rejection.to_string(),
            format!("Invalid content: {}", details.join("\n"))
        );
        assert_eq!(rejection.problems().len(), details.len());
    }

    #[test]
    fn problems_give_kind_document_place_and_message() {
        let content = "kind: Agent\nname: a\n---\nkind: Agent\nname: b\nprovides:\n  - name: s\n    bogus: 1\n";
        let problem = contract::read(content).problems[0].clone();
        assert_eq!(
            rejected(content).problems(),
            vec![ReportedProblem {
                kind: "not-an-item",
                document: 2,
                line: problem.line,
                column: problem.column,
                message: problem.message.clone(),
            }]
        );
        assert!(problem.line.is_some() && problem.column.is_some());
        assert!(!problem.message.contains(" at line "));

        let syntax = rejected("kind: Agent\nname: [x\n").problems();
        assert_eq!(syntax[0].kind, "syntax");
        assert_eq!(syntax[0].document, 1);
        assert!(syntax[0].line.is_some());
    }

    #[test]
    fn check_items_problems_keep_their_order() {
        let content = "kind: Agent\nname: a\nprovides:\n  - name: \"{{?one}} is up\"\n---\nkind: Agent\nname: b\nprovides:\n  - name: \"{{?two}} is up\"\n";
        let problems = rejected(content).problems();
        assert_eq!(problems.len(), 2);
        assert_eq!((problems[0].document, problems[1].document), (1, 2));
        assert!(
            problems[0].message.contains("{{?one}}"),
            "{}",
            problems[0].message
        );
        assert!(
            problems[1].message.contains("{{?two}}"),
            "{}",
            problems[1].message
        );
    }

    #[test]
    fn a_check_items_problem_has_no_place() {
        let content = "kind: Agent\nname: a\n---\nkind: Agent\nname: b\nprovides:\n  - name: \"{{?svc}} is up\"\n";
        let problems = rejected(content).problems();
        assert!(!problems.is_empty());
        for p in &problems {
            assert_eq!(p.kind, "semantic");
            assert_eq!(p.document, 2);
            assert_eq!(p.line, None);
            assert_eq!(p.column, None);
        }
    }

    #[test]
    fn text_that_reads_gives_its_items() {
        let items = validate_contract("kind: Agent\nname: a1\n---\nkind: SuperAgent\nname: s\n")
            .expect("the contract reads");
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn empty_text_is_accepted() {
        for content in ["", "\n", "# nothing\n", "---\n"] {
            assert_eq!(validate_contract(content).map(|items| items.len()), Ok(0));
        }
    }
}
