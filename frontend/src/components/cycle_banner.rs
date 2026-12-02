//! CycleBanner component - says what is wrong with a simulation as a whole.
//!
//! It began with loops, and they keep the first two blocks. Two different
//! loops leave a simulation unable to answer, and neither says so on its own:
//!
//! - Collectives that contain each other. Each makes a template of the next, so
//!   none of them stands as a working agent and everything they hold is simply
//!   absent. The contract parses and every document loads.
//! - A promise that depends on itself, however far around. The resolver's guard
//!   returns an empty answer, which draws exactly like nobody having promised
//!   the behavior at all.
//!
//! The contract is valid either way, the views render either way, and the
//! reason the simulation cannot answer is nowhere on the page. This is that
//! reason.
//!
//! The strip reads the one list of problems the loaded contracts have
//! together, `Tracker::problems()`, and asks no check itself
//! (`docs/design/contract-reading.md` decision 4). Under the two loop blocks
//! each of the other four kinds gets a block of the same weight: a heading,
//! then the core's sentences.

use leptos::prelude::*;
use promise_tracker::contract::SetProblem;
use promise_tracker::marks::Marks;
use promise_tracker::Tracker;

/// How many loops, or sentences, to name before summarizing the rest.
const SHOWN: usize = 5;

/// The blocks of the strip, in the order they are shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Block {
    MembershipCycle,
    DependencyLoop,
    DanglingBase,
    NonGroundWant,
    UnnamableVariable,
    OverWorkLimit,
}

/// A block's heading, for `n` problems of its kind (`n` is at least one).
fn heading(block: Block, n: usize) -> String {
    let (one, more) = match block {
        Block::MembershipCycle => (
            "Collectives contain each other",
            "sets of collectives contain each other",
        ),
        Block::DependencyLoop => ("Circular dependency", "circular dependencies"),
        Block::DanglingBase => ("Instance base not found", "Instance bases not found"),
        Block::NonGroundWant => ("Want names no one behavior", "wants name no one behavior"),
        Block::UnnamableVariable => ("Variable can be anything", "variables can be anything"),
        Block::OverWorkLimit => (
            "Behavior not resolved in full",
            "behaviors not resolved in full",
        ),
    };
    if n == 1 {
        one.to_string()
    } else {
        format!("{} {}", n, more)
    }
}

/// The problems sorted into the strip's blocks. The loop blocks keep their
/// cycles, to be written as chains; the others keep the core's sentences.
/// Each keeps the order of `problems()`.
#[derive(Clone, Debug, Default, PartialEq)]
struct Blocks {
    membership: Vec<Vec<String>>,
    dependency: Vec<Vec<String>>,
    dangling: Vec<String>,
    non_ground: Vec<String>,
    unnamable: Vec<String>,
    over_work: Vec<String>,
}

impl Blocks {
    fn of(problems: &[SetProblem]) -> Blocks {
        let mut blocks = Blocks::default();
        for problem in problems {
            match problem {
                SetProblem::MembershipCycle(cycle) => blocks.membership.push(cycle.clone()),
                SetProblem::DependencyLoop(cycle) => blocks.dependency.push(cycle.clone()),
                SetProblem::DanglingBase { .. } => blocks.dangling.push(problem.to_string()),
                SetProblem::NonGroundWant { .. } => blocks.non_ground.push(problem.to_string()),
                SetProblem::UnnamableVariable(_) => blocks.unnamable.push(problem.to_string()),
                SetProblem::OverWorkLimit(_) => blocks.over_work.push(problem.to_string()),
            }
        }
        blocks
    }

    /// The sentences of one of the four blocks that list sentences.
    fn sentences(&self, block: Block) -> &[String] {
        match block {
            Block::DanglingBase => &self.dangling,
            Block::NonGroundWant => &self.non_ground,
            Block::UnnamableVariable => &self.unnamable,
            Block::OverWorkLimit => &self.over_work,
            Block::MembershipCycle | Block::DependencyLoop => &[],
        }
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

/// One of the four blocks that list the core's sentences: a heading, then
/// the sentences. Renders nothing when there are none.
#[component]
fn SentenceBlock(block: Block, blocks: Memo<Blocks>) -> impl IntoView {
    let sentences = Memo::new(move |_| blocks.with(|b| b.sentences(block).to_vec()));

    view! {
        <Show when=move || !sentences.get().is_empty()>
            <div class="alert alert-danger py-2 px-2 mb-2" role="alert" style="font-size: 0.85em;">
                <div style="font-weight: bold;">
                    {move || heading(block, sentences.get().len())}
                </div>
                <SentenceList sentences=sentences />
            </div>
        </Show>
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
    let membership = Memo::new(move |_| blocks.with(|b| b.membership.clone()));
    let dependency = Memo::new(move |_| blocks.with(|b| b.dependency.clone()));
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

    // Every block is an alert of the same weight. They differ in what is
    // wrong and so in what fixes it, not in how much it matters: either way
    // the simulation's answer cannot be trusted, and none is something to
    // proceed past. The headings are what tell them apart.
    view! {
        // Membership first, because it is the one that explains agents being
        // absent rather than merely unsatisfied.
        <Show when=move || !membership.get().is_empty()>
            <div class="alert alert-danger py-2 px-2 mb-2" role="alert" style="font-size: 0.85em;">
                <div style="font-weight: bold;">
                    {move || heading(Block::MembershipCycle, membership.get().len())}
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
                    {move || heading(Block::DependencyLoop, dependency.get().len())}
                </div>
                <div style="margin-bottom: 0.25rem;">
                    "These promises depend on themselves, so nothing can keep them. \
                     Resolution stops at the loop, and every behavior below it reads \
                     as unpromised."
                </div>
                <CycleList cycles=dependency_shown />
            </div>
        </Show>

        // The other four kinds, in the order of `problems()`.
        <SentenceBlock block=Block::DanglingBase blocks=blocks />
        <SentenceBlock block=Block::NonGroundWant blocks=blocks />
        <SentenceBlock block=Block::UnnamableVariable blocks=blocks />
        <SentenceBlock block=Block::OverWorkLimit blocks=blocks />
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
        ];
        let sentence = |i: usize| problems[i].to_string();
        assert_eq!(
            Blocks::of(&problems),
            Blocks {
                membership: vec![s(&["sa1", "sa2"]), s(&["sa3"])],
                dependency: vec![s(&["b1", "b2"])],
                dangling: vec![sentence(2), sentence(3)],
                non_ground: vec![sentence(4)],
                unnamable: vec![sentence(5)],
                over_work: vec![sentence(7), sentence(8)],
            }
        );
        assert_eq!(Blocks::of(&[]), Blocks::default());
    }

    #[test]
    fn each_sentence_block_lists_its_own_kind() {
        let blocks = Blocks {
            membership: vec![s(&["m"])],
            dependency: vec![s(&["d"])],
            dangling: s(&["dangling"]),
            non_ground: s(&["non-ground"]),
            unnamable: s(&["unnamable"]),
            over_work: s(&["over-work"]),
        };
        assert_eq!(blocks.sentences(Block::DanglingBase), s(&["dangling"]));
        assert_eq!(blocks.sentences(Block::NonGroundWant), s(&["non-ground"]));
        assert_eq!(
            blocks.sentences(Block::UnnamableVariable),
            s(&["unnamable"])
        );
        assert_eq!(blocks.sentences(Block::OverWorkLimit), s(&["over-work"]));
        assert!(blocks.sentences(Block::MembershipCycle).is_empty());
        assert!(blocks.sentences(Block::DependencyLoop).is_empty());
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
    fn headings_for_one_and_for_several() {
        let cases = [
            (
                Block::MembershipCycle,
                "Collectives contain each other",
                "3 sets of collectives contain each other",
            ),
            (
                Block::DependencyLoop,
                "Circular dependency",
                "3 circular dependencies",
            ),
            (
                Block::DanglingBase,
                "Instance base not found",
                "3 Instance bases not found",
            ),
            (
                Block::NonGroundWant,
                "Want names no one behavior",
                "3 wants name no one behavior",
            ),
            (
                Block::UnnamableVariable,
                "Variable can be anything",
                "3 variables can be anything",
            ),
            (
                Block::OverWorkLimit,
                "Behavior not resolved in full",
                "3 behaviors not resolved in full",
            ),
        ];
        for (block, one, three) in cases {
            assert_eq!(heading(block, 1), one);
            assert_eq!(heading(block, 3), three);
        }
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
        assert_eq!(blocks.membership, t.membership_cycles());
        assert_eq!(blocks.dependency, t.resolved().loops());
        assert_eq!(blocks.membership.len(), 2, "{:?}", blocks);
        assert_eq!(blocks.dependency.len(), 2, "{:?}", blocks);
        assert_eq!(blocks.dangling.len(), 1, "{:?}", blocks);
    }
}
