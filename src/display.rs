//! The display options: how a simulation is shown, never what it is.
//!
//! One type, [`ViewOptions`], is what the core's entry points take.
//! `docs/design/display.md` has what each switch means and the order they
//! apply in.

use crate::Tracker;
use serde::{Deserialize, Serialize};

/// How every view reads the contract. One value, so the overview, the
/// detailed views and the trace never disagree about what is folded.
///
/// On always means folded, or marked. There is no `Default`: the UI starts
/// with `bundle` on and the CLI with it off, so each names the value it
/// starts from. A field that is absent from serialized options is as
/// [`ViewOptions::PLAIN`] has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default = "plain")]
pub struct ViewOptions {
    /// Agents stand folded into their SuperAgent. Off, the tracker is built
    /// with every member as an agent of its own.
    pub collectives: bool,
    /// Promises between the same two agents, in the same direction, are
    /// shown as one.
    pub bundle: bool,
    /// Promises an agent makes to itself are folded away.
    pub fold_self: bool,
    /// Offers that are not kept are folded away, with everything they rest
    /// on, where another offer already keeps the same behavior. A behavior
    /// nobody keeps still shows every offer. Display only.
    pub fold_alternatives: bool,
    /// Values a variable was replaced with are wrapped in `<>` wherever a
    /// behavior is named. Display only.
    pub mark_bound: bool,
}

/// [`ViewOptions::PLAIN`], for serde, which takes a function.
fn plain() -> ViewOptions {
    ViewOptions::PLAIN
}

impl ViewOptions {
    /// SuperAgents stand folded, as a tracker has them unless told
    /// otherwise, and nothing else is folded or marked.
    pub const PLAIN: ViewOptions = ViewOptions {
        collectives: true,
        bundle: false,
        fold_self: false,
        fold_alternatives: false,
        mark_bound: false,
    };

    /// These options with every switch the walk of a resolution does not
    /// read set as in [`ViewOptions::PLAIN`]. A view memoizes this, so that
    /// the other switches never repeat the walk.
    pub fn for_walk(self) -> ViewOptions {
        ViewOptions {
            fold_alternatives: self.fold_alternatives,
            ..ViewOptions::PLAIN
        }
    }

    /// As [`ViewOptions::for_walk`], for the labels.
    pub fn for_labels(self) -> ViewOptions {
        ViewOptions {
            mark_bound: self.mark_bound,
            ..ViewOptions::PLAIN
        }
    }

    /// As [`ViewOptions::for_walk`], for the lists of [`crate::query`].
    pub fn for_lists(self) -> ViewOptions {
        ViewOptions {
            fold_self: self.fold_self,
            bundle: self.bundle,
            fold_alternatives: self.fold_alternatives,
            ..ViewOptions::PLAIN
        }
    }

    /// What is folded, for an export's subtitle.
    pub fn describe(&self) -> String {
        let mut folded: Vec<&str> = vec![];
        if self.collectives {
            folded.push("SuperAgents folded");
        }
        if self.bundle {
            folded.push("parallel promises bundled");
        }
        if self.fold_self {
            folded.push("self-fulfilling promises folded");
        }
        // Said only when on, like the mark below.
        if self.fold_alternatives {
            folded.push("unneeded alternatives folded");
        }
        let folded = if folded.is_empty() {
            "nothing folded".to_string()
        } else {
            folded.join(", ")
        };
        // Said only when on, so an export without it reads as it always has.
        if self.mark_bound {
            format!("{}, bound values marked", folded)
        } else {
            folded
        }
    }

    /// A want as a view's heading names it: while bound values are marked,
    /// as `agent` wrote it, with what a substitution filled in wrapped in
    /// `<>`; otherwise, or with no tracker to ask, the want itself.
    ///
    /// For titles and labels only. A file name, an option's value and every
    /// lookup keep the plain want.
    pub fn want_label(&self, tracker: Option<&Tracker>, agent: &str, want: &str) -> String {
        match tracker {
            Some(tracker) if self.mark_bound => tracker.marked_want(agent, want),
            _ => want.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::{Agent, Behavior};

    const BUNDLE: ViewOptions = ViewOptions {
        bundle: true,
        ..ViewOptions::PLAIN
    };

    /// Each switch by its field's name, with a way to flip it.
    const SWITCHES: [(&str, fn(&mut ViewOptions)); 5] = [
        ("collectives", |o| o.collectives ^= true),
        ("bundle", |o| o.bundle ^= true),
        ("fold_self", |o| o.fold_self ^= true),
        ("fold_alternatives", |o| o.fold_alternatives ^= true),
        ("mark_bound", |o| o.mark_bound ^= true),
    ];

    /// `PLAIN` with the named switches flipped.
    fn flipped(names: &[&str]) -> ViewOptions {
        let mut options = ViewOptions::PLAIN;
        for (name, flip) in SWITCHES {
            if names.contains(&name) {
                flip(&mut options);
            }
        }
        options
    }

    #[test]
    fn plain_folds_superagents_and_nothing_else() {
        assert_eq!(
            ViewOptions::PLAIN,
            ViewOptions {
                collectives: true,
                bundle: false,
                fold_self: false,
                fold_alternatives: false,
                mark_bound: false,
            }
        );
    }

    #[test]
    fn a_field_that_is_absent_is_as_in_plain() {
        let read = |text: &str| -> ViewOptions { serde_json::from_str(text).unwrap() };
        assert_eq!(read("{}"), ViewOptions::PLAIN);
        for (name, _) in SWITCHES {
            let options = flipped(&[name]);
            let value = &serde_json::to_value(options).unwrap()[name];
            assert_eq!(read(&format!("{{\"{}\":{}}}", name, value)), options);
        }
        // What the queries' own options were written as, before and after
        // they had `fold_alternatives`.
        assert_eq!(
            read(r#"{"fold_self":true,"bundle":true}"#),
            flipped(&["fold_self", "bundle"])
        );
        assert_eq!(
            read(r#"{"fold_self":false,"bundle":false,"fold_alternatives":true}"#),
            flipped(&["fold_alternatives"])
        );
    }

    #[test]
    fn a_stage_keeps_the_switches_it_reads_and_no_other() {
        let stages: [(fn(ViewOptions) -> ViewOptions, &[&str]); 3] = [
            (ViewOptions::for_walk, &["fold_alternatives"]),
            (ViewOptions::for_labels, &["mark_bound"]),
            (
                ViewOptions::for_lists,
                &["fold_self", "bundle", "fold_alternatives"],
            ),
        ];
        let all = SWITCHES.map(|(name, _)| name);
        for (stage, reads) in stages {
            for name in all {
                let kept: &[&str] = if reads.contains(&name) { &[name] } else { &[] };
                assert_eq!(stage(flipped(&[name])), flipped(kept), "{}", name);
            }
            assert_eq!(stage(flipped(&all)), flipped(reads));
            assert_eq!(stage(ViewOptions::PLAIN), ViewOptions::PLAIN);
        }
    }

    fn tracker() -> Tracker {
        let mut t = Tracker::new();
        t.add_agent(
            Agent::build("a1")
                .with_wants(vec![
                    Behavior::build("{{!self}} reads r1"),
                    Behavior::build("a2 reads r1"),
                ])
                .with_provides(vec![Behavior::build("{{who}} reads r1")]),
        );
        t
    }

    #[test]
    fn a_heading_marks_the_want_only_while_marking_is_on() {
        let t = tracker();
        let off = BUNDLE;
        let on = ViewOptions {
            mark_bound: true,
            ..off
        };
        assert_eq!(off.want_label(Some(&t), "a1", "a1 reads r1"), "a1 reads r1");
        assert_eq!(on.want_label(Some(&t), "a1", "a1 reads r1"), "<a1> reads r1");
        // Written out: plain either way, whatever the agent's promise does
        // with the same text.
        assert_eq!(on.want_label(Some(&t), "a1", "a2 reads r1"), "a2 reads r1");
        // Nothing chosen yet, or nothing to ask.
        assert_eq!(on.want_label(Some(&t), "---", "---"), "---");
        assert_eq!(on.want_label(None, "a1", "a1 reads r1"), "a1 reads r1");
    }

    #[test]
    fn describe_names_alternative_folding_only_when_on() {
        let off = BUNDLE;
        assert!(!off.fold_alternatives);
        assert_eq!(off.describe(), "SuperAgents folded, parallel promises bundled");
        let on = ViewOptions {
            fold_alternatives: true,
            ..off
        };
        assert_eq!(
            on.describe(),
            "SuperAgents folded, parallel promises bundled, unneeded alternatives folded"
        );
        // after the other folds, before the mark
        let all = ViewOptions {
            fold_self: true,
            mark_bound: true,
            ..on
        };
        assert_eq!(
            all.describe(),
            "SuperAgents folded, parallel promises bundled, self-fulfilling promises folded, \
             unneeded alternatives folded, bound values marked"
        );
        // alone, it is still something folded
        let only = ViewOptions {
            collectives: false,
            bundle: false,
            ..on
        };
        assert_eq!(only.describe(), "unneeded alternatives folded");
    }
}
