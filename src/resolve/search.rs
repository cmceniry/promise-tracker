use super::descent::{below, Memo, Stored, MAX_RESOLVE_DEPTH};
use crate::components::{Bindings, Pattern};
use std::collections::BTreeMap;

/// What the candidate search proposes for the variables of one goal
/// ([`Tracker::propose`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Proposals {
    /// Values for the goal's variables, each the set one answering promise
    /// names together. A set may leave some variables out: the promise held
    /// for any value of those, or something further down named only some.
    /// In the order found (agents by name, then declaration order), each once.
    pub values: Vec<Bindings>,
    /// Promises that answered a variable while holding for any value of it,
    /// each once.
    pub any: Vec<HoldsForAny>,
}

/// A promise that answers one of a goal's variables while none of its own
/// conditions says anything about that value: it holds for any value, so it
/// proposes nothing, and accepts whatever something else proposes.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct HoldsForAny {
    /// The goal's variable.
    pub variable: String,
    /// The agent making the promise.
    pub agent: String,
    /// The promise, as written.
    pub promise: String,
}

/// A declared variable that can be anything ([`Tracker::unnamable_variables`]).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct UnnamableVariable {
    /// The agent whose promise declares the variable.
    pub agent: String,
    /// That promise, as written.
    pub promise: String,
    pub variable: String,
    /// The promises that answer it while holding for any value, in the
    /// order found; never empty.
    pub holders: Vec<HoldsForAny>,
}

impl std::fmt::Display for UnnamableVariable {
    /// "`kc` can be anything: B's `{{appname}} deploys to {{kc}}` holds for
    /// any value and nothing names one".
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let holders: Vec<String> = self
            .holders
            .iter()
            .map(|h| format!("{}'s `{}`", h.agent, h.promise))
            .collect();
        write!(
            f,
            "`{}` can be anything: {} {} for any value and nothing names one",
            self.variable,
            holders.join(" and "),
            if holders.len() == 1 { "holds" } else { "hold" }
        )
    }
}

impl Proposals {
    /// Does any proposal name a value for `variable`?
    pub fn names(&self, variable: &str) -> bool {
        self.values.iter().any(|v| v.contains_key(variable))
    }

    /// The promises that held for any value of `variable`.
    pub fn holding_for_any(&self, variable: &str) -> Vec<&HoldsForAny> {
        self.any.iter().filter(|a| a.variable == variable).collect()
    }

    fn renamed(&self, renaming: &BTreeMap<String, String>) -> Proposals {
        let rename = |v: &String| renaming.get(v).cloned().unwrap_or_else(|| v.clone());
        Proposals {
            values: self
                .values
                .iter()
                .map(|b| b.iter().map(|(k, v)| (rename(k), v.clone())).collect())
                .collect(),
            any: self
                .any
                .iter()
                .map(|a| HoldsForAny {
                    variable: rename(&a.variable),
                    ..a.clone()
                })
                .collect(),
        }
    }

    fn push_value(&mut self, value: Bindings) {
        // Naming nothing proposes nothing.
        if !value.is_empty() && !self.values.contains(&value) {
            self.values.push(value);
        }
    }

    fn push_any(&mut self, any: HoldsForAny) {
        if !self.any.contains(&any) {
            self.any.push(any);
        }
    }
}

impl crate::Tracker {
    /// What promises propose for the variables of `goal`, a name still
    /// holding some: the candidate search, two-sided
    /// ([`Pattern::unify`]). See [`Proposals`].
    ///
    /// Display and checks use this; resolution uses it to choose candidates
    /// and leaves deciding what holds to the concrete resolver.
    pub fn propose(&self, goal: &str) -> Proposals {
        self.propose_pattern(&Pattern::parse_lossy(goal))
    }

    /// [`Tracker::propose`] for a name with the parts already filled in
    /// marked ([`Pattern::bound`]), which the wording rule treats as values.
    pub fn propose_pattern(&self, goal: &Pattern) -> Proposals {
        self.with_state(|state| self.search(goal, &mut vec![], &mut state.memo).0)
    }

    /// The candidate search. For each promise whose name matches `goal`
    /// two-sided: a variable that took the promise's text has that text as a
    /// value; one lined up with a promise variable is looked for in the
    /// promise's conditions that mention it, with what the match filled in,
    /// and if none does the promise holds for any value of it.
    ///
    /// Guarded like resolution: an in-progress stack of goals with their
    /// variables renamed ([`Pattern::canonical`]), so the same question under
    /// other names is recognized, and the depth cap. A goal cut short by
    /// either proposes nothing, and the second return value is `None`;
    /// otherwise it is the answer's height ([`Stored`]). Answers not cut
    /// short are kept in `memo`, by the renamed text, and reused under the
    /// same rule as the descent's ([`Stored::reusable_at`]), on this stack.
    pub(super) fn search(
        &self,
        goal: &Pattern,
        stack: &mut Vec<String>,
        memo: &mut Memo,
    ) -> (Proposals, Option<usize>) {
        let (canonical, renaming) = goal.canonical();
        let back: BTreeMap<String, String> = renaming
            .into_iter()
            .map(|(written, renamed)| (renamed, written))
            .collect();
        // Text and spans: the wording rule reads what was filled in, so the
        // same text with other parts filled in is another question.
        let key = canonical.key();
        if stack.contains(&key) || stack.len() >= MAX_RESOLVE_DEPTH {
            return (Proposals::default(), None);
        }
        let depth = stack.len();
        if let Some(known) = memo.searched.get(&key).filter(|s| s.reusable_at(depth)) {
            return (known.answer.renamed(&back), Some(known.height));
        }
        stack.push(key.clone());
        let mut found = Proposals::default();
        let mut height = Some(0);

        let mut agent_names: Vec<&String> = self.working_agents.keys().collect();
        agent_names.sort();
        for agent_name in agent_names {
            for variant in &self.working_agents[agent_name] {
                for promise in variant.provides() {
                    let Some(unifier) = canonical.unify(promise.get_name_pattern()) else {
                        continue;
                    };
                    let taken = unifier.left_values();
                    let aligned = unifier.aligned();
                    if aligned.is_empty() {
                        found.push_value(taken);
                        continue;
                    }
                    let known = unifier.right_values();
                    let conditions: Vec<Pattern> = promise
                        .get_condition_patterns()
                        .iter()
                        .map(|c| c.substitute(&known))
                        .collect();
                    let mentions = |c: &Pattern, v: &str| c.vars().contains(v);
                    for (ours, theirs) in &aligned {
                        if !conditions.iter().any(|c| mentions(c, theirs)) {
                            found.push_any(HoldsForAny {
                                variable: ours.clone(),
                                agent: agent_name.clone(),
                                promise: promise.get_name().clone(),
                            });
                        }
                    }
                    let asking: Vec<&Pattern> = conditions
                        .iter()
                        .filter(|c| aligned.iter().any(|(_, theirs)| mentions(c, theirs)))
                        .collect();
                    if asking.is_empty() {
                        found.push_value(taken);
                        continue;
                    }
                    for condition in asking {
                        let (deeper, child) = self.search(condition, stack, memo);
                        height = below(height, child);
                        for value in deeper.values {
                            let mut proposal = taken.clone();
                            for (ours, theirs) in &aligned {
                                if let Some(v) = value.get(theirs) {
                                    proposal.insert(ours.clone(), v.clone());
                                }
                            }
                            found.push_value(proposal);
                        }
                        for any in deeper.any {
                            if let Some((ours, _)) =
                                aligned.iter().find(|(_, theirs)| *theirs == any.variable)
                            {
                                found.push_any(HoldsForAny {
                                    variable: ours.clone(),
                                    ..any
                                });
                            }
                        }
                    }
                }
            }
        }

        stack.pop();
        if let Some(height) = height {
            memo.searched.insert(
                key,
                Stored {
                    answer: found.clone(),
                    height,
                },
            );
        }
        (found.renamed(&back), height)
    }
}
