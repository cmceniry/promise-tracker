use super::descent::MAX_GOAL_LEN;
use crate::components::{Bindings, Pattern, Segment};
use std::cmp::Ordering;
use std::collections::BTreeSet;

/// How much of the start of a condition too long to read is kept to show
/// it by, in bytes.
const SHOWN: usize = 64;

/// A condition with values filled in, made only by [`Condition::fill`].
///
/// One too long to read ([`MAX_GOAL_LEN`]) is never built. Its pattern is a
/// short name to show it by, and its length and variables are those it would
/// have had, so the guard refuses it as it would have refused the whole
/// text.
#[derive(Debug, Clone)]
pub(super) struct Condition {
    pattern: Pattern,
    /// The pattern is only a short name.
    short: bool,
    len: usize,
    vars: BTreeSet<String>,
}

impl Condition {
    /// `written` with `values` filled in.
    ///
    /// Its literal text and the values are measured first. Over the limit by
    /// those alone, no value for the variables still open can bring it back
    /// under, and only the short name is made: its start, then
    /// `… (N bytes)`. One that only its open variables bring over the limit
    /// is built, and left to the guard.
    pub(super) fn fill(written: &Pattern, values: &Bindings) -> Condition {
        let (certain, open) = measure(written, values);
        let short = is_too_long(written, values);
        let (pattern, len) = if short {
            let len = certain + open;
            (short_name(written, values, len), len)
        } else {
            let pattern = written.substitute(values);
            let len = pattern.canonical_len();
            (pattern, len)
        };
        let vars = written.vars().into_iter();
        Condition {
            pattern,
            short,
            len,
            vars: vars
                .filter(|v| !values.contains_key(*v))
                .map(str::to_string)
                .collect(),
        }
    }

    /// The condition as filled in, or the short name of one too long.
    pub(super) fn pattern(&self) -> &Pattern {
        &self.pattern
    }

    /// The text it is shown by. A short name does not identify it: another
    /// too long may have the same, and so may a behavior really so named.
    pub(super) fn text(&self) -> &str {
        self.pattern.source()
    }

    /// Is its text only a short name?
    pub(super) fn is_short(&self) -> bool {
        self.short
    }

    /// The length the guard measures: of the whole text, whatever of it was
    /// built.
    pub(super) fn len(&self) -> usize {
        self.len
    }

    /// The variables it still holds, in name order.
    pub(super) fn vars(&self) -> &BTreeSet<String> {
        &self.vars
    }

    pub(super) fn is_ground(&self) -> bool {
        self.vars.is_empty()
    }
}

/// The length of `written` with `values` filled in, without building it: its
/// literal text and the values, and apart from those its open variables.
fn measure(written: &Pattern, values: &Bindings) -> (usize, usize) {
    let (mut certain, mut open) = (0, 0);
    for segment in written.segments() {
        match segment {
            Segment::Literal(l) => certain += l.len(),
            Segment::Var(v) => match values.get(v) {
                Some(value) => certain += value.len(),
                None => open += v.len() + "{{}}".len(),
            },
        }
    }
    (certain, open)
}

/// Is `written` with `values` filled in too long to read, whatever its open
/// variables take? Resolution never builds such a condition
/// ([`Condition::fill`]).
pub(crate) fn is_too_long(written: &Pattern, values: &Bindings) -> bool {
    measure(written, values).0 > MAX_GOAL_LEN
}

/// The start of `written` with `values` filled in, and the length `len` of
/// the whole, which is not built. What was filled in is marked as far as it
/// is shown.
fn short_name(written: &Pattern, values: &Bindings, len: usize) -> Pattern {
    // A value cut a little past what is shown leaves the start as it was.
    let starts: Bindings = values
        .iter()
        .map(|(variable, value)| (variable.clone(), cut(value, SHOWN + 4).to_string()))
        .collect();
    let filled = written.substitute(&starts);
    let shown = cut(filled.source(), SHOWN);
    let bound: Vec<(usize, usize)> = filled
        .bound()
        .iter()
        .filter(|(start, _)| *start < shown.len())
        .map(|(start, end)| (*start, (*end).min(shown.len())))
        .collect();
    Pattern::parse_lossy(&shortened(filled.source(), len)).with_bound(&bound)
}

/// How a text of `len` bytes too long to read is shown, given at least as
/// much of its `start` as is shown.
pub(crate) fn shortened(start: &str, len: usize) -> String {
    format!("{}… ({} bytes)", cut(start, SHOWN), len)
}

/// The start of `text`, at most `at` bytes, ending between two characters.
fn cut(text: &str, at: usize) -> &str {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    &text[..at]
}

/// `written` with what `goal` and then `values` give its variables, piece by
/// piece, and every variable still open as `{{}}`, whatever it is called:
/// for ordering readings without regard to variable names, and without
/// building their text.
pub(super) fn pieces<'a>(
    written: &'a Pattern,
    goal: &'a Bindings,
    values: &'a Bindings,
) -> impl Iterator<Item = &'a str> {
    written.segments().iter().map(move |segment| match segment {
        Segment::Literal(l) => l.as_str(),
        Segment::Var(v) => goal
            .get(v)
            .or_else(|| values.get(v))
            .map_or("{{}}", String::as_str),
    })
}

/// Does what [`compare`] looks at of `written`, with what `goal` gives, hold
/// a variable still open? If not, it is the same in every reading.
pub(super) fn varies(written: &Pattern, goal: &Bindings) -> bool {
    let mut at = 0;
    for segment in written.segments() {
        at += match segment {
            Segment::Literal(l) => l.len(),
            Segment::Var(v) => match goal.get(v) {
                Some(value) => value.len(),
                None => return true,
            },
        };
        if at > MAX_GOAL_LEN {
            return false;
        }
    }
    false
}

/// The order of two texts given in pieces, as if each were joined. Only as
/// much is compared as tells a text that can be read from any other: two too
/// long to read that are the same that far are equal.
pub(super) fn compare<'a>(
    a: impl Iterator<Item = &'a str>,
    b: impl Iterator<Item = &'a str>,
) -> Ordering {
    let mut a = a.map(str::as_bytes).filter(|piece| !piece.is_empty());
    let mut b = b.map(str::as_bytes).filter(|piece| !piece.is_empty());
    let (mut x, mut y): (&[u8], &[u8]) = (&[], &[]);
    let mut left = MAX_GOAL_LEN + 1;
    while left > 0 {
        if x.is_empty() {
            x = a.next().unwrap_or_default();
        }
        if y.is_empty() {
            y = b.next().unwrap_or_default();
        }
        let both = x.len().min(y.len()).min(left);
        if both == 0 {
            return x.len().cmp(&y.len());
        }
        let order = x[..both].cmp(&y[..both]);
        if order.is_ne() {
            return order;
        }
        (x, y, left) = (&x[both..], &y[both..], left - both);
    }
    Ordering::Equal
}

/// The text [`compare`] looks at, joined.
pub(super) fn compared<'a>(pieces: impl Iterator<Item = &'a str>) -> Vec<u8> {
    let mut out: Vec<u8> = vec![];
    for piece in pieces {
        let left = MAX_GOAL_LEN + 1 - out.len();
        out.extend_from_slice(&piece.as_bytes()[..piece.len().min(left)]);
        if out.len() > MAX_GOAL_LEN {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{compare, compared, pieces, varies, Condition, SHOWN};
    use crate::components::{Bindings, Pattern};
    use crate::resolve::descent::MAX_GOAL_LEN;

    fn values(given: &[(&str, &str)]) -> Bindings {
        given
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn a_condition_too_long_keeps_a_short_name_its_length_and_its_variables() {
        let written = Pattern::parse_lossy("{{w}} é{{w}} for {{z}}");
        // `é` is two bytes. Where the cut falls inside one it is left out.
        for first in [0, 1] {
            let long = "x".repeat(first) + &"é".repeat(3000);
            let condition = Condition::fill(&written, &values(&[("w", &long)]));
            let len = 2 * long.len() + " é for {{z}}".len();
            let shown = "x".repeat(first) + &"é".repeat((SHOWN - first) / 2);
            assert_eq!(condition.text(), format!("{}… ({} bytes)", shown, len));
            assert_eq!(condition.pattern().bound(), &[(0, shown.len())]);
            assert_eq!(condition.len(), len);
            assert_eq!(condition.vars().iter().collect::<Vec<_>>(), vec!["z"]);
        }

        // The start is the whole text's, past a short value and a long one.
        let written = Pattern::parse_lossy("{{a}} needs {{w}} for {{z}}");
        let long = "x".repeat(5000);
        let given = values(&[("a", "web"), ("w", &long), ("z", "z1")]);
        let condition = Condition::fill(&written, &given);
        let whole = written.substitute(&given);
        assert_eq!(condition.len(), whole.source().len());
        assert!(condition.is_ground());
        assert_eq!(
            condition.text(),
            format!("{}… ({} bytes)", &whole.source()[..SHOWN], condition.len())
        );
        assert_eq!(condition.pattern().bound(), &[(0, 3), (10, SHOWN)]);
    }

    #[test]
    fn open_variables_do_not_make_a_condition_too_long_to_build() {
        let written = Pattern::parse_lossy("{{w}} {{open}}");
        let at_limit = "x".repeat(MAX_GOAL_LEN - 1);
        let condition = Condition::fill(&written, &values(&[("w", &at_limit)]));
        assert_eq!(condition.text(), format!("{} {{{{open}}}}", at_limit));
        assert_eq!(condition.len(), MAX_GOAL_LEN + "{{_0}}".len());
        // One byte more and no value could make it readable.
        let over = format!("x{}", at_limit);
        let condition = Condition::fill(&written, &values(&[("w", &over)]));
        assert_eq!(condition.len(), MAX_GOAL_LEN + 1 + "{{open}}".len());
        assert!(condition.text().ends_with("… (4105 bytes)"));
    }

    #[test]
    fn texts_in_pieces_are_ordered_as_if_joined() {
        let none = Bindings::new();
        let long = "x".repeat(MAX_GOAL_LEN - 1);
        let texts: Vec<(Pattern, Bindings)> = [
            ("{{a}}b", vec![("a", "a")]),
            ("ab", vec![]),
            ("a{{a}}", vec![]),
            ("a{{b}}", vec![("a", "z")]),
            ("a{{a}}c", vec![("a", "b")]),
            ("a", vec![]),
            ("{{a}} b", vec![("a", "é")]),
            ("{{a}}", vec![("a", "")]),
            ("{{a}}", vec![("a", long.as_str())]),
            ("{{a}}a", vec![("a", long.as_str())]),
            ("{{a}}ab", vec![("a", long.as_str())]),
        ]
        .into_iter()
        .map(|(text, given)| (Pattern::parse_lossy(text), values(&given)))
        .collect();
        for (a, with_a) in &texts {
            for (b, with_b) in &texts {
                let joined = |p, v| pieces(p, v, &none).collect::<String>();
                let expected = joined(a, with_a).cmp(&joined(b, with_b));
                // The values may come from the goal or from the reading.
                let found = compare(pieces(a, with_a, &none), pieces(b, &none, with_b));
                assert_eq!(found, expected, "{} {}", a, b);
                assert_eq!(
                    compared(pieces(a, with_a, &none)).cmp(&compared(pieces(b, with_b, &none))),
                    expected
                );
            }
        }
        // A variable counts when it is in reach of the comparison.
        for (text, reached) in [
            ("{{w}}x{{z}}", true),
            ("{{w}}xx{{z}}", false),
            ("{{w}}", false),
        ] {
            let written = Pattern::parse_lossy(text);
            assert_eq!(
                varies(&written, &values(&[("w", &long)])),
                reached,
                "{}",
                text
            );
        }
        // Past the first byte that makes both too long, they are equal.
        let text = |end: &str| Pattern::parse_lossy(&format!("{}xx{}", long, end));
        let (a, b) = (text("a"), text("b"));
        assert!(compare(pieces(&a, &none, &none), pieces(&b, &none, &none)).is_eq());
        assert_eq!(compared(pieces(&a, &none, &none)).len(), MAX_GOAL_LEN + 1);
    }
}
