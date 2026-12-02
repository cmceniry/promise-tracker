use crate::models::Contract;
use promise_tracker::contract::{self, Problem, ProblemKind};

/// Validates a contract filename according to the rules:
/// - Must only contain lowercase a-z, digits 0-9, forward slash (/)
/// - Must end with ".yaml"
/// - Cannot start with "/"
/// - No path segment may start with "." (no dot-files or dot-directories)
/// - Cannot be empty
///
/// Returns Some(error_message) if invalid, None if valid
pub fn validate_filename(filename: &str) -> Option<String> {
    let trimmed = filename.trim();

    if trimmed.is_empty() {
        return Some("Filename cannot be empty".to_string());
    }

    // Cannot start with "/"
    if trimmed.starts_with('/') {
        return Some("Filename cannot start with \"/\"".to_string());
    }

    // No segment may be hidden - the server skips dot-files and dot-directories,
    // so such a contract would vanish from listings the moment it was written.
    for segment in trimmed.split('/') {
        if segment.starts_with('.') {
            return Some(format!(
                "Path segment \"{}\" cannot start with \".\". Dot-files and dot-directories are not allowed.",
                segment
            ));
        }
    }

    // Must end with ".yaml"
    if !trimmed.ends_with(".yaml") {
        return Some("Filename must end with \".yaml\"".to_string());
    }

    // Get the name part (everything before ".yaml")
    let name_part = &trimmed[..trimmed.len() - 5];

    if name_part.is_empty() {
        return Some("Filename must have a name before \".yaml\"".to_string());
    }

    // Check each character in the name part
    for ch in name_part.chars() {
        let is_lowercase = ch.is_ascii_lowercase();
        let is_digit = ch.is_ascii_digit();
        let is_slash = ch == '/';

        if !is_lowercase && !is_digit && !is_slash {
            return Some(format!(
                "Filename contains invalid character \"{}\". Only lowercase letters (a-z), digits (0-9), and forward slash (/) are allowed.",
                ch
            ));
        }
    }

    None // Valid
}

/// Generates a random 8-character lowercase alphabetic filename with ".yaml" suffix
pub fn generate_random_filename() -> String {
    format!(
        "{}.yaml",
        super::superagent::random_name(&mut js_sys::Math::random)
    )
}

/// Generates a unique random filename by checking against existing contracts
pub fn generate_unique_random_filename(
    existing_contracts: &[Contract],
    max_attempts: usize,
) -> String {
    use js_sys::Date;
    use std::collections::HashSet;

    let existing_filenames: HashSet<&str> = existing_contracts
        .iter()
        .map(|c| c.filename.as_str())
        .filter(|f| !f.trim().is_empty())
        .collect();

    for _ in 0..max_attempts {
        let filename = generate_random_filename();
        if !existing_filenames.contains(filename.as_str()) {
            return filename;
        }
    }

    // If we've exhausted attempts, append a timestamp to make it unique
    let base_name = &generate_random_filename()[..8]; // Remove .yaml
    let timestamp = Date::now() as u64;
    // Convert to base36-like string (using simple hex for simplicity)
    let timestamp_suffix = format!("{:x}", timestamp % 0xFFFF);
    format!(
        "{}{}.yaml",
        base_name,
        &timestamp_suffix[timestamp_suffix.len().saturating_sub(4)..]
    )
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
    fn test_validate_filename_valid() {
        assert!(validate_filename("test.yaml").is_none());
        assert!(validate_filename("mycontract.yaml").is_none());
        assert!(validate_filename("path/to/file.yaml").is_none());
        assert!(validate_filename("abc123.yaml").is_none());
    }

    #[test]
    fn test_validate_filename_invalid() {
        assert!(validate_filename("").is_some());
        assert!(validate_filename("   ").is_some());
        assert!(validate_filename("/test.yaml").is_some());
        assert!(validate_filename("test.yml").is_some());
        assert!(validate_filename("Test.yaml").is_some()); // uppercase
        assert!(validate_filename("test-file.yaml").is_some()); // hyphen
        assert!(validate_filename(".yaml").is_some()); // no name
    }

    #[test]
    fn test_validate_filename_rejects_dot_paths() {
        assert!(validate_filename(".hidden.yaml").is_some());
        assert!(validate_filename(".config/test.yaml").is_some());
        assert!(validate_filename("dir/.hidden.yaml").is_some());
        assert!(validate_filename("a/.b/c.yaml").is_some());
    }

    const BOGUS: &str = "kind: Agent\nname: a\nprovides:\n  - name: http\n    bogus: 1\n";

    #[test]
    fn a_located_problem_names_its_line_and_column() {
        assert_eq!(
            validate_contract_content(BOGUS),
            "Line 5, column 5: provides[0]: unknown field `bogus`, \
             expected one of `name`, `comment`, `forSome`, `conditions`"
        );
    }

    #[test]
    fn the_line_comes_before_the_column() {
        let text = "kind: Agent\nname: db\n---\nkind: Agent\nname: web\nprovides:\n  - name: http\n    bogus: 1\n";
        assert!(
            validate_contract_content(text).starts_with("Line 8, column 5: provides[0]: "),
            "{}",
            validate_contract_content(text)
        );
    }

    #[test]
    fn a_reading_problem_is_written_without_the_check_items_problems() {
        // The first document has a check_items problem, the second is not an
        // item: only the second is written.
        let text =
            "kind: Agent\nname: a\nprovides:\n  - name: \"{{x\"\n---\nkind: Component\nname: c\n";
        let sentence = validate_contract_content(text);
        assert!(
            sentence.starts_with("Line 6, column 7: kind: unknown variant"),
            "{}",
            sentence
        );
        assert_eq!(sentence.lines().count(), 1, "{}", sentence);
        assert!(!contract_error_detail(text).contains("{{x"));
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
        let expected = "Agent/a provides[0]: `{{x`: `{{` with no closing `}}`\n\
                        Agent/a provides[1]: `{{y`: `{{` with no closing `}}`";
        assert_eq!(validate_contract_content(text), expected);
        assert_eq!(contract_error_detail(text), expected);
    }

    #[test]
    fn text_with_no_items_is_valid() {
        for text in [
            "",
            "  \n",
            "# a comment\n",
            "---\n",
            "kind: Agent\nname: a\n---\n",
            "~\n",
        ] {
            assert_eq!(validate_contract_content(text), "", "{:?}", text);
            assert_eq!(contract_error_detail(text), "", "{:?}", text);
        }
    }

    #[test]
    fn the_detail_carries_the_pointer_and_the_sentence_does_not() {
        let sentence = validate_contract_content(BOGUS);
        assert_eq!(sentence.lines().count(), 1, "{}", sentence);
        assert_eq!(
            contract_error_detail(BOGUS),
            format!("{}\n  |\n5 |     bogus: 1\n  |     ^", sentence)
        );
    }

    #[test]
    fn only_the_first_reading_problem_is_written() {
        let text = "name: a\n---\nkind: Agent\nname: b\n---\n- c\n";
        assert_eq!(
            validate_contract_content(text),
            "Line 1, column 1: missing field `kind`"
        );
        assert_eq!(contract_error_detail(text).lines().count(), 4);
    }
}
