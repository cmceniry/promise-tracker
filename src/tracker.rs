use crate::assembly::{assemble, Declared, Membership};
// For one test, until #56 removes these.
#[cfg(test)]
use crate::assembly::{by_name, Standing};
use crate::components::Agent;
use crate::components::Behavior;
use crate::components::Instance;
use crate::components::Item;
use crate::components::SuperAgent;
use crate::contract::SetProblem;
use crate::contract::UnknownMember;
use crate::resolve::SharedMemo;
use crate::resolve::UnnamableVariable;
use std::collections::BTreeMap;
// For one test, until #56 removes it.
#[cfg(test)]
use std::collections::BTreeSet;
use std::collections::HashSet;

/// The fields are private to this module: the rest of the crate reads the
/// working agents through [`Tracker::each_working_agent`] and
/// [`Tracker::working_agent`], and `resolve` reaches its memo through
/// [`Tracker::memo`].
#[derive(Debug, Clone)]
pub struct Tracker {
    available_agents: Vec<Agent>,
    available_superagents: Vec<SuperAgent>,
    available_instances: Vec<Instance>,
    /// Each working agent's declarations (one per variant), by name. Kept in
    /// name order, the order resolution walks them in.
    working_agents: BTreeMap<String, Vec<Agent>>,
    /// Who is in which collective, as the items say it.
    membership: Membership,
    /// Whether a collective stands as one merged agent. See
    /// [`Tracker::set_fold_collectives`].
    fold_collectives: bool,
    /// What resolution has settled about the working agents. Filled as
    /// questions are asked, shared by clones, and replaced by an empty one
    /// whenever the working agents are rebuilt.
    memo: SharedMemo,
}

// Need:
// - TODO - schema validation  - ContractCarder
// - TODO ptdiagram?

impl Tracker {
    pub fn new() -> Tracker {
        Tracker {
            available_agents: vec![],
            available_superagents: vec![],
            available_instances: vec![],
            working_agents: BTreeMap::new(),
            membership: Membership::default(),
            fold_collectives: true,
            memo: SharedMemo::default(),
        }
    }

    /// Whether collectives are folded into one working agent each. On by
    /// default.
    pub fn folds_collectives(&self) -> bool {
        self.fold_collectives
    }

    /// Choose how a collective (SuperAgent) stands among the working agents,
    /// and rebuild if that changes anything.
    ///
    /// It changes what is shown, never what is kept, but for the exceptions
    /// `docs/design/parameterized-behaviors.md` §8.1 lists.
    ///
    /// Folded (the default): the collective is one working agent with its
    /// members merged in and its internally-met conditions reduced away; the
    /// members are templates and do not stand on their own.
    ///
    /// Unfolded: the collective is not a working agent. Every agent it
    /// reaches, through any nesting, stands as its own working agent, so a
    /// promise one member makes to another is an ordinary promise between two
    /// agents and a want resolves against the members one by one.
    ///
    /// Instances are the exception. An instance is a copy of its base, and a
    /// copy of a collective is a copy of the whole folded collective, so an
    /// instance built on one is materialized exactly as in folded mode. A
    /// collective that exists only to be copied (an instance base, or one
    /// nested inside one) is a template, and so is an agent that nothing but
    /// such collectives reaches: unfolding it as well would put its promises
    /// on the board twice, once as itself and once inside every copy.
    ///
    /// Unfolding never loses a promise, though. An agent that any other
    /// collective reaches, through any nesting, stands on its own even when
    /// a copied collective also holds it, because folded it would stand
    /// inside that other collective. The same goes for an agent that is
    /// itself an instance base: folded into a collective it still counts
    /// there, so unfolded it stands.
    ///
    /// Collectives that contain one another (see
    /// [`Tracker::membership_cycles`]) leave nothing standing when folded;
    /// unfolded, the agents the loop reaches stand on their own.
    pub fn set_fold_collectives(&mut self, fold: bool) {
        if self.fold_collectives != fold {
            self.fold_collectives = fold;
            self.rebuild();
        }
    }

    pub fn is_empty(&self) -> bool {
        self.working_agents.len() == 0
    }

    pub fn add_agent(&mut self, a: Agent) {
        if self.push_agent(a) {
            self.rebuild();
        }
    }

    pub fn add_superagent(&mut self, sa: SuperAgent) {
        if self.push_superagent(sa) {
            self.rebuild();
        }
    }

    pub fn add_instance(&mut self, i: Instance) {
        if self.push_instance(i) {
            self.rebuild();
        }
    }

    pub fn add_item(&mut self, i: Item) {
        if self.push_item(i) {
            self.rebuild();
        }
    }

    /// Add many items and rebuild once at the end. Adding them one at a time
    /// rebuilds after each, which is quadratic in the size of the contracts.
    pub fn add_items<I: IntoIterator<Item = Item>>(&mut self, items: I) {
        let mut changed = false;
        for i in items {
            changed |= self.push_item(i);
        }
        if changed {
            self.rebuild();
        }
    }

    /// Record an item without rebuilding; false when it was already there.
    fn push_item(&mut self, i: Item) -> bool {
        match i {
            Item::Agent(a) => self.push_agent(a),
            Item::SuperAgent(sa) => self.push_superagent(sa),
            Item::Instance(i) => self.push_instance(i),
        }
    }

    fn push_agent(&mut self, a: Agent) -> bool {
        if self.available_agents.contains(&a) {
            return false;
        }
        self.available_agents.push(a);
        true
    }

    fn push_superagent(&mut self, sa: SuperAgent) -> bool {
        if self.available_superagents.contains(&sa) {
            return false;
        }
        self.available_superagents.push(sa);
        true
    }

    fn push_instance(&mut self, i: Instance) -> bool {
        if self.available_instances.contains(&i) {
            return false;
        }
        self.available_instances.push(i);
        true
    }

    pub fn rebuild(&mut self) {
        let assembly = assemble(&self.declared(), self.fold_collectives);
        self.working_agents = assembly.working_agents;
        self.membership = assembly.membership;
        // What was settled is about the old working agents. A clone taken
        // before keeps the old memo with its old agents.
        self.memo = SharedMemo::default();
    }

    /// The items as added, for `assembly` to read.
    fn declared(&self) -> Declared<'_> {
        Declared {
            agents: &self.available_agents,
            superagents: &self.available_superagents,
            instances: &self.available_instances,
        }
    }

    /// For one test, until #56 removes this.
    #[cfg(test)]
    fn standing(&self) -> Vec<Standing> {
        self.declared()
            .standing(&self.membership, self.fold_collectives)
    }

    /// Working agents whose wants are still parameterized, as
    /// `(agent, want)` pairs.
    ///
    /// Restriction A: resolution starts from a concrete goal, so a want has to
    /// name one. A want may carry a variable in the document that declares it,
    /// as long as an instance's bindings fill it in — which is why this is
    /// answered here, with every document in play, rather than per contract.
    pub fn non_ground_wants(&self) -> Vec<(String, String)> {
        let mut ret: Vec<(String, String)> = vec![];
        for (agent_name, variants) in &self.working_agents {
            for variant in variants {
                for want in variant.wants() {
                    if !want.get_name_pattern().is_ground() {
                        ret.push((agent_name.clone(), want.get_name().clone()));
                    }
                }
            }
        }
        ret.sort();
        ret.dedup();
        ret
    }

    /// Collectives that contain one another, as the loop of names that comes
    /// back around to itself.
    ///
    /// A collective folded into another is a template: it describes something
    /// rather than being it, so it does not stand as a working agent of its
    /// own. When two contain each other, each makes a template of the other and
    /// neither is left standing — nor is anything they hold. The contract
    /// parses, every document loads, and the agents simply are not there.
    ///
    /// Rotated and deduplicated the way [`Resolved::loops`](crate::resolve::Resolved::loops) is, so
    /// `["sa1", "sa2"]` is sa1 containing sa2 containing sa1. A collective that
    /// lists itself comes back as a loop of one.
    pub fn membership_cycles(&self) -> Vec<Vec<String>> {
        self.membership.cycles()
    }

    /// Members of a collective that name no Agent and no SuperAgent loaded
    /// here. Such a name contributes nothing and is not a member
    /// ([`Tracker::collective_members`] leaves it out). Sorted, each
    /// collective and member once.
    ///
    /// Like [`Tracker::dangling_instance_bases`], this needs every document in
    /// play to answer: a member may be declared in a different file.
    pub fn unknown_members(&self) -> Vec<UnknownMember> {
        self.membership.unknown_members()
    }

    /// Declared (`forSome`) variables that can be anything: the only answer
    /// is a promise that holds for any value of them, and nothing could name
    /// one — whoever asks. Sorted, each once.
    ///
    /// The search runs on each condition using the variable as written, the
    /// promise name's variables left open too, so a value something names
    /// for any asker counts. A variable nothing answers at all is not listed:
    /// that is an unsatisfied condition, not an invalid one.
    ///
    /// Like [`Tracker::non_ground_wants`], this needs every document in
    /// play to answer.
    pub fn unnamable_variables(&self) -> Vec<UnnamableVariable> {
        // Each declaration as its author wrote it, under the document that
        // wrote it: an agent (a collective's member or an instance's base
        // included) or an instance's own promises. Not the working agents,
        // where folding puts a member's promise under the collective and
        // hoisting renames what an inner promise declared. The search runs
        // against the working agents, as resolution does.
        let mut declarations: Vec<(String, Behavior)> = vec![];
        for agent in &self.available_agents {
            for promise in agent.bind_self().provides() {
                declarations.push((agent.get_name().clone(), promise.clone()));
            }
        }
        for instance in &self.available_instances {
            for promise in instance.get_provides() {
                declarations.push((
                    instance.get_name().clone(),
                    promise.bind_self(instance.get_name()),
                ));
            }
        }
        self.resolved().unnamable(&declarations)
    }

    /// Instances whose `base` names nothing loaded here, as
    /// `(instance, base)` pairs.
    ///
    /// This needs every document in play to answer, which is why it lives on
    /// the tracker rather than in the per-contract validation pass: a base may
    /// perfectly well be declared in a different file.
    pub fn dangling_instance_bases(&self) -> Vec<(String, String)> {
        self.declared().dangling_instance_bases(&self.membership)
    }

    /// One list of the problems these contracts have together: every check
    /// that needs every document in play, in this order, each in its own
    /// order. This is the one place that knows the full set
    /// (`docs/design/contract-reading.md` decision 3).
    pub fn problems(&self) -> Vec<SetProblem> {
        let mut ret: Vec<SetProblem> = vec![];
        ret.extend(
            self.membership_cycles()
                .into_iter()
                .map(SetProblem::MembershipCycle),
        );
        ret.extend(
            self.unknown_members()
                .into_iter()
                .map(SetProblem::UnknownMember),
        );
        ret.extend(
            self.dangling_instance_bases()
                .into_iter()
                .map(|(instance, base)| SetProblem::DanglingBase { instance, base }),
        );
        ret.extend(
            self.non_ground_wants()
                .into_iter()
                .map(|(agent, want)| SetProblem::NonGroundWant { agent, want }),
        );
        ret.extend(
            self.unnamable_variables()
                .into_iter()
                .map(SetProblem::UnnamableVariable),
        );
        let resolved = self.resolved();
        ret.extend(resolved.loops().into_iter().map(SetProblem::DependencyLoop));
        ret.extend(
            resolved
                .over_work_limit()
                .into_iter()
                .map(SetProblem::OverWorkLimit),
        );
        ret.extend(
            resolved
                .kept_not_in_full()
                .into_iter()
                .map(SetProblem::KeptNotInFull),
        );
        ret
    }

    /// Each working agent's name with its declarations (one per variant), in
    /// name order (byte-wise). For the rest of the crate: resolution and
    /// marks read the working agents through this.
    pub(crate) fn each_working_agent(&self) -> impl Iterator<Item = (&str, &[Agent])> {
        self.working_agents
            .iter()
            .map(|(name, variants)| (name.as_str(), variants.as_slice()))
    }

    /// One working agent's declarations (one per variant), by name. None
    /// when no such working agent.
    pub(crate) fn working_agent(&self, name: &str) -> Option<&[Agent]> {
        self.working_agents.get(name).map(Vec::as_slice)
    }

    /// The memo, for `resolve` only: what it holds is private to that
    /// module, which takes it through `Tracker::with_state`.
    pub(crate) fn memo(&self) -> &SharedMemo {
        &self.memo
    }

    pub fn get_agent_names(&self) -> Vec<&String> {
        let mut ret = vec![];
        for a in &self.available_agents {
            ret.push(a.get_name());
        }
        ret.sort();
        ret
    }

    pub fn has_agent(&self, agent_name: String) -> bool {
        self.working_agents.contains_key(&agent_name)
    }

    /// Is `behavior_name` a concrete behavior something here could answer, ask
    /// for, or depend on — matching a plain declaration, or a pattern covering it?
    ///
    /// Anything guarding a call to
    /// [`Resolved::goal`](crate::resolve::Resolved::goal) wants this: once
    /// names can be parameterized, a name need not be written down anywhere to
    /// have an answer.
    pub fn has_ground_behavior(&self, behavior_name: &str) -> bool {
        self.working_agents.iter().any(|(_, variants)| {
            variants
                .iter()
                .any(|a| a.has_ground_behavior(behavior_name))
        })
    }

    /// The parameterized names in play, as written. Each stands for a family of
    /// behaviors rather than naming one, so none of these can be resolved.
    pub fn get_behavior_patterns(&self) -> HashSet<String> {
        let mut ret = HashSet::new();
        for (_, variants) in &self.working_agents {
            for variant_agent in variants {
                ret.extend(variant_agent.get_behavior_patterns());
            }
        }
        ret
    }

    /// The concrete behaviors this agent promises.
    pub fn get_agent_provides(&self, agent_name: &str) -> Option<HashSet<String>> {
        let agents = self.working_agents.get(agent_name)?;
        let mut ret: HashSet<String> = HashSet::new();
        for agent in agents {
            for behavior in agent.get_all_provides() {
                if behavior.get_name_pattern().is_ground() {
                    ret.insert(behavior.get_name().clone());
                }
            }
        }
        Some(ret)
    }

    /// The agents a collective is built from, flattened through any
    /// collectives among them, in declaration order without repeats. A member
    /// that names nothing is left out ([`Tracker::unknown_members`]). None
    /// when nothing declares a collective by that name.
    pub fn collective_members(&self, name: &str) -> Option<Vec<String>> {
        self.membership.collective_members(name)
    }

    /// The collectives that stand in for `member` when collectives are
    /// folded: every collective reaching it, through any nesting, that is not
    /// itself folded into another collective or copied by an instance. Sorted;
    /// empty when nothing folds it. Answered the same whether or not the
    /// tracker is folded at the moment, so a view can ask before switching.
    pub fn folding_collectives(&self, member: &str) -> Vec<String> {
        self.membership.folding_collectives(member)
    }

    /// Does the collective of this name stand when collectives are folded?
    /// Not when it is a template, or when none is declared. An agent or an
    /// instance of the name may stand either way.
    pub(crate) fn collective_stands_folded(&self, name: &str) -> bool {
        self.membership.stands_folded(name)
    }

    /// Every promise a working agent makes, conditions and all, in
    /// declaration order without repeats. None when no such working agent.
    pub fn get_agent_promises(&self, agent_name: &str) -> Option<Vec<Behavior>> {
        let agents = self.working_agents.get(agent_name)?;
        let mut ret: Vec<Behavior> = vec![];
        for agent in agents {
            for behavior in agent.provides() {
                if !ret.contains(behavior) {
                    ret.push(behavior.clone());
                }
            }
        }
        Some(ret)
    }

    /// `name` as `agent` declares it — a promise, a condition or a want — with
    /// every value a substitution filled in wrapped in `<>`: `<A1> reads R1`
    /// for a want written `{{!self}} reads R1`.
    ///
    /// None when the agent wrote the name out in full, or does not declare it.
    /// For display only; the marked text is not a behavior name.
    pub fn marked_name(&self, agent: &str, name: &str) -> Option<String> {
        let variants = self.working_agents.get(agent)?;
        variants.iter().find_map(|variant| {
            variant
                .provides()
                .iter()
                .flat_map(|p| {
                    std::iter::once(p.get_name_pattern()).chain(p.get_condition_patterns())
                })
                .chain(variant.wants().iter().map(|w| w.get_name_pattern()))
                .find(|p| p.source() == name && p.has_bound())
                .map(|p| p.marked())
        })
    }

    /// The comment on a working agent, if it has one. An instance carries
    /// its base's comment; a collective's members keep their own.
    pub fn get_agent_comment(&self, agent_name: &str) -> Option<String> {
        let agents = self.working_agents.get(agent_name)?;
        agents
            .iter()
            .map(|a| a.get_comment())
            .find(|c| !c.is_empty())
            .map(str::to_string)
    }

    /// The comment on one of an agent's promises, if the promise is written
    /// with one.
    pub fn get_behavior_comment(&self, agent_name: &str, behavior_name: &str) -> Option<String> {
        let agents = self.working_agents.get(agent_name)?;
        agents
            .iter()
            .flat_map(|a| a.provides().iter())
            .filter(|b| b.get_name() == behavior_name)
            .map(|b| b.get_comment())
            .find(|c| !c.is_empty())
            .map(str::to_string)
    }

    /// The parameterized promises this agent makes, as written.
    pub fn get_agent_provide_patterns(&self, agent_name: &str) -> Option<HashSet<String>> {
        let agents = self.working_agents.get(agent_name)?;
        let mut ret: HashSet<String> = HashSet::new();
        for agent in agents {
            for behavior in agent.get_all_provides() {
                if !behavior.get_name_pattern().is_ground() {
                    ret.insert(behavior.get_name().clone());
                }
            }
        }
        Some(ret)
    }

    pub fn get_working_agent_names(&self) -> Vec<&String> {
        let mut ret = vec![];
        for (n, _) in &self.working_agents {
            ret.push(n);
        }
        ret.sort();
        ret
    }

    pub fn get_agent_wants(&self, agent_name: String) -> HashSet<String> {
        let mut ret = HashSet::new();
        let Some(&ref variants) = self.working_agents.get(&agent_name) else {
            return ret;
        };
        for varient in variants {
            ret.extend(varient.get_wants());
        }
        ret
    }

    pub fn get_working_behaviors(&self) -> HashSet<String> {
        let mut ret = HashSet::new();
        for (_, variants) in &self.working_agents {
            for variant_agent in variants {
                ret.extend(variant_agent.get_behaviors());
            }
        }
        ret
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::promise_graph;

    #[test]
    fn test_a_condition_met_inside_and_outside_is_kept_either_way() {
        // #95. `a` can keep `c` only with `out`, which nobody promises; `z`
        // keeps it outright.
        let contract = |around: &dyn Fn(&mut Tracker)| {
            let mut t = Tracker::new();
            t.add_agent(Agent::build("a").with_provides(vec![
                Behavior::build("b1").with_conditions(vec!["c".into()]),
                Behavior::build("c").with_conditions(vec!["out".into()]),
            ]));
            t.add_agent(Agent::build("z").with_provides(vec![Behavior::build("c")]));
            around(&mut t);
            t
        };
        let collective = |name: &str, agents: &[&str]| {
            let new = SuperAgent::new(name.to_string());
            agents.iter().fold(new, |sa, a| sa.with_agent(a))
        };
        for mut t in [
            contract(&|t| t.add_superagent(collective("s", &["a"]))),
            // `z` in a collective of its own, or around the one `a` is in.
            contract(&|t| {
                t.add_superagent(collective("s", &["a"]));
                t.add_superagent(collective("other", &["z"]));
            }),
            contract(&|t| {
                t.add_superagent(collective("inner", &["a"]));
                t.add_superagent(collective("s", &["inner", "z"]));
            }),
            // A copy of the collective, and a copy that keeps `c` itself.
            contract(&|t| {
                t.add_superagent(collective("s", &["a"]));
                t.add_instance(Instance::new("s1", "SuperAgent/s"));
            }),
            contract(&|t| {
                t.add_superagent(collective("s", &["a"]));
                t.add_superagent(collective("unused", &["z"]));
                t.add_instance(Instance::new("u1", "SuperAgent/unused"));
                t.add_instance(
                    Instance::new("s1", "SuperAgent/s").with_provides(vec![Behavior::build("c")]),
                );
            }),
        ] {
            for fold in [true, false] {
                t.set_fold_collectives(fold);
                assert!(t.resolved().goal("b1").is_satisfied());
            }
        }
    }

    #[test]
    fn test_a_promise_made_alike_elsewhere_is_still_folded_in() {
        // Two copies of one collective: what one keeps the other does, so
        // each is still shown needing only what is outside.
        let mut t = Tracker::new();
        t.add_agent(Agent::build("a").with_provides(vec![
            Behavior::build("b").with_conditions(vec!["c".into()]),
            Behavior::build("c").with_conditions(vec!["out".into()]),
        ]));
        t.add_superagent(SuperAgent::new("s".into()).with_agent("a"));
        t.add_instance(Instance::new("s1", "SuperAgent/s"));
        t.add_instance(Instance::new("s2", "SuperAgent/s"));
        for name in ["s1", "s2"] {
            assert_eq!(
                t.get_agent_promises(name).unwrap()[0],
                Behavior::build("b").with_conditions(vec!["out".into()])
            );
        }
    }

    #[test]
    fn test_folding_keeps_apart_what_only_reads_the_same() {
        // `a/{{x}} up`, written out and through `{{!self}}`: the wording rule
        // lets only one of them take `a` from `{{n}}/web up`. In one promise,
        // and in one promise each of two members.
        let needing = |conditions: &[&str]| {
            Behavior::build("p")
                .with_for_some(vec!["x".into()])
                .with_conditions(conditions.iter().map(|c| c.to_string()).collect())
        };
        let (own, plain) = ("{{!self}}/{{x}} up", "a/{{x}} up");
        let one: Vec<(&str, Behavior)> = vec![("a", needing(&[own, plain]))];
        let two = vec![("b", needing(&[plain])), ("a", needing(&[own]))];
        for members in [one, two] {
            let mut t = Tracker::new();
            let mut s = SuperAgent::new("s".into());
            for (name, promise) in members {
                t.add_agent(Agent::build(name).with_provides(vec![promise]));
                s = s.with_agent(name);
            }
            t.add_superagent(s);
            t.add_agent(Agent::build("z").with_provides(vec![Behavior::build("{{n}}/web up")]));
            assert!(t.resolved().goal("p").is_satisfied());
            t.set_fold_collectives(false);
            assert!(t.resolved().goal("p").is_satisfied());
        }
    }

    #[test]
    fn test_a_copy_is_reduced_with_its_bindings_filled_in() {
        // `s` meets `x up` by `{{v}} up`. The copy promises `y up` only, so
        // `b` needs `x up` from outside it, and nobody promises that; what it
        // needs of `y up` it meets itself.
        let mut t = Tracker::new();
        t.add_agent(Agent::build("a").with_provides(vec![
            Behavior::build("b").with_conditions(vec!["x up".into()]),
            Behavior::build("c/{{v}}").with_conditions(vec!["{{v}} up".into()]),
            Behavior::build("{{v}} up").with_conditions(vec!["power".into()]),
        ]));
        t.add_superagent(SuperAgent::new("s".into()).with_agent("a"));
        t.add_instance(Instance::new("s1", "SuperAgent/s").with_binding("v", "y"));
        let mut promises = t.get_agent_promises("s1").unwrap();
        promises.sort();
        let needing = |name: &str, needs: &str| {
            Behavior::build(name).with_conditions(vec![needs.to_string()])
        };
        assert_eq!(
            promises,
            [
                needing("b", "x up"),
                needing("c/y", "power"),
                needing("y up", "power"),
            ]
        );
        assert!(!t.resolved().goal("b").is_satisfied());
    }

    #[test]
    fn test_neither_folding_nor_reducing_changes_what_is_kept() {
        // Random small contracts: agents in collectives, nested ones, copies
        // with a binding, and agents outside them, promising the same few
        // names in several ways, with loops. About half have an agent `s0`
        // or `s1`, the names collectives have.
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut below = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 8) % n
        };
        let (mut compared, mut kept, mut folded_in) = (0, 0, 0);
        for _ in 0..1000 {
            let mut items: Vec<Item> = vec![];
            for agent in 0..5 {
                let provides = (0..1 + below(3))
                    .map(|_| {
                        let name = match below(8) {
                            0 => "{{v}} up".to_string(),
                            n => format!("b{}", n % 7),
                        };
                        let conditions = (0..below(3))
                            .map(|_| match below(10) {
                                0 if name.contains("{{v}}") => "{{v}} up".to_string(),
                                1 if name.contains("{{v}}") => "{{v}} near".to_string(),
                                0 => "x up".to_string(),
                                1 => "y near".to_string(),
                                n => format!("b{}", n % 7),
                            })
                            .collect();
                        Behavior::build(&name).with_conditions(conditions)
                    })
                    .collect();
                items.push(Item::Agent(
                    Agent::build(&format!("a{agent}")).with_provides(provides),
                ));
            }
            if below(2) == 0 {
                let conditions = (0..below(2)).map(|_| format!("b{}", below(7))).collect();
                let promise = Behavior::build(&format!("b{}", below(7)));
                items.push(Item::Agent(
                    Agent::build(&format!("s{}", below(2)))
                        .with_provides(vec![promise.with_conditions(conditions)]),
                ));
            }
            for sa in 0..1 + below(3) {
                let mut collective = SuperAgent::new(format!("s{sa}"))
                    .with_agent(&format!("a{}", below(5)))
                    .with_agent(&format!("a{}", below(5)));
                if sa > 0 && below(2) == 0 {
                    collective = collective.with_agent(&format!("s{}", sa - 1));
                }
                items.push(Item::SuperAgent(collective));
                if below(3) == 0 {
                    for copy in 0..1 + below(2) {
                        let mut i = Instance::new(&format!("i{sa}{copy}"), &format!("s{sa}"));
                        if below(2) == 0 {
                            i = i.with_binding("v", ["x", "y"][below(2) as usize]);
                        }
                        if below(3) == 0 {
                            let name = format!("b{}", below(7));
                            i = i.with_provides(vec![Behavior::build(&name)]);
                        }
                        items.push(Item::Instance(i));
                    }
                }
            }

            let mut folded = Tracker::new();
            folded.add_items(items);
            let mut unfolded = folded.clone();
            unfolded.set_fold_collectives(false);
            let whole = |t: &Tracker| {
                let mut t = t.clone();
                t.working_agents = by_name(t.standing().into_iter().map(|s| s.whole).collect());
                t.memo = SharedMemo::default();
                t
            };
            let all = [whole(&folded), whole(&unfolded), folded, unfolded];
            let conditions = |t: &Tracker| -> BTreeSet<Behavior> {
                (t.each_working_agent())
                    .flat_map(|(_, variants)| variants.iter().flat_map(|a| a.provides()))
                    .cloned()
                    .collect()
            };
            folded_in += usize::from(conditions(&all[0]) != conditions(&all[2]));
            let goals = (0..7).map(|n| format!("b{n}"));
            for goal in goals.chain(["x up".into(), "y up".into()]) {
                let answers = all.each_ref().map(|t| t.resolved().goal(&goal));
                if answers.iter().any(|r| r.is_over_work_limit()) {
                    continue;
                }
                let got = answers.map(|r| r.is_satisfied());
                compared += 1;
                kept += usize::from(got[0]);
                assert!(
                    got.iter().all(|k| *k == got[0]),
                    "`{goal}` kept: whole {} and {}, folded {}, unfolded {}\n{}",
                    got[0],
                    got[1],
                    got[2],
                    got[3],
                    serde_yaml::to_string(&(
                        &all[2].available_agents,
                        &all[2].available_superagents,
                        &all[2].available_instances
                    ))
                    .unwrap()
                );
            }
        }
        // It is about something: both answers are common, and reduction did
        // something in many of them.
        assert!(kept > 1000 && compared - kept > 1000 && folded_in > 300);
    }

    #[test]
    fn test_add_superagent() {
        let mut t = Tracker::new();
        t.add_agent(Agent::build("a1").with_provides(vec![Behavior::build("b1")]));
        t.add_agent(Agent::build("a2").with_provides(vec![Behavior::build("b2")]));
        t.add_agent(Agent::build("a3").with_provides(vec![Behavior::build("b3")]));
        t.add_superagent(
            SuperAgent::new(String::from("sa1"))
                .with_agent("a1")
                .with_agent("a2")
                .with_agent("a3"),
        );
        assert_eq!(t.working_agents.len(), 1);
        let wsa = t.working_agents.get("sa1").unwrap();
        assert_eq!(wsa.len(), 1);
        let all_provides = wsa[0].get_all_provides();
        let mut combined_provides = all_provides.iter().collect::<Vec<&Behavior>>();
        combined_provides.sort();
        assert_eq!(
            combined_provides,
            vec![
                &Behavior::build("b1"),
                &Behavior::build("b2"),
                &Behavior::build("b3"),
            ]
        );

        let mut t = Tracker::new();
        t.add_agent(Agent::build("a1").with_provides(vec![
            Behavior::build("b1").with_conditions(vec![String::from("b2")]),
        ]));
        t.add_agent(Agent::build("a2").with_provides(vec![Behavior::build("b2")]));
        t.add_agent(Agent::build("a3").with_provides(vec![
            Behavior::build("b3").with_conditions(vec![String::from("b4")]),
        ]));
        t.add_superagent(
            SuperAgent::new(String::from("sa1"))
                .with_agent("a1")
                .with_agent("a2")
                .with_agent("a3"),
        );
        t.add_instance(
            Instance::new("i1", "SuperAgent/sa1")
                .with_provides(vec![Behavior::build("i1p1")])
                .with_wants(vec![Behavior::build("i1w1")]),
        );
        t.add_instance(Instance::new("i2", "SuperAgent/sa1"));
        // The collective is a template once something is built from it, so
        // only the copies stand as working agents.
        assert_eq!(t.working_agents.len(), 2);
        let wsa = t.working_agents.get("i1").unwrap();
        let all_provides = wsa[0].get_all_provides();
        let mut combined_provides = all_provides.iter().collect::<Vec<&Behavior>>();
        combined_provides.sort();
        assert_eq!(
            combined_provides,
            vec![
                &Behavior::build("b1"),
                &Behavior::build("b2"),
                &Behavior::build("b3").with_conditions(vec![String::from("b4")]),
                &Behavior::build("i1p1"),
            ]
        );
        let wsa = t.working_agents.get("i2").unwrap();
        let all_provides = wsa[0].get_all_provides();
        let mut combined_provides = all_provides.iter().collect::<Vec<&Behavior>>();
        combined_provides.sort();
        assert_eq!(
            combined_provides,
            vec![
                &Behavior::build("b1"),
                &Behavior::build("b2"),
                &Behavior::build("b3").with_conditions(vec![String::from("b4")]),
            ]
        );

        assert_eq!(
            t.get_agent_provides("i1"),
            Some(
                HashSet::from(["i1p1", "b1", "b2", "b3"])
                    .iter()
                    .map(|x| x.to_string())
                    .collect()
            )
        );

        // Instance-specific wants land on that instance and no other.
        assert_eq!(
            t.get_agent_wants(String::from("i1")),
            HashSet::from([String::from("i1w1")])
        );
        assert_eq!(t.get_agent_wants(String::from("i2")), HashSet::new());
    }

    #[test]
    fn add_items_matches_adding_one_at_a_time() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/kubernetes");
        let mut paths: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "yaml"))
            .collect();
        paths.sort();
        let texts: Vec<String> = paths
            .into_iter()
            .map(|p| std::fs::read_to_string(p).unwrap())
            .collect();
        // Every file twice over, so duplicates are skipped the same way by both.
        let items = || {
            let mut items = Vec::new();
            for text in texts.iter().chain(texts.iter()) {
                items.extend(crate::contract::items(text));
            }
            items
        };

        for fold in [true, false] {
            let mut one_by_one = Tracker::new();
            one_by_one.set_fold_collectives(fold);
            for item in items() {
                one_by_one.add_item(item);
            }
            let mut batched = Tracker::new();
            batched.set_fold_collectives(fold);
            batched.add_items(items());

            assert!(!batched.is_empty());
            // Same inputs kept, and the same working agents built from them
            // (compared in name order: working_agents is a BTreeMap).
            let view = |t: &Tracker| {
                let mut working: Vec<String> = t
                    .working_agents
                    .iter()
                    .map(|(name, agents)| format!("{name}: {agents:?}"))
                    .collect();
                working.sort();
                (
                    format!("{:?}", t.available_agents),
                    format!("{:?}", t.available_superagents),
                    format!("{:?}", t.available_instances),
                    working,
                )
            };
            assert_eq!(view(&batched), view(&one_by_one));
            assert_eq!(
                promise_graph::promise_graph(&batched),
                promise_graph::promise_graph(&one_by_one)
            );
        }
    }

    #[test]
    fn test_a_change_drops_the_memo_and_a_clone_keeps_its_own() {
        let mut t = Tracker::new();
        t.add_agent(Agent::build("a").with_provides(vec![
            Behavior::build("top").with_conditions(vec![String::from("base")]),
        ]));
        let before = t.resolved().goal("top");
        assert!(!before.is_satisfied());
        assert!(t.memo.holds("top"));

        let earlier = t.clone();
        assert!(earlier.memo.is_shared_with(&t.memo));

        t.add_item(Item::Agent(
            Agent::build("b").with_provides(vec![Behavior::build("base")]),
        ));
        assert!(!earlier.memo.is_shared_with(&t.memo));
        assert!(!t.memo.holds("top"));
        assert!(t.resolved().goal("top").is_satisfied());
        assert_eq!(earlier.resolved().goal("top"), before);
    }
}
