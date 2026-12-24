use super::condition::Condition;
use super::descent::{DescentState, NotInFull};
use super::readings::as_reached_by;
#[cfg(test)]
use super::search::Proposals;
use super::search::{HoldsForAny, UnnamableVariable};
use super::Resolution;
use crate::components::{Behavior, Bindings, Pattern};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// The resolved view of a tracker: what its contracts resolve to, asked
/// question by question. Handed out by [`crate::Tracker::resolved`]; every
/// answer comes from the tracker's memo, so asking again costs nothing
/// until the working agents change.
#[derive(Clone, Copy)]
pub struct Resolved<'a> {
    tracker: &'a crate::Tracker,
}

/// One want of one working agent, resolved: an entry of
/// [`Resolved::wants`].
#[derive(Debug, Clone)]
pub struct ResolvedWant {
    agent: String,
    want: String,
    resolution: Resolution,
    /// Every way the agent wrote the want, as its variants declare it, in
    /// declaration order (variant by variant), the same text written twice
    /// kept twice. Two variants can write the same text with different
    /// parts substituted.
    written: Vec<Pattern>,
}

/// One want of one working agent as its agent wrote it, nothing resolved:
/// an entry of [`Resolved::written_wants`].
pub(crate) struct WrittenWant<'a> {
    pub(crate) agent: &'a str,
    pub(crate) want: &'a str,
    /// Every way the agent wrote it, as [`ResolvedWant`] keeps them.
    pub(crate) written: Vec<&'a Pattern>,
}

impl crate::Tracker {
    /// The resolved view of this tracker.
    pub fn resolved(&self) -> Resolved<'_> {
        Resolved { tracker: self }
    }
}

impl<'a> Resolved<'a> {
    /// One concrete goal, resolved: who provides it, and on what.
    ///
    /// As a rule of thumb:
    /// - satisfied conditions will result in an Offer
    /// - unsatisfied conditions will result in an Resolution
    pub fn goal(&self, name: &str) -> Resolution {
        self.goal_and_ran_out(name).0
    }

    /// [`Resolved::goal`], and whether its question ran out of work
    /// ([`crate::MAX_QUESTION_WORK`]), so that some promise may not have
    /// been read in full. The answer's marks do not say that: a goal that
    /// is kept has none, and a candidate search that ran out sets the same
    /// one. Like the answer, it does not depend on what was asked before.
    pub(crate) fn goal_and_ran_out(&self, name: &str) -> (Resolution, bool) {
        self.tracker.with_state(|state| {
            let (resolved, _) = self.tracker.resolve_goal(name, state);
            (resolved, state.work.ran_out)
        })
    }

    /// [`Resolved::goal`] for a want as `agent` declares it, so that the
    /// answer also knows which parts of the want the agent's own
    /// `{{!self}}` or Instance binding filled in
    /// ([`Resolution::marked_name`]). The offers are the same either way.
    pub fn want(&self, agent: &str, want: &str) -> Resolution {
        let resolved = self.goal(want);
        match self.tracker.declared_want(agent, want) {
            Some(pattern) => as_reached_by(resolved, pattern),
            None => resolved,
        }
    }

    /// The circular dependencies resolution meets in the contract, each as the
    /// loop of goals that comes back around to itself.
    ///
    /// [`Resolved::goal`] keeps nothing from a promise that depends on
    /// itself: the guard returns an empty resolution. That is the right
    /// answer — a circular promise keeps nothing. For one goal,
    /// [`Resolution::gap`] tells it apart from nobody having promised the
    /// goal at all ([`crate::resolve::Gap::Loop`]). This lists the loops of
    /// the whole contract, each with every goal it goes through.
    ///
    /// Each loop is listed once, rotated to its smallest rotation (with no
    /// name repeated, the one starting at its first name in sort order) so
    /// that the same loop reached from two different goals is recognized as
    /// one. The loop closes back on its first entry: `["b1", "b2"]` is b1
    /// depending on b2 depending on b1. A loop is listed by text: two
    /// gathered rows that read the same but differ in what was filled in
    /// are two questions, and a loop through both has that text twice.
    ///
    /// The loops are the ones the descent records as it meets them: every
    /// working behavior is resolved, in sort order, with one shared
    /// descent state, and what it recorded is read back. Only the loops
    /// met from those roots: what an earlier question met is not kept. The
    /// finished answer is kept in the memo.
    ///
    /// Each root has its own work allowance ([`crate::MAX_QUESTION_WORK`]).
    /// A root that runs out stops there, and nothing below a goal too long
    /// to read (`MAX_GOAL_LEN`) is looked at, so these are the loops met
    /// before the limit, not necessarily all of them.
    /// [`Resolved::over_work_limit`] names the roots so stopped that are
    /// marked for it, and [`Resolved::kept_not_in_full`] those that are
    /// kept. A root not kept for a reason of its own is in neither, though a
    /// limit stopped something under it.
    pub fn loops(&self) -> Vec<Vec<String>> {
        let tracker = self.tracker;
        let mut roots: Vec<String> = tracker.get_working_behaviors().into_iter().collect();
        roots.sort();

        tracker.with_state(|state| {
            if let Some(known) = &state.memo.loops {
                return known.clone();
            }
            for root in &roots {
                tracker.resolve_goal(root, state);
            }
            let loops: Vec<Vec<String>> = std::mem::take(&mut state.loops).into_iter().collect();
            state.memo.loops = Some(loops.clone());
            loops
        })
    }

    /// Every goal that was not resolved in full: each working behavior and
    /// each want whose resolution stopped at the work limit
    /// ([`crate::MAX_QUESTION_WORK`]) before it was kept
    /// ([`Resolution::is_over_work_limit`]), because its question or a
    /// candidate search it relied on ran out of work or met a goal too long
    /// to read (`MAX_GOAL_LEN`). Sorted, each once.
    /// Empty for any contract resolution gets through.
    ///
    /// Each is asked as a question of its own, as [`Resolved::goal`] asks
    /// it. The finished list is kept in the memo, and so is the wants list
    /// it reads ([`Resolved::wants`]).
    pub fn over_work_limit(&self) -> Vec<String> {
        self.not_in_full().over_work_limit
    }

    /// Every goal that is kept, though not everything about it was looked
    /// at: each working behavior and each want, asked as
    /// [`Resolved::over_work_limit`] asks them, where the question ran out
    /// of work, a goal was too long to read, or a candidate search relied on
    /// ran out. That it is kept is certain; there may be offers and loops
    /// that are not shown. Sorted, each once, and none of them in
    /// `over_work_limit()`.
    pub fn kept_not_in_full(&self) -> Vec<String> {
        self.not_in_full().kept
    }

    /// Both lists, built in one pass and kept in the memo.
    fn not_in_full(&self) -> NotInFull {
        let tracker = self.tracker;
        let mut roots: Vec<String> = tracker.get_working_behaviors().into_iter().collect();
        roots.sort();

        tracker.with_state(|state| {
            if let Some(known) = &state.memo.not_in_full {
                return known.clone();
            }
            let mut over: BTreeSet<String> = BTreeSet::new();
            let mut kept: BTreeSet<String> = BTreeSet::new();
            let mut sort = |goal: &str, r: &Resolution| {
                if r.is_over_work_limit() {
                    over.insert(goal.to_string());
                } else if r.is_satisfied() && r.is_not_in_full() {
                    kept.insert(goal.to_string());
                }
            };
            for root in roots {
                sort(&root, &tracker.resolve_goal(&root, state).0);
            }
            let wants = match &state.memo.wants {
                Some(known) => known.clone(),
                None => {
                    let built = tracker.resolve_every_want(state);
                    state.memo.wants = Some(built.clone());
                    built
                }
            };
            for want in wants.iter() {
                sort(want.want(), want.resolution());
            }
            // The loops met on the way belong to this question, not to
            // `loops()`: they are not kept.
            let found = NotInFull {
                over_work_limit: over.into_iter().collect(),
                kept: kept.into_iter().collect(),
            };
            state.memo.not_in_full = Some(found.clone());
            found
        })
    }

    /// A promise's conditions, resolved together: one list per reading, in
    /// the order the conditions were given. There is more than one reading
    /// only where a condition finds a value its siblings share, and then one
    /// for each value found.
    ///
    /// `promise` is taken as it stands, conditions, declared variables and
    /// what was filled in alike, so that its conditions are read exactly as
    /// resolution reads them.
    pub(crate) fn conditions(&self, promise: &Behavior) -> Vec<Vec<Resolution>> {
        let tracker = self.tracker;
        let goal = Bindings::new();
        tracker.with_state(|state| {
            let readings = tracker.readings(promise, &goal, &mut state.memo);
            tracker.resolve_readings(&readings, state).0
        })
    }

    /// What promises propose for the variables of `goal`, a name still
    /// holding some: the candidate search, two-sided
    /// ([`Pattern::unify`]), with its own work allowance. See [`Proposals`].
    ///
    /// Only the tests ask it, and only test builds have it. Resolution
    /// calls the search itself, to choose candidates, and leaves deciding
    /// what holds to the concrete resolver; the crate's own checks ask
    /// [`Resolved::unnamable`].
    #[cfg(test)]
    pub(crate) fn propose(&self, goal: &str) -> Proposals {
        let goal = Condition::fill(&Pattern::parse_lossy(goal), &Bindings::new());
        self.tracker
            .with_state(|state| self.tracker.search(&goal, &mut state.memo))
    }

    /// Of `declarations`, each a promise under the name of the agent that
    /// declared it, the declared (`forSome`) variables that can be anything:
    /// the answer to [`crate::Tracker::unnamable_variables`], which gathers
    /// the declarations. Sorted, each once.
    ///
    /// For each declared variable the candidate search runs on every
    /// condition using it, as written (the promise name's variables left
    /// open too), against the working agents. The variable is listed when
    /// no search names a value for it and some promise holds for any value
    /// of it; the holders in the order found, each once. It is not listed
    /// when one of those searches ran out of work: that search may not have
    /// reached the promise that names it.
    pub(crate) fn unnamable(&self, declarations: &[(String, Behavior)]) -> Vec<UnnamableVariable> {
        let tracker = self.tracker;
        tracker.with_state(|state| {
            let mut ret: Vec<UnnamableVariable> = vec![];
            for (agent_name, promise) in declarations {
                for variable in promise.get_for_some() {
                    let mut named = false;
                    let mut searched_out = false;
                    let mut holders: Vec<HoldsForAny> = vec![];
                    for condition in promise.get_condition_patterns() {
                        if !condition.vars().contains(variable.as_str()) {
                            continue;
                        }
                        // Each search is a question of its own: an empty
                        // stack, the memo shared, as a separate asking has.
                        let condition = Condition::fill(condition, &Bindings::new());
                        let found = tracker.search(&condition, &mut state.memo);
                        named |= found.names(variable);
                        searched_out |= found.over_work_limit;
                        for holder in found.holding_for_any(variable) {
                            if !holders.contains(holder) {
                                holders.push(holder.clone());
                            }
                        }
                    }
                    if named || searched_out || holders.is_empty() {
                        continue;
                    }
                    let found = UnnamableVariable {
                        agent: agent_name.clone(),
                        promise: promise.get_name().clone(),
                        variable: variable.clone(),
                        holders,
                    };
                    if !ret.contains(&found) {
                        ret.push(found);
                    }
                }
            }
            ret.sort();
            ret
        })
    }

    /// Every want of every working agent as written, nothing resolved: one
    /// entry per agent and distinct want text, in the order of
    /// [`Resolved::wants`]. Read straight off the working agents, so it
    /// takes no lock and may be asked from under one.
    pub(crate) fn written_wants(&self) -> Vec<WrittenWant<'a>> {
        let tracker: &'a crate::Tracker = self.tracker;
        let mut ret: Vec<WrittenWant<'a>> = vec![];
        for (agent, variants) in tracker.each_working_agent() {
            let mut by_text: BTreeMap<&'a str, Vec<&'a Pattern>> = BTreeMap::new();
            for variant in variants {
                for want in variant.wants() {
                    let pattern = want.get_name_pattern();
                    by_text
                        .entry(pattern.source().as_str())
                        .or_default()
                        .push(pattern);
                }
            }
            ret.extend(by_text.into_iter().map(|(want, written)| WrittenWant {
                agent,
                want,
                written,
            }));
        }
        ret
    }

    /// Every want of every working agent, each resolved once: one entry per
    /// agent and distinct want text, by agent name, then by want text.
    ///
    /// Built on first asking and kept in the tracker's memo, so a second
    /// call hands out the same list and resolves nothing; a change to the
    /// working agents (`rebuild`) drops it with the rest of the memo.
    pub fn wants(&self) -> Arc<[ResolvedWant]> {
        let tracker = self.tracker;
        tracker.with_state(|state| {
            if let Some(known) = &state.memo.wants {
                return known.clone();
            }
            let built = tracker.resolve_every_want(state);
            state.memo.wants = Some(built.clone());
            built
        })
    }
}

impl crate::Tracker {
    /// [`Resolved::wants`], built on `state`. Calls the descent only, never
    /// an entry point: it runs under the lock.
    fn resolve_every_want(&self, state: &mut DescentState) -> Arc<[ResolvedWant]> {
        self.resolved()
            .written_wants()
            .into_iter()
            .map(|w| ResolvedWant {
                agent: w.agent.to_string(),
                want: w.want.to_string(),
                resolution: self.resolve_goal(w.want, state).0,
                written: w.written.into_iter().cloned().collect(),
            })
            .collect()
    }
}

impl ResolvedWant {
    /// The working agent that wants it.
    pub fn agent(&self) -> &str {
        &self.agent
    }

    /// The want's text.
    pub fn want(&self) -> &str {
        &self.want
    }

    /// The want resolved, exactly as [`Resolved::goal`] gives it:
    /// nothing in it depends on how the want was written.
    pub fn resolution(&self) -> &Resolution {
        &self.resolution
    }

    /// The want as its agent wrote it: [`ResolvedWant::resolution`] with
    /// what the agent's `{{!self}}` or Instance binding filled in, as
    /// [`Resolved::want`] gives it. Made on asking, never
    /// stored.
    pub fn as_written(&self) -> Resolution {
        match self.written.iter().find(|p| p.has_bound()) {
            Some(pattern) => as_reached_by(self.resolution.clone(), pattern),
            None => self.resolution.clone(),
        }
    }

    /// Every way the agent wrote the want, in declaration order (variant by
    /// variant, the same text written twice given twice), each with the
    /// resolution as that writing reaches it. Made on asking, never stored.
    pub fn each_as_written(&self) -> impl Iterator<Item = (&Pattern, Resolution)> + '_ {
        self.written
            .iter()
            .map(|pattern| (pattern, as_reached_by(self.resolution.clone(), pattern)))
    }
}

#[cfg(test)]
mod tests {
    use super::super::search::{HoldsForAny, UnnamableVariable};
    use crate::components::Behavior;

    const GATEWAY: &str = r#"kind: Agent
name: A
wants:
  - name: "sampleapp gateway is configured"
provides:
  - name: "sampleapp CD deployjob is run"
---
kind: Agent
name: B
provides:
  - name: "{{appname}} gateway is configured"
    forSome: [kc]
    conditions:
      - "{{appname}} deploys to {{kc}}"
      - "{{kc}} deploys {{appname}} gateway"
  - name: "{{appname}} deploys to {{kc}}"
    conditions:
      - "{{appname}} CD deployjob is run"
"#;

    /// B's promises as written: what `Tracker::unnamable_variables`
    /// gathers for B.
    fn declarations() -> Vec<(String, Behavior)> {
        vec![
            (
                "B".into(),
                Behavior::build("{{appname}} gateway is configured")
                    .with_for_some(vec!["kc".into()])
                    .with_conditions(vec![
                        "{{appname}} deploys to {{kc}}".into(),
                        "{{kc}} deploys {{appname}} gateway".into(),
                    ]),
            ),
            (
                "B".into(),
                Behavior::build("{{appname}} deploys to {{kc}}")
                    .with_conditions(vec!["{{appname}} CD deployjob is run".into()]),
            ),
        ]
    }

    #[test]
    fn test_unnamable_answers_as_the_tracker_check_does() {
        // Only B's own `{{appname}} deploys to {{kc}}` answers `kc`, and it
        // holds for any value: reported, with it as the holder.
        let t = crate::marks::tracker(GATEWAY);
        let found = t.resolved().unnamable(&declarations());
        assert_eq!(
            found,
            vec![UnnamableVariable {
                agent: "B".into(),
                promise: "{{appname}} gateway is configured".into(),
                variable: "kc".into(),
                holders: vec![HoldsForAny {
                    variable: "kc".into(),
                    agent: "B".into(),
                    promise: "{{appname}} deploys to {{kc}}".into(),
                }],
            }]
        );
        assert_eq!(found, t.unnamable_variables());

        // C names a value for `kc`: not reported.
        let t = crate::marks::tracker(&format!(
            "{GATEWAY}---\nkind: Agent\nname: C\nprovides:\n  - name: \"C deploys sampleapp gateway\"\n"
        ));
        let found = t.resolved().unnamable(&declarations());
        assert!(found.is_empty());
        assert_eq!(found, t.unnamable_variables());
    }
}
