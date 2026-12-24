//! CycleBanner component - says what is wrong with a simulation as a whole.
//!
//! It began with loops, and they keep the first two blocks. Two different
//! loops leave a simulation unable to answer, and neither says so on its own:
//!
//! - Collectives that contain each other. Each makes a template of the next, so
//!   none of them stands as a working agent and everything they hold is simply
//!   absent. The contract parses and every document loads.
//! - A promise that depends on itself, however far around. The resolver's guard
//!   returns an empty answer. The Trace and the Inventory's Unsatisfied tab
//!   give the loop as the reason, for the want they show it under; the other
//!   views draw it exactly like nobody having promised the behavior at all.
//!
//! The contract is valid either way, the views render either way, and none of
//! them says why the simulation as a whole cannot answer. This says why.
//!
//! The strip reads the one list of problems the loaded contracts have
//! together, `Tracker::problems()`, and asks no check itself
//! (`docs/design/contract-reading.md` decision 4). Under the two loop blocks
//! each other kind in the list gets a block of its own: the core's
//! heading, then the core's sentences. No kind but the loops is named here,
//! so a kind added in the core shows with no edit. A kind that is only a
//! note (`SetProblem::is_note`) has its block in a calmer colour.

use leptos::prelude::*;
use promise_tracker::contract::SetProblem;
use promise_tracker::marks::Marks;
use promise_tracker::Tracker;
use std::mem::{discriminant, Discriminant};

/// How many loops, or sentences, to name before summarizing the rest.
const SHOWN: usize = 5;

/// Which kind of problem a sentence block lists.
type Kind = Discriminant<SetProblem>;

/// The problems of one kind: their heading, whether they are only notes, and
/// what is listed under it. With no problems the heading and the list are
/// empty.
#[derive(Clone, Debug, PartialEq)]
struct Listed<T> {
    heading: String,
    note: bool,
    items: Vec<T>,
}

impl<T> Default for Listed<T> {
    fn default() -> Self {
        Listed {
            heading: String::new(),
            note: false,
            items: vec![],
        }
    }
}

impl<T> Listed<T> {
    /// Lists `problem` as `item`, and counts it in the heading.
    fn push(&mut self, problem: &SetProblem, item: T) {
        self.items.push(item);
        self.heading = problem.heading(self.items.len());
        self.note = problem.is_note();
    }
}

/// The problems sorted into the strip's blocks. The loop blocks keep their
/// cycles, to be written as chains. Every other kind has a block of the
/// core's sentences, the kinds in the order they first come in `problems()`.
/// Each block keeps the order of `problems()`.
#[derive(Clone, Debug, Default, PartialEq)]
struct Blocks {
    membership: Listed<Vec<String>>,
    dependency: Listed<Vec<String>>,
    others: Vec<(Kind, Listed<String>)>,
}

impl Blocks {
    fn of(problems: &[SetProblem]) -> Blocks {
        let mut blocks = Blocks::default();
        for problem in problems {
            match problem {
                SetProblem::MembershipCycle(cycle) => {
                    blocks.membership.push(problem, cycle.clone())
                }
                SetProblem::DependencyLoop(cycle) => blocks.dependency.push(problem, cycle.clone()),
                _ => blocks
                    .other(discriminant(problem))
                    .push(problem, problem.to_string()),
            }
        }
        blocks
    }

    /// The sentence block of a kind, added at the end if there is none yet.
    fn other(&mut self, kind: Kind) -> &mut Listed<String> {
        let at = match self.others.iter().position(|(k, _)| *k == kind) {
            Some(at) => at,
            None => {
                self.others.push((kind, Listed::default()));
                self.others.len() - 1
            }
        };
        &mut self.others[at].1
    }

    /// The kinds that have a sentence block, in order.
    fn kinds(&self) -> Vec<Kind> {
        self.others.iter().map(|(kind, _)| *kind).collect()
    }

    /// What the sentence block of a kind lists; empty when it has none.
    fn sentences(&self, kind: Kind) -> Listed<String> {
        self.others
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, listed)| listed.clone())
            .unwrap_or_default()
    }
}

/// The first `SHOWN` of a list, and how many were left off the end.
fn shown<T>(list: &[T]) -> (&[T], usize) {
    let n = list.len().min(SHOWN);
    (&list[..n], list.len() - n)
}

/// One loop written the way it reads, closing back on where it started.
fn as_chain(cycle: &[String]) -> String {
    let mut chain: Vec<&str> = cycle.iter().map(|g| g.as_str()).collect();
    if let Some(first) = cycle.first() {
        chain.push(first);
    }
    chain.join(" \u{2192} ")
}

/// The listed loops, and how many were left off the end.
#[component]
fn CycleList(#[prop(into)] cycles: Signal<Vec<Vec<String>>>) -> impl IntoView {
    // Held apart from the view because the macro reads a bare `>` in an
    // attribute as the end of the tag.
    let elided = Memo::new(move |_| cycles.with(|c| shown(c).1));

    view! {
        <ul class="mb-0" style="padding-left: 1.25rem;">
            {move || {
                shown(&cycles.get())
                    .0
                    .iter()
                    .map(|cycle| {
                        view! { <li style="font-family: monospace;">{as_chain(cycle)}</li> }
                    })
                    .collect::<Vec<_>>()
            }}
        </ul>
        <Show when=move || elided.get() != 0>
            <div style="margin-top: 0.25rem;">
                {move || format!("and {} more", elided.get())}
            </div>
        </Show>
    }
}

/// The listed sentences, and how many were left off the end.
#[component]
fn SentenceList(#[prop(into)] sentences: Signal<Vec<String>>) -> impl IntoView {
    let elided = Memo::new(move |_| sentences.with(|s| shown(s).1));

    view! {
        <ul class="mb-0" style="padding-left: 1.25rem;">
            {move || {
                shown(&sentences.get())
                    .0
                    .iter()
                    .map(|sentence| {
                        view! { <li style="overflow-wrap: anywhere;">{sentence.clone()}</li> }
                    })
                    .collect::<Vec<_>>()
            }}
        </ul>
        <Show when=move || elided.get() != 0>
            <div style="margin-top: 0.25rem;">
                {move || format!("and {} more", elided.get())}
            </div>
        </Show>
    }
}

/// The colour of a block: a note is not an alert that the simulation's
/// answer cannot be trusted.
fn colour(note: bool) -> &'static str {
    if note {
        "alert-info"
    } else {
        "alert-danger"
    }
}

/// The block of one kind that lists the core's sentences: a heading, then
/// the sentences.
#[component]
fn SentenceBlock(kind: Kind, blocks: Memo<Blocks>) -> impl IntoView {
    let listed = Memo::new(move |_| blocks.with(|b| b.sentences(kind)));
    let sentences = Memo::new(move |_| listed.with(|l| l.items.clone()));
    // Read once: a kind is a note or it is not.
    let class = format!(
        "alert {} py-2 px-2 mb-2",
        colour(listed.with_untracked(|l| l.note))
    );

    view! {
        <div class=class role="alert" style="font-size: 0.85em;">
            <div style="font-weight: bold;">{move || listed.with(|l| l.heading.clone())}</div>
            <SentenceList sentences=sentences />
        </div>
    }
}

/// Warning strip for a simulation built on a loop, or on any other problem
/// the loaded contracts have together.
///
/// Renders nothing when there is no problem, so it can sit unconditionally at
/// the top of any panel.
#[component]
pub fn CycleBanner(
    #[prop(into)] tracker: Signal<Option<Tracker>>,
    /// Whether substituted values in the looping behaviors are wrapped in
    /// `<>`. A loop belongs to no one agent, so each name is marked with
    /// whatever any agent substituted in it.
    #[prop(into)]
    mark_bound: Signal<bool>,
) -> impl IntoView {
    // The checks cover the whole contract, so the one list is memoized
    // against the tracker rather than asked per render.
    let blocks =
        Memo::new(move |_| Blocks::of(&tracker.get().map(|t| t.problems()).unwrap_or_default()));
    let membership = Memo::new(move |_| blocks.with(|b| b.membership.items.clone()));
    let dependency = Memo::new(move |_| blocks.with(|b| b.dependency.items.clone()));
    // Apart from what each block lists, so a block is drawn anew only when
    // its kind comes or goes.
    let kinds = Memo::new(move |_| blocks.with(|b| b.kinds()));
    // What the loops are shown as. Nothing to mark without a loop, so the
    // marks are only read when there is one.
    // The switch arrives derived from the whole options value; memoized so
    // that another option changing does not re-read the marks.
    let mark_bound = Memo::new(move |_| mark_bound.get());
    let dependency_shown = Memo::new(move |_| {
        let cycles = dependency.get();
        if cycles.is_empty() || !mark_bound.get() {
            return cycles;
        }
        match tracker.with(|t| t.as_ref().map(Marks::new)) {
            Some(marks) => cycles
                .iter()
                .map(|cycle| cycle.iter().map(|goal| marks.any(goal)).collect())
                .collect(),
            None => cycles,
        }
    });

    // Every block but a note's is an alert of the same weight. They differ in
    // what is wrong and so in what fixes it, not in how much it matters:
    // either way the simulation's answer cannot be trusted, and none is
    // something to proceed past. The headings are what tell them apart. A
    // note says only what may not be shown: the answer stands.
    view! {
        // Membership first, because it is the one that explains agents being
        // absent rather than merely unsatisfied.
        <Show when=move || !membership.get().is_empty()>
            <div class="alert alert-danger py-2 px-2 mb-2" role="alert" style="font-size: 0.85em;">
                <div style="font-weight: bold;">
                    {move || blocks.with(|b| b.membership.heading.clone())}
                </div>
                <div style="margin-bottom: 0.25rem;">
                    "A collective folded into another describes it rather than being it, \
                     so each of these makes a template of the next and none of them stands \
                     as an agent. Everything they hold is missing from this simulation."
                </div>
                <CycleList cycles=membership />
            </div>
        </Show>

        <Show when=move || !dependency.get().is_empty()>
            <div class="alert alert-danger py-2 px-2 mb-2" role="alert" style="font-size: 0.85em;">
                <div style="font-weight: bold;">
                    {move || blocks.with(|b| b.dependency.heading.clone())}
                </div>
                <div style="margin-bottom: 0.25rem;">
                    "These promises depend on themselves, so nothing can keep them. \
                     Resolution stops where the loop comes back around, and keeps \
                     nothing there."
                </div>
                <CycleList cycles=dependency_shown />
            </div>
        </Show>

        // Every other kind, in the order of `problems()`.
        <For
            each=move || kinds.get()
            key=|kind| *kind
            children=move |kind| view! { <SentenceBlock kind=kind blocks=blocks /> }
        />
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chain_closes_on_where_it_started() {
        assert_eq!(
            as_chain(&["b1".to_string(), "b2".to_string()]),
            "b1 \u{2192} b2 \u{2192} b1"
        );
    }

    #[test]
    fn a_promise_depending_on_itself_reads_as_one_step() {
        assert_eq!(as_chain(&["b1".to_string()]), "b1 \u{2192} b1");
    }

    use promise_tracker::contract;
    use promise_tracker::resolve::UnnamableVariable;

    fn tracker(text: &str) -> Tracker {
        let reading = contract::read(text);
        assert!(
            reading
                .problems
                .iter()
                .all(|p| p.kind == contract::ProblemKind::Semantic),
            "{:?}",
            reading.problems
        );
        let mut t = Tracker::new();
        t.add_items(reading.items);
        t
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn each_kind_lands_in_its_block_in_the_core_order() {
        let unnamable = UnnamableVariable {
            agent: "p".into(),
            promise: "{{n}} is ready".into(),
            variable: "x".into(),
            holders: vec![promise_tracker::HoldsForAny {
                variable: "x".into(),
                agent: "p".into(),
                promise: "{{n}} is ready".into(),
            }],
        };
        let problems = vec![
            SetProblem::MembershipCycle(s(&["sa1", "sa2"])),
            SetProblem::MembershipCycle(s(&["sa3"])),
            SetProblem::DanglingBase {
                instance: "i1".into(),
                base: "missing".into(),
            },
            SetProblem::DanglingBase {
                instance: "i2".into(),
                base: "gone".into(),
            },
            SetProblem::NonGroundWant {
                agent: "w".into(),
                want: "{{v}} is wanted".into(),
            },
            SetProblem::UnnamableVariable(unnamable),
            SetProblem::DependencyLoop(s(&["b1", "b2"])),
            SetProblem::OverWorkLimit("g-a".into()),
            SetProblem::OverWorkLimit("g-b".into()),
            SetProblem::KeptNotInFull("k".into()),
        ];
        let listed = |heading: &str, at: &[usize]| Listed {
            heading: heading.to_string(),
            note: false,
            items: at.iter().map(|&i| problems[i].to_string()).collect(),
        };
        assert_eq!(
            Blocks::of(&problems),
            Blocks {
                membership: Listed {
                    heading: "2 sets of collectives contain each other".into(),
                    note: false,
                    items: vec![s(&["sa1", "sa2"]), s(&["sa3"])],
                },
                dependency: Listed {
                    heading: "Circular dependency".into(),
                    note: false,
                    items: vec![s(&["b1", "b2"])],
                },
                others: vec![
                    (
                        discriminant(&problems[2]),
                        listed("2 Instance bases not found", &[2, 3]),
                    ),
                    (
                        discriminant(&problems[4]),
                        listed("Want names no one behavior", &[4]),
                    ),
                    (
                        discriminant(&problems[5]),
                        listed("Variable can be anything", &[5]),
                    ),
                    (
                        discriminant(&problems[7]),
                        listed("2 behaviors not resolved in full", &[7, 8]),
                    ),
                    (
                        discriminant(&problems[9]),
                        Listed {
                            note: true,
                            ..listed("Behavior kept, but not looked at in full", &[9])
                        },
                    ),
                ],
            }
        );
        assert_eq!(Blocks::of(&[]), Blocks::default());
        assert_ne!(colour(true), colour(false));
    }

    #[test]
    fn each_sentence_block_lists_its_own_kind() {
        let dangling = SetProblem::DanglingBase {
            instance: "i".into(),
            base: "missing".into(),
        };
        let over_work = SetProblem::OverWorkLimit("g".into());
        let cycle = SetProblem::DependencyLoop(s(&["b"]));
        // Not the order of `problems()`: the strip has no order of its own.
        let blocks = Blocks::of(&[over_work.clone(), cycle.clone(), dangling.clone()]);
        assert_eq!(
            blocks.kinds(),
            vec![discriminant(&over_work), discriminant(&dangling)]
        );
        for problem in [&over_work, &dangling] {
            assert_eq!(
                blocks.sentences(discriminant(problem)),
                Listed {
                    heading: problem.heading(1),
                    note: false,
                    items: vec![problem.to_string()],
                }
            );
        }
        assert_eq!(blocks.sentences(discriminant(&cycle)), Listed::default());
    }

    #[test]
    fn five_are_shown_and_the_rest_counted() {
        let list: Vec<usize> = (0..8).collect();
        assert_eq!(shown(&list), (&list[..5], 3));
        assert_eq!(shown(&list[..5]), (&list[..5], 0));
        assert_eq!(shown(&list[..2]), (&list[..2], 0));
        assert_eq!(shown(&list[..0]), (&list[..0], 0));
    }

    #[test]
    fn the_loop_blocks_get_the_cycles_the_checks_give() {
        let t = tracker(
            "kind: SuperAgent\nname: sa1\nagents: [sa2]\n---\nkind: SuperAgent\nname: sa2\nagents: [sa1]\n---\n\
             kind: SuperAgent\nname: sa3\nagents: [sa3]\n---\n\
             kind: Agent\nname: q\nprovides:\n  - name: b1\n    conditions: [b2]\n  - name: b2\n    conditions: [b1]\n  - name: c1\n    conditions: [c1]\n---\n\
             kind: Instance\nname: i\nbase: missing\n",
        );
        let blocks = Blocks::of(&t.problems());
        assert_eq!(blocks.membership.items, t.membership_cycles());
        assert_eq!(blocks.dependency.items, t.resolved().loops());
        assert_eq!(blocks.membership.items.len(), 2, "{:?}", blocks);
        assert_eq!(blocks.dependency.items.len(), 2, "{:?}", blocks);
        assert_eq!(blocks.others.len(), 1, "{:?}", blocks);
    }
}
