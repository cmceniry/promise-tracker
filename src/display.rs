//! The display options, and the order they apply in: how a simulation is
//! shown, never what it is.
//!
//! One type, [`ViewOptions`], is what the core's entry points take.
//! `docs/design/display.md` has what each switch means and why the order is
//! as it is.
//!
//! # A view of one resolution
//!
//! It is a [`ChainView`]: it gives the steps, and the functions here take
//! them in order. [`shown`] does it in one call; [`walked`], [`folded`] and
//! [`labelled`] are the same three stages one by one, for a view that
//! memoizes each.
//!
//! # The Overview
//!
//! It draws every want of a tracker at once, and folds in the reader's own
//! groups, so it is not a [`ChainView`]. It has the same three stages:
//! [`graph_walked`], [`graph_folded`] and [`graph_labelled`]. The last takes
//! the marks from [`marks_for`], since a line of the graph stands for many
//! places in many resolutions and carries no spans of its own.
//!
//! # The Inventory's lists
//!
//! The Inventory, and the CLI commands that print what it lists, ask
//! [`crate::query`]. A list of promises is not a resolution tree, so the
//! queries keep their own order and their own reading of the alternatives
//! rule:
//!
//! | | A resolution, and the Overview | The Inventory's lists |
//! |---|---|---|
//! | order | alternatives, self promises, bundle, marks | self promises, alternatives, bundle, marks |
//! | an unneeded alternative | an offer that is not kept, for a behavior that is, at every depth ([`Resolution::without_unneeded_alternatives`]) | a promise that is not held, for a behavior something else keeps |
//!
//! A row has no chain under it, so the list's rule asks only whether the row
//! is held and whether something else keeps the behavior. The order of its
//! first two steps does not show: among a behavior's providers the self fold
//! takes every row or none, and in what an agent provides each row is judged
//! by itself. A row's marks are looked up when it is written, in what
//! [`marks_for`] gives.

use crate::components::{mark_spans, merge_spans};
use crate::fold::{fold, mark, FoldedGraph, GroupSpec};
use crate::marks::Marks;
use crate::promise_graph::{promise_graph_with, PromiseGraphData};
use crate::resolve::{Resolution, Spans};
use crate::Tracker;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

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

    /// These options with every switch a view's walk does not read set as in
    /// [`ViewOptions::PLAIN`]. A view memoizes this, so that the other
    /// switches never repeat the walk.
    pub fn for_walk(self) -> ViewOptions {
        ViewOptions {
            fold_alternatives: self.fold_alternatives,
            ..ViewOptions::PLAIN
        }
    }

    /// As [`ViewOptions::for_walk`], for the folds of what was walked.
    pub fn for_fold(self) -> ViewOptions {
        ViewOptions {
            collectives: self.collectives,
            bundle: self.bundle,
            fold_self: self.fold_self,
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

    /// What is folded, in the switches' own names, for the subtitle of every
    /// frame and export.
    pub fn describe(&self) -> String {
        let mut folded: Vec<&str> = vec![];
        if self.collectives {
            folded.push("SuperAgents folded");
        }
        if self.bundle {
            folded.push("parallel promises bundled");
        }
        if self.fold_self {
            folded.push("self promises folded");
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

/// A view drawn from one resolution, as the steps the functions below take
/// it through. The view says how each step is done, and never when.
///
/// What it holds between the steps has plain names, with the parts that were
/// substituted beside them, and compares those parts too: a memo that gates
/// on equality then sees a name that is only marked another way.
pub trait ChainView: Sized {
    /// What is drawn or printed, its labels written.
    type Shown;

    /// All of `resolution`, as this view lays it out. `agent` is the one
    /// that needs it, or None where it stands for no one agent: then nothing
    /// at the top is a self promise.
    fn walk(agent: Option<&str>, resolution: &Resolution) -> Self;

    /// Without the promises an agent makes to itself.
    fn without_self_promises(self) -> Self;

    /// With parallel promises as one. What is merged is compared by its
    /// plain name, and shows the marks of all it stands for.
    fn bundled(self) -> Self;

    /// The labels written, with substituted values marked when `marking`.
    fn shown(&self, marking: bool) -> Self::Shown;
}

// The order the options apply in is these functions: alternatives, the walk,
// self promises, bundle, marks. A view of one resolution and the Overview
// both go through them, and each stage takes what the one before it gives.
// Two parts are applied elsewhere: `fold` does all of the Overview's second
// stage, the reader's groups, then self promises, then bundle; and `query`
// has the order of the Inventory's lists, which the module's docs give.

/// `resolution` as the options have it before anything is laid out: without
/// its unneeded alternatives, when those are folded.
pub fn displayed(resolution: &Resolution, options: ViewOptions) -> Cow<'_, Resolution> {
    if options.fold_alternatives {
        Cow::Owned(resolution.clone().without_unneeded_alternatives())
    } else {
        Cow::Borrowed(resolution)
    }
}

/// The first stage: what is displayed of `resolution`, walked. Reads what
/// [`ViewOptions::for_walk`] keeps.
pub fn walked<V: ChainView>(
    agent: Option<&str>,
    resolution: &Resolution,
    options: ViewOptions,
) -> V {
    V::walk(agent, &displayed(resolution, options))
}

/// The second stage: what was walked, folded. Reads what
/// [`ViewOptions::for_fold`] keeps, but for `collectives`, which the tracker
/// has already applied.
pub fn folded<V: ChainView>(walked: V, options: ViewOptions) -> V {
    let view = if options.fold_self {
        walked.without_self_promises()
    } else {
        walked
    };
    if options.bundle {
        view.bundled()
    } else {
        view
    }
}

/// The last stage: what is shown of what was folded. Reads what
/// [`ViewOptions::for_labels`] keeps.
pub fn labelled<V: ChainView>(folded: &V, options: ViewOptions) -> V::Shown {
    folded.shown(options.mark_bound)
}

/// The three stages in one call, for a caller with nothing to memoize.
pub fn shown<V: ChainView>(
    agent: Option<&str>,
    resolution: &Resolution,
    options: ViewOptions,
) -> V::Shown {
    labelled(
        &folded(walked::<V>(agent, resolution, options), options),
        options,
    )
}

/// [`walked`], for what `agent` wants. Resolved as the agent wrote the want,
/// so that marking can show what its own declaration filled in.
pub fn walked_want<V: ChainView>(
    tracker: &Tracker,
    agent: &str,
    want: &str,
    options: ViewOptions,
) -> V {
    walked(Some(agent), &tracker.resolved().want(agent, want), options)
}

/// [`shown`], for what `agent` wants, resolved as [`walked_want`] does.
pub fn shown_want<V: ChainView>(
    tracker: &Tracker,
    agent: &str,
    want: &str,
    options: ViewOptions,
) -> V::Shown {
    shown::<V>(Some(agent), &tracker.resolved().want(agent, want), options)
}

/// The Overview's first stage: every want of `tracker`, as a graph with a line
/// for each promise. Reads what [`ViewOptions::for_walk`] keeps.
pub fn graph_walked(tracker: &Tracker, options: ViewOptions) -> PromiseGraphData {
    promise_graph_with(tracker, options)
}

/// The Overview's second stage: what was walked, folded. The reader's
/// `groups` are folded first, so a promise between two members of a folded
/// one is a self promise. Reads what [`ViewOptions::for_fold`] keeps;
/// `collectives` only labels what the tracker has already folded.
pub fn graph_folded(
    walked: &PromiseGraphData,
    tracker: &Tracker,
    options: ViewOptions,
    groups: &[GroupSpec],
) -> FoldedGraph {
    fold(walked, tracker, options, groups)
}

/// The Overview's last stage: the graph as it is drawn, with what `marks`
/// says was substituted marked, or as it was folded when there are none.
/// Only labels change.
pub fn graph_labelled(folded: FoldedGraph, marks: Option<&Marks>) -> FoldedGraph {
    match marks {
        Some(marks) => mark(folded, marks),
        None => folded,
    }
}

/// Where values were substituted in all of `tracker`, while they are to be
/// marked; None while they are not, and nothing is read then. For the
/// Overview and the lists of [`crate::query`]. Reads what
/// [`ViewOptions::for_labels`] keeps.
pub fn marks_for(tracker: &Tracker, options: ViewOptions) -> Option<Marks> {
    options.mark_bound.then(|| Marks::new(tracker))
}

/// Whether an offer is a self promise in a view of one chain: it comes from
/// the agent that needs it.
pub(crate) fn is_self_offer(needed_by: Option<&str>, offered_by: &str) -> bool {
    needed_by == Some(offered_by)
}

/// A behavior's name until the labels are written: plain, with the parts of
/// it that were substituted beside it. Which behavior it is goes by `text`
/// alone; `==` compares both.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Name {
    pub(crate) text: String,
    pub(crate) spans: Spans,
}

impl Name {
    pub(crate) fn new(text: &str, spans: Spans) -> Name {
        Name {
            text: text.to_string(),
            spans,
        }
    }

    /// Add the marks of `other`, the same behavior come upon again.
    pub(crate) fn merge_marks(&mut self, other: &Name) {
        debug_assert_eq!(self.text, other.text);
        self.spans = merge_spans(&self.spans, &other.spans);
    }

    /// The name as it is shown.
    pub(crate) fn label(&self, marking: bool) -> String {
        if marking {
            mark_spans(&self.text, &self.spans)
        } else {
            self.text.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::{Agent, Behavior};
    use crate::diagram::Sequence;
    use crate::resolve::Offer;
    use crate::text::Tree;
    use crate::trace::Trail;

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
        let stages: [(fn(ViewOptions) -> ViewOptions, &[&str]); 4] = [
            (ViewOptions::for_walk, &["fold_alternatives"]),
            (
                ViewOptions::for_fold,
                &["collectives", "bundle", "fold_self"],
            ),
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
            "SuperAgents folded, parallel promises bundled, self promises folded, \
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

    /// The wants each view is tried on: a tracker, an agent and its want.
    fn wants() -> Vec<(Tracker, &'static str, &'static str)> {
        use crate::test_contracts::{load, DISPLAY_OPTIONS, REACHED_TWICE};
        vec![
            (load(DISPLAY_OPTIONS), "ann", "ann page"),
            (load(DISPLAY_OPTIONS), "ann", "tape"),
            (load(REACHED_TWICE), "w", "page"),
            (
                crate::marks::tracker(crate::marks::IAM),
                "appname",
                "Read Secret Contents appsecret by appname",
            ),
        ]
    }

    /// Every combination of the switches.
    fn every_option() -> Vec<ViewOptions> {
        (0..1 << SWITCHES.len())
            .map(|on: usize| {
                let mut options = ViewOptions::PLAIN;
                for (i, (_, flip)) in SWITCHES.iter().enumerate() {
                    if on & (1 << i) != 0 {
                        flip(&mut options);
                    }
                }
                options
            })
            .collect()
    }

    fn stages_give_what_one_call_gives<V>()
    where
        V: ChainView,
        V::Shown: PartialEq + std::fmt::Debug,
    {
        for (tracker, agent, want) in wants() {
            for options in every_option() {
                let walk: V = walked_want(&tracker, agent, want, options.for_walk());
                let fold = folded(walk, options.for_fold());
                assert_eq!(
                    labelled(&fold, options.for_labels()),
                    shown_want::<V>(&tracker, agent, want, options),
                    "{} {:?}",
                    want,
                    options
                );
            }
        }
    }

    #[test]
    fn the_stages_one_after_another_give_what_the_one_call_gives() {
        stages_give_what_one_call_gives::<Sequence>();
        stages_give_what_one_call_gives::<Tree>();
        stages_give_what_one_call_gives::<Trail>();
    }

    #[test]
    fn what_a_stage_returns_is_not_equal_with_other_marks() {
        fn told_apart<V: ChainView + PartialEq>() {
            let plain = Resolution::new("a1 is up").add_satisfying_offer(Offer::new("p"));
            let need = plain.clone().with_bound(vec![(0, 2)]);
            let offer = Resolution::new("a1 is up")
                .add_satisfying_offer(Offer::new("p").with_bound(vec![(0, 2)]));
            let under = |r: &Resolution| {
                Resolution::new("top")
                    .add_satisfying_offer(Offer::new_conditional("t", vec![r.clone()]))
            };
            let walk = |r: &Resolution| V::walk(Some("w"), r);
            assert!(walk(&plain) == walk(&plain));
            assert!(walk(&plain) != walk(&need));
            // A memo could not hold the resolutions themselves.
            assert_eq!(plain, need);
            for marked in [need, offer] {
                assert!(walk(&under(&plain)) != walk(&under(&marked)));
            }
        }
        told_apart::<Sequence>();
        told_apart::<Tree>();
        told_apart::<Trail>();
    }

    #[test]
    fn marking_changes_nothing_but_the_marks() {
        let bare = |text: String| {
            text.replace("-->", "\u{1}")
                .replace("->>", "\u{2}")
                .replace("#lt;", "")
                .replace("#gt;", "")
                .replace(['<', '>'], "")
        };
        for (tracker, agent, want) in wants() {
            for options in every_option().into_iter().filter(|o| o.mark_bound) {
                let off = ViewOptions {
                    mark_bound: false,
                    ..options
                };
                let said = |o: ViewOptions| {
                    let rows = shown_want::<Tree>(&tracker, agent, want, o);
                    let cards = shown_want::<Trail>(&tracker, agent, want, o);
                    let sequence = shown_want::<Sequence>(&tracker, agent, want, o);
                    format!("{:#?}\n{:#?}\n{}", rows, cards, sequence)
                };
                assert_eq!(bare(said(options)), bare(said(off)), "{} {:?}", want, off);
                assert!(!said(off).contains("#lt;"), "{} {:?}", want, off);
            }
        }
    }

    #[test]
    fn with_no_one_agent_nothing_at_the_top_is_a_self_promise() {
        let mut t = Tracker::new();
        t.add_agent(
            Agent::build("a")
                .with_wants(vec![Behavior::build("x")])
                .with_provides(vec![Behavior::build("x")]),
        );
        let x = t.resolved().goal("x");
        let options = flipped(&["fold_self"]);
        assert_eq!(shown::<Tree>(Some("a"), &x, options), vec![]);
        assert_eq!(shown::<Tree>(None, &x, options)[0].children.len(), 1);
        assert!(shown::<Sequence>(None, &x, options).contains("anyone ->> a: x"));
        assert_eq!(shown::<Trail>(Some("a"), &x, options).len(), 1);
        assert_eq!(shown::<Trail>(None, &x, options).len(), 2);
    }

    /// The trackers the Overview is tried on, folded as `options` says.
    fn drawn_trackers(options: ViewOptions) -> Vec<Tracker> {
        use crate::test_contracts::{load, DISPLAY_OPTIONS, REACHED_TWICE};
        let mut trackers = vec![
            load(DISPLAY_OPTIONS),
            load(REACHED_TWICE),
            crate::marks::tracker(crate::marks::IAM),
            wanted_and_needed(),
        ];
        for t in trackers.iter_mut() {
            t.set_fold_collectives(options.collectives);
        }
        trackers
    }

    /// `a` wants `a is up`, which it writes out, and its page needs the same
    /// text by way of `{{!self}}`. `b` wants `b is up` by way of `{{!self}}`.
    /// Nobody keeps either.
    fn wanted_and_needed() -> Tracker {
        let mut t = Tracker::new();
        t.add_agent(
            Agent::build("a")
                .with_wants(vec![Behavior::build("a is up")])
                .with_provides(vec![
                    Behavior::build("page").with_conditions(vec!["{{!self}} is up".into()])
                ]),
        );
        t.add_agent(Agent::build("b").with_wants(vec![Behavior::build("{{!self}} is up")]));
        t
    }

    /// No scratch group, an open one, and a folded one, around agents of the
    /// contracts above.
    fn scratch_groups() -> Vec<Vec<GroupSpec>> {
        let around = |folded: bool| GroupSpec {
            name: "mine".to_string(),
            members: ["web", "mirror", "z", "appname", "a"]
                .map(String::from)
                .to_vec(),
            folded,
        };
        vec![vec![], vec![around(false)], vec![around(true)]]
    }

    #[test]
    fn the_overviews_stages_give_what_their_parts_give() {
        for options in every_option() {
            for (i, tracker) in drawn_trackers(options).iter().enumerate() {
                for groups in scratch_groups() {
                    let at = format!("{} {:?} {:?}", i, options, groups);
                    let raw = promise_graph_with(tracker, options);
                    let folds = fold(&raw, tracker, options, &groups);
                    let shown = if options.mark_bound {
                        mark(folds.clone(), &Marks::new(tracker))
                    } else {
                        folds.clone()
                    };

                    // Each stage with only the switches it reads.
                    let walked = graph_walked(tracker, options.for_walk());
                    assert_eq!(walked, raw, "{}", at);
                    let folded = graph_folded(&walked, tracker, options.for_fold(), &groups);
                    assert_eq!(folded, folds, "{}", at);
                    let marks = marks_for(tracker, options.for_labels());
                    assert_eq!(graph_labelled(folded, marks.as_ref()), shown, "{}", at);
                }
            }
        }
    }

    #[test]
    fn labelling_the_overview_changes_labels_and_nothing_else() {
        let bare = |label: &str| label.replace(['<', '>'], "");
        for options in every_option().into_iter().filter(|o| o.mark_bound) {
            for (i, tracker) in drawn_trackers(options).iter().enumerate() {
                for groups in scratch_groups() {
                    let at = format!("{} {:?} {:?}", i, options, groups);
                    let raw = promise_graph_with(tracker, options);
                    let plain = fold(&raw, tracker, options, &groups);
                    let marks = Marks::new(tracker);
                    let mut shown = graph_labelled(plain.clone(), Some(&marks));
                    // A folded group can hold every line there is to mark.
                    if groups.is_empty() {
                        assert_ne!(shown, plain, "{}", at);
                    }

                    // With its labels as they were it is the same graph, and
                    // a label that changed only gained its marks.
                    for (node, was) in shown.nodes.iter_mut().zip(&plain.nodes) {
                        assert_eq!(bare(&node.label), was.label, "{}", at);
                        node.label = was.label.clone();
                    }
                    for (edge, was) in shown.edges.iter_mut().zip(&plain.edges) {
                        assert_eq!(bare(&edge.label), was.label, "{}", at);
                        edge.label = was.label.clone();
                        for promise in edge.promises.iter_mut() {
                            if let Some(label) = promise.label.take() {
                                assert_ne!(label, promise.behavior, "{}", at);
                                assert_eq!(bare(&label), promise.behavior, "{}", at);
                            }
                        }
                    }
                    for want in shown.unsatisfied.iter_mut() {
                        if let Some(label) = want.label.take() {
                            assert_ne!(label, want.behavior, "{}", at);
                            assert_eq!(bare(&label), want.behavior, "{}", at);
                        }
                    }
                    assert_eq!(shown, plain, "{}", at);
                }
            }
        }
    }

    #[test]
    fn an_unsatisfied_want_is_marked_as_its_agent_wrote_it() {
        let t = wanted_and_needed();
        let shown = |options: ViewOptions| {
            let folded = graph_folded(&graph_walked(&t, options), &t, options, &[]);
            graph_labelled(folded, marks_for(&t, options).as_ref())
        };
        let marked = shown(flipped(&["mark_bound"]));
        // The line stands for everything `a` needs by that name.
        let line = marked.edges.iter().find(|e| e.source == "a").unwrap();
        assert_eq!(line.label, "<a> is up");
        // The want is one that `a` wrote out. The page's status strip and its
        // export read this, and a want with no mark has no `label` in it.
        assert_eq!(
            serde_json::to_value(&marked.unsatisfied).unwrap(),
            serde_json::json!([
                {"agent": "a", "behavior": "a is up"},
                {"agent": "b", "behavior": "b is up", "label": "<b> is up"},
            ])
        );
        assert_eq!(
            serde_json::to_value(&shown(ViewOptions::PLAIN).unsatisfied).unwrap(),
            serde_json::json!([
                {"agent": "a", "behavior": "a is up"},
                {"agent": "b", "behavior": "b is up"},
            ])
        );
    }

    #[test]
    fn there_are_marks_only_while_marking_is_on() {
        for options in every_option() {
            for tracker in drawn_trackers(options) {
                match marks_for(&tracker, options) {
                    Some(marks) => {
                        assert!(options.mark_bound, "{:?}", options);
                        assert_eq!(marks, Marks::new(&tracker), "{:?}", options);
                    }
                    None => assert!(!options.mark_bound, "{:?}", options),
                }
            }
        }
    }
}
