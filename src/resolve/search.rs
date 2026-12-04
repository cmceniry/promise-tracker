use super::descent::{below, Memo, Stored, MAX_QUESTION_WORK, MAX_RESOLVE_DEPTH};
use crate::components::{Bindings, Pattern};
use std::collections::BTreeMap;

/// The longest goal the candidate search reads, in bytes, its variables
/// renamed ([`Pattern::canonical`]). A goal's text can double at each step
/// down (a promise whose condition repeats one of its name's variables), so
/// a chain to the depth cap would build names no machine can hold, and
/// matching one such name costs more than all the rest of the search. A
/// longer goal is refused as if the search's work had run out
/// ([`Proposals::over_work_limit`]).
const MAX_SEARCH_GOAL_LEN: usize = 4096;

/// What the candidate search proposes for the variables of one goal
/// (resolution's own readings ask it, and so do the view's `unnamable`
/// and, in tests, its `propose`).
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
    /// The search ran out of work before it finished
    /// ([`crate::MAX_QUESTION_WORK`]), or met a goal too long to read
    /// (`MAX_SEARCH_GOAL_LEN`): there may be values, and promises holding
    /// for any value, that it did not reach.
    pub over_work_limit: bool,
}

/// The work one search has done: the search nodes finished without their
/// answer being stored, and whether one was refused (out of work, or too
/// long to read).
#[derive(Default)]
struct SearchWork {
    count: usize,
    ran_out: bool,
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
            over_work_limit: self.over_work_limit,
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
    /// The candidate search. For each promise whose name matches `goal`
    /// two-sided: a variable that took the promise's text has that text as a
    /// value; one lined up with a promise variable is looked for in the
    /// promise's conditions that mention it, with what the match filled in,
    /// and if none does the promise holds for any value of it.
    ///
    /// Asked from an empty stack, with a work allowance of its own: it may
    /// finish `MAX_QUESTION_WORK` search nodes without their answer being
    /// stored, as a question may descents. Past that, every node entered is
    /// refused and proposes nothing, and the answer says the search ran out
    /// ([`Proposals::over_work_limit`]). A goal longer than
    /// `MAX_SEARCH_GOAL_LEN` is refused the same way. The count is the same
    /// whatever the memo held before, so the answer is too.
    pub(super) fn search(&self, goal: &Pattern, memo: &mut Memo) -> Proposals {
        let mut work = SearchWork::default();
        let (mut found, _) = self.search_from(goal, &mut vec![], memo, &mut work);
        found.over_work_limit = work.ran_out;
        found
    }

    /// One node of the search, on `stack`.
    ///
    /// Out of work, or with a goal too long to read, it is refused first:
    /// before the cycle guard, the depth cap and the memo, as a descent is.
    /// A goal's length is that of its text with the variables renamed
    /// ([`Pattern::canonical`]), so the same question under other names is
    /// the same length. Guarded like resolution: an in-progress stack of
    /// goals with their variables renamed, so the same question under
    /// other names is recognized, and the depth cap. A goal refused or cut
    /// short by either guard proposes nothing, and the second return value
    /// is `None`; otherwise it is the answer's height ([`Stored`]). Answers
    /// not cut short are kept in `memo`, by the renamed text, and reused
    /// under the same rule as the descent's ([`Stored::reusable_at`]), on
    /// this stack. A node whose answer is not stored counts towards `work`
    /// when it finishes.
    fn search_from(
        &self,
        goal: &Pattern,
        stack: &mut Vec<String>,
        memo: &mut Memo,
        work: &mut SearchWork,
    ) -> (Proposals, Option<usize>) {
        let (canonical, renaming) = goal.canonical();
        if work.count >= MAX_QUESTION_WORK || canonical.source().len() > MAX_SEARCH_GOAL_LEN {
            work.ran_out = true;
            return (Proposals::default(), None);
        }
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

        for (agent_name, variants) in self.each_working_agent() {
            for variant in variants {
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
                                agent: agent_name.to_string(),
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
                        let (deeper, child) = self.search_from(condition, stack, memo, work);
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
        match height {
            Some(height) => {
                memo.searched.insert(
                    key,
                    Stored {
                        answer: found.clone(),
                        height,
                    },
                );
            }
            None => work.count += 1,
        }
        (found.renamed(&back), height)
    }
}

#[cfg(test)]
mod tests {
    use super::{SearchWork, MAX_SEARCH_GOAL_LEN};
    use crate::components::{Agent, Behavior, Pattern};
    use crate::resolve::descent::{Memo, MAX_QUESTION_WORK, MAX_RESOLVE_DEPTH};
    use crate::Tracker;

    /// `{{w}} p {{v}}` with `conditions`, as agent `ag`.
    fn self_matching(conditions: &[&str]) -> Tracker {
        let mut t = Tracker::new();
        t.add_agent(
            Agent::build("ag").with_provides(vec![Behavior::build("{{w}} p {{v}}")
                .with_conditions(conditions.iter().map(|c| c.to_string()).collect())]),
        );
        t
    }

    /// Each search node for `1 p {{a}}` asks two longer ones, each a
    /// character longer, down to the depth cap: far more nodes than the
    /// allowance, none of them stored.
    fn branching() -> Tracker {
        self_matching(&[
            "{{v}} p {{w}}a",
            "{{v}} p {{w}}b",
            "{{v}}c p {{w}}",
            "{{v}}d p {{w}}",
        ])
    }

    #[test]
    fn a_search_out_of_work_says_so_and_answers_the_same_warm() {
        let t = branching();
        let cold = t.resolved().propose("1 p {{a}}");
        assert!(cold.over_work_limit);
        assert!(cold.values.is_empty());
        // Warm, and after other searches and goals: the same answer.
        assert_eq!(t.resolved().propose("1 p {{a}}"), cold);
        t.resolved().propose("{{a}} p 1");
        t.resolved().goal("1 p 2");
        assert_eq!(t.resolved().propose("1 p {{a}}"), cold);

        // Refused at the allowance: only the nodes under way finish after
        // it.
        let mut memo = Memo::default();
        let mut work = SearchWork::default();
        let goal = Pattern::parse_lossy("1 p {{a}}");
        t.search_from(&goal, &mut vec![], &mut memo, &mut work);
        assert!(work.ran_out);
        assert!(work.count <= MAX_QUESTION_WORK + MAX_RESOLVE_DEPTH);
        assert!(memo.searched.get(&goal.canonical().0.key()).is_none());
    }

    #[test]
    fn a_search_out_of_work_refuses_a_node_already_stored() {
        // `ag` uses up the allowance first. Then `z` would answer `a`
        // through `{{y}} named`, which `zn` names outright: a node stored
        // whenever it is searched. After the allowance it is refused, cold
        // and with it already in the memo alike.
        let contract = || {
            let mut t = branching();
            t.add_agent(Agent::build("z").with_provides(vec![
                Behavior::build("1 p {{y}}").with_conditions(vec!["{{y}} named".into()]),
            ]));
            t.add_agent(Agent::build("zn").with_provides(vec![Behavior::build("val named")]));
            t
        };
        let named_val = |p: &super::Proposals| {
            p.values
                .iter()
                .any(|v| v.get("a").map(String::as_str) == Some("val"))
        };
        let cold = contract().resolved().propose("1 p {{a}}");
        assert!(cold.over_work_limit);
        assert!(!named_val(&cold));

        let t = contract();
        let stored = t.resolved().propose("{{a}} named");
        assert!(!stored.over_work_limit);
        assert!(named_val(&stored));
        assert_eq!(t.resolved().propose("1 p {{a}}"), cold);
    }

    #[test]
    fn a_search_chain_to_the_depth_cap_is_well_inside_its_allowance() {
        // One node a level, a character longer each time, none stored.
        let t = self_matching(&["{{v}} p {{w}}a", "{{v}}c p {{w}}"]);
        let mut work = SearchWork::default();
        let goal = Pattern::parse_lossy("1 p {{a}}");
        t.search_from(&goal, &mut vec![], &mut Memo::default(), &mut work);
        assert!(!work.ran_out);
        assert_eq!(work.count, MAX_RESOLVE_DEPTH);
        assert!(!t.resolved().propose("1 p {{a}}").over_work_limit);
    }

    #[test]
    fn a_goal_too_long_to_read_is_refused() {
        // Issue #28's promise: `{{w}}` is written twice in a condition, so
        // the goal's text doubles every few levels. The search stops at a
        // goal longer than the limit, long before the depth cap.
        let t = self_matching(&["{{v}}1 p {{w}}", "{{v}} p {{w}} q {{w}}"]);
        let mut work = SearchWork::default();
        let goal = Pattern::parse_lossy("1 p {{a}}");
        t.search_from(&goal, &mut vec![], &mut Memo::default(), &mut work);
        assert!(work.ran_out);
        assert!(work.count < MAX_QUESTION_WORK);
        assert!(t.resolved().propose("1 p {{a}}").over_work_limit);

        // A goal just at the limit is read: the promise, with no
        // conditions, holds for any value. One byte more is refused. The
        // length is the renamed text's (`{{_0}}`), whatever the variable is
        // called.
        let t = self_matching(&[]);
        let x = "x".repeat(MAX_SEARCH_GOAL_LEN - " p {{_0}}".len());
        for variable in ["a", "_0", "a_much_longer_name"] {
            let at_limit = format!("{} p {{{{{}}}}}", x, variable);
            let read = t.resolved().propose(&at_limit);
            assert!(!read.over_work_limit, "{}", variable);
            assert_eq!(read.any.len(), 1);
            let refused = t.resolved().propose(&format!("x{}", at_limit));
            assert!(refused.over_work_limit, "{}", variable);
            assert!(refused.any.is_empty());
        }
    }
}
