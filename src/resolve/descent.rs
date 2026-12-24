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
///
/// It also bounds each candidate search asked from an empty stack, by the
/// same rule: a search has an allowance of its own, of search nodes
/// finished without their answer being stored. A goal not kept that relied
/// on a search that ran out is marked too.
pub const MAX_QUESTION_WORK: usize = 256;

/// The longest goal the descent and the candidate search read, in bytes; a
/// gathered row's or a searched goal's length is that of its text with the
/// variables renamed ([`Pattern::canonical`]). A goal's text can double at
/// each step down (a promise whose condition repeats one of its name's
/// variables), so a single chain to the depth cap would build names no
/// machine can hold, before any of it finishes and counts as work. A longer
/// goal is refused, as one met out of work is
/// ([`Resolution::is_over_work_limit`]). A question goes on after it, with
/// one less of its work left; a search says it ran out.
/// See `docs/design/resolved-view.md`.
pub(super) const MAX_GOAL_LEN: usize = 4096;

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
    /// call an entry point (the view's `goal`, `goal_and_ran_out`, `want`,
    /// `loops`, `over_work_limit`, `kept_not_in_full`, `conditions`,
    /// `unnamable`, `propose` or `wants`), or it would wait on itself.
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
    /// be reused for the same goal elsewhere; and when something in it was
    /// refused, out of work or too long ([`MAX_GOAL_LEN`]).
    ///
    /// A goal found on the in-progress stack closes a loop, which is recorded
    /// in `state` ([`DescentState`]) as it is met.
    ///
    /// This is where a question starts: the goal gets a work allowance of
    /// its own ([`MAX_QUESTION_WORK`]), whatever `state` answered before.
    pub(super) fn resolve_goal(&self, goal: &str, state: &mut DescentState) -> (Resolution, bool) {
        state.work = Work::of_question();
        let (r, height) = self.descend(goal, goal.len(), state);
        (r, height.is_some())
    }

    /// [`Tracker::resolve_goal`], with how far below the goal its descent
    /// went in place of whether it stands on its own: `None` when it was
    /// cut short, else its height ([`Stored`]).
    ///
    /// `len` is the goal's length. For a condition too long to read, `goal`
    /// is only a short name for it ([`Condition`](super::condition::Condition)).
    pub(super) fn descend(
        &self,
        goal: &str,
        len: usize,
        state: &mut DescentState,
    ) -> (Resolution, Option<usize>) {
        match state.enter(goal, len) {
            Entry::OutOfWork | Entry::TooLong => return (refused(goal), None),
            // A promise that depends on itself, however far around, keeps
            // nothing.
            Entry::Loop(_) => return (Resolution::new(goal).with_gap(Gap::Loop), None),
            Entry::TooDeep => {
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
            Entry::Settled(known) => return (known.answer.clone(), Some(known.height)),
            Entry::Open => {}
        }

        state.in_progress.push(InProgress::goal(goal));
        let mut r = Resolution::new(goal);
        let mut height = Some(0);
        // Some promise's answer is uncertain because of the cap.
        let mut promise_cut_short = false;
        // Some promise matches the goal, whether or not it made an offer.
        let mut promised = false;
        // A candidate search for some promise's readings ran out of work.
        let mut searched_out = false;

        for (agent_name, variants) in self.each_working_agent() {
            for variant_agent in variants {
                for (behavior, bindings) in variant_agent.get_matching_provides(goal) {
                    promised = true;
                    // Once the question has run out, nothing more is tried:
                    // no reading, no candidate search. A promise with no
                    // conditions costs nothing and still counts.
                    if state.work.ran_out && !behavior.is_unconditional() {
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
                    let readings = self.readings(behavior, &bindings, &mut state.memo);
                    let (combinations, below, cut_short, out, passed_over) =
                        self.resolve_readings(&readings, state);
                    height = deepest(height, below);
                    promise_cut_short |= cut_short;
                    searched_out |= out;
                    for resolved_conditions in combinations {
                        // if all conditions are satisfied, add this as a satisfied Offer
                        if resolved_conditions.iter().all(|x| x.is_satisfied()) {
                            r = r.add_satisfying_offer(
                                Offer::new_conditional(agent_name, resolved_conditions)
                                    .with_bound(bound.clone())
                                    .made_by(promise.clone())
                                    .with_readings_passed_over(passed_over),
                            );
                        // otherwise, add this as an unsatisfied Offer
                        } else {
                            r = r.add_unsatisfying_offer(
                                Offer::new_conditional(agent_name, resolved_conditions)
                                    .with_bound(bound.clone())
                                    .made_by(promise.clone())
                                    .with_readings_passed_over(passed_over),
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
        // Not kept, and resting on a candidate search that ran out, or on a
        // condition marked so: what was not reached could have kept it.
        // Before the question itself runs out this mark comes only from a
        // search, or from a goal too long to read. Both are the same
        // whatever was asked first.
        let condition_marked = r.get_unsatisfying_offers().iter().any(|o| {
            o.get_resolved_conditions()
                .iter()
                .any(|c| c.is_over_work_limit())
        });
        if (searched_out || condition_marked) && !r.is_satisfied() {
            r = r.with_over_work_limit();
        }
        // Kept or not, a limit stopped something under it. What a question
        // that ran out passed over is added by `finish`.
        let mut offers = (r.get_satisfying_offers().iter()).chain(r.get_unsatisfying_offers());
        if searched_out
            || offers.any(|o| {
                o.get_resolved_conditions()
                    .iter()
                    .any(|c| c.is_not_in_full())
            })
        {
            r = r.with_not_in_full();
        }
        // No offers: nobody promises it, or every promise for it was passed
        // over once the question ran out (`finish` says so too).
        if !has_offers(&r) {
            let marked = r.is_over_work_limit();
            r = r.with_gap(if promised || marked {
                Gap::WorkLimit
            } else {
                Gap::Unpromised
            });
        }
        (state.finish(r, height), height)
    }
}

/// A goal or gathered row refused, out of work or too long to read
/// ([`MAX_GOAL_LEN`]): no offers, marked, and [`Gap::WorkLimit`].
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
    /// The goals and gathered rows on the way down to the one being
    /// resolved, outermost first.
    pub(super) in_progress: Vec<InProgress>,
    /// What earlier answers settled.
    pub(super) memo: Memo,
    /// Every loop met at a cycle guard, as the texts on it, each rotated to
    /// its smallest rotation ([`rotate_to_first`]), so each is held once.
    pub(super) loops: BTreeSet<Vec<String>>,
    /// What this question has used of its allowance.
    pub(super) work: Work,
}

/// The work one question or one candidate search has done, held against its
/// allowance ([`MAX_QUESTION_WORK`]) by [`guard`].
///
/// The two are counted alike but for a goal too long to read
/// ([`MAX_GOAL_LEN`]). It costs a question one of its work and does not end
/// it: the answer keeps a name for it, and one question may not hold any
/// number of those. A search's answer keeps no name, so there it counts
/// nothing, and the search says it ran out.
#[derive(Default)]
pub(super) struct Work {
    /// The walks finished whose answer was not stored, and in a question
    /// the goals refused as too long. The same whatever the memo holds:
    /// nothing above a refusal is stored.
    pub(super) count: usize,
    /// A question: some descent was refused, out of work. A search: some
    /// node was refused, out of work or too long to read.
    pub(super) ran_out: bool,
    /// Whether this is a search's work, not a question's.
    of_search: bool,
}

impl Work {
    pub(super) fn of_question() -> Work {
        Work::default()
    }

    pub(super) fn of_search() -> Work {
        Work {
            of_search: true,
            ..Work::default()
        }
    }
}

/// What [`guard`] says of a goal, gathered row or searched goal on the way
/// in.
pub(super) enum Entry<'a, T> {
    /// The allowance is used up: refused.
    OutOfWork,
    /// Its text is too long to read: refused.
    TooLong,
    /// It is already in progress, at this place on the stack.
    Loop(usize),
    /// The stack is at the depth cap.
    TooDeep,
    /// Answered before, by an answer that may stand in for this one.
    Settled(&'a Stored<T>),
    /// None of these: it is to be walked.
    Open,
}

/// The way into every walk: a goal's descent, a gathered row's and a node of
/// the candidate search. The one place its checks and their order are
/// written; each walk only decides what its answer looks like for each
/// [`Entry`].
///
/// `key` is the question asked, as `in_progress` and `settled` know it, and
/// `len` the length of its text in bytes, its variables renamed. The two
/// refusals come first, before the memo above all, so that a walk runs out
/// at the same place whatever the memo already holds.
pub(super) fn guard<'a, T>(
    key: &str,
    len: usize,
    in_progress: &[InProgress],
    work: &mut Work,
    settled: &'a HashMap<String, Stored<T>>,
) -> Entry<'a, T> {
    if work.count >= MAX_QUESTION_WORK {
        work.ran_out = true;
        return Entry::OutOfWork;
    }
    if len > MAX_GOAL_LEN {
        if work.of_search {
            work.ran_out = true;
        } else {
            work.count += 1;
        }
        return Entry::TooLong;
    }
    if let Some(at) = in_progress.iter().position(|e| e.key == key) {
        return Entry::Loop(at);
    }
    let depth = in_progress.len();
    if depth >= MAX_RESOLVE_DEPTH {
        return Entry::TooDeep;
    }
    match settled.get(key).filter(|s| s.reusable_at(depth)) {
        Some(known) => Entry::Settled(known),
        None => Entry::Open,
    }
}

/// The way out of every walk [`guard`] found open: it is no longer in
/// progress, and its answer is stored under its key and `height` when it
/// stands on its own, and counts as work when it does not (no `height`).
pub(super) fn leave<T: Clone>(
    answer: &T,
    height: Option<usize>,
    in_progress: &mut Vec<InProgress>,
    work: &mut Work,
    settled: &mut HashMap<String, Stored<T>>,
) {
    let done = in_progress.pop().expect("the walk left is in progress");
    match height {
        Some(height) => {
            let answer = answer.clone();
            settled.insert(done.key, Stored { answer, height });
        }
        None => work.count += 1,
    }
}

/// One goal or gathered row being resolved: the text it is shown by, and
/// the question it is, which is what the cycle guard compares. A goal's key
/// is its text. A gathered row's is its memo key (`gathered_key`: its text
/// and the parts filled in, apart from every goal), so two rows that only
/// read the same are two questions and neither stops the other. A searched
/// goal's is its renamed text and the parts filled in (`Pattern::key`).
pub(super) struct InProgress {
    text: String,
    key: String,
}

impl InProgress {
    pub(super) fn goal(goal: &str) -> InProgress {
        InProgress {
            text: goal.to_string(),
            key: goal.to_string(),
        }
    }

    /// A gathered row, or a goal the candidate search is on.
    pub(super) fn pattern(text: &str, key: String) -> InProgress {
        InProgress {
            text: text.to_string(),
            key,
        }
    }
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
    /// [`super::Resolved::over_work_limit`] and
    /// [`super::Resolved::kept_not_in_full`], once either is asked.
    pub(super) not_in_full: Option<NotInFull>,
}

/// The working behaviors and wants a limit stopped something under, each
/// list sorted, each once. No goal is in both.
#[derive(Clone)]
pub(super) struct NotInFull {
    /// Those not kept, and marked for it.
    pub(super) over_work_limit: Vec<String>,
    /// Those kept all the same.
    pub(super) kept: Vec<String>,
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
    /// The way into a descent, of a goal or a gathered row: [`guard`], on
    /// this question. The loop a goal in progress closes is recorded: the
    /// texts from that entry to the top of the stack.
    pub(super) fn enter(&mut self, key: &str, len: usize) -> Entry<'_, Resolution> {
        let entry = guard(
            key,
            len,
            &self.in_progress,
            &mut self.work,
            &self.memo.settled,
        );
        if let Entry::Loop(at) = entry {
            let texts: Vec<String> = self.in_progress[at..]
                .iter()
                .map(|e| e.text.clone())
                .collect();
            self.loops.insert(rotate_to_first(&texts));
        }
        entry
    }

    /// The way out of a descent's body: an answer not kept, in a question
    /// that has run out, says it was not resolved in full, and then
    /// [`leave`]. An answer that is kept is never marked. One so marked with
    /// no offers has [`Gap::WorkLimit`], whatever else was known: the mark
    /// and the reason are set together. Kept or not, it is not looked at in
    /// full: what was refused is under it, and its promises may have been
    /// passed over since.
    pub(super) fn finish(&mut self, mut r: Resolution, height: Option<usize>) -> Resolution {
        if self.work.ran_out {
            r = r.with_not_in_full();
            if !r.is_satisfied() {
                r = r.with_over_work_limit();
                if !has_offers(&r) {
                    r = r.with_gap(Gap::WorkLimit);
                }
            }
        }
        leave(
            &r,
            height,
            &mut self.in_progress,
            &mut self.work,
            &mut self.memo.settled,
        );
        r
    }

    /// The loops recorded so far, in sort order.
    #[cfg(test)]
    pub(super) fn loops(&self) -> Vec<Vec<String>> {
        self.loops.iter().cloned().collect()
    }
}

/// One loop rotated to its smallest rotation, the whole lists compared, so
/// the same loop entered at two different points comes out as one answer.
/// With no name repeated that begins at its first name in sort order; a
/// name can come twice (two gathered rows that read the same), and then the
/// names after it decide.
pub(crate) fn rotate_to_first(loop_goals: &[String]) -> Vec<String> {
    let from = |start: usize| loop_goals[start..].iter().chain(loop_goals[..start].iter());
    let start = (0..loop_goals.len())
        .min_by(|a, b| from(*a).cmp(from(*b)))
        .unwrap_or(0);
    from(start).cloned().collect()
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
        assert_eq!(state.work.count, super::MAX_RESOLVE_DEPTH);
        assert!(!state.work.ran_out);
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
        assert!(state.work.ran_out);
        // Refused at the limit: only the goals under way finish after it.
        assert!(state.work.count <= super::MAX_QUESTION_WORK + super::MAX_RESOLVE_DEPTH);
        assert!(!resolved.is_satisfied());
        assert!(resolved.is_over_work_limit());
        assert!(!t.memo().holds("a"));

        // The next question starts with an allowance of its own.
        t.add_agent(Agent::build("plain").with_provides(vec![Behavior::build("b1")]));
        let (resolved, _) = t.resolve_goal("b1x", &mut state);
        assert!(state.work.ran_out);
        assert!(resolved.is_over_work_limit());
        let (resolved, stands_alone) = t.resolve_goal("b1", &mut state);
        assert!(resolved.is_satisfied());
        assert!(!resolved.is_over_work_limit());
        // `b1` is also a name the grower answers, so it ran out all the same.
        assert!(state.work.ran_out);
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
        assert!(state.work.ran_out);
        assert!(unkept.is_over_work_limit());

        t.add_agent(Agent::build("zlast").with_provides(vec![Behavior::build("c on")]));
        let (kept, stands_alone) = t.resolve_goal("c on", &mut state);
        assert!(state.work.ran_out);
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

    use crate::resolve::descent::MAX_GOAL_LEN;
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
        // No valid one reaching this case was found, fuzzing about 250,000
        // condition groups (#26).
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
    fn a_search_that_ran_out_does_not_depend_on_what_was_asked_first() {
        // Issue #28's contract, with a goal whose own search is the row's,
        // asked from the other side: the marks and reasons are the same
        // whichever is asked first, and so is the serialized form.
        let contract = || {
            let mut t = crate::test_contracts::load(crate::test_contracts::SELF_MATCHING_SEARCH);
            t.add_agent(
                Agent::build("q").with_provides(vec![Behavior::build("other")
                    .with_for_some(vec!["b".into()])
                    .with_conditions(vec![String::from("1 p {{b}}")])]),
            );
            t
        };
        same_whatever_was_asked_first(&contract, &["goal", "other"]);
        let serialized =
            |t: &Tracker, goal: &str| serde_json::to_string(&t.resolved().goal(goal)).unwrap();
        let t = contract();
        let other_first = (serialized(&t, "other"), serialized(&t, "goal"));
        let t = contract();
        let goal_first = (serialized(&t, "goal"), serialized(&t, "other"));
        assert_eq!(other_first.0, goal_first.1);
        assert_eq!(other_first.1, goal_first.0);
        assert!(goal_first.0.contains("\"over_work_limit\":true"));
    }

    #[test]
    fn a_search_out_of_nodes_does_not_depend_on_what_was_asked_first() {
        // The row's search runs out on its node allowance, never on the
        // length of a goal. `other` asks the same search under another
        // variable name, and `1 p 2` descends the same promise.
        let contract = || {
            let mut t = crate::test_contracts::load(crate::test_contracts::SEARCH_OUT_OF_NODES);
            t.add_agent(
                Agent::build("q").with_provides(vec![Behavior::build("other")
                    .with_for_some(vec!["b".into()])
                    .with_conditions(vec![String::from("1 p {{b}}")])]),
            );
            t
        };
        same_whatever_was_asked_first(&contract, &["goal", "other", "1 p 2"]);
        let serialized =
            |t: &Tracker, goal: &str| serde_json::to_string(&t.resolved().goal(goal)).unwrap();
        let t = contract();
        let other_first = (serialized(&t, "other"), serialized(&t, "goal"));
        let t = contract();
        let goal_first = (serialized(&t, "goal"), serialized(&t, "other"));
        assert_eq!(other_first.0, goal_first.1);
        assert_eq!(other_first.1, goal_first.0);
        assert!(goal_first.0.contains("\"over_work_limit\":true"));

        // The want: the same answer cold, and after everything else.
        let t = contract();
        let cold = t.resolved().want("u", "goal");
        assert!(cold.is_over_work_limit());
        let t = contract();
        for goal in ["1 p 2", "other", "goal"] {
            t.resolved().goal(goal);
        }
        let warm = t.resolved().want("u", "goal");
        assert_eq!(warm, cold);
        assert_eq!(
            serde_json::to_string(&warm).unwrap(),
            serde_json::to_string(&cold).unwrap()
        );
        assert_eq!(
            t.resolved().over_work_limit(),
            vec!["goal".to_string(), "other".to_string()]
        );
    }

    #[test]
    fn a_row_nothing_names_met_again_on_its_own_text_is_unfound() {
        // `by-self`'s row names `web/prod reads R1` (through `{{!self}}`),
        // which needs `by-hand`, whose row has the same text: another
        // question, so not stopped, and written out by hand it names
        // nothing, wherever met.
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

    // --- A row is stopped only by the same question (issue #24) ---------

    /// Issue #24's example. The row `web/{{env}} reads R1` is asked two
    /// ways: with `web` filled in through `{{!self}}` (`by-self`), which
    /// names `web/prod reads R1` and `web/dev reads R1`, and written out by
    /// hand (`by-hand`), which names only `web/dev reads R1`. No loop:
    /// `web/dev reads R1` needs something nobody promises.
    const SAME_TEXT_TWO_QUESTIONS: &str = r#"kind: Agent
name: web
provides:
  - name: by-self
    forSome: [env]
    conditions: ["{{!self}}/{{env}} reads R1"]
  - name: by-hand
    forSome: [env]
    conditions: ["web/{{env}} reads R1"]
---
kind: Agent
name: P
provides:
  - name: "{{who}}/prod reads R1"
    conditions: [by-hand]
  - name: "web/dev reads R1"
    conditions: [nothing-here]
"#;

    /// The same, but `web/dev reads R1` needs `by-self`: a loop through
    /// both rows, `by-self` → the row filled in → `web/prod reads R1` →
    /// `by-hand` → the row written by hand → `web/dev reads R1` →
    /// `by-self`. The row filled in also names `web/dev reads R1` itself,
    /// which is a second, shorter loop.
    const A_LOOP_THROUGH_BOTH_ROWS: &str = r#"kind: Agent
name: web
provides:
  - name: by-self
    forSome: [env]
    conditions: ["{{!self}}/{{env}} reads R1"]
  - name: by-hand
    forSome: [env]
    conditions: ["web/{{env}} reads R1"]
---
kind: Agent
name: P
provides:
  - name: "{{who}}/prod reads R1"
    conditions: [by-hand]
  - name: "web/dev reads R1"
    conditions: [by-self]
"#;

    const THE_ROW: &str = "web/{{env}} reads R1";

    /// Every resolution in `r` named `name`, outermost first.
    fn named<'a>(r: &'a Resolution, name: &str) -> Vec<&'a Resolution> {
        fn walk<'a>(r: &'a Resolution, name: &str, out: &mut Vec<&'a Resolution>) {
            if r.get_behavior_name() == name {
                out.push(r);
            }
            for offer in r
                .get_satisfying_offers()
                .iter()
                .chain(r.get_unsatisfying_offers())
            {
                for condition in offer.get_resolved_conditions() {
                    walk(condition, name, out);
                }
            }
        }
        let mut out = vec![];
        walk(r, name, &mut out);
        out
    }

    fn strings(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn a_row_is_not_stopped_by_another_that_only_reads_the_same() {
        let load = || crate::test_contracts::load(SAME_TEXT_TWO_QUESTIONS);
        let cold = load().resolved().goal("by-self");
        let t = load();
        t.resolved().goal("by-hand");
        let after = t.resolved().goal("by-self");
        assert_eq!(after, cold);
        assert_eq!(
            serde_json::to_string(&after).unwrap(),
            serde_json::to_string(&cold).unwrap()
        );
        assert_eq!(gaps(&after), gaps(&cold));

        // Under `by-self`: its own row, and below `web/prod reads R1` and
        // `by-hand`, the row written by hand, with the one offer it has
        // asked on its own.
        for by_self in [&cold, &after] {
            let rows = named(by_self, THE_ROW);
            assert_eq!(rows.len(), 2);
            let by_hand = rows[1];
            assert_eq!(by_hand.gap(), None);
            assert!(by_hand.get_satisfying_offers().is_empty());
            let offers = by_hand.get_unsatisfying_offers();
            assert_eq!(offers.len(), 1);
            assert_eq!(offers[0].get_behavior(), Some("web/dev reads R1"));
            assert!(gaps(by_self)
                .iter()
                .all(|(_, gap, _)| gap != &Some(Gap::Loop)));
            assert_eq!(gap_of(by_self, "nothing-here"), Some(Gap::Unpromised));
        }
        let alone = load().resolved().goal("by-hand");
        assert_eq!(named(&alone, THE_ROW)[0], named(&cold, THE_ROW)[1]);
    }

    #[test]
    fn two_rows_that_only_read_the_same_are_no_loop() {
        let load = || crate::test_contracts::load(SAME_TEXT_TWO_QUESTIONS);
        assert!(load().resolved().loops().is_empty());
        for first in ["by-self", "by-hand"] {
            let t = load();
            t.resolved().goal(first);
            assert!(t.resolved().loops().is_empty(), "{} first", first);
        }
        // Nor does either question meet one, asked on its own.
        for goal in ["by-self", "by-hand"] {
            let mut state = resolve::DescentState::default();
            load().resolve_goal(goal, &mut state);
            assert!(state.loops().is_empty(), "{}", goal);
        }
    }

    #[test]
    fn a_loop_through_two_rows_that_read_the_same_lists_the_text_twice() {
        let load = || crate::test_contracts::load(A_LOOP_THROUGH_BOTH_ROWS);
        let through_both = strings(&[
            "by-hand",
            THE_ROW,
            "web/dev reads R1",
            "by-self",
            THE_ROW,
            "web/prod reads R1",
        ]);
        // The row filled in names `web/dev reads R1` too.
        let short = strings(&["by-self", THE_ROW, "web/dev reads R1"]);
        let expected = vec![through_both.clone(), short];

        assert_eq!(load().resolved().loops(), expected);
        for first in ["by-self", "by-hand"] {
            let t = load();
            let asked = t.resolved().goal(first);
            assert!(!asked.is_satisfied());
            assert!(
                gaps(&asked)
                    .iter()
                    .any(|(_, gap, _)| gap == &Some(Gap::Loop)),
                "{} first: {:?}",
                first,
                gaps(&asked)
            );
            assert_eq!(t.resolved().loops(), expected, "{} first", first);
        }

        // Entered at any goal on it, the loop is recorded once and the same.
        for entry in [
            "by-self",
            "by-hand",
            "web/dev reads R1",
            "web/prod reads R1",
        ] {
            let mut state = resolve::DescentState::default();
            let (r, stands_alone) = load().resolve_goal(entry, &mut state);
            assert!(!stands_alone);
            assert!(!r.is_satisfied());
            let met: Vec<_> = state
                .loops()
                .into_iter()
                .filter(|l| l.len() == through_both.len())
                .collect();
            assert_eq!(met, vec![through_both.clone()], "entered at {}", entry);
        }
    }

    #[test]
    fn a_row_meeting_itself_with_the_same_parts_filled_in_is_a_loop() {
        // Both rows are filled in through `{{!self}}`: one question. Under
        // `by-self` it names `web/prod reads R1`, which needs `also-self`,
        // whose row is the one in progress.
        let t = crate::test_contracts::load(
            r#"kind: Agent
name: web
provides:
  - name: by-self
    forSome: [env]
    conditions: ["{{!self}}/{{env}} reads R1"]
  - name: also-self
    forSome: [env]
    conditions: ["{{!self}}/{{env}} reads R1"]
---
kind: Agent
name: P
provides:
  - name: "web/prod reads R1"
    conditions: [also-self]
"#,
        );
        let mut state = resolve::DescentState::default();
        let (by_self, stands_alone) = t.resolve_goal("by-self", &mut state);
        assert!(!stands_alone);
        let rows = named(&by_self, THE_ROW);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].gap(), None, "the outer row has an offer");
        assert_eq!(rows[1].gap(), Some(&Gap::Loop));
        assert!(!has_any_offer(rows[1]));
        assert_eq!(
            state.loops(),
            vec![strings(&["also-self", THE_ROW, "web/prod reads R1"])]
        );
    }

    fn has_any_offer(r: &Resolution) -> bool {
        !r.get_satisfying_offers().is_empty() || !r.get_unsatisfying_offers().is_empty()
    }

    #[test]
    fn a_loop_with_a_repeated_name_is_rotated_alike_from_every_entry() {
        // The smallest name comes twice: the first one found is not enough
        // to tell where the loop begins.
        for looped in [
            strings(&["a", "x", "a", "b"]),
            strings(&["row", "n1", "h", "row", "n2", "s"]),
            strings(&["a", "b", "a", "b"]),
            strings(&["a", "a", "b", "a", "c"]),
        ] {
            let canonical = super::rotate_to_first(&looped);
            for at in 0..looped.len() {
                let mut entered = looped[at..].to_vec();
                entered.extend_from_slice(&looped[..at]);
                assert_eq!(super::rotate_to_first(&entered), canonical, "{:?}", entered);
            }
        }
        assert_eq!(
            super::rotate_to_first(&strings(&["b", "a", "x", "a"])),
            strings(&["a", "b", "a", "x"])
        );
        // With no name repeated: from its first name in sort order.
        assert_eq!(
            super::rotate_to_first(&strings(&["c", "a", "b"])),
            strings(&["a", "b", "c"])
        );
        assert!(super::rotate_to_first(&[]).is_empty());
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

    /// A promise whose conditions each write one of its name's variables
    /// twice, and a want for it: `a` (#29).
    fn doubler(conditions: &[&str]) -> Agent {
        Agent::build("a")
            .with_provides(vec![Behavior::build("{{w}} p {{v}}")
                .with_conditions(conditions.iter().map(|c| c.to_string()).collect())])
            .with_wants(vec![Behavior::build("1 p 2")])
    }

    #[test]
    fn a_goal_whose_name_doubles_is_refused_by_its_length() {
        // One chain of ever longer names. It stops at the first one over the
        // limit, long before the depth cap.
        let build = || {
            let mut t = Tracker::new();
            t.add_agent(doubler(&["{{v}} p {{w}} q {{w}}"]));
            t
        };
        let t = build();
        let (goal, ran_out) = t.resolved().goal_and_ran_out("1 p 2");
        assert!(!goal.is_satisfied());
        assert!(goal.is_over_work_limit());
        assert!(!ran_out, "a length refusal does not end the question");
        let ends = gaps(&goal);
        assert_eq!(ends.len(), 1);
        // Shown by its start and its length.
        let (name, gap, marked) = &ends[0];
        assert!(name.starts_with("2 q 2 q 2 q 2"), "{}", name);
        assert!(name.ends_with(" bytes)"), "{}", name);
        assert!(name.len() < 100);
        assert_eq!((gap, marked), (&Some(Gap::WorkLimit), &true));

        // Named by `validate`, and the want's first cause.
        assert_eq!(t.resolved().over_work_limit(), vec!["1 p 2"]);
        assert_eq!(
            t.problems(),
            vec![crate::contract::SetProblem::OverWorkLimit("1 p 2".into())]
        );
        let rows = crate::query::unsatisfied(&t, crate::query::QueryOptions::default());
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].causes[0].kind,
            crate::query::CauseKind::WorkLimit,
            "{:?}",
            rows[0].causes
        );

        // The same whatever was asked first.
        let warm = build();
        warm.resolved().goal("2 p 1 q 1");
        warm.resolved().goal("1 q 1 p 2 q 2");
        let again = warm.resolved().goal("1 p 2");
        assert_eq!(again, goal);
        assert_eq!(gaps(&again), ends);
    }

    #[test]
    fn names_that_double_two_ways_stop_at_the_work_limit() {
        // Each name needs two longer ones, all different. None of them is
        // stored, so each counts as work and the question ends.
        let mut t = Tracker::new();
        t.add_agent(doubler(&["{{v}} p {{w}} q {{w}}", "{{v}} p {{w}} r {{w}}"]));
        let mut state = resolve::DescentState::default();
        let (goal, stands_alone) = t.resolve_goal("1 p 2", &mut state);
        assert!(!stands_alone);
        assert!(goal.is_over_work_limit());
        assert!(state.work.ran_out);
        assert!(state.work.count <= super::MAX_QUESTION_WORK + super::MAX_RESOLVE_DEPTH);
    }

    #[test]
    fn a_question_holds_only_so_many_names_too_long() {
        // One promise needing more too-long names than a question has work:
        // each refusal counts, and the rest are refused for the work. A
        // sibling after them is not reached.
        let mut conditions: Vec<String> = (0..2 * super::MAX_QUESTION_WORK)
            .map(|i| format!("{} {}", i, "x".repeat(MAX_GOAL_LEN)))
            .collect();
        conditions.push(String::from("b"));
        let mut t = Tracker::new();
        t.add_agent(
            Agent::build("a")
                .with_provides(vec![Behavior::build("top").with_conditions(conditions)]),
        );
        t.add_agent(Agent::build("z").with_provides(vec![Behavior::build("b")]));
        let ask = |t: &Tracker| {
            let mut state = resolve::DescentState::default();
            let (top, _) = t.resolve_goal("top", &mut state);
            (gaps(&top), state.work.count, state.work.ran_out)
        };
        let (ends, work, ran_out) = ask(&t);
        assert!(ran_out);
        // The refusals, and `top` itself on the way out.
        assert_eq!(work, super::MAX_QUESTION_WORK + 1);
        assert_eq!(ends.last().unwrap().0, "b");
        // The same once `b` is stored.
        assert!(t.resolved().goal("b").is_satisfied());
        let (top, warm_out) = t.resolved().goal_and_ran_out("top");
        assert!(warm_out);
        assert_eq!(gaps(&top), ends);
    }

    #[test]
    fn a_goal_just_at_the_length_limit_is_read() {
        let mut t = Tracker::new();
        t.add_agent(Agent::build("a").with_provides(vec![Behavior::build("{{x}} up")]));
        let at_limit = format!("{} up", "x".repeat(MAX_GOAL_LEN - " up".len()));
        assert_eq!(at_limit.len(), MAX_GOAL_LEN);
        assert!(t.resolved().goal(&at_limit).is_satisfied());
        // One byte more is refused, whoever promises it.
        let refused = t.resolved().goal(&format!("x{}", at_limit));
        assert!(!refused.is_satisfied());
        assert!(refused.is_over_work_limit());
        assert_eq!(refused.gap(), Some(&Gap::WorkLimit));
    }

    #[test]
    fn a_goal_too_long_does_not_stop_its_siblings() {
        let long = "x".repeat(MAX_GOAL_LEN + 1);
        let mut t = Tracker::new();
        t.add_agent(Agent::build("a").with_provides(vec![
            Behavior::build("kept").with_conditions(vec![long.clone(), String::from("b")]),
            Behavior::build("not kept").with_conditions(vec![long.clone(), String::from("b")]),
        ]));
        t.add_agent(
            Agent::build("z").with_provides(vec![Behavior::build("b"), Behavior::build("kept")]),
        );
        let goal = t.resolved().goal("not kept");
        assert!(goal.is_over_work_limit());
        let conditions = goal.get_unsatisfying_offers()[0].get_resolved_conditions();
        assert_eq!(conditions[0].gap(), Some(&Gap::WorkLimit));
        assert!(conditions[1].is_satisfied());

        // Kept by another promise, a goal is never marked.
        let kept = t.resolved().goal("kept");
        assert!(kept.is_satisfied());
        assert!(!kept.is_over_work_limit());
        // The long name is a behavior of its own, written as a condition.
        assert_eq!(
            t.resolved().over_work_limit(),
            vec!["not kept".to_string(), long]
        );
    }

    #[test]
    fn a_gathered_row_is_measured_with_its_variables_renamed() {
        // Renamed, `{{_0}}`, whatever the variable is called.
        for variable in ["a", "_0", "a_much_longer_name"] {
            for (extra, gap) in [
                (
                    0,
                    Gap::Unfound {
                        variables: vec![variable.to_string()],
                        holds_for_any: vec![],
                    },
                ),
                (1, Gap::WorkLimit),
            ] {
                let text = "x".repeat(MAX_GOAL_LEN - "{{_0}} ".len() + extra);
                let mut t = Tracker::new();
                t.add_agent(
                    Agent::build("p").with_provides(vec![Behavior::build("top")
                        .with_for_some(vec![variable.to_string()])
                        .with_conditions(vec![format!("{{{{{}}}}} {}", variable, text)])]),
                );
                let top = t.resolved().goal("top");
                let row = &top.get_unsatisfying_offers()[0].get_resolved_conditions()[0];
                assert_eq!(row.gap(), Some(&gap), "{} {}", variable, extra);
                assert_eq!(top.is_over_work_limit(), extra == 1);
            }
        }
    }

    /// Every name in the answer, once for each place it is in.
    fn names(r: &Resolution) -> Vec<&str> {
        let mut out = vec![r.get_behavior_name()];
        let satisfying = r.get_satisfying_offers().iter();
        for offer in satisfying.chain(r.get_unsatisfying_offers()) {
            for condition in offer.get_resolved_conditions() {
                out.extend(names(condition));
            }
        }
        out
    }

    /// Agent `a`, promising `go {{w}}` when `conditions` hold for some
    /// `declared`, and agent `u`, promising each of `ups` for u00, u01, ...
    fn many_values(conditions: Vec<String>, declared: &[&str], ups: &[&str], n: usize) -> Tracker {
        let mut t = Tracker::new();
        t.add_agent(
            Agent::build("a").with_provides(vec![Behavior::build("go {{w}}")
                .with_for_some(declared.iter().map(|v| v.to_string()).collect())
                .with_conditions(conditions)]),
        );
        let up = |i: usize| {
            ups.iter()
                .map(move |up| Behavior::build(&format!("u{:02} {}", i, up)))
        };
        t.add_agent(Agent::build("u").with_provides((0..n).flat_map(up).collect()));
        t
    }

    /// `n` conditions, each `{{w}}` five times over and then `end`.
    fn long_conditions(n: usize, end: &str) -> Vec<String> {
        let long = vec!["{{w}}"; 5].join("-");
        (0..n).map(|i| format!("n{} {}{}", i, long, end)).collect()
    }

    #[test]
    fn conditions_too_long_that_share_a_variable_are_never_built() {
        // Issue #82's `tied.yaml`, smaller. Every reading fills its value
        // into 20 conditions too long to read, and `{{q}}`, which nothing
        // declares, is searched for in each reading.
        let mut conditions = long_conditions(20, " {{z}}");
        conditions.extend(["{{z}} is up", "{{z}} is ok", "{{z}} for {{q}}"].map(String::from));
        let t = many_values(conditions, &["z"], &["is up", "is ok"], 64);
        let goal = format!("go {}", "x".repeat(4000));
        let mut state = resolve::DescentState::default();
        let (go, _) = t.resolve_goal(&goal, &mut state);
        assert!(go.is_over_work_limit());
        assert!(state.work.ran_out);
        // 20 refused in each reading: the question runs out in the 13th.
        assert_eq!(go.get_unsatisfying_offers().len(), 13);
        let refused = &go.get_unsatisfying_offers()[1].get_resolved_conditions()[0];
        let shown = format!("n0 {}… (20011 bytes)", "x".repeat(61));
        assert_eq!(refused.get_behavior_name(), shown);
        assert_eq!(refused.get_bound(), &[(3, 64)]);
        assert_eq!(refused.gap(), Some(&Gap::WorkLimit));
        assert!(names(&go).iter().all(|n| n.len() <= MAX_GOAL_LEN));
        assert!(names(&go).iter().map(|n| n.len()).sum::<usize>() < 40_000);

        // The readings after that are never built, so nothing is searched
        // for them.
        let searched = |z: &str| {
            state
                .memo
                .searched
                .contains_key(&format!("{} for {{{{_0}}}}\u{0}0-3", z))
        };
        assert!(searched("u12"));
        assert!(!searched("u13"));

        // The same once everything else is stored.
        t.resolved().over_work_limit();
        let warm = t.resolved().goal(&goal);
        assert_eq!(warm, go);
        assert_eq!(gaps(&warm), gaps(&go));
    }

    #[test]
    fn conditions_too_long_beside_a_variable_are_short_in_every_offer() {
        // Issue #82's `beside.yaml`, smaller: an offer for each value, each
        // with the long conditions beside it.
        let mut conditions = long_conditions(20, "");
        conditions.extend(["{{z}} is up", "{{z}} is ok"].map(String::from));
        let t = many_values(conditions, &["z"], &["is up", "is ok"], 64);
        let (go, ran_out) = t
            .resolved()
            .goal_and_ran_out(&format!("go {}", "x".repeat(4000)));
        assert!(go.is_over_work_limit());
        assert!(!ran_out);
        assert_eq!(go.get_unsatisfying_offers().len(), 64);
        assert!(names(&go).iter().all(|n| n.len() <= MAX_GOAL_LEN));
        assert!(names(&go).iter().map(|n| n.len()).sum::<usize>() < 64 * 20 * 100);
    }

    #[test]
    fn a_chain_with_a_condition_too_long_at_every_level_holds_none_of_them() {
        // Down to the depth cap, every level under way at once.
        let long = vec!["{{w}}"; 50].join("-");
        let mut t = Tracker::new();
        t.add_agent(Agent::build("a").with_provides(vec![
            Behavior::build("go {{w}}").with_conditions(vec![long, String::from("go {{w}}a")]),
        ]));
        let (go, ran_out) = t
            .resolved()
            .goal_and_ran_out(&format!("go {}", "x".repeat(4000)));
        assert!(go.is_over_work_limit());
        assert!(!ran_out);
        let names = names(&go);
        assert_eq!(names.len(), 1 + 2 * super::MAX_RESOLVE_DEPTH);
        assert!(names.iter().all(|n| n.len() <= MAX_GOAL_LEN));
        let goals = (super::MAX_RESOLVE_DEPTH + 1) * MAX_GOAL_LEN;
        assert!(names.iter().map(|n| n.len()).sum::<usize>() < goals + 100 * names.len());
    }

    #[test]
    fn readings_of_conditions_just_under_the_limit_are_taken_in_order() {
        // 289 pairs of values for two variables, so as many readings of
        // conditions of nearly 4,000 bytes. 256 are kept, by their text.
        let mut conditions: Vec<String> = (0..3)
            .map(|i| format!("n{} {{{{w}}}} {{{{b}}}} {{{{a}}}}", i))
            .collect();
        conditions.push(String::from("{{a}} with {{b}}"));
        let pairs: Vec<String> = (0..17).map(|i| format!("with u{:02}", i)).collect();
        let pairs: Vec<&str> = pairs.iter().map(String::as_str).collect();
        let t = many_values(conditions, &["a", "b"], &pairs, 17);
        let go = t.resolved().goal(&format!("go {}", "x".repeat(3980)));
        assert!(go.is_cut_short());
        assert!(!go.is_over_work_limit());
        let offers = go.get_unsatisfying_offers();
        assert_eq!(offers.len(), 256);
        for (i, offer) in offers.iter().enumerate() {
            let first = offer.get_resolved_conditions()[0].get_behavior_name();
            // `{{b}}` comes first in the text.
            let values = format!(" u{:02} u{:02}", i / 17, i % 17);
            assert!(first.ends_with(&values), "{} {}", i, &first[3980..]);
        }
    }

    #[test]
    fn each_name_too_long_a_row_could_have_counts_as_work() {
        // Two names of 6,007 bytes that differ only at the end of `x`, and
        // so are shown alike.
        let value = |end: &str| format!("{}{}", "x".repeat(3000), end);
        let mut t = Tracker::new();
        t.add_agent(Agent::build("a").with_provides(vec![
            Behavior::build("top")
                .with_for_some(vec!["x".into()])
                .with_conditions(vec!["{{x}} and {{x}}".into()]),
            Behavior::build("{{y}} and {{y}}").with_conditions(vec!["{{y}} is up".into()]),
            Behavior::build(&format!("{} is up", value("1"))),
            Behavior::build(&format!("{} is up", value("2"))),
        ]));
        let mut state = resolve::DescentState::default();
        let (top, _) = t.resolve_goal("top", &mut state);
        let row = &top.get_unsatisfying_offers()[0].get_resolved_conditions()[0];
        assert_eq!(row.gap(), Some(&Gap::WorkLimit));
        assert!(top.is_over_work_limit());
        // The two names, the row and the goal.
        assert_eq!(state.work.count, 4);
    }

    #[test]
    fn a_behavior_named_like_a_short_name_is_not_taken_for_one() {
        // The second name is the short name of the first, which is found
        // first and is too long to read. The second is kept all the same.
        let long = format!("q is {}", "z".repeat(5000));
        let named = format!("q is {}… (5005 bytes)", "z".repeat(59));
        let mut t = Tracker::new();
        t.add_agent(Agent::build("a").with_provides(vec![Behavior::build("top")
            .with_for_some(vec!["x".into(), "y".into()])
            .with_conditions(vec!["{{x}} is {{y}}".into()])]));
        t.add_agent(
            Agent::build("u").with_provides(vec![Behavior::build(&long), Behavior::build(&named)]),
        );
        let top = t.resolved().goal("top");
        assert!(top.is_satisfied());
        let row = &top.get_satisfying_offers()[0].get_resolved_conditions()[0];
        assert_eq!(
            row.get_satisfying_offers()[0].get_behavior(),
            Some(&named[..])
        );
    }
}

/// The one guard's checks and their order ([`guard`]).
#[cfg(test)]
mod guard_tests {
    use super::*;

    /// What [`guard`] said, by name; a settled answer by its height.
    #[derive(Debug, PartialEq)]
    enum Said {
        OutOfWork,
        TooLong,
        Loop(usize),
        TooDeep,
        Settled(usize),
        Open,
    }

    /// One way in, for the key `k`.
    #[derive(Clone, Copy)]
    struct Case {
        count: usize,
        len: usize,
        /// How many are in progress, and which of them is `k` itself.
        depth: usize,
        loop_at: Option<usize>,
        /// The height `k` is settled at.
        settled: Option<usize>,
    }

    const OPEN: Case = Case {
        count: 0,
        len: 1,
        depth: 2,
        loop_at: None,
        settled: None,
    };

    /// The guard on `case`, and the work's count and `ran_out` after it.
    fn ask(case: Case, mut work: Work) -> (Said, usize, bool) {
        work.count = case.count;
        let in_progress: Vec<InProgress> = (0..case.depth)
            .map(|i| match case.loop_at {
                Some(at) if at == i => InProgress::goal("k"),
                _ => InProgress::goal(&format!("g{}", i)),
            })
            .collect();
        let settled: HashMap<String, Stored<()>> = case
            .settled
            .map(|height| ("k".to_string(), Stored { answer: (), height }))
            .into_iter()
            .collect();
        let said = match guard("k", case.len, &in_progress, &mut work, &settled) {
            Entry::OutOfWork => Said::OutOfWork,
            Entry::TooLong => Said::TooLong,
            Entry::Loop(at) => Said::Loop(at),
            Entry::TooDeep => Said::TooDeep,
            Entry::Settled(known) => Said::Settled(known.height),
            Entry::Open => Said::Open,
        };
        (said, work.count, work.ran_out)
    }

    #[test]
    fn each_check_stops_a_walk_and_the_first_that_applies_is_given() {
        let out = MAX_QUESTION_WORK;
        let long = MAX_GOAL_LEN + 1;
        let cap = MAX_RESOLVE_DEPTH;
        #[rustfmt::skip]
        let cases = [
            // Each on its own, and just short of it.
            ("open", OPEN, Said::Open),
            ("out of work", Case { count: out, ..OPEN }, Said::OutOfWork),
            ("work left", Case { count: out - 1, ..OPEN }, Said::Open),
            ("too long", Case { len: long, ..OPEN }, Said::TooLong),
            ("at the length", Case { len: long - 1, ..OPEN }, Said::Open),
            ("loop", Case { loop_at: Some(1), ..OPEN }, Said::Loop(1)),
            ("too deep", Case { depth: cap, ..OPEN }, Said::TooDeep),
            ("at the last depth", Case { depth: cap - 1, ..OPEN }, Said::Open),
            ("settled, fits", Case { settled: Some(cap - 3), ..OPEN }, Said::Settled(cap - 3)),
            ("settled, does not fit", Case { settled: Some(cap - 2), ..OPEN }, Said::Open),
            // Two at once: the order.
            ("out of work, too long", Case { count: out, len: long, ..OPEN }, Said::OutOfWork),
            ("out of work, loop", Case { count: out, loop_at: Some(0), ..OPEN }, Said::OutOfWork),
            ("out of work, too deep", Case { count: out, depth: cap, ..OPEN }, Said::OutOfWork),
            ("out of work, settled", Case { count: out, settled: Some(0), ..OPEN }, Said::OutOfWork),
            ("too long, loop", Case { len: long, loop_at: Some(0), ..OPEN }, Said::TooLong),
            ("too long, too deep", Case { len: long, depth: cap, ..OPEN }, Said::TooLong),
            ("too long, settled", Case { len: long, settled: Some(0), ..OPEN }, Said::TooLong),
            ("loop, too deep", Case { loop_at: Some(3), depth: cap, ..OPEN }, Said::Loop(3)),
            ("loop, settled", Case { loop_at: Some(0), settled: Some(0), ..OPEN }, Said::Loop(0)),
            ("too deep, settled", Case { depth: cap, settled: Some(0), ..OPEN }, Said::TooDeep),
        ];
        for (name, case, said) in cases {
            // A question and a search differ only in what too long costs.
            let (question, search) = match said {
                Said::OutOfWork => ((case.count, true), (case.count, true)),
                Said::TooLong => ((case.count + 1, false), (case.count, true)),
                _ => ((case.count, false), (case.count, false)),
            };
            let expected = (said, question.0, question.1);
            assert_eq!(ask(case, Work::of_question()), expected, "{}", name);
            let expected = (expected.0, search.0, search.1);
            assert_eq!(ask(case, Work::of_search()), expected, "{}", name);
        }
    }

    #[test]
    fn a_walk_left_is_stored_or_counted_never_both() {
        for (height, count) in [(Some(3), 0), (None, 1)] {
            let mut in_progress = vec![InProgress::goal("above"), InProgress::goal("k")];
            let mut work = Work::of_question();
            let mut settled: HashMap<String, Stored<()>> = HashMap::new();
            leave(&(), height, &mut in_progress, &mut work, &mut settled);
            assert_eq!(in_progress.len(), 1);
            assert_eq!(work.count, count);
            assert!(!work.ran_out);
            assert_eq!(settled.get("k").map(|s| s.height), height);
            assert_eq!(settled.len(), 1 - count);
        }
    }
}
