use super::readings::{as_reached_by, ConditionGoal};
use super::{Offer, Resolution};
use crate::components::Pattern;
use std::collections::{BTreeSet, HashMap, HashSet};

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
        let mut in_progress: Vec<String> = vec![];
        let mut settled: HashMap<String, Resolution> = HashMap::new();
        self.resolve_goal(behavior_name, &mut in_progress, &mut settled)
            .0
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
    pub fn dependency_cycles(&self) -> Vec<Vec<String>> {
        let mut roots: Vec<String> = self.get_working_behaviors().into_iter().collect();
        roots.sort();

        let mut found: BTreeSet<Vec<String>> = BTreeSet::new();
        // Goals whose dependencies have been walked all the way down without
        // being cut short, and so need not be walked again from another root.
        let mut clean: HashSet<String> = HashSet::new();
        for root in &roots {
            let mut in_progress: Vec<String> = vec![];
            self.walk_for_cycles(root, &mut in_progress, &mut clean, &mut found);
        }
        found.into_iter().collect()
    }

    /// The same descent [`Tracker::resolve_goal`] makes, keeping the loops
    /// rather than the offers.
    ///
    /// Returns whether the goal's dependencies were walked in full. A goal that
    /// was cut short — by the loop it sits on, or by the depth cap — is not
    /// recorded as clean, because what it reached depends on the path it was
    /// reached by.
    pub(super) fn walk_for_cycles(
        &self,
        goal: &str,
        in_progress: &mut Vec<String>,
        clean: &mut HashSet<String>,
        found: &mut BTreeSet<Vec<String>>,
    ) -> bool {
        if let Some(at) = in_progress.iter().position(|g| g == goal) {
            found.insert(rotate_to_first(&in_progress[at..]));
            return false;
        }
        if in_progress.len() >= MAX_RESOLVE_DEPTH {
            return false;
        }
        if clean.contains(goal) {
            return true;
        }

        in_progress.push(goal.to_string());
        let mut complete = true;

        let mut agent_names: Vec<&String> = self.working_agents.keys().collect();
        agent_names.sort();
        for agent_name in agent_names {
            let Some(variants) = self.working_agents.get(agent_name) else {
                continue;
            };
            for variant_agent in variants {
                for (behavior, bindings) in variant_agent.get_matching_provides(goal) {
                    let conditions: Vec<Pattern> = behavior
                        .get_condition_patterns()
                        .iter()
                        .map(|c| c.substitute(&bindings))
                        .collect();
                    let readings = self.readings(&behavior, &conditions);
                    for condition in readings.groups.into_iter().flat_map(|g| g.readings).flatten() {
                        {
                            let sub_goal = match condition {
                                ConditionGoal::Goal(sub_goal) => sub_goal.source().clone(),
                                ConditionGoal::Gathered(pattern) => {
                                    complete &=
                                        self.walk_gathered(&pattern, in_progress, clean, found);
                                    continue;
                                }
                                ConditionGoal::Unbound(_) => continue,
                            };
                            complete &= self.walk_for_cycles(&sub_goal, in_progress, clean, found);
                        }
                    }
                }
            }
        }

        in_progress.pop();
        if complete {
            clean.insert(goal.to_string());
        }
        complete
    }

    /// Resolve one concrete goal.
    ///
    /// The answer is the same however the goal was reached, which is what
    /// lets `settled` hold it under the goal's text. What does depend on the
    /// way here — which parts of the goal's own name were substituted — is
    /// added afterwards by [`as_reached_by`], never stored.
    ///
    /// The second return value says whether the answer stands on its own. It is
    /// false when the subtree was cut short by the cycle guard or the depth cap,
    /// because such an answer depends on the path it was reached by and must not
    /// be reused for the same goal elsewhere.
    pub(crate) fn resolve_goal(
        &self,
        goal: &str,
        in_progress: &mut Vec<String>,
        settled: &mut HashMap<String, Resolution>,
    ) -> (Resolution, bool) {
        // A promise that depends on itself, however far around, keeps nothing.
        if in_progress.iter().any(|g| g == goal) {
            return (Resolution::new(goal), false);
        }
        if in_progress.len() >= MAX_RESOLVE_DEPTH {
            return (Resolution::new(goal), false);
        }
        if let Some(known) = settled.get(goal) {
            return (known.clone(), true);
        }

        in_progress.push(goal.to_string());
        let mut r = Resolution::new(goal);
        let mut self_contained = true;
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
                    let readings = self.readings(&behavior, &conditions);
                    let (combinations, stands_alone, cut_short) =
                        self.resolve_readings(readings, conditions.len(), in_progress, settled);
                    self_contained &= stands_alone;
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
        in_progress.pop();
        if self_contained {
            settled.insert(goal.to_string(), r.clone());
        }
        (r, self_contained)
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
