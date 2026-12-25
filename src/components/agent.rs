use crate::components::behavior::Behavior;
use crate::components::pattern::{self_bindings, Bindings, Pattern};
use crate::resolve::MAX_GOAL_LEN;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};

#[derive(Debug, PartialEq, Eq, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "camelCase")]
pub struct IntermediateAgent {
    pub name: String,
    #[serde(default)]
    #[serde(skip_serializing_if = "String::is_empty")]
    pub comment: String,
    #[serde(default)]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub provides: Vec<Behavior>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub wants: Vec<Behavior>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub global_conditions: Vec<String>,
}

impl From<Agent> for IntermediateAgent {
    fn from(value: Agent) -> Self {
        let mut conditions = value.get_conditions().into_iter().collect::<Vec<String>>();
        conditions.sort();
        let mut global_conditions = vec![];
        for c in conditions {
            let mut inuse = true;
            for p in value.provides.iter() {
                if !p.get_conditions().contains(&c) {
                    inuse = false;
                    break;
                }
            }
            if inuse {
                global_conditions.push(c);
            }
        }
        let provides = value
            .provides
            .iter()
            .map(|p| {
                let conditions = p
                    .get_conditions()
                    .iter()
                    .filter(|c| !global_conditions.contains(c))
                    .cloned()
                    .collect();
                Behavior::new(p.get_name().clone())
                    .with_for_some(p.get_for_some().to_vec())
                    .with_conditions(conditions)
            })
            .collect::<Vec<Behavior>>();

        IntermediateAgent {
            name: value.name,
            comment: value.comment,
            provides: provides,
            wants: value.wants,
            global_conditions: global_conditions,
        }
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(try_from = "IntermediateAgent")]
#[serde(into = "IntermediateAgent")]
pub struct Agent {
    name: String,
    #[serde(default)]
    comment: String,

    #[serde(default)]
    provides: Vec<Behavior>,

    #[serde(default)]
    wants: Vec<Behavior>,
}

impl TryFrom<IntermediateAgent> for Agent {
    type Error = String;

    fn try_from(value: IntermediateAgent) -> Result<Self, Self::Error> {
        let mut provides = value.provides.clone();
        for p in &mut provides {
            for c in &value.global_conditions {
                p.add_condition(c.clone());
            }
        }

        Ok(Agent {
            name: value.name,
            comment: value.comment,
            provides: provides,
            wants: value.wants,
        })
    }
}

impl Agent {
    pub fn new(name: String) -> Agent {
        Agent {
            name: name,
            comment: String::from(""),
            provides: vec![],
            wants: vec![],
        }
    }

    pub fn build(name: &str) -> Agent {
        Agent::new(String::from(name))
    }

    pub fn with_provides(mut self, provides: Vec<Behavior>) -> Agent {
        self.provides = provides;
        self
    }

    pub fn with_wants(mut self, wants: Vec<Behavior>) -> Agent {
        self.wants = wants;
        self
    }

    pub fn with_comment(mut self, comment: &str) -> Agent {
        self.comment = comment.to_string();
        self
    }

    // Does not provide a global_conditions since that could be modified after the fact

    pub fn get_name(&self) -> &String {
        &self.name
    }

    /// The comment written on the agent, empty when there is none.
    pub fn get_comment(&self) -> &str {
        &self.comment
    }

    /// What this agent promises, as declared.
    pub fn provides(&self) -> &[Behavior] {
        &self.provides
    }

    /// What this agent needs, as declared.
    pub fn wants(&self) -> &[Behavior] {
        &self.wants
    }

    pub fn add_provide(&mut self, p: Behavior) {
        self.provides.push(p)
    }

    pub fn add_want(&mut self, w: Behavior) {
        self.wants.push(w)
    }

    pub fn get_conditions(&self) -> HashSet<String> {
        let mut ret = HashSet::new();
        for p in &self.provides {
            for c in p.get_conditions() {
                ret.insert(c.clone());
            }
        }
        ret
    }

    pub fn get_wants(&self) -> HashSet<String> {
        let mut ret = HashSet::new();
        for w in &self.wants {
            ret.insert(w.get_name().clone());
        }
        ret
    }

    /// Every promise this agent could keep for `goal`, with the bindings that
    /// goal implies for the promise's variables.
    ///
    /// Declaration order rather than a set: one agent may declare the same
    /// behavior twice, and two matches of one pattern carry different bindings.
    pub fn get_matching_provides(&self, goal: &str) -> Vec<(Behavior, Bindings)> {
        self.provides
            .iter()
            .filter_map(|b| b.match_goal(goal).map(|bindings| (b.clone(), bindings)))
            .collect()
    }

    /// The promises this agent describes with variables still in them.
    pub fn get_provide_patterns(&self) -> Vec<&Behavior> {
        self.provides
            .iter()
            .filter(|b| !b.get_name_pattern().is_ground())
            .collect()
    }

    pub fn get_all_provides(&self) -> HashSet<Behavior> {
        let mut ret = HashSet::new();
        for b in self.provides.iter() {
            ret.insert(b.clone());
        }
        ret
    }

    /// Every concrete behavior name this agent mentions.
    ///
    /// A parameterized name is left out: it is not a behavior, it stands for a
    /// family of them. Those come from [`Agent::get_behavior_patterns`].
    pub fn get_behaviors(&self) -> HashSet<String> {
        let mut ret = HashSet::new();
        for p in &self.provides {
            if p.get_name_pattern().is_ground() {
                ret.insert(p.get_name().clone());
            }
            for c in p.get_condition_patterns() {
                if c.is_ground() {
                    ret.insert(c.source().clone());
                }
            }
        }
        for w in &self.wants {
            if w.get_name_pattern().is_ground() {
                ret.insert(w.get_name().clone());
            }
        }
        ret
    }

    /// The parameterized names this agent mentions, as written.
    pub fn get_behavior_patterns(&self) -> HashSet<String> {
        let mut ret = HashSet::new();
        for p in &self.provides {
            if !p.get_name_pattern().is_ground() {
                ret.insert(p.get_name().clone());
            }
            for c in p.get_condition_patterns() {
                if !c.is_ground() {
                    ret.insert(c.source().clone());
                }
            }
        }
        ret
    }

    /// Could this agent take part in answering the concrete `behavior_name` —
    /// by promising it, needing it, or depending on it?
    ///
    /// A pattern that covers the name counts.
    pub fn has_ground_behavior(&self, behavior_name: &str) -> bool {
        self.provides.iter().any(|p| {
            p.match_goal(behavior_name).is_some()
                || p.get_condition_patterns()
                    .iter()
                    .any(|c| c.match_ground(behavior_name).is_some())
        }) || self.wants.iter().any(|w| w.get_name() == behavior_name)
    }

    /// Take in what `other` promises and wants, but for what is here already,
    /// and its comment where this agent has none.
    ///
    /// Returns where each of its promises, then each of its wants, now is in
    /// this agent. What was not here is added at the end, in order.
    pub fn merge(&mut self, other: &Agent) -> (Vec<usize>, Vec<usize>) {
        fn place(own: &mut Vec<Behavior>, new: &Behavior, at: Option<usize>) -> usize {
            at.unwrap_or_else(|| {
                own.push(new.clone());
                own.len() - 1
            })
        }
        let mut provides = vec![];
        for p in &other.provides {
            let at = self.provides.iter().position(|own| own.reads_as(p));
            provides.push(place(&mut self.provides, p, at));
        }
        let mut wants = vec![];
        for w in &other.wants {
            let at = self.wants.iter().position(|own| own == w);
            wants.push(place(&mut self.wants, w, at));
        }
        if self.comment.is_empty() {
            self.comment.clone_from(&other.comment);
        }
        (provides, wants)
    }

    /// Replace the conditions the agent already meets itself with whatever
    /// meeting them depends on from outside, where one promise meets each and
    /// that settles (`reduce_one`).
    ///
    /// `elsewhere(condition, inside)` says whether anyone else may keep
    /// `condition` in another way than the agent's own promise `inside` does.
    /// Such a condition stays, so that reducing never changes what is kept.
    ///
    /// The promises come out sorted. Returns, for each in its new place, the
    /// place it had, and the places had by the promises hoisted into it: those
    /// that met a condition now replaced. One left as written has none.
    pub fn reduce(
        &mut self,
        elsewhere: impl Fn(&str, &Behavior) -> bool,
    ) -> Vec<(usize, BTreeSet<usize>)> {
        let originals = std::mem::take(&mut self.provides);
        let mut reduced: Vec<(Behavior, (usize, BTreeSet<usize>))> = originals
            .iter()
            .enumerate()
            .map(|(was, b)| {
                let (b, hoisted) = reduce_one(b, &originals, &elsewhere);
                (b, (was, hoisted))
            })
            .collect();
        // By the promise alone, and stable: equal ones stay in order.
        reduced.sort_by(|(a, _), (b, _)| a.cmp(b));
        let (provides, places) = reduced.into_iter().unzip();
        self.provides = provides;
        places
    }

    /// A copy of this agent under an instance name, with `bindings`
    /// substituted through everything it promises and needs.
    ///
    /// What the bindings do not cover stays parameterized, so a copy can fix
    /// some values and leave the rest to whoever wants the promise.
    ///
    /// `{{!self}}` becomes the instance's name: the copy is the agent, the
    /// base only describes it.
    pub fn make_instance(&self, instance_name: &str, bindings: &Bindings) -> Agent {
        let mut bindings = bindings.clone();
        bindings.extend(self_bindings(instance_name));
        Agent::new(instance_name.to_string())
            .with_provides(
                self.provides
                    .iter()
                    .map(|p| p.instantiate(&bindings))
                    .collect(),
            )
            .with_wants(
                self.wants
                    .iter()
                    .map(|w| w.instantiate(&bindings))
                    .collect(),
            )
    }

    /// A copy with `{{!self}}` replaced by this agent's own name, through
    /// everything it promises and needs.
    pub fn bind_self(&self) -> Agent {
        let mut agent = self.clone();
        agent.provides = self.provides.iter().map(|p| p.bind_self(&self.name)).collect();
        agent.wants = self.wants.iter().map(|w| w.bind_self(&self.name)).collect();
        agent
    }
}

/// How many condition expansions one promise may go through before reduction
/// gives up and leaves the promise as written. A parameterized condition
/// can name something longer than itself, so expansion is not guaranteed to
/// settle on its own.
const MAX_REDUCE_STEPS: usize = 1_000;

/// One promise with its internally-met conditions replaced by their own
/// external conditions, transitively, and which of `provides` met them.
///
/// A promise met inside may declare variables its conditions find
/// (`forSome`). Its conditions come along holding them, so the variables are
/// declared on the outer promise too, renamed (`kc` to `kc_2`, ...) where
/// the outer promise already uses the name.
///
/// A promise that does not settle is returned as written, with none that met
/// it: one that rests on a loop inside (#94), and one that takes over
/// `MAX_REDUCE_STEPS` expansions or comes to a condition too long to read
/// (`MAX_GOAL_LEN`). The agent still makes every promise its conditions are
/// met by, so resolution goes through them one by one, under its own limits,
/// and meets the loop itself. Half expanded, a promise that grows would have
/// up to a thousand conditions, each longer than the last, and every one of
/// them would be resolved (#31).
fn reduce_one(
    behavior: &Behavior,
    provides: &[Behavior],
    elsewhere: &impl Fn(&str, &Behavior) -> bool,
) -> (Behavior, BTreeSet<usize>) {
    let as_written = || (behavior.clone(), BTreeSet::new());
    let own = behavior.get_name().clone();
    let mut for_some: Vec<String> = behavior.get_for_some().to_vec();
    // The names already taken, worked out only once something is hoisted.
    let mut in_use: Option<BTreeSet<String>> = None;
    // Conditions already dealt with, so that a chain reconverging on one is
    // expanded once rather than once per path into it.
    let mut seen: HashSet<String> = HashSet::new();
    // Those being expanded, on the way down to the one at hand.
    let mut open: HashSet<String> = HashSet::new();
    // Taken from the end, so depth first: what one condition needs in turn
    // is all dealt with before `Close` is reached.
    enum Step {
        Look(Pattern),
        Close(String),
    }
    let mut queue: Vec<Step> = (behavior.get_condition_patterns().iter().cloned())
        .map(Step::Look)
        .collect();
    let mut external: Vec<Pattern> = vec![];
    let mut hoisted: BTreeSet<usize> = BTreeSet::new();
    let mut steps = 0;

    while let Some(step) = queue.pop() {
        let condition = match step {
            Step::Look(condition) => condition,
            Step::Close(name) => {
                open.remove(&name);
                continue;
            }
        };
        steps += 1;
        if steps > MAX_REDUCE_STEPS || condition.source().len() > MAX_GOAL_LEN {
            return as_written();
        }
        // It comes back around, to the promise carrying it or to a condition
        // on the way here. Dropping it would hide the loop, and the
        // collective would report as kept what nothing keeps.
        if condition.source() == &own || open.contains(condition.source()) {
            return as_written();
        }
        // One still holding a variable is the same only if the same parts of
        // it were filled in: the wording rule goes by them.
        let known_as = if condition.is_ground() {
            condition.source().clone()
        } else {
            condition.key()
        };
        if !seen.insert(known_as) {
            continue;
        }
        match internally_met(&condition, provides, elsewhere) {
            Some((by, inner, declared)) => {
                hoisted.extend(by);
                open.insert(condition.source().clone());
                queue.push(Step::Close(condition.source().clone()));
                let mut renaming: BTreeMap<String, String> = BTreeMap::new();
                let in_use = in_use.get_or_insert_with(|| {
                    behavior
                        .get_name_pattern()
                        .vars()
                        .into_iter()
                        .map(str::to_string)
                        .chain(behavior.get_for_some().iter().cloned())
                        .collect()
                });
                for variable in declared {
                    let mut name = variable.clone();
                    let mut n = 2;
                    while in_use.contains(&name) {
                        name = format!("{}_{}", variable, n);
                        n += 1;
                    }
                    in_use.insert(name.clone());
                    for_some.push(name.clone());
                    if name != variable {
                        renaming.insert(variable, name);
                    }
                }
                queue.extend(inner.into_iter().map(|c| {
                    Step::Look(if renaming.is_empty() {
                        c
                    } else {
                        c.rename_vars(&renaming)
                    })
                }));
            }
            None => {
                external.push(condition);
            }
        }
    }

    external.sort_by_cached_key(|c| (c.clone(), c.key()));
    let reduced = behavior
        .clone()
        .with_condition_patterns(external)
        .with_for_some(for_some);
    (reduced, hoisted)
}

/// If one of `provides`, and no other that differs, covers `condition`: the
/// places of that promise and of any that reads the same, what it depends on
/// in turn, with the condition's own values substituted through, and the
/// variables it declares for those conditions to find.
///
/// Only ground conditions are expanded. A parameterized condition would have to
/// be matched against a parameterized provider — two open sides, the general
/// unification this design avoids — so it passes through as external.
fn internally_met(
    condition: &Pattern,
    provides: &[Behavior],
    elsewhere: &impl Fn(&str, &Behavior) -> bool,
) -> Option<(Vec<usize>, Vec<Pattern>, Vec<String>)> {
    if !condition.is_ground() {
        return None;
    }
    // Where several promises could cover it, following one would leave out
    // what the others need, and the loops they are on. That is so whether they
    // are all in here or not. Resolution tries them all, so it is left to that.
    let mut covering = provides
        .iter()
        .enumerate()
        .filter_map(|(at, p)| Some((at, p, p.match_goal(condition.source())?)));
    let (at, inner, bindings) = covering.next()?;
    let mut by = vec![at];
    for (at, p, _) in covering {
        if !p.reads_as(inner) {
            return None;
        }
        by.push(at);
    }
    if elsewhere(condition.source(), inner) {
        return None;
    }
    Some((
        by,
        inner
            .get_condition_patterns()
            .iter()
            .map(|c| c.substitute(&bindings))
            .collect(),
        inner.get_for_some().to_vec(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_yaml::{self};

    #[test]
    fn simple() {
        let mut a = Agent::new(String::from("foo"));
        assert_eq!(a.name, "foo");
        assert_eq!(a.comment, "");
        assert_eq!(a.get_name(), "foo");

        a.add_want(Behavior::new(String::from("w1")));
        assert_eq!(a.wants, vec!(Behavior::new(String::from("w1"))));
        assert_eq!(a.get_wants(), HashSet::from([String::from("w1")]));

        assert_eq!(a.provides, vec!());
        a.add_provide(Behavior::new(String::from("p1")));
        a.add_provide(Behavior::new_with_conditions(
            String::from("p2"),
            vec![String::from("c1"), String::from("c2")],
        ));
        assert_eq!(
            a.provides,
            vec!(
                Behavior::new(String::from("p1")),
                Behavior::new_with_conditions(
                    String::from("p2"),
                    vec!(String::from("c1"), String::from("c2")),
                ),
            ),
        );
    }

    #[test]
    fn simple_from_yaml() {
        let a: Agent = serde_yaml::from_str(
            "name: foo
comment: this is a comment
provides:
  - name: p2
    conditions:
      - c2
      - c1
  - name: p1
wants:
  - name: w2
  - name: w1
",
        )
        .expect("Unable to parse");
        assert_eq!(a.name, "foo");
        assert_eq!(a.comment, "this is a comment");
        assert_eq!(
            a.provides,
            vec!(
                Behavior::new_with_conditions(
                    String::from("p2"),
                    vec!(String::from("c2"), String::from("c1"))
                ),
                Behavior::new(String::from("p1")),
            )
        );
        assert_eq!(
            a.wants,
            vec!(
                Behavior::new(String::from("w2")),
                Behavior::new(String::from("w1")),
            )
        );
    }

    #[test]
    fn from_yaml_with_global_conditions() {
        let a: Agent = serde_yaml::from_str(
            "name: foo
comment: this is a comment
provides:
  - name: p1
  - name: p2
    conditions:
      - c2
      - c1
wants:
  - name: w1
  - name: w2
globalConditions:
  - gc1
  - gc2
",
        )
        .expect("Unable to parse");
        assert_eq!(a.name, "foo");
        assert_eq!(a.comment, "this is a comment");
        assert_eq!(
            a.provides,
            vec!(
                Behavior::new_with_conditions(
                    String::from("p1"),
                    vec!(String::from("gc1"), String::from("gc2"))
                ),
                Behavior::new_with_conditions(
                    String::from("p2"),
                    vec!(
                        String::from("c2"),
                        String::from("c1"),
                        String::from("gc1"),
                        String::from("gc2")
                    )
                ),
            ),
        );
    }

    #[test]
    fn to_yaml_simple() {
        let a = Agent::new(String::from("foo"))
            .with_provides(vec![
                Behavior::new(String::from("p1"))
                    .with_conditions(vec![String::from("p1c1"), String::from("p1c2")]),
                Behavior::new(String::from("p2")),
            ])
            .with_wants(vec![
                Behavior::new(String::from("w1")),
                Behavior::new(String::from("w2")),
            ]);
        let s = serde_yaml::to_string(&a).expect("Unable to serialize");
        let expected = "name: foo\nprovides:\n- name: p1\n  conditions:\n  - p1c1\n  - p1c2\n- name: p2\nwants:\n- name: w1\n- name: w2\n";
        assert_eq!(s, expected);
    }

    #[test]
    fn to_yaml_keeps_for_some() {
        let yaml = "name: B\nprovides:\n- name: '{{app}} is up'\n  forSome:\n  - kc\n  conditions:\n  - '{{app}} runs on {{kc}}'\n- name: p2\n";
        let a: Agent = serde_yaml::from_str(yaml).expect("Unable to parse");
        assert_eq!(a.provides()[0].get_for_some(), &["kc".to_string()]);
        assert_eq!(serde_yaml::to_string(&a).expect("Unable to serialize"), yaml);
    }

    #[test]
    fn to_yaml_with_global_conditions() {
        let a = Agent {
            name: String::from("foo"),
            comment: String::from(""),
            provides: vec![
                Behavior::new(String::from("p1")).with_conditions(vec![String::from("gc1")]),
                Behavior::new(String::from("p2")).with_conditions(vec![
                    String::from("c1"),
                    String::from("c2"),
                    String::from("gc1"),
                ]),
            ],
            wants: vec![
                Behavior::new(String::from("w1")),
                Behavior::new(String::from("w2")),
            ],
        };
        let s = serde_yaml::to_string(&a).expect("Unable to serialize");
        let expected = "name: foo\nprovides:\n- name: p1\n- name: p2\n  conditions:\n  - c1\n  - c2\nwants:\n- name: w1\n- name: w2\nglobalConditions:\n- gc1\n";
        assert_eq!(s, expected);
    }

    #[test]
    fn get_conditions() {
        let a: Agent = serde_yaml::from_str(
            "name: foo
provides:
  - name: b3
    conditions:
      - c3
  - name: b1
    conditions:
      - c2
      - c1
  - name: b2
    conditions:
      - c4
  - name: b2
    conditions:
      - c2
",
        )
        .expect("Test parse failure");
        let expected: HashSet<String> = HashSet::from(["c1", "c2", "c3", "c4"])
            .iter()
            .map(|x| x.to_string())
            .collect();
        assert_eq!(a.get_conditions(), expected);
    }

    #[test]
    fn get_behaviors() {
        let a: Agent = serde_yaml::from_str(
            "name: foo
provides:
  - name: b3
    conditions:
      - c3
  - name: b1
    conditions:
      - c2
      - c1
  - name: b2
    conditions:
      - c4
  - name: b2
    conditions:
      - c2
wants:
  - name: w1
  - name: w1
  - name: w2
",
        )
        .expect("Test parse failure");
        let expected: HashSet<String> =
            HashSet::from(["b1", "b2", "b3", "c1", "c2", "c3", "c4", "w1", "w2"])
                .iter()
                .map(|x| x.to_string())
                .collect();
        assert_eq!(a.get_behaviors(), expected);
    }

    #[test]
    fn test_get_all_provides() {
        let a = Agent::build("foo").with_provides(vec![
            Behavior::build("b1").with_conditions(vec![String::from("c1")]),
            Behavior::build("b2").with_conditions(vec![String::from("c2")]),
        ]);
        assert_eq!(
            a.get_all_provides(),
            HashSet::from([
                Behavior::build("b1").with_conditions(vec![String::from("c1")]),
                Behavior::build("b2").with_conditions(vec![String::from("c2")]),
            ])
        );
    }

    #[test]
    fn test_merge() {
        let mut a = Agent::new(String::from("foo")).with_provides(vec![
            Behavior::new(String::from("b1")),
            Behavior::new(String::from("b2")),
        ]);
        a.merge(&Agent::new(String::from("bar")).with_provides(vec![
            Behavior::new(String::from("b2")),
            Behavior::new(String::from("b3")),
        ]));
        assert_eq!(
            a.provides,
            vec!(
                Behavior::new(String::from("b1")),
                Behavior::new(String::from("b2")),
                Behavior::new(String::from("b3")),
            )
        );
    }

    #[test]
    fn test_reduce() {
        let mut a: Agent = serde_yaml::from_str(
            "name: foo
provides:
  - name: b1
    conditions:
      - b2
  - name: b2
    conditions:
      - b3
",
        )
        .unwrap();
        a.reduce(|_, _| false);
        assert_eq!(
            a.provides,
            vec!(
                Behavior::build("b1").with_conditions(vec!(String::from("b3"))),
                Behavior::build("b2").with_conditions(vec!(String::from("b3"))),
            )
        );

        let mut a: Agent = serde_yaml::from_str(
            "name: foo
provides:
  - name: b1
    conditions:
      - b2
  - name: b2
    conditions:
      - b3
  - name: b2
    conditions:
      - b4
",
        )
        .unwrap();
        a.reduce(|_, _| false);
        // `b3` keeps b1, and so does `b4`.
        assert_eq!(
            a.provides,
            vec!(
                Behavior::build("b1").with_conditions(vec!(String::from("b2"))),
                Behavior::build("b2").with_conditions(vec!(String::from("b3"))),
                Behavior::build("b2").with_conditions(vec!(String::from("b4"))),
            )
        );
    }

    #[test]
    fn test_make_instance() {
        let a = Agent::new(String::from("a1"))
            .with_provides(vec![
                Behavior::new(String::from("p1"))
                    .with_conditions(vec![String::from("p1c1"), String::from("p1c2")]),
                Behavior::new(String::from("p2")),
            ])
            .with_wants(vec![
                Behavior::new(String::from("w1")),
                Behavior::new(String::from("w2")),
            ]);
        let result = a.make_instance("i1", &Bindings::new());
        assert_eq!(
            result,
            Agent::new(String::from("i1"))
                .with_provides(vec![
                    Behavior::new(String::from("p1"))
                        .with_conditions(vec![String::from("p1c1"), String::from("p1c2")]),
                    Behavior::new(String::from("p2")),
                ])
                .with_wants(vec![
                    Behavior::new(String::from("w1")),
                    Behavior::new(String::from("w2")),
                ])
        );
    }

    #[test]
    fn test_make_instance_global_conditions() {
        let ia = IntermediateAgent {
            name: String::from("a1"),
            comment: String::from(""),
            provides: vec![Behavior::new(String::from("p1"))
                .with_conditions(vec![String::from("p1c1"), String::from("p1c2")])],
            wants: vec![Behavior::new(String::from("w1"))],
            global_conditions: vec![String::from("gc1"), String::from("gc2")],
        };
        let a = Agent::try_from(ia).unwrap();
        assert_eq!(
            a,
            Agent::new(String::from("a1"))
                .with_provides(vec![Behavior::new(String::from("p1")).with_conditions(
                    vec![
                        String::from("p1c1"),
                        String::from("p1c2"),
                        String::from("gc1"),
                        String::from("gc2"),
                    ]
                )])
                .with_wants(vec![Behavior::new(String::from("w1"))])
        );
    }

    #[test]
    fn test_reduce_carries_declared_variables_along() {
        let mut a: Agent = serde_yaml::from_str(
            "name: sa
provides:
  - name: \"{{node}} served\"
    forSome: [kc]
    conditions:
      - web runs
      - \"{{kc}} hosts {{node}}\"
  - name: web runs
    forSome: [node, kc]
    conditions:
      - \"web on {{node}} via {{kc}}\"
      - \"{{node}} is up\"
",
        )
        .unwrap();
        a.reduce(|_, _| false);
        // `web runs` is met inside, so its conditions move up to the outer
        // promise with their variables; `node` and `kc` are taken there
        // (one by the name, one by its own `forSome`), so they are renamed.
        assert_eq!(
            a.provides,
            vec![
                Behavior::build("web runs")
                    .with_for_some(vec!["node".into(), "kc".into()])
                    .with_conditions(vec![
                        "web on {{node}} via {{kc}}".into(),
                        "{{node}} is up".into()
                    ]),
                Behavior::build("{{node}} served")
                    .with_for_some(vec!["kc".into(), "node_2".into(), "kc_2".into()])
                    .with_conditions(vec![
                        "web on {{node_2}} via {{kc_2}}".into(),
                        "{{kc}} hosts {{node}}".into(),
                        "{{node_2}} is up".into(),
                    ]),
            ]
        );
    }

    #[test]
    fn test_reduce_leaves_parameterized_conditions() {
        let mut a: Agent = serde_yaml::from_str(
            "name: sa
provides:
  - name: outer
    conditions:
      - inner/{{v}}
  - name: inner/{{v}}
",
        )
        .unwrap();
        a.reduce(|_, _| false);
        // `inner/{{v}}` is not ground, so it survives even though the agent
        // looks like it provides it: expanding would need matching an open
        // pattern against an open pattern.
        assert_eq!(
            a.provides,
            vec![
                Behavior::build("inner/{{v}}"),
                Behavior::build("outer").with_conditions(vec![String::from("inner/{{v}}")]),
            ]
        );
    }

    #[test]
    fn test_reduce_expands_a_ground_condition_through_a_pattern() {
        let mut a: Agent = serde_yaml::from_str(
            "name: sa
provides:
  - name: outer
    conditions:
      - inner/p1
  - name: inner/{{v}}
    conditions:
      - external/{{v}}
",
        )
        .unwrap();
        a.reduce(|_, _| false);
        // The ground condition binds v = p1, and what `inner` needs in turn
        // comes out carrying that value.
        assert_eq!(
            a.provides,
            vec![
                Behavior::build("inner/{{v}}")
                    .with_conditions(vec![String::from("external/{{v}}")]),
                Behavior::build("outer").with_conditions(vec![String::from("external/p1")]),
            ]
        );
    }

    #[test]
    fn test_reduce_leaves_a_promise_that_never_settles_as_written() {
        // Each condition is met inside and names something longer: one
        // letter more, or twice as long. The first would go on to the cap on
        // steps; the second to a name no machine can hold long before.
        for longer in ["{{x}}x up", "{{x}}-{{x}} up"] {
            let mut a = Agent::build("sa").with_provides(vec![
                Behavior::build("b").with_conditions(vec!["x up".into(), "c".into()]),
                Behavior::build("c").with_conditions(vec!["outside".into()]),
                Behavior::build("{{x}} up").with_conditions(vec![longer.into()]),
            ]);
            a.reduce(|_, _| false);
            assert_eq!(
                a.provides[0],
                Behavior::build("b").with_conditions(vec!["x up".into(), "c".into()])
            );
        }
    }

    #[test]
    fn test_reduce_keeps_a_self_referential_condition() {
        // b1 needing b1 is a promise that cannot be kept. Reduction has to
        // leave the condition standing: dropping it would say the opposite,
        // that b1 is promised unconditionally.
        let mut a: Agent = serde_yaml::from_str(
            "name: sa
provides:
  - name: b1
    conditions:
      - b1
",
        )
        .unwrap();
        a.reduce(|_, _| false);
        assert_eq!(
            a.provides,
            vec![Behavior::build("b1").with_conditions(vec![String::from("b1")])]
        );
    }

    #[test]
    fn test_reduce_keeps_a_loop_that_closes_through_another_promise() {
        // The shape a collective folds two agents into: b1 needs b2, b2 needs
        // b1. Expanding b1's condition arrives back at b1, so both stay as
        // written rather than b1 being promised outright.
        let mut a: Agent = serde_yaml::from_str(
            "name: sa
provides:
  - name: b1
    conditions:
      - b2
  - name: b2
    conditions:
      - b1
",
        )
        .unwrap();
        a.reduce(|_, _| false);
        assert_eq!(
            a.provides,
            vec![
                Behavior::build("b1").with_conditions(vec![String::from("b2")]),
                Behavior::build("b2").with_conditions(vec![String::from("b1")]),
            ]
        );
    }

    #[test]
    fn test_reduce_leaves_a_promise_above_a_loop_as_written() {
        let provides = |promises: &[(&str, &[&str])]| -> Vec<Behavior> {
            let mut ret: Vec<Behavior> = (promises.iter())
                .map(|(name, conditions)| {
                    Behavior::build(name)
                        .with_conditions(conditions.iter().map(|c| c.to_string()).collect())
                })
                .collect();
            ret.sort();
            ret
        };
        let as_written: [&[(&str, &[&str])]; 4] = [
            &[("b", &["c"]), ("c", &["c"])],
            // Further round, beside what is needed from outside.
            &[("b", &["c"]), ("c", &["d", "out"]), ("d", &["c"])],
            // Reached by two ways.
            &[("b", &["e", "c"]), ("e", &["c"]), ("c", &["c"])],
            // Through the promise's own pattern.
            &[("{{x}} up", &["a up"])],
        ];
        for promises in as_written {
            let mut a = Agent::build("sa").with_provides(provides(promises));
            a.reduce(|_, _| false);
            assert_eq!(a.provides, provides(promises));
        }
    }

    #[test]
    fn test_reduce_leaves_a_condition_several_promises_meet() {
        // `c` can be kept two ways, one needing `out` and one nothing, so
        // `b` is not said to need `out`. `d` has one way and is folded in.
        let mut a = Agent::build("sa").with_provides(vec![
            Behavior::build("b").with_conditions(vec!["c".into(), "d".into()]),
            Behavior::build("c").with_conditions(vec!["out".into()]),
            Behavior::build("c"),
            Behavior::build("d").with_conditions(vec!["far".into()]),
        ]);
        a.reduce(|_, _| false);
        assert_eq!(
            a.provides[0],
            Behavior::build("b").with_conditions(vec!["c".into(), "far".into()])
        );
    }

    #[test]
    fn test_reduce_still_settles_a_chain_that_reconverges() {
        // Two conditions meeting at the same inner promise is not a loop; the
        // shared one is expanded once and its own external condition kept.
        let mut a: Agent = serde_yaml::from_str(
            "name: sa
provides:
  - name: b1
    conditions:
      - c1
      - c2
  - name: c1
    conditions:
      - d
  - name: c2
    conditions:
      - d
  - name: d
    conditions:
      - outside
",
        )
        .unwrap();
        a.reduce(|_, _| false);
        assert_eq!(
            a.provides[0],
            Behavior::build("b1").with_conditions(vec![String::from("outside")])
        );
    }
}
