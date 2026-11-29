use super::readings::as_reached_by;
use super::search::Proposals;
use super::view::ResolvedWant;
use super::{Offer, Resolution};
use crate::components::Pattern;
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

/// How deep a chain of conditions may go before resolution stops descending.
/// The cycle guard catches a goal that comes back around to itself; this
/// catches a chain that keeps naming something new, which a parameterized
/// condition can do indefinitely.
pub(super) const MAX_RESOLVE_DEPTH: usize = 64;

impl crate::Tracker {
    // As a rule of thumb:
    // - satisfied conditions will result in an Offer
    // - unsatisfied conditions will result in an Resolution
    pub fn resolve(&self, behavior_name: &str) -> Resolution {
        self.with_state(|state| self.resolve_goal(behavior_name, state).0)
    }

    /// [`Tracker::resolve`] for a want as `agent` declares it, so that the
    /// answer also knows which parts of the want the agent's own
    /// `{{!self}}` or Instance binding filled in
    /// ([`Resolution::marked_name`]). The offers are the same either way.
    pub fn resolve_want(&self, agent: &str, want: &str) -> Resolution {
        let resolved = self.resolve(want);
        match self.declared_want(agent, want) {
            Some(pattern) => as_reached_by(resolved, pattern),
            None => resolved,
        }
    }

    /// `want` as `agent` wrote it, when the agent wants it and a
    /// substitution filled part of it in.
    fn declared_want(&self, agent: &str, want: &str) -> Option<&Pattern> {
        self.working_agents.get(agent)?.iter().find_map(|variant| {
            variant
                .wants()
                .iter()
                .map(|w| w.get_name_pattern())
                .find(|p| p.source() == want && p.has_bound())
        })
    }

    /// `want` as `agent` wants it, with what the agent's own `{{!self}}` or
    /// Instance binding filled in wrapped in `<>`: `<A1> reads R1`. The same
    /// text as [`Tracker::resolve_want`]'s [`Resolution::marked_name`],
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

    /// Every circular dependency the contract holds, as the loop of goals that
    /// comes back around to itself.
    ///
    /// [`Tracker::resolve`] keeps nothing from a promise that depends on
    /// itself: the guard returns an empty resolution, which reads exactly like
    /// nobody having promised the goal at all. That is the right answer — a
    /// circular promise keeps nothing — but it is not the whole story, and this
    /// is what tells the two apart for anything that wants to say so.
    ///
    /// Each loop is listed once, rotated to start at its first name in sort
    /// order so that the same loop reached from two different goals is
    /// recognized as one. The loop closes back on its first entry: `["b1",
    /// "b2"]` is b1 depending on b2 depending on b1.
    ///
    /// The loops are the ones the descent records as it meets them: every
    /// working behavior is resolved, in sort order, with one shared
    /// [`DescentState`], and what it recorded is read back. Only the loops
    /// met from those roots: what an earlier question met is not kept. The
    /// finished answer is kept in the memo.
    pub fn dependency_cycles(&self) -> Vec<Vec<String>> {
        let mut roots: Vec<String> = self.get_working_behaviors().into_iter().collect();
        roots.sort();

        self.with_state(|state| {
            if let Some(known) = &state.memo.loops {
                return known.clone();
            }
            for root in &roots {
                self.resolve_goal(root, state);
            }
            let loops: Vec<Vec<String>> = std::mem::take(&mut state.loops).into_iter().collect();
            state.memo.loops = Some(loops.clone());
            loops
        })
    }

    /// Answer one question on the tracker's memo: take the lock, move the
    /// memo into a fresh [`DescentState`] (an empty stack, no loops met),
    /// run `question` on it, and put the memo back.
    ///
    /// The one place the lock is taken. Nothing called from `question` may
    /// call an entry point (`resolve`, `resolve_conditions`,
    /// `dependency_cycles`, `propose_pattern`, `resolved().wants()`), or it
    /// would wait on itself.
    /// Should `question` panic, the memo stays behind empty, never half
    /// written: what it holds while out is only ever whole answers, and it
    /// is put back only when the question is done. A lock poisoned by such
    /// a panic is taken as it is.
    pub(super) fn with_state<R>(&self, question: impl FnOnce(&mut DescentState) -> R) -> R {
        let mut held = self
            .memo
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
    pub(crate) fn resolve_goal(&self, goal: &str, state: &mut DescentState) -> (Resolution, bool) {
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
        // A promise that depends on itself, however far around, keeps nothing.
        if let Some(at) = state.in_progress.iter().position(|g| g == goal) {
            state
                .loops
                .insert(rotate_to_first(&state.in_progress[at..]));
            return (Resolution::new(goal), None);
        }
        let depth = state.in_progress.len();
        if depth >= MAX_RESOLVE_DEPTH {
            return (Resolution::new(goal), None);
        }
        if let Some(known) = state.memo.settled_at(goal, depth) {
            return (known.answer.clone(), Some(known.height));
        }

        state.in_progress.push(goal.to_string());
        let mut r = Resolution::new(goal);
        let mut height = Some(0);
        // Some promise's answer is uncertain because of the cap.
        let mut promise_cut_short = false;

        let mut agent_names: Vec<&String> = self.working_agents.keys().collect();
        agent_names.sort();
        for agent_name in agent_names {
            let Some(variants) = self.working_agents.get(agent_name) else {
                continue;
            };
            for variant_agent in variants {
                for (behavior, bindings) in variant_agent.get_matching_provides(goal) {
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
                        r = r.add_satisfying_offer(Offer::new(agent_name).with_bound(bound));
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
                    let readings = self.readings(&behavior, &conditions, &mut state.memo);
                    let (combinations, below, cut_short) =
                        self.resolve_readings(readings, conditions.len(), state);
                    height = deepest(height, below);
                    promise_cut_short |= cut_short;
                    for resolved_conditions in combinations {
                        // if all conditions are satisfied, add this as a satisfied Offer
                        if resolved_conditions.iter().all(|x| x.is_satisfied()) {
                            r = r.add_satisfying_offer(
                                Offer::new_conditional(agent_name, resolved_conditions)
                                    .with_bound(bound.clone()),
                            );
                        // otherwise, add this as an unsatisfied Offer
                        } else {
                            r = r.add_unsatisfying_offer(
                                Offer::new_conditional(agent_name, resolved_conditions)
                                    .with_bound(bound.clone()),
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
pub(crate) struct DescentState {
    /// The goals (and gathered rows, by pattern text) on the way down to the
    /// one being resolved, outermost first.
    pub(super) in_progress: Vec<String>,
    /// What earlier answers settled.
    pub(super) memo: Memo,
    /// Every loop met at a cycle guard, each rotated to its first name in sort
    /// order ([`rotate_to_first`]), so each is held once.
    pub(super) loops: BTreeSet<Vec<String>>,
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
pub(crate) struct Memo {
    /// Settled goals by goal text; gathered rows under their own key
    /// (`gathered_key`).
    pub(super) settled: HashMap<String, Stored<Resolution>>,
    /// The candidate search's answers, by canonical text and spans
    /// (`Pattern::key`).
    pub(super) searched: HashMap<String, Stored<Proposals>>,
    /// [`Tracker::dependency_cycles`], once asked.
    pub(super) loops: Option<Vec<Vec<String>>>,
    /// Every want resolved ([`super::Resolved::wants`]), once asked: kept
    /// apart from the settled answers and never reused by a descent, since
    /// an entry also holds how its agent wrote the want.
    pub(super) wants: Option<Arc<[ResolvedWant]>>,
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
/// `Tracker::rebuild`. Taken only through [`Tracker::with_state`].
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
    /// The loops recorded so far, in sort order.
    #[cfg(test)]
    pub(crate) fn loops(&self) -> Vec<Vec<String>> {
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
