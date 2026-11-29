use super::search::Proposals;
use super::view::ResolvedWant;
use super::{Gap, Offer, Resolution};
use crate::components::Pattern;
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

/// How deep a chain of conditions may go before resolution stops descending.
/// The cycle guard catches a goal that comes back around to itself; this
/// catches a chain that keeps naming something new, which a parameterized
/// condition can do indefinitely.
pub(crate) const MAX_RESOLVE_DEPTH: usize = 64;

/// How many descents one question (one goal or want, asked from an empty
/// stack) may finish without their answer being stored. A goal on a loop,
/// above one, or above a chain that reaches the depth cap is never stored,
/// so it is descended again on every path that reaches it; a few goals tied
/// into loops can then take longer than anyone will wait. Past this many,
/// the question stops: what it had not kept by then says so
/// ([`Resolution::is_over_work_limit`]).
///
/// Only the descents that are not stored count, because those are the ones
/// the memo cannot save, and their number is the same whatever was resolved
/// before. See `docs/design/resolved-view.md`.
pub const MAX_QUESTION_WORK: usize = 256;

impl crate::Tracker {
    /// `want` as `agent` wrote it, when the agent wants it and a
    /// substitution filled part of it in.
    pub(super) fn declared_want(&self, agent: &str, want: &str) -> Option<&Pattern> {
        self.working_agent(agent)?.iter().find_map(|variant| {
            variant
                .wants()
                .iter()
                .map(|w| w.get_name_pattern())
                .find(|p| p.source() == want && p.has_bound())
        })
    }

    /// `want` as `agent` wants it, with what the agent's own `{{!self}}` or
    /// Instance binding filled in wrapped in `<>`: `<A1> reads R1`. The same
    /// text as [`super::Resolved::want`]'s [`Resolution::marked_name`],
    /// without resolving anything.
    ///
    /// Only the want counts: a promise or condition of the same agent that
    /// reaches the same text through a variable adds nothing. The plain name
    /// when the agent wrote the want out, or does not want it. Display only;
    /// never a behavior name.
    pub fn marked_want(&self, agent: &str, want: &str) -> String {
        match self.declared_want(agent, want) {
            Some(pattern) => pattern.marked(),
            None => want.to_string(),
        }
    }

    /// Answer one question on the tracker's memo: take the lock, move the
    /// memo into a fresh [`DescentState`] (an empty stack, no loops met),
    /// run `question` on it, and put the memo back.
    ///
    /// The one place the lock is taken. Nothing called from `question` may
    /// call an entry point (the view's `goal`, `want`, `loops`,
    /// `over_work_limit`, `conditions`, `unnamable`, `propose` or `wants`),
    /// or it would wait on itself.
    /// Should `question` panic, the memo stays behind empty, never half
    /// written: what it holds while out is only ever whole answers, and it
    /// is put back only when the question is done. A lock poisoned by such
    /// a panic is taken as it is.
    pub(super) fn with_state<R>(&self, question: impl FnOnce(&mut DescentState) -> R) -> R {
        let mut held = self
            .memo()
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut state = DescentState {
            memo: std::mem::take(&mut *held),
            ..DescentState::default()
        };
        let answer = question(&mut state);
        *held = state.memo;
        answer
    }

    /// Resolve one concrete goal.
    ///
    /// The answer is the same however the goal was reached, which is what
    /// lets the memo hold it under the goal's text. What does depend on the
    /// way here — which parts of the goal's own name were substituted — is
    /// added afterwards by [`as_reached_by`], never stored.
    ///
    /// The second return value says whether the answer stands on its own. It is
    /// false when the subtree was cut short by the cycle guard or the depth cap,
    /// because such an answer depends on the path it was reached by and must not
    /// be reused for the same goal elsewhere.
    ///
    /// A goal found on the in-progress stack closes a loop, which is recorded
    /// in `state` ([`DescentState`]) as it is met.
    ///
    /// This is where a question starts: the goal gets a work allowance of
    /// its own ([`MAX_QUESTION_WORK`]), whatever `state` answered before.
    pub(super) fn resolve_goal(&self, goal: &str, state: &mut DescentState) -> (Resolution, bool) {
        state.work = 0;
        state.ran_out = false;
        let (r, height) = self.descend(goal, state);
        (r, height.is_some())
    }

    /// [`Tracker::resolve_goal`], with how far below the goal its descent
    /// went in place of whether it stands on its own: `None` when it was
    /// cut short, else its height ([`Stored`]).
    pub(super) fn descend(
        &self,
        goal: &str,
        state: &mut DescentState,
    ) -> (Resolution, Option<usize>) {
        // Out of work: refused, before anything else is looked at. Before
        // the memo above all, so that a question runs out at the same place
        // whatever the memo already holds.
        if state.refuses() {
            return (refused(goal), None);
        }
        // A promise that depends on itself, however far around, keeps nothing.
        if let Some(at) = state.in_progress.iter().position(|g| g == goal) {
            state
                .loops
                .insert(rotate_to_first(&state.in_progress[at..]));
            return (Resolution::new(goal).with_gap(Gap::Loop), None);
        }
        let depth = state.in_progress.len();
        if depth >= MAX_RESOLVE_DEPTH {
            // Not descended. A goal nobody promises is that at any depth.
            let promised = self.each_working_agent().any(|(_, variants)| {
                variants
                    .iter()
                    .any(|v| v.provides().iter().any(|b| b.match_goal(goal).is_some()))
            });
            let gap = if promised {
                Gap::TooDeep
            } else {
                Gap::Unpromised
            };
            return (Resolution::new(goal).with_gap(gap), None);
        }
        if let Some(known) = state.memo.settled_at(goal, depth) {
            return (known.answer.clone(), Some(known.height));
        }

        state.in_progress.push(goal.to_string());
        let mut r = Resolution::new(goal);
        let mut height = Some(0);
        // Some promise's answer is uncertain because of the cap.
        let mut promise_cut_short = false;
        // Some promise matches the goal, whether or not it made an offer.
        let mut promised = false;

        for (agent_name, variants) in self.each_working_agent() {
            for variant_agent in variants {
                for (behavior, bindings) in variant_agent.get_matching_provides(goal) {
                    promised = true;
                    // Once the question has run out, nothing more is tried:
                    // no reading, no candidate search. A promise with no
                    // conditions costs nothing and still counts.
                    if state.ran_out && !behavior.is_unconditional() {
                        continue;
                    }
                    // The promise as its agent declares it, once, for every
                    // offer it makes here.
                    let promise = Arc::new(behavior);
                    let behavior: &crate::components::Behavior = &promise;
                    // The parts of the goal this promise names through a
                    // variable, for display: what its agent's own name or
                    // an Instance binding filled in, and what a
                    // parameterized name took from the goal.
                    let bound = behavior
                        .get_name_pattern()
                        .substitute(&bindings)
                        .bound()
                        .to_vec();
                    // if unconditional, add this as a satisfied Offer
                    if behavior.is_unconditional() {
                        r = r.add_satisfying_offer(
                            Offer::new(agent_name)
                                .with_bound(bound)
                                .made_by(promise.clone()),
                        );
                        continue;
                    }
                    // resolve conditions, with whatever the goal bound
                    // substituted into them — once for every reading, where
                    // a value one condition finds is shared with the others
                    let conditions: Vec<Pattern> = behavior
                        .get_condition_patterns()
                        .iter()
                        .map(|c| c.substitute(&bindings))
                        .collect();
                    let readings = self.readings(behavior, &conditions, &mut state.memo);
                    let (combinations, below, cut_short) =
                        self.resolve_readings(readings, conditions.len(), state);
                    height = deepest(height, below);
                    promise_cut_short |= cut_short;
                    for resolved_conditions in combinations {
                        // if all conditions are satisfied, add this as a satisfied Offer
                        if resolved_conditions.iter().all(|x| x.is_satisfied()) {
                            r = r.add_satisfying_offer(
                                Offer::new_conditional(agent_name, resolved_conditions)
                                    .with_bound(bound.clone())
                                    .made_by(promise.clone()),
                            );
                        // otherwise, add this as an unsatisfied Offer
                        } else {
                            r = r.add_unsatisfying_offer(
                                Offer::new_conditional(agent_name, resolved_conditions)
                                    .with_bound(bound.clone())
                                    .made_by(promise.clone()),
                            );
                        }
                    }
                }
            }
        }

        // Kept by some offer, the answer is certain whatever the cap left.
        if promise_cut_short && !r.is_satisfied() {
            r = r.with_cut_short();
        }
        state.in_progress.pop();
        // No offers: nobody promises it, or every promise for it was passed
        // over once the question ran out (`finish` says so too).
        if !has_offers(&r) {
            r = r.with_gap(if promised {
                Gap::WorkLimit
            } else {
                Gap::Unpromised
            });
        }
        r = state.finish(r, height);
        if let Some(height) = height {
            state.memo.settled.insert(
                goal.to_string(),
                Stored {
                    answer: r.clone(),
                    height,
                },
            );
        }
        (r, height)
    }
}

/// A goal or gathered row the work limit refused: no offers, marked, and
/// [`Gap::WorkLimit`].
pub(super) fn refused(name: &str) -> Resolution {
    Resolution::new(name)
        .with_over_work_limit()
        .with_gap(Gap::WorkLimit)
}

/// Does `r` have any offer, kept or not?
pub(super) fn has_offers(r: &Resolution) -> bool {
    !r.get_satisfying_offers().is_empty() || !r.get_unsatisfying_offers().is_empty()
}

/// How far below a goal its descent has gone, after one more child: the
/// child's own height, plus one for the step down to it. `None` (cut short)
/// as soon as either is.
pub(super) fn below(height: Option<usize>, child: Option<usize>) -> Option<usize> {
    Some(height?.max(child? + 1))
}

/// The deeper of two heights of the same goal, `None` if either is.
pub(super) fn deepest(a: Option<usize>, b: Option<usize>) -> Option<usize> {
    Some(a?.max(b?))
}

/// What one question carries from goal to goal: the goals it is in the
/// middle of and the loops it has met, which last for the question, and the
/// tracker's memo, lent to it for the question ([`Tracker::with_state`]).
/// A `DescentState::default()` has a memo of its own, empty.
#[derive(Default)]
pub(super) struct DescentState {
    /// The goals (and gathered rows, by pattern text) on the way down to the
    /// one being resolved, outermost first.
    pub(super) in_progress: Vec<String>,
    /// What earlier answers settled.
    pub(super) memo: Memo,
    /// Every loop met at a cycle guard, each rotated to its first name in sort
    /// order ([`rotate_to_first`]), so each is held once.
    pub(super) loops: BTreeSet<Vec<String>>,
    /// The descents finished in this question whose answer was not stored
    /// (counted towards [`MAX_QUESTION_WORK`]).
    pub(super) work: usize,
    /// Some descent of this question was refused: the work ran out.
    pub(super) ran_out: bool,
}

/// Every answer that stands on its own, kept for as long as the working
/// agents stay the same. It belongs to the tracker ([`SharedMemo`]).
///
/// Among the settled answers, the ones other descents reuse, nothing cut
/// short by the cycle guard or a depth cap is held, nor anything that
/// depends on how a goal was reached (`as_reached_by`). The wants list is
/// not one of those: it is the finished answer to one question, each want
/// asked from an empty stack, so a want on a loop holds what a cold answer
/// gives; how each want was written is kept beside its answer and put on
/// only when asked.
#[derive(Default)]
pub(super) struct Memo {
    /// Settled goals by goal text; gathered rows under their own key
    /// (`gathered_key`).
    pub(super) settled: HashMap<String, Stored<Resolution>>,
    /// The candidate search's answers, by canonical text and spans
    /// (`Pattern::key`).
    pub(super) searched: HashMap<String, Stored<Proposals>>,
    /// [`super::Resolved::loops`], once asked.
    pub(super) loops: Option<Vec<Vec<String>>>,
    /// Every want resolved ([`super::Resolved::wants`]), once asked: kept
    /// apart from the settled answers and never reused by a descent, since
    /// an entry also holds how its agent wrote the want.
    pub(super) wants: Option<Arc<[ResolvedWant]>>,
    /// [`super::Resolved::over_work_limit`], once asked.
    pub(super) over_work_limit: Option<Vec<String>>,
}

impl Memo {
    /// The settled answer under `key`, if it may stand in for a descent
    /// entered with `depth` entries on the stack ([`Stored::reusable_at`]).
    pub(super) fn settled_at(&self, key: &str, depth: usize) -> Option<&Stored<Resolution>> {
        self.settled.get(key).filter(|s| s.reusable_at(depth))
    }
}

/// One stored answer, and its height: how far below itself its descent
/// went. 0 when it descended into nothing; otherwise one more than its
/// deepest child (a goal or gathered row, descended or taken from the memo;
/// for the search, a deeper search).
pub(super) struct Stored<T> {
    pub(super) answer: T,
    pub(super) height: usize,
}

impl<T> Stored<T> {
    /// May the answer stand in for a descent entered with `depth` entries
    /// already on the stack? Only if that descent, cold, would not have
    /// reached the cap: its deepest entry would be met with `depth + height`
    /// on the stack, and the guard stops anything met with
    /// `MAX_RESOLVE_DEPTH` or more. Otherwise the goal is descended as if
    /// cold, and this answer is left where it is.
    pub(super) fn reusable_at(&self, depth: usize) -> bool {
        depth + self.height < MAX_RESOLVE_DEPTH
    }
}

/// The tracker's memo: shared by its clones, replaced by an empty one in
/// `Tracker::rebuild`. The tracker hands it over through `Tracker::memo`;
/// what it holds is private to `resolve`, and taken only through
/// [`Tracker::with_state`].
#[derive(Clone, Default)]
pub(crate) struct SharedMemo(Arc<Mutex<Memo>>);

impl SharedMemo {
    /// Do the two trackers holding these share one memo?
    #[cfg(test)]
    pub(crate) fn is_shared_with(&self, other: &SharedMemo) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Does the memo hold an answer for the concrete goal `goal`?
    #[cfg(test)]
    pub(crate) fn holds(&self, goal: &str) -> bool {
        let held = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        held.settled.contains_key(goal)
    }

    /// Does the memo hold every want resolved ([`super::Resolved::wants`])?
    #[cfg(test)]
    pub(crate) fn holds_wants(&self) -> bool {
        let held = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        held.wants.is_some()
    }
}

impl std::fmt::Debug for SharedMemo {
    /// What was resolved is not part of what a tracker is.
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("SharedMemo")
    }
}

impl DescentState {
    /// Is the question out of work? Asked on the way into a descent (a goal
    /// or a gathered row), first; a yes is remembered (`ran_out`), and the
    /// descent is refused.
    pub(super) fn refuses(&mut self) -> bool {
        if self.work >= MAX_QUESTION_WORK {
            self.ran_out = true;
        }
        self.work >= MAX_QUESTION_WORK
    }

    /// The way out of a descent's body: one that will not be stored (no
    /// `height`) counts as work, and an answer not kept, in a question that
    /// has run out, says it was not resolved in full. An answer that is
    /// kept is never marked. One so marked with no offers has
    /// [`Gap::WorkLimit`], whatever else was known: the mark and the reason
    /// are set together.
    pub(super) fn finish(&mut self, r: Resolution, height: Option<usize>) -> Resolution {
        if height.is_none() {
            self.work += 1;
        }
        if self.ran_out && !r.is_satisfied() {
            let r = r.with_over_work_limit();
            if has_offers(&r) {
                r
            } else {
                r.with_gap(Gap::WorkLimit)
            }
        } else {
            r
        }
    }

    /// The loops recorded so far, in sort order.
    #[cfg(test)]
    pub(super) fn loops(&self) -> Vec<Vec<String>> {
        self.loops.iter().cloned().collect()
    }
}

/// One loop rotated to begin at its first name in sort order, so the same loop
/// entered at two different points comes out as one answer.
pub(crate) fn rotate_to_first(loop_goals: &[String]) -> Vec<String> {
    let start = loop_goals
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| a.cmp(b))
        .map(|(i, _)| i)
        .unwrap_or(0);
    loop_goals[start..]
        .iter()
        .chain(loop_goals[..start].iter())
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use crate::components::{Agent, Behavior};
    use crate::resolve;
    use crate::Tracker;

    #[test]
    fn test_resolving_a_goal_on_a_loop_records_the_loop() {
        let mut t = Tracker::new();
        t.add_agent(Agent::build("a").with_provides(vec![
            Behavior::build("b2").with_conditions(vec![String::from("b1")]),
        ]));
        t.add_agent(Agent::build("b").with_provides(vec![
            Behavior::build("b1").with_conditions(vec![String::from("b2")]),
        ]));

        // Entered at b2, the loop is still recorded from its first name, and
        // the answer is the one `resolve` gives, cut short.
        let mut state = resolve::DescentState::default();
        let (resolved, stands_alone) = t.resolve_goal("b2", &mut state);
        assert_eq!(resolved, t.resolved().goal("b2"));
        assert!(!stands_alone);
        assert_eq!(
            state.loops(),
            vec![vec!["b1".to_string(), "b2".to_string()]]
        );

        // The depth cap cuts a goal short too, but it is not a loop.
        let mut t = Tracker::new();
        t.add_agent(Agent::build("grower").with_provides(vec![
            Behavior::build("{{x}}").with_conditions(vec![String::from("{{x}}x")]),
        ]));
        let mut state = resolve::DescentState::default();
        let (_, stands_alone) = t.resolve_goal("a", &mut state);
        assert!(!stands_alone);
        assert!(state.loops().is_empty());
    }

    #[test]
    fn test_dependency_cycles_reports_only_loops_from_its_own_roots() {
        // `{{x}} up` and `{{x}} power` depend on each other for every x, and
        // b1 and b2 on each other outright. The roots are the behaviors as
        // written, so `a up` is not one of them.
        let contract = || {
            let mut t = Tracker::new();
            t.add_agent(Agent::build("p").with_provides(vec![
                Behavior::build("{{x}} up").with_conditions(vec![String::from("{{x}} power")]),
                Behavior::build("{{x}} power").with_conditions(vec![String::from("{{x}} up")]),
            ]));
            t.add_agent(Agent::build("a").with_provides(vec![
                Behavior::build("b2").with_conditions(vec![String::from("b1")]),
            ]));
            t.add_agent(Agent::build("b").with_provides(vec![
                Behavior::build("b1").with_conditions(vec![String::from("b2")]),
            ]));
            t
        };
        let cold = contract().resolved().loops();
        assert!(cold.contains(&vec!["b1".to_string(), "b2".to_string()]));

        // A loop met while resolving `a up` is not one met from the roots.
        let t = contract();
        let mut state = resolve::DescentState::default();
        t.resolve_goal("a up", &mut state);
        let elsewhere = vec!["a power".to_string(), "a up".to_string()];
        assert_eq!(state.loops(), vec![elsewhere.clone()]);
        assert!(!cold.contains(&elsewhere));

        assert!(!t.resolved().goal("a up").is_satisfied());
        assert!(!t.resolved().goal("b1").is_satisfied());
        assert_eq!(t.resolved().loops(), cold);
        assert_eq!(t.resolved().loops(), cold);
    }

    #[test]
    fn test_resolving_a_loop_through_a_gathered_row_records_the_pattern() {
        let mut t = Tracker::new();
        t.add_agent(
            Agent::build("a").with_provides(vec![Behavior::build("a is ready")
                .with_for_some(vec!["x".into()])
                .with_conditions(vec![String::from("{{x}} is ready")])]),
        );

        // The row sits on the loop under the condition as written.
        let mut state = resolve::DescentState::default();
        let (resolved, stands_alone) = t.resolve_goal("a is ready", &mut state);
        assert_eq!(resolved, t.resolved().goal("a is ready"));
        assert!(!stands_alone);
        assert_eq!(
            state.loops(),
            vec![vec!["a is ready".to_string(), "{{x}} is ready".to_string()]]
        );

        // The same row met again below itself closes a loop at the row's own
        // guard: through b, the row comes back around to its own text.
        t.add_agent(
            Agent::build("b").with_provides(vec![Behavior::build("b is ready")
                .with_for_some(vec!["x".into()])
                .with_conditions(vec![String::from("{{x}} is ready")])]),
        );
        let mut state = resolve::DescentState::default();
        let (resolved, stands_alone) = t.resolve_goal("a is ready", &mut state);
        assert_eq!(resolved, t.resolved().goal("a is ready"));
        assert!(!stands_alone);
        assert_eq!(
            state.loops(),
            vec![
                vec!["a is ready".to_string(), "{{x}} is ready".to_string()],
                vec!["b is ready".to_string(), "{{x}} is ready".to_string()],
            ]
        );
    }

    #[test]
    fn test_a_chain_to_the_depth_cap_is_well_inside_the_work_limit() {
        // One descent per goal down to the cap, none of them stored.
        let mut t = Tracker::new();
        t.add_agent(Agent::build("grower").with_provides(vec![
            Behavior::build("{{x}}").with_conditions(vec![String::from("{{x}}x")]),
        ]));
        let mut state = resolve::DescentState::default();
        let (resolved, stands_alone) = t.resolve_goal("a", &mut state);
        assert!(!stands_alone);
        assert_eq!(state.work, super::MAX_RESOLVE_DEPTH);
        assert!(!state.ran_out);
        assert!(!resolved.is_over_work_limit());
    }

    #[test]
    fn test_a_question_out_of_work_stops_and_says_so() {
        // Every name needs two longer ones, each down to the depth cap:
        // more paths than anyone could walk.
        let mut t = Tracker::new();
        t.add_agent(Agent::build("grower").with_provides(vec![
            Behavior::build("{{x}}")
                .with_conditions(vec![String::from("{{x}}x"), String::from("{{x}}y")]),
        ]));
        let mut state = resolve::DescentState::default();
        let (resolved, stands_alone) = t.resolve_goal("a", &mut state);
        assert!(!stands_alone);
        assert!(state.ran_out);
        // Refused at the limit: only the goals under way finish after it.
        assert!(state.work <= super::MAX_QUESTION_WORK + super::MAX_RESOLVE_DEPTH);
        assert!(!resolved.is_satisfied());
        assert!(resolved.is_over_work_limit());
        assert!(!t.memo().holds("a"));

        // The next question starts with an allowance of its own.
        t.add_agent(Agent::build("plain").with_provides(vec![Behavior::build("b1")]));
        let (resolved, _) = t.resolve_goal("b1x", &mut state);
        assert!(state.ran_out);
        assert!(resolved.is_over_work_limit());
        let (resolved, stands_alone) = t.resolve_goal("b1", &mut state);
        assert!(resolved.is_satisfied());
        assert!(!resolved.is_over_work_limit());
        // `b1` is also a name the grower answers, so it ran out all the same.
        assert!(state.ran_out);
        assert!(!stands_alone);
    }

    #[test]
    fn test_a_goal_kept_is_not_marked_when_its_question_runs_out() {
        // Issue #23's first contract, where `c on` runs out, and one agent
        // that keeps it outright: last in name order, so it is reached
        // after the work has run out.
        let mut t = crate::test_contracts::load(crate::test_contracts::EVER_LONGER_NAMES);
        let mut state = resolve::DescentState::default();
        let (unkept, _) = t.resolve_goal("c on", &mut state);
        assert!(state.ran_out);
        assert!(unkept.is_over_work_limit());

        t.add_agent(Agent::build("zlast").with_provides(vec![Behavior::build("c on")]));
        let (kept, stands_alone) = t.resolve_goal("c on", &mut state);
        assert!(state.ran_out);
        assert!(!stands_alone);
        assert!(kept.is_satisfied());
        assert!(!kept.is_over_work_limit());
        // The promises that ran out are still there, as offers not kept.
        assert!(!kept.get_unsatisfying_offers().is_empty());
        assert_eq!(t.resolved().goal("c on").is_over_work_limit(), false);
        assert!(!t.resolved().over_work_limit().contains(&"c on".to_string()));
    }

    #[test]
    fn an_offer_names_the_promise_that_made_it() {
        use crate::resolve::{Offer, Resolution};
        let mut t = Tracker::new();
        t.add_agent(Agent::build("a").with_provides(vec![
            Behavior::build("s").with_conditions(vec![String::from("c1")]),
            Behavior::build("s").with_conditions(vec![String::from("c2")]),
            Behavior::build("c1"),
        ]));
        t.add_agent(Agent::build("u").with_provides(vec![Behavior::build("s")]));
        let a = t.get_agent_promises("a").unwrap();
        let u = t.get_agent_promises("u").unwrap();

        // Two promises of one name: each offer names its own, and an
        // offer with no conditions carries its promise too.
        let s = t.resolved().goal("s");
        let named = |o: &Offer| (o.get_agent_name().to_string(), o.promise().cloned());
        assert_eq!(
            s.get_satisfying_offers().iter().map(named).collect::<Vec<_>>(),
            vec![
                ("a".to_string(), Some(a[0].clone())),
                ("u".to_string(), Some(u[0].clone())),
            ]
        );
        assert_eq!(
            s.get_unsatisfying_offers().iter().map(named).collect::<Vec<_>>(),
            vec![("a".to_string(), Some(a[1].clone()))]
        );

        // An offer built by hand names none.
        assert_eq!(Offer::new("a").promise(), None);
        assert_eq!(Offer::new_conditional("a", vec![]).promise(), None);

        // It is no part of equality, of `Debug` or of the serialized form.
        let by_hand = Resolution::new("s")
            .add_satisfying_offer(Offer::new_conditional(
                "a",
                vec![Resolution::new("c1").add_satisfying_offer(Offer::new("a"))],
            ))
            .add_satisfying_offer(Offer::new("u"))
            .add_unsatisfying_offer(Offer::new_conditional("a", vec![Resolution::new("c2")]));
        assert_eq!(s, by_hand);
        assert_eq!(format!("{:?}", s), format!("{:?}", by_hand));
        let text = serde_json::to_string(&s).unwrap();
        assert_eq!(text, serde_json::to_string(&by_hand).unwrap());
        let back: Resolution = serde_json::from_str(&text).unwrap();
        assert!(back.get_satisfying_offers().iter().all(|o| o.promise().is_none()));

        // Folding alternatives keeps it.
        let folded = s.clone().without_unneeded_alternatives();
        assert_eq!(
            folded.get_satisfying_offers().iter().map(named).collect::<Vec<_>>(),
            vec![
                ("a".to_string(), Some(a[0].clone())),
                ("u".to_string(), Some(u[0].clone())),
            ]
        );
    }

    #[test]
    fn a_gathered_rows_offers_and_a_want_name_their_promises() {
        let yaml = r#"
kind: Agent
name: x
provides:
  - name: p
    forSome: [w]
    conditions: ["{{w}} is up"]
---
kind: Agent
name: e1
wants:
  - name: "{{!self}} is up"
provides:
  - name: "{{!self}} is up"
"#;
        let t = crate::test_contracts::load(yaml);
        let x = t.get_agent_promises("x").unwrap();
        let e1 = t.get_agent_promises("e1").unwrap();

        let p = t.resolved().goal("p");
        let offer = &p.get_satisfying_offers()[0];
        assert!(offer.promise().unwrap().is_same_declaration(&x[0]));
        // The row's offer is a copy of the concrete behavior's, and names
        // the same promise, filled-in parts and all.
        let row = &offer.get_resolved_conditions()[0];
        assert_eq!(row.get_behavior_name(), "{{w}} is up");
        let under_row = &row.get_satisfying_offers()[0];
        assert_eq!(under_row.get_behavior(), Some("e1 is up"));
        assert!(under_row.promise().unwrap().is_same_declaration(&e1[0]));
        let concrete = t.resolved().goal("e1 is up");
        assert!(concrete.get_satisfying_offers()[0]
            .promise()
            .unwrap()
            .is_same_declaration(&e1[0]));

        // A want, put on as its agent wrote it, keeps it as well.
        let want = t.resolved().want("e1", "e1 is up");
        assert!(want.get_satisfying_offers()[0]
            .promise()
            .unwrap()
            .is_same_declaration(&e1[0]));
    }

    // --- Why a goal has no offers (`Resolution::gap`) -------------------

    use crate::resolve::{Gap, HoldsForAny, Resolution};

    /// Every resolution in `r` with no offers, outermost first, as (name,
    /// gap, marked over the work limit).
    fn gaps(r: &Resolution) -> Vec<(String, Option<Gap>, bool)> {
        fn walk(r: &Resolution, out: &mut Vec<(String, Option<Gap>, bool)>) {
            let offers: Vec<_> = r
                .get_satisfying_offers()
                .iter()
                .chain(r.get_unsatisfying_offers())
                .collect();
            if offers.is_empty() {
                out.push((
                    r.get_behavior_name().to_string(),
                    r.gap().cloned(),
                    r.is_over_work_limit(),
                ));
            }
            for offer in offers {
                for condition in offer.get_resolved_conditions() {
                    walk(condition, out);
                }
            }
        }
        let mut out = vec![];
        walk(r, &mut out);
        out
    }

    fn gap_of(r: &Resolution, name: &str) -> Option<Gap> {
        gaps(r)
            .into_iter()
            .find(|(n, _, _)| n == name)
            .unwrap_or_else(|| panic!("no empty {} in {:?}", name, gaps(r)))
            .1
    }

    fn holder(variable: &str, agent: &str, promise: &str) -> HoldsForAny {
        HoldsForAny {
            variable: variable.into(),
            agent: agent.into(),
            promise: promise.into(),
        }
    }

    #[test]
    fn a_goal_nobody_promises_is_unpromised() {
        let mut t = Tracker::new();
        t.add_agent(Agent::build("a").with_provides(vec![
            Behavior::build("s").with_conditions(vec![String::from("c")]),
        ]));
        assert_eq!(t.resolved().goal("nobody").gap(), Some(&Gap::Unpromised));
        assert_eq!(gap_of(&t.resolved().goal("s"), "c"), Some(Gap::Unpromised));
    }

    #[test]
    fn a_goal_met_again_on_its_own_chain_is_a_loop() {
        let mut t = Tracker::new();
        t.add_agent(Agent::build("a").with_provides(vec![
            Behavior::build("b2").with_conditions(vec![String::from("b1")]),
        ]));
        t.add_agent(Agent::build("b").with_provides(vec![
            Behavior::build("b1").with_conditions(vec![String::from("b2")]),
        ]));
        assert_eq!(
            gaps(&t.resolved().goal("b2")),
            vec![("b2".to_string(), Some(Gap::Loop), false)]
        );
    }

    #[test]
    fn a_gathered_row_answered_only_by_itself_is_a_loop() {
        // The row names `a is ready`, which is in progress: the row takes
        // the reason its first name met.
        let mut t = Tracker::new();
        t.add_agent(
            Agent::build("a").with_provides(vec![Behavior::build("a is ready")
                .with_for_some(vec!["x".into()])
                .with_conditions(vec![String::from("{{x}} is ready")])]),
        );
        assert_eq!(
            gaps(&t.resolved().goal("a is ready")),
            vec![("{{x}} is ready".to_string(), Some(Gap::Loop), false)]
        );

        // Through b, the row comes back around to its own text, and its own
        // guard stops it.
        t.add_agent(
            Agent::build("b").with_provides(vec![Behavior::build("b is ready")
                .with_for_some(vec!["x".into()])
                .with_conditions(vec![String::from("{{x}} is ready")])]),
        );
        let b = t.resolved().goal("b is ready");
        let row = &b.get_unsatisfying_offers()[0].get_resolved_conditions()[0];
        assert_eq!(row.gap(), None, "the row has offers");
        let inner = &row.get_unsatisfying_offers()[0].get_resolved_conditions()[0];
        assert_eq!(inner.get_behavior_name(), "{{x}} is ready");
        assert_eq!(inner.gap(), Some(&Gap::Loop));
    }

    #[test]
    fn a_goal_at_the_depth_cap_is_too_deep_unless_nobody_promises_it() {
        // `{{x}} on` needs a longer name and `{{x}} gone`, which nobody
        // promises: at the cap the longer name is too deep, and the other
        // is unpromised there as everywhere.
        let mut t = Tracker::new();
        t.add_agent(
            Agent::build("grower").with_provides(vec![Behavior::build("{{x}} on")
                .with_conditions(vec![String::from("{{x}}x on"), String::from("{{x}} gone")])]),
        );
        let found = gaps(&t.resolved().goal("a on"));
        let deepest = format!("a{} on", "x".repeat(super::MAX_RESOLVE_DEPTH));
        assert!(
            found.contains(&(deepest, Some(Gap::TooDeep), false)),
            "{:?}",
            found
        );
        let gone_at_cap = format!("a{} gone", "x".repeat(super::MAX_RESOLVE_DEPTH - 1));
        assert!(found.contains(&(gone_at_cap, Some(Gap::Unpromised), false)));
        for (name, gap, _) in &found {
            let expected = if name.ends_with(" gone") {
                Gap::Unpromised
            } else {
                Gap::TooDeep
            };
            assert_eq!(gap.as_ref(), Some(&expected), "{}", name);
        }
        assert_eq!(
            found
                .iter()
                .filter(|(_, g, _)| *g == Some(Gap::TooDeep))
                .count(),
            1
        );
    }

    /// `{{x}} grows` needs two longer names, down to the depth cap: any
    /// question that reaches it runs out of work.
    fn grower() -> Agent {
        Agent::build("grower").with_provides(vec![Behavior::build("{{x}} grows").with_conditions(
            vec![String::from("{{x}}x grows"), String::from("{{x}}y grows")],
        )])
    }

    #[test]
    fn a_goal_refused_at_the_work_limit_is_work_limit() {
        let mut t = Tracker::new();
        t.add_agent(grower());
        let found = gaps(&t.resolved().goal("a grows"));
        let refused: Vec<_> = found.iter().filter(|(_, _, marked)| *marked).collect();
        assert!(!refused.is_empty());
        for (name, gap, _) in refused {
            assert_eq!(gap.as_ref(), Some(&Gap::WorkLimit), "{}", name);
        }
    }

    #[test]
    fn a_goal_whose_promises_were_passed_over_is_work_limit() {
        // `g`'s conditions are two groups: `a grows` uses up the work, so
        // `b` is never read and the promise makes no offer.
        let mut t = Tracker::new();
        t.add_agent(grower());
        t.add_agent(Agent::build("p").with_provides(vec![Behavior::build("g")
            .with_for_some(vec!["v".into()])
            .with_conditions(vec![String::from("a grows"), String::from("b")])]));
        let g = t.resolved().goal("g");
        assert!(g.get_unsatisfying_offers().is_empty());
        assert!(g.is_over_work_limit());
        assert_eq!(g.gap(), Some(&Gap::WorkLimit));
    }

    #[test]
    fn a_row_out_of_work_after_its_first_name_met_a_loop_is_work_limit() {
        // The row names `a is ready` (in progress: a loop), then
        // `b is ready`, whose promise runs out of work with no offer. The
        // row is marked over the limit, and so has that reason.
        let mut t = Tracker::new();
        t.add_agent(grower());
        t.add_agent(
            Agent::build("a").with_provides(vec![Behavior::build("a is ready")
                .with_for_some(vec!["x".into()])
                .with_conditions(vec![String::from("{{x}} is ready")])]),
        );
        t.add_agent(
            Agent::build("b").with_provides(vec![Behavior::build("b is ready")
                .with_for_some(vec!["v".into()])
                .with_conditions(vec![String::from("a grows"), String::from("zzz")])]),
        );
        let a = t.resolved().goal("a is ready");
        let row = &a.get_unsatisfying_offers()[0].get_resolved_conditions()[0];
        assert_eq!(row.get_behavior_name(), "{{x}} is ready");
        assert!(row.get_unsatisfying_offers().is_empty());
        assert!(row.is_over_work_limit());
        assert_eq!(row.gap(), Some(&Gap::WorkLimit));
    }

    #[test]
    fn a_row_nothing_names_is_unfound_with_the_promises_holding_for_any() {
        let mut t = Tracker::new();
        t.add_agent(
            Agent::build("w").with_provides(vec![Behavior::build("w is covered")
                .with_for_some(vec!["who".into()])
                .with_conditions(vec![String::from("{{who}} backs up")])]),
        );
        t.add_agent(Agent::build("bk").with_provides(vec![Behavior::build("{{x}} backs up")]));
        assert_eq!(
            gap_of(&t.resolved().goal("w is covered"), "{{who}} backs up"),
            Some(Gap::Unfound {
                variables: vec!["who".into()],
                holds_for_any: vec![holder("who", "bk", "{{x}} backs up")],
            })
        );
    }

    #[test]
    fn a_row_named_in_part_is_unfound_for_what_is_not_named() {
        // `a` is named (1); `b` only by a promise holding for any value.
        let mut t = Tracker::new();
        t.add_agent(
            Agent::build("o").with_provides(vec![Behavior::build("paired")
                .with_for_some(vec!["a".into(), "b".into()])
                .with_conditions(vec![String::from("{{a}} pairs with {{b}}")])]),
        );
        t.add_agent(Agent::build("k").with_provides(vec![Behavior::build("1 pairs with {{z}}")]));
        assert_eq!(
            gap_of(&t.resolved().goal("paired"), "{{a}} pairs with {{b}}"),
            Some(Gap::Unfound {
                variables: vec!["b".into()],
                holds_for_any: vec![holder("b", "k", "1 pairs with {{z}}")],
            })
        );
    }

    #[test]
    fn conditions_sharing_values_nothing_fills_are_unfound_or_waiting() {
        // `1 is ok` names `a`; nothing names `b`. The conditions holding
        // `b` are unfound; `{{a}} is ok`, named in full, waits on them.
        let mut t = Tracker::new();
        t.add_agent(
            Agent::build("o").with_provides(vec![Behavior::build("paired")
                .with_for_some(vec!["a".into(), "b".into()])
                .with_conditions(vec![
                    String::from("{{a}} is ok"),
                    String::from("{{a}} pairs with {{b}}"),
                    String::from("{{b}} is fine"),
                ])]),
        );
        t.add_agent(Agent::build("k").with_provides(vec![Behavior::build("1 is ok")]));
        let paired = t.resolved().goal("paired");
        assert_eq!(gap_of(&paired, "{{a}} is ok"), Some(Gap::Waiting));
        assert_eq!(
            gap_of(&paired, "{{a}} pairs with {{b}}"),
            Some(Gap::Unfound {
                variables: vec!["a".into(), "b".into()],
                holds_for_any: vec![],
            })
        );
        assert_eq!(
            gap_of(&paired, "{{b}} is fine"),
            Some(Gap::Unfound {
                variables: vec!["b".into()],
                holds_for_any: vec![],
            })
        );
    }

    #[test]
    fn a_condition_named_in_full_with_no_unfound_sibling_is_unfound_for_all() {
        // Not a valid contract: `{{x}}` is neither in the name nor declared.
        // Something names it, but nothing fills it in, and no sibling is
        // the cause, so it is unfound for all its variables.
        let mut t = Tracker::new();
        t.add_agent(Agent::build("o").with_provides(vec![
            Behavior::build("p").with_conditions(vec![String::from("{{x}} up")]),
            Behavior::build("q").with_conditions(vec![
                String::from("{{x}} up"),
                String::from("{{y}} gone"),
            ]),
        ]));
        t.add_agent(Agent::build("a").with_provides(vec![Behavior::build("a up")]));
        assert_eq!(
            gap_of(&t.resolved().goal("p"), "{{x}} up"),
            Some(Gap::Unfound {
                variables: vec!["x".into()],
                holds_for_any: vec![],
            })
        );
        // Beside `{{y}} gone`, which nothing names, it waits.
        let q = t.resolved().goal("q");
        assert_eq!(gap_of(&q, "{{x}} up"), Some(Gap::Waiting));
        assert_eq!(
            gap_of(&q, "{{y}} gone"),
            Some(Gap::Unfound {
                variables: vec!["y".into()],
                holds_for_any: vec![],
            })
        );
    }

    #[test]
    fn a_gap_is_only_on_a_resolution_without_offers_and_is_no_part_of_one() {
        let mut t = Tracker::new();
        t.add_agent(Agent::build("a").with_provides(vec![
            Behavior::build("s").with_conditions(vec![String::from("c")]),
            Behavior::build("k"),
        ]));
        t.add_agent(Agent::build("u").with_wants(vec![Behavior::build("s")]));
        // With offers, none, kept or not.
        assert_eq!(t.resolved().goal("k").gap(), None);
        let s = t.resolved().goal("s");
        assert_eq!(s.gap(), None);
        // Built by hand, none.
        assert_eq!(Resolution::new("c").gap(), None);

        // No part of equality, `Debug` or the serialized form.
        let by_hand = Resolution::new("s").add_unsatisfying_offer(
            crate::resolve::Offer::new_conditional("a", vec![Resolution::new("c")]),
        );
        assert_eq!(s, by_hand);
        assert_eq!(format!("{:?}", s), format!("{:?}", by_hand));
        let text = serde_json::to_string(&s).unwrap();
        assert_eq!(text, serde_json::to_string(&by_hand).unwrap());
        let back: Resolution = serde_json::from_str(&text).unwrap();
        assert_eq!(gap_of(&back, "c"), None);
        let refused = Resolution::new("c").with_gap(Gap::Loop);
        assert_eq!(refused, Resolution::new("c"));
        assert_eq!(
            format!("{:?}", refused),
            format!("{:?}", Resolution::new("c"))
        );
        assert_eq!(
            serde_json::to_string(&refused).unwrap(),
            serde_json::to_string(&Resolution::new("c")).unwrap()
        );

        // Kept by folding alternatives, by `want()`, by `wants()` and by a
        // second ask from the memo.
        assert_eq!(gap_of(&s, "c"), Some(Gap::Unpromised));
        assert_eq!(
            gap_of(&s.clone().without_unneeded_alternatives(), "c"),
            Some(Gap::Unpromised)
        );
        assert_eq!(
            gap_of(&t.resolved().want("u", "s"), "c"),
            Some(Gap::Unpromised)
        );
        assert_eq!(
            gap_of(t.resolved().wants()[0].resolution(), "c"),
            Some(Gap::Unpromised)
        );
        assert!(t.memo().holds("s"));
        assert_eq!(gap_of(&t.resolved().goal("s"), "c"), Some(Gap::Unpromised));
        assert_eq!(t.resolved().goal("nobody").gap(), Some(&Gap::Unpromised));
        assert_eq!(t.resolved().goal("nobody").gap(), Some(&Gap::Unpromised));
    }

    /// Every goal of `contract` (its working behaviors and `extra`) asked in
    /// sort order, in reverse, and each cold: the same reasons throughout
    /// each tree.
    fn same_whatever_was_asked_first(contract: &dyn Fn() -> Tracker, extra: &[&str]) {
        let mut goals: Vec<String> = contract().get_working_behaviors().into_iter().collect();
        goals.extend(extra.iter().map(|g| g.to_string()));
        goals.sort();
        goals.dedup();
        let ask = |order: &[String]| {
            let t = contract();
            let mut out: Vec<(String, Vec<(String, Option<Gap>, bool)>)> = order
                .iter()
                .map(|g| (g.clone(), gaps(&t.resolved().goal(g))))
                .collect();
            out.sort_by(|a, b| a.0.cmp(&b.0));
            out
        };
        let forward = ask(&goals);
        let mut reversed = goals.clone();
        reversed.reverse();
        assert_eq!(forward, ask(&reversed));
        for (goal, found) in &forward {
            assert_eq!(&gaps(&contract().resolved().goal(goal)), found, "{}", goal);
        }
    }

    /// The same row written out by hand (`by-hand`) and through
    /// `{{!self}}` (`by-self`): one text, different parts filled in, so two
    /// questions. Nothing names `env` for the row written by hand.
    const BY_SELF_AND_BY_HAND: &str = r#"kind: Agent
name: web
provides:
  - name: by-self
    forSome: [env]
    conditions: ["{{!self}}/{{env}} reads R1"]
  - name: by-hand
    forSome: [env]
    conditions: ["web/{{env}} reads R1"]
wants:
  - name: by-self
---
kind: Agent
name: P
provides:
  - name: "{{who}}/prod reads R1"
    conditions: [by-hand]
"#;

    #[test]
    fn the_reasons_do_not_depend_on_what_was_asked_first() {
        same_whatever_was_asked_first(
            &|| {
                let mut t = crate::test_contracts::load(crate::test_contracts::EVER_LONGER_NAMES);
                t.add_agent(grower());
                t.add_agent(
                    Agent::build("w").with_provides(vec![Behavior::build("w is covered")
                        .with_for_some(vec!["who".into()])
                        .with_conditions(vec![
                            String::from("{{who}} backs up"),
                            String::from("b4"),
                        ])]),
                );
                t.add_agent(
                    Agent::build("bk").with_provides(vec![Behavior::build("{{x}} backs up")]),
                );
                t.add_agent(
                    Agent::build("r").with_provides(vec![Behavior::build("r is ready")
                        .with_for_some(vec!["x".into()])
                        .with_conditions(vec![String::from("{{x}} is ready")])]),
                );
                t
            },
            &["a grows", "c on", "w is covered", "r is ready", "nobody"],
        );
        same_whatever_was_asked_first(&|| crate::test_contracts::load(BY_SELF_AND_BY_HAND), &[]);
    }

    #[test]
    fn a_row_nothing_names_met_again_on_its_own_text_is_unfound() {
        // `by-self`'s row names `web/prod reads R1` (through `{{!self}}`),
        // which needs `by-hand`, whose row has the same text: the guard
        // stops it, but written out by hand it names nothing, wherever met.
        let t = crate::test_contracts::load(BY_SELF_AND_BY_HAND);
        let unfound = Some(Gap::Unfound {
            variables: vec!["env".into()],
            holds_for_any: vec![],
        });
        let by_self = t.resolved().goal("by-self");
        let found = gaps(&by_self);
        assert_eq!(
            found,
            vec![("web/{{env}} reads R1".to_string(), unfound.clone(), false)]
        );
        assert_eq!(
            gap_of(&t.resolved().goal("by-hand"), "web/{{env}} reads R1"),
            unfound
        );
    }

    #[test]
    fn a_row_with_names_at_the_depth_cap_is_too_deep_and_takes_its_first_names_reason() {
        // Every `{{x}} g` needs a longer one and the row `{{y}} is ready`,
        // which names `first is ready` (the want, in progress throughout)
        // and `second is ready`. Above the cap the second keeps the row.
        // One level above the cap the row's names are descended at the cap:
        // the first is a loop, the second too deep, and the row is the
        // first's. At the cap the row has names, so it is too deep.
        let contract = |first: &str, second: &str| {
            let mut t = Tracker::new();
            t.add_agent(Agent::build(first).with_provides(vec![
                Behavior::build("first is ready").with_conditions(vec![String::from("s0 g")]),
            ]));
            t.add_agent(Agent::build(second).with_provides(vec![
                Behavior::build("second is ready").with_conditions(vec![String::from("fine")]),
                Behavior::build("fine"),
            ]));
            t.add_agent(
                Agent::build("g").with_provides(vec![Behavior::build("{{x}} g")
                    .with_for_some(vec!["y".into()])
                    .with_conditions(vec![
                        String::from("{{x}}x g"),
                        String::from("{{y}} is ready"),
                    ])]),
            );
            t
        };
        let rows = |t: &Tracker| -> Vec<Option<Gap>> {
            gaps(&t.resolved().goal("first is ready"))
                .into_iter()
                .filter(|(name, _, _)| name == "{{y}} is ready")
                .map(|(_, gap, _)| gap)
                .collect()
        };
        // The deeper row comes first (at the cap, then one above it).
        // Agents by name: `first is ready` is named first.
        assert_eq!(
            rows(&contract("a1", "a2")),
            vec![Some(Gap::TooDeep), Some(Gap::Loop)]
        );
        // `second is ready` first: the row one above the cap is too deep.
        assert_eq!(
            rows(&contract("z1", "a2")),
            vec![Some(Gap::TooDeep), Some(Gap::TooDeep)]
        );
    }

    #[test]
    fn conditions_put_together_from_several_groups_are_settled_as_one_offer() {
        // Not a valid contract: `{{x}}` is neither in the name nor declared.
        // `{{d}} ready` and `{{x}} up` are groups of their own, put together
        // into one offer; `{{x}} up` is named (`a up`).
        let t = crate::test_contracts::load(
            r#"kind: Agent
name: o
provides:
  - name: p
    forSome: [d]
    conditions: ["{{d}} ready", "{{x}} up"]
  - name: q
    forSome: [d]
    conditions: ["{{d}} nothing", "{{x}} up"]
---
kind: Agent
name: a
provides:
  - name: a up
  - name: b ready
"#,
        );
        // Beside a row that has offers: unfound for all its variables.
        assert_eq!(
            gap_of(&t.resolved().goal("p"), "{{x}} up"),
            Some(Gap::Unfound {
                variables: vec!["x".into()],
                holds_for_any: vec![],
            })
        );
        // Beside a row nothing names, in the other group: waiting.
        let q = t.resolved().goal("q");
        assert_eq!(gap_of(&q, "{{x}} up"), Some(Gap::Waiting));
        assert_eq!(
            gap_of(&q, "{{d}} nothing"),
            Some(Gap::Unfound {
                variables: vec!["d".into()],
                holds_for_any: vec![],
            })
        );
    }
}
