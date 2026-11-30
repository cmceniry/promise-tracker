//! Reading a contract: text in, items and located problems out.
//!
//! This is the one reader of contract text (`docs/design/contract-reading.md`
//! decisions 1 and 2). Reading a file stays with the caller; nothing here
//! touches the filesystem.
//!
//! - A document with nothing in it (empty, blank, comments only, `null`, `~`)
//!   is skipped. It gives no item and no problem, but still counts in
//!   document numbers.
//! - A document that has content but is not an [`Item`] gives a
//!   [`ProblemKind::NotAnItem`] problem, and reading goes on.
//! - A YAML syntax error gives a [`ProblemKind::Syntax`] problem and ends the
//!   reading.
//! - [`check_items`] runs once on the items that read. Its problems are
//!   [`ProblemKind::Semantic`] and follow the reading problems.
//!
//! # The serde_yaml trap
//!
//! After a syntax error, serde_yaml's document iterator never ends: it yields
//! a document holding that same error forever. (After an alias to an anchor
//! that does not exist it goes on mid document instead, which is no better.) This module is the one place
//! that knows it. The text is therefore gone over more than once. The first
//! pass asks each document only whether it parses, ignoring its content
//! ([`IgnoredAny`] fails on a document exactly when it holds a syntax error:
//! it follows no alias and has no depth limit, so nothing else can make it
//! fail), and stops at the first one that does not. The later passes look at
//! the documents up to that point, and no further. One tells the empty
//! documents, by reading each as a [`serde_yaml::Value`]: `Null` is empty. An
//! `Item` that fails cannot say whether it found anything, and asking `Item`
//! through an `Option` would let serde_yaml's null check, not `Item`, word
//! some of the errors. The last reads the items.
//!
//! The document holding a syntax error is read as an `Item` too, and its
//! problem is what that gives, so the message is the one the readers gave
//! before. It is not always the scanner's: for `name: [x` with nothing after,
//! `Item` stops at the type of `name` first.
//!
//! Each document is read on its own (serde_yaml loads it whole before handing
//! it out), so an `Item` that fails part way through one leaves the next
//! untouched. `Item` is deserialized straight from the document, never through
//! an intermediate value, so its errors keep their line and column (see
//! `src/components/item.rs`).

use crate::components::Item;
use crate::validate::check_items;
use serde::de::IgnoredAny;
use serde::Deserialize;

/// What reading a contract found.
#[derive(Debug)]
pub struct Reading {
    /// Every document that read, in order.
    pub items: Vec<Item>,
    /// The reading problems in document order, then the [`check_items`]
    /// problems.
    pub problems: Vec<Problem>,
}

impl Reading {
    /// True when there are no problems at all.
    pub fn is_valid(&self) -> bool {
        self.problems.is_empty()
    }

    /// The problems a caller shows: the first reading problem alone, or, with
    /// none, every semantic problem (decision 2, "What each caller shows").
    pub fn reported(&self) -> Vec<&Problem> {
        match self
            .problems
            .iter()
            .find(|p| p.kind != ProblemKind::Semantic)
        {
            Some(first) => vec![first],
            None => self
                .problems
                .iter()
                .filter(|p| p.kind == ProblemKind::Semantic)
                .collect(),
        }
    }
}

/// What kind of problem a [`Problem`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProblemKind {
    /// The text is not YAML. Reading ends here.
    Syntax,
    /// The document is YAML, but not an Agent, SuperAgent or Instance.
    NotAnItem,
    /// The document read, and [`check_items`] found something wrong in it.
    Semantic,
}

/// One problem in a contract, with where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub kind: ProblemKind,
    /// The document it is in, counted from 1 over every document in the text,
    /// empty ones included.
    pub document: usize,
    /// The line, from 1, where serde_yaml gives one. Never for `Semantic`.
    pub line: Option<usize>,
    /// The column, from 1, where serde_yaml gives one. Never for `Semantic`.
    pub column: Option<usize>,
    /// The problem without serde_yaml's " at line N column M".
    pub message: String,
    /// The problem exactly as serde_yaml or [`check_items`] wrote it.
    pub detail: String,
    /// A three line pointer at the offending line and column, when the line
    /// is known and in the text.
    pub snippet: Option<String>,
}

impl Problem {
    fn yaml(kind: ProblemKind, document: usize, error: serde_yaml::Error, text: &str) -> Problem {
        let location = error.location();
        let detail = error.to_string();
        Problem {
            kind,
            document,
            line: location.as_ref().map(|l| l.line()),
            column: location.as_ref().map(|l| l.column()),
            message: strip_location(&detail),
            snippet: location.and_then(|l| render_snippet(text, l.line(), l.column())),
            detail,
        }
    }
}

/// Read every document of `text`.
pub fn read(text: &str) -> Reading {
    // Blank text is an empty contract. libyaml does not take a tab for
    // blank, so text of tabs alone would otherwise read as a syntax error.
    // Only the blanks YAML has count: other white space (a no-break space,
    // a form feed) is content, and is left for YAML to judge.
    if text.chars().all(|c| matches!(c, ' ' | '\t' | '\r' | '\n')) {
        return Reading {
            items: vec![],
            problems: vec![],
        };
    }

    // Pass 1: how many documents to look at, and whether the last of them
    // holds a syntax error. Stopping at the first error is what ends the
    // otherwise endless iteration after one.
    let mut count = 0;
    let mut broken = false;
    for document in serde_yaml::Deserializer::from_str(text) {
        count += 1;
        if IgnoredAny::deserialize(document).is_err() {
            broken = true;
            break;
        }
    }

    // Which of those documents have nothing in them. The broken one is never
    // asked: its reading below is the problem whatever it holds.
    let empty: Vec<bool> = serde_yaml::Deserializer::from_str(text)
        .take(count)
        .enumerate()
        .map(|(i, document)| {
            !(broken && i + 1 == count)
                && matches!(
                    serde_yaml::Value::deserialize(document),
                    Ok(serde_yaml::Value::Null)
                )
        })
        .collect();

    // Read the documents that have something in them.
    let mut items = vec![];
    let mut documents = vec![];
    let mut problems = vec![];
    for (i, document) in serde_yaml::Deserializer::from_str(text)
        .take(count)
        .enumerate()
    {
        let number = i + 1;
        if empty[i] {
            continue;
        }
        match Item::deserialize(document) {
            Ok(item) => {
                items.push(item);
                documents.push(number);
            }
            Err(e) => {
                let kind = if broken && number == count {
                    ProblemKind::Syntax
                } else {
                    ProblemKind::NotAnItem
                };
                problems.push(Problem::yaml(kind, number, e, text));
            }
        }
    }

    // `check_items` judges each item on its own, so asking it one item at a
    // time gives the same problems in the same order as one call, and ties
    // each problem to its item's document.
    for (item, number) in items.iter().zip(&documents) {
        for e in check_items(std::slice::from_ref(item)) {
            let text = e.to_string();
            problems.push(Problem {
                kind: ProblemKind::Semantic,
                document: *number,
                line: None,
                column: None,
                message: text.clone(),
                detail: text,
                snippet: None,
            });
        }
    }

    Reading { items, problems }
}

/// serde_yaml writes " at line N column M" into its messages, at the end for
/// deserialization errors and mid sentence for scanner errors. The location is
/// carried separately, so drop the duplicate. (A copy of the CLI's, until the
/// CLI formats what this module returns.)
fn strip_location(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    while let Some(start) = rest.find(" at line ") {
        match position_len(&rest[start..]) {
            Some(len) => {
                out.push_str(&rest[..start]);
                rest = &rest[start + len..];
            }
            None => {
                let keep = start + " at line ".len();
                out.push_str(&rest[..keep]);
                rest = &rest[keep..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The length of a leading " at line N column M", if that is what starts here.
fn position_len(s: &str) -> Option<usize> {
    let mut len = " at line ".len();
    let line = s[len..].chars().take_while(|c| c.is_ascii_digit()).count();
    if line == 0 {
        return None;
    }
    len += line;
    if !s[len..].starts_with(" column ") {
        return None;
    }
    len += " column ".len();
    let column = s[len..].chars().take_while(|c| c.is_ascii_digit()).count();
    if column == 0 {
        return None;
    }
    Some(len + column)
}

/// A rustc style pointer at the offending line:
///
/// ```text
///   |
/// 5 |     bogus: 1
///   |     ^
/// ```
fn render_snippet(contents: &str, line: usize, column: usize) -> Option<String> {
    let text = contents.lines().nth(line.checked_sub(1)?)?;
    let number = line.to_string();
    let gutter = " ".repeat(number.len());
    // Columns are 1 based and counted in characters, and tabs are widened to
    // a single space so the caret keeps lining up with what is printed.
    let printable: String = text
        .chars()
        .map(|c| if c == '\t' { ' ' } else { c })
        .collect();
    let pad = " ".repeat(column.saturating_sub(1).min(printable.chars().count()));
    Some(format!(
        "{} |\n{} | {}\n{} | {}^",
        gutter, number, printable, gutter, pad
    ))
}

/// The items of a contract the crate's tests load. Panics when a document
/// does not read; what `check_items` says is left to the test.
#[cfg(test)]
pub(crate) fn items(text: &str) -> Vec<Item> {
    let reading = read(text);
    if let Some(p) = reading
        .problems
        .iter()
        .find(|p| p.kind != ProblemKind::Semantic)
    {
        panic!("test contract should read: {}", p.detail);
    }
    reading.items
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate::check_items;
    use ProblemKind::{NotAnItem, Semantic, Syntax};

    /// What a row expects of a problem: kind, document, line, column, message.
    type Expected = (
        ProblemKind,
        usize,
        Option<usize>,
        Option<usize>,
        &'static str,
    );

    struct Row {
        name: &'static str,
        text: &'static str,
        items: &'static [&'static str],
        problems: Vec<Expected>,
    }

    fn table() -> Vec<Row> {
        vec![
            Row {
                name: "valid, one document",
                text: "kind: Agent\nname: a\n",
                items: &["Agent/a"],
                problems: vec![],
            },
            Row {
                name: "valid, several documents",
                text: "kind: Agent\nname: a\n---\nkind: SuperAgent\nname: s\nagents: [a]\n---\nkind: Agent\nname: b\n",
                items: &["Agent/a", "SuperAgent/s", "Agent/b"],
                problems: vec![],
            },
            Row {
                name: "empty",
                text: "",
                items: &[],
                problems: vec![],
            },
            Row {
                name: "blank",
                text: "  \n\n   \n",
                items: &[],
                problems: vec![],
            },
            Row {
                name: "blank, with a tab",
                text: "  \n\t\n",
                items: &[],
                problems: vec![],
            },
            Row {
                name: "comments only",
                text: "# one\n# two\n",
                items: &[],
                problems: vec![],
            },
            Row {
                name: "a bare ---",
                text: "---\n",
                items: &[],
                problems: vec![],
            },
            Row {
                name: "a trailing ---",
                text: "kind: Agent\nname: a\n---\n",
                items: &["Agent/a"],
                problems: vec![],
            },
            Row {
                name: "an empty document between two items",
                text: "kind: Agent\nname: a\n---\n---\nkind: Agent\nname: b\n",
                items: &["Agent/a", "Agent/b"],
                problems: vec![],
            },
            Row {
                name: "a null document",
                text: "null\n",
                items: &[],
                problems: vec![],
            },
            Row {
                name: "a ~ document beside an item",
                text: "~\n---\nkind: Agent\nname: a\n",
                items: &["Agent/a"],
                problems: vec![],
            },
            Row {
                name: "a syntax error in the first document",
                text: "kind: Agent\nname: \"x\n---\nkind: Agent\nname: b\n",
                items: &[],
                problems: vec![(
                    Syntax,
                    1,
                    Some(3),
                    Some(1),
                    "found unexpected document indicator, while scanning a quoted scalar",
                )],
            },
            Row {
                name: "a syntax error in a middle document",
                text: "kind: Agent\nname: a\n---\nkind: Agent\nname: \"x\n---\nkind: Agent\nname: c\n",
                items: &["Agent/a"],
                problems: vec![(
                    Syntax,
                    2,
                    Some(6),
                    Some(1),
                    "found unexpected document indicator, while scanning a quoted scalar",
                )],
            },
            Row {
                name: "a syntax error in the last document",
                text: "kind: Agent\nname: a\n---\nkind: Agent\nname: \"x\n",
                items: &["Agent/a"],
                problems: vec![(
                    Syntax,
                    2,
                    Some(6),
                    Some(1),
                    "found unexpected end of stream, while scanning a quoted scalar",
                )],
            },
            Row {
                name: "a syntax error read as Item reads it",
                text: "kind: Agent\nname: [x\n",
                items: &[],
                problems: vec![(
                    Syntax,
                    1,
                    Some(2),
                    Some(7),
                    "name: invalid type: sequence, expected a string",
                )],
            },
            Row {
                name: "a plain string",
                text: "just a string\n",
                items: &[],
                problems: vec![(
                    NotAnItem,
                    1,
                    Some(1),
                    Some(1),
                    "invalid type: string \"just a string\", expected an Agent, SuperAgent or Instance mapping with a `kind` field",
                )],
            },
            Row {
                name: "a list",
                text: "- a\n- b\n",
                items: &[],
                problems: vec![(
                    NotAnItem,
                    1,
                    Some(1),
                    Some(1),
                    "invalid type: sequence, expected an Agent, SuperAgent or Instance mapping with a `kind` field",
                )],
            },
            Row {
                name: "white space YAML does not have is content",
                text: "\u{a0}\n",
                items: &[],
                problems: vec![(
                    NotAnItem,
                    1,
                    Some(1),
                    Some(1),
                    "invalid type: string \"\\u{a0}\", expected an Agent, SuperAgent or Instance mapping with a `kind` field",
                )],
            },
            Row {
                name: "an empty mapping is not an empty document",
                text: "{}\n",
                items: &[],
                problems: vec![(NotAnItem, 1, Some(1), Some(1), "missing field `kind`")],
            },
            Row {
                name: "a mapping with no kind",
                text: "name: a\n",
                items: &[],
                problems: vec![(NotAnItem, 1, Some(1), Some(1), "missing field `kind`")],
            },
            Row {
                name: "an unknown kind",
                text: "kind: Component\nname: a\n",
                items: &[],
                problems: vec![(
                    NotAnItem,
                    1,
                    Some(1),
                    Some(7),
                    "kind: unknown variant `Component`, expected one of `Agent`, `SuperAgent`, `Instance`",
                )],
            },
            Row {
                name: "an unknown field",
                text: "kind: Agent\nname: a\nbogus: 1\n",
                items: &[],
                problems: vec![(
                    NotAnItem,
                    1,
                    Some(3),
                    Some(1),
                    "unknown field `bogus`, expected one of `name`, `comment`, `provides`, `wants`, `globalConditions`",
                )],
            },
            Row {
                name: "a wrong type",
                text: "kind: Agent\nname: [x]\n",
                items: &[],
                problems: vec![(
                    NotAnItem,
                    1,
                    Some(2),
                    Some(7),
                    "name: invalid type: sequence, expected a string",
                )],
            },
            Row {
                name: "a bad document, then a good one",
                text: "name: a\n---\nkind: Agent\nname: b\n",
                items: &["Agent/b"],
                problems: vec![(NotAnItem, 1, Some(1), Some(1), "missing field `kind`")],
            },
            Row {
                name: "two bad documents with a good one between",
                text: "- a\n---\nkind: Agent\nname: b\n---\nkind: Agent\nname: c\nbogus: 1\n",
                items: &["Agent/b"],
                problems: vec![
                    (
                        NotAnItem,
                        1,
                        Some(1),
                        Some(1),
                        "invalid type: sequence, expected an Agent, SuperAgent or Instance mapping with a `kind` field",
                    ),
                    (
                        NotAnItem,
                        3,
                        Some(8),
                        Some(1),
                        "unknown field `bogus`, expected one of `name`, `comment`, `provides`, `wants`, `globalConditions`",
                    ),
                ],
            },
            Row {
                name: "a check_items problem",
                text: "kind: Agent\nname: a\nprovides:\n  - name: \"{{x\"\n",
                items: &["Agent/a"],
                problems: vec![(
                    Semantic,
                    1,
                    None,
                    None,
                    "Agent/a provides[0]: `{{x`: `{{` with no closing `}}`",
                )],
            },
            Row {
                name: "a check_items problem beside a reading problem",
                text: "kind: Agent\nname: a\n---\nname: b\n---\nkind: Agent\nname: c\nprovides:\n  - name: \"{{x\"\n",
                items: &["Agent/a", "Agent/c"],
                problems: vec![
                    (NotAnItem, 2, Some(4), Some(1), "missing field `kind`"),
                    (
                        Semantic,
                        3,
                        None,
                        None,
                        "Agent/c provides[0]: `{{x`: `{{` with no closing `}}`",
                    ),
                ],
            },
        ]
    }

    fn names(reading: &Reading) -> Vec<String> {
        reading.items.iter().map(|i| i.get_name()).collect()
    }

    fn summary(
        reading: &Reading,
    ) -> Vec<(ProblemKind, usize, Option<usize>, Option<usize>, String)> {
        reading
            .problems
            .iter()
            .map(|p| (p.kind, p.document, p.line, p.column, p.message.clone()))
            .collect()
    }

    #[test]
    fn every_row_of_the_table_reads_as_expected() {
        for row in table() {
            let reading = read(row.text);
            assert_eq!(names(&reading), row.items, "{}: items", row.name);
            let expected: Vec<_> = row
                .problems
                .iter()
                .map(|&(k, d, l, c, m)| (k, d, l, c, m.to_string()))
                .collect();
            assert_eq!(summary(&reading), expected, "{}: problems", row.name);
            assert_eq!(reading.is_valid(), row.problems.is_empty(), "{}", row.name);
            for p in &reading.problems {
                match p.kind {
                    Semantic => {
                        assert_eq!(p.detail, p.message, "{}", row.name);
                        assert_eq!(p.snippet, None, "{}", row.name);
                    }
                    _ => {
                        assert_eq!(strip_location(&p.detail), p.message, "{}", row.name);
                        assert_eq!(
                            p.snippet,
                            render_snippet(row.text, p.line.unwrap(), p.column.unwrap()),
                            "{}",
                            row.name
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn reading_ends_at_a_syntax_error() {
        let text = "kind: Agent\nname: a\n---\nkind: Agent\nname: b\n---\n[\n---\nkind: Agent\nname: d\n---\nname: e\n";
        let reading = read(text);
        assert_eq!(names(&reading), vec!["Agent/a", "Agent/b"]);
        assert_eq!(reading.problems.len(), 1, "{:?}", reading.problems);
        assert_eq!(reading.problems[0].kind, Syntax);
        assert_eq!(reading.problems[0].document, 3);
    }

    #[test]
    fn a_document_after_a_failed_one_reads_in_full() {
        // Item gives up on the first document part way through its mapping;
        // the next document is read from its own start all the same.
        let reading = read(
            "kind: Agent\nname: [x]\nprovides:\n  - name: p\n---\nkind: Agent\nname: b\nprovides:\n  - name: q\n",
        );
        assert_eq!(names(&reading), vec!["Agent/b"]);
        match &reading.items[0] {
            Item::Agent(agent) => {
                let provides: Vec<&String> =
                    agent.provides().iter().map(|b| b.get_name()).collect();
                assert_eq!(provides, vec!["q"]);
            }
            other => panic!("expected an Agent, got {:?}", other),
        }
    }

    #[test]
    fn document_numbers_count_empty_documents() {
        let reading = read("kind: Agent\nname: a\n---\n---\n# nothing\n---\nbogus\n");
        assert_eq!(names(&reading), vec!["Agent/a"]);
        assert_eq!(reading.problems.len(), 1);
        assert_eq!(reading.problems[0].document, 4);
        assert_eq!(reading.problems[0].line, Some(7));

        let reading = read("---\n---\nkind: Agent\nname: a\nprovides:\n  - name: \"{{x\"\n");
        assert_eq!(reading.problems.len(), 1);
        assert_eq!(reading.problems[0].kind, Semantic);
        assert_eq!(reading.problems[0].document, 2);
    }

    #[test]
    fn reported_is_the_first_reading_problem_alone() {
        let reading =
            read("kind: Agent\nname: a\nprovides:\n  - name: \"{{x\"\n---\nname: b\n---\n- c\n");
        assert_eq!(reading.problems.len(), 3);
        let reported = reading.reported();
        assert_eq!(reported.len(), 1);
        assert_eq!(reported[0].kind, NotAnItem);
        assert_eq!(reported[0].document, 2);
    }

    #[test]
    fn reported_is_every_semantic_problem_without_a_reading_problem() {
        let reading = read(
            "kind: Agent\nname: a\nprovides:\n  - name: \"{{x\"\n  - name: \"{{y\"\n---\nkind: Agent\nname: b\nwants:\n  - name: \"{{z\"\n",
        );
        let reported = reading.reported();
        assert_eq!(reported.len(), 3, "{:?}", reported);
        assert!(reported.iter().all(|p| p.kind == Semantic));
        assert_eq!(
            reported.iter().map(|p| p.document).collect::<Vec<_>>(),
            vec![1, 1, 2]
        );
        assert!(!reading.is_valid());
    }

    #[test]
    fn reported_is_empty_when_valid() {
        let reading = read("kind: Agent\nname: a\n");
        assert!(reading.is_valid());
        assert!(reading.reported().is_empty());
        assert!(read("").is_valid());
    }

    #[test]
    fn semantic_problems_match_one_check_over_every_item() {
        // Two items share a name; each problem still goes to its own document.
        let text = "kind: Agent\nname: a\nprovides:\n  - name: \"{{x\"\n---\nkind: Agent\nname: b\n---\n\
                    kind: Agent\nname: a\nwants:\n  - name: \"{{y\"\n---\nkind: Instance\nname: i\nbase: a\n\
                    bindings:\n  v: \"{{w}}\"\nprovides:\n  - name: \"{{q\"\n";
        let reading = read(text);
        assert!(reading.problems.iter().all(|p| p.kind == Semantic));
        let one_call: Vec<String> = check_items(&reading.items)
            .iter()
            .map(|e| e.to_string())
            .collect();
        let details: Vec<String> = reading.problems.iter().map(|p| p.detail.clone()).collect();
        assert_eq!(details, one_call);
        assert!(one_call.len() >= 3, "{:?}", one_call);
        let documents: Vec<usize> = reading.problems.iter().map(|p| p.document).collect();
        let mut expected = vec![1, 3];
        expected.resize(one_call.len(), 4);
        assert_eq!(documents, expected);
    }

    /// What the CLI's reader builds from the first `Item::deserialize` error
    /// today (`AddError::yaml` in `cli/src/lib.rs`), and the number of the
    /// document it came from.
    fn the_old_way(
        text: &str,
    ) -> Option<(usize, Option<usize>, Option<usize>, String, Option<String>)> {
        for (i, document) in serde_yaml::Deserializer::from_str(text).enumerate() {
            if let Err(e) = Item::deserialize(document) {
                let location = e.location();
                return Some((
                    i + 1,
                    location.as_ref().map(|l| l.line()),
                    location.as_ref().map(|l| l.column()),
                    strip_location(&e.to_string()),
                    location.and_then(|l| render_snippet(text, l.line(), l.column())),
                ));
            }
        }
        None
    }

    #[test]
    fn the_first_reported_problem_is_what_the_cli_reports_today() {
        let mut compared = 0;
        for row in table() {
            let reading = read(row.text);
            let Some((number, line, column, message, snippet)) = the_old_way(row.text) else {
                assert!(
                    reading.problems.iter().all(|p| p.kind == Semantic),
                    "{}",
                    row.name
                );
                continue;
            };
            let document = serde_yaml::Deserializer::from_str(row.text)
                .nth(number - 1)
                .unwrap();
            if matches!(
                serde_yaml::Value::deserialize(document),
                Ok(serde_yaml::Value::Null)
            ) {
                // An empty document is skipped now (decision 1).
                continue;
            }
            if row
                .text
                .chars()
                .all(|c| matches!(c, ' ' | '\t' | '\r' | '\n'))
            {
                // So is blank text libyaml would not read (decision 1).
                continue;
            }
            let first = reading.reported()[0];
            assert_ne!(first.kind, Semantic, "{}", row.name);
            assert_eq!(
                (first.line, first.column, &first.message, &first.snippet),
                (line, column, &message, &snippet),
                "{}",
                row.name
            );
            compared += 1;
        }
        assert!(compared >= 10, "only {} rows compared", compared);
    }

    const BOGUS: &str = "kind: Agent\nname: a\nprovides:\n  - name: http\n    bogus: 1\n";

    #[test]
    fn reports_file_line_and_column() {
        let reading = read(BOGUS);
        let p = reading.reported()[0];
        assert_eq!((p.document, p.line, p.column), (1, Some(5), Some(5)));
        assert_eq!(
            p.message,
            "provides[0]: unknown field `bogus`, \
             expected one of `name`, `comment`, `forSome`, `conditions`"
        );
    }

    #[test]
    fn points_at_the_offending_column() {
        let reading = read(BOGUS);
        let snippet = reading.reported()[0].snippet.clone().unwrap();
        assert_eq!(
            snippet.lines().collect::<Vec<&str>>(),
            vec!["  |", "5 |     bogus: 1", "  |     ^"]
        );
    }

    #[test]
    fn keeps_a_single_copy_of_the_location() {
        let reading = read("kind: Agent\nname:\n  - a\n");
        let p = reading.reported()[0];
        assert_eq!(p.message.matches("line").count(), 0, "{}", p.message);
        assert_eq!((p.line, p.column), (Some(3), Some(3)));
        assert!(p.detail.contains(" at line 3 column 3"), "{}", p.detail);
    }

    #[test]
    fn drops_the_location_from_scanner_messages() {
        assert_eq!(
            strip_location("did not find expected ',' at line 4 column 1, while parsing"),
            "did not find expected ',', while parsing"
        );
        assert_eq!(
            strip_location("invalid type: sequence at line 6 column 3"),
            "invalid type: sequence"
        );
    }

    #[test]
    fn keeps_prose_that_only_looks_like_a_location() {
        let message = "unknown field `at line width`, expected one of `name`";
        assert_eq!(strip_location(message), message);
    }

    #[test]
    fn keeps_a_line_with_no_column_after_it() {
        let message = "stopped at line 4 column , which is odd";
        assert_eq!(strip_location(message), message);
    }

    #[test]
    fn snippet_widens_a_tab_to_one_space() {
        assert_eq!(
            render_snippet("a:\tb\n", 1, 4).unwrap(),
            "  |\n1 | a: b\n  |    ^"
        );
    }

    #[test]
    fn snippet_caret_counts_characters_not_bytes() {
        let snippet = render_snippet("n\u{e9}\u{e9}\n", 1, 40).unwrap();
        assert_eq!(snippet.lines().last().unwrap(), "  |    ^");
    }

    #[test]
    fn keeps_a_column_with_no_line_before_it() {
        let message = "stopped at line  column 5, which is odd";
        assert_eq!(strip_location(message), message);
    }

    #[test]
    fn keeps_a_line_number_with_other_text_after_it() {
        let message = "stopped at line 4abcdefgh5, which is odd";
        assert_eq!(strip_location(message), message);
    }

    #[test]
    fn blank_is_spaces_tabs_and_line_ends_only() {
        assert!(read("\t\r\n").is_valid());
        // A tab beside other white space is left to YAML, which refuses it.
        assert_eq!(read("\t\u{a0}\n").problems[0].kind, Syntax);
        assert_eq!(read("\u{feff}\t\n").problems[0].kind, Syntax);
    }

    /// A repeated key is YAML that reads, though not as a value. It is not
    /// a syntax error, so the next document is still read, and it is not
    /// an empty document either.
    #[test]
    fn a_document_only_a_value_cannot_hold_is_not_an_item() {
        let reading = read("a: 1\na: 2\n---\nkind: Agent\nname: c\n");
        assert_eq!(
            reading.items.iter().map(Item::get_name).collect::<Vec<_>>(),
            vec!["Agent/c"]
        );
        assert_eq!(
            reading
                .problems
                .iter()
                .map(|p| (p.kind, p.document))
                .collect::<Vec<_>>(),
            vec![(NotAnItem, 1)]
        );
    }

    #[test]
    fn snippet_is_skipped_when_the_line_is_past_the_end() {
        assert_eq!(render_snippet("kind: Agent\n", 4, 1), None);
    }

    #[test]
    fn snippet_caret_stops_at_the_end_of_the_line() {
        let snippet = render_snippet("kind: Agent\n", 1, 40).unwrap();
        assert_eq!(
            snippet.lines().last().unwrap(),
            format!("  | {}^", " ".repeat("kind: Agent".len()))
        );
    }
}
