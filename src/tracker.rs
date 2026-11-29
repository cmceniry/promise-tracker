use crate::components::Agent;
use crate::components::BaseKind;
use crate::components::Behavior;
use crate::components::Instance;
use crate::components::Item;
use crate::components::SuperAgent;
use crate::resolve::{rotate_to_first, SharedMemo};
use crate::resolve::{HoldsForAny, UnnamableVariable};
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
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
        // An agent folded into a collective, and anything an instance is built
        // from, are templates: they describe something rather than being it, so
        // they do not stand as working agents of their own.
        let mut templates: HashSet<String> = HashSet::new();
        for instance in &self.available_instances {
            templates.insert(instance.get_base().name().clone());
        }
        if self.fold_collectives {
            for sa in &self.available_superagents {
                templates.extend(sa.get_agent_names());
            }
        } else {
            // Only what nothing but a copy reaches stays a template; see
            // `set_fold_collectives`. First the collectives that exist only
            // to be copied: instance bases, and what is nested inside them.
            let mut copied: HashSet<String> = HashSet::new();
            let mut queue: Vec<String> = self
                .available_instances
                .iter()
                .filter_map(|i| self.collective_base(i))
                .map(str::to_string)
                .collect();
            while let Some(name) = queue.pop() {
                if !copied.insert(name.clone()) {
                    continue;
                }
                for sa in self
                    .available_superagents
                    .iter()
                    .filter(|sa| sa.get_name() == &name)
                {
                    for member in sa.get_agent_names() {
                        if self
                            .available_superagents
                            .iter()
                            .any(|other| other.get_name() == &member)
                        {
                            queue.push(member);
                        }
                    }
                }
            }
            for name in &copied {
                templates.extend(self.collective_members(name).unwrap_or_default());
            }
            // Then everything any other collective reaches stands, copied or
            // not, since folded it would stand inside that collective.
            let mut standing: HashSet<String> = HashSet::new();
            for sa in &self.available_superagents {
                if !copied.contains(sa.get_name()) {
                    standing.extend(self.collective_members(sa.get_name()).unwrap_or_default());
                }
            }
            templates.retain(|t| !standing.contains(t));
        }

        // Collectives first, flattened: an instance built on one needs it
        // whole before it can copy it. Unfolded, none of them stands, and an
        // instance flattens its own base in `find_base`.
        let collective_names: Vec<String> = if self.fold_collectives {
            self.available_superagents
                .iter()
                .map(|sa| sa.get_name().clone())
                .collect()
        } else {
            vec![]
        };
        let mut collectives: HashMap<String, Agent> = HashMap::new();
        for name in collective_names {
            if collectives.contains_key(&name) {
                continue;
            }
            if let Some(agent) = self.flatten_collective(&name, &mut HashSet::new()) {
                collectives.insert(name, agent);
            }
        }

        let mut new_working_agents: BTreeMap<String, Vec<Agent>> = BTreeMap::new();

        for (name, collective) in &collectives {
            if templates.contains(name) {
                continue;
            }
            let e = new_working_agents
                .entry(name.clone())
                .or_insert(vec![collective.clone()]);
            e[0].merge(collective);
        }

        for instance in &self.available_instances {
            let base = self.find_base(instance);
            let instance_agent = instance.materialize(&base);
            let e = new_working_agents
                .entry(instance_agent.get_name().clone())
                .or_insert(vec![instance_agent.clone()]);
            e[0].merge(&instance_agent);
        }

        for a in &self.available_agents {
            if templates.contains(a.get_name()) {
                continue;
            }
            let a = a.bind_self();
            let e = new_working_agents
                .entry(a.get_name().clone())
                .or_insert(vec![a.clone()]);
            e[0].merge(&a);
        }

        self.working_agents = new_working_agents;
        // What was settled is about the old working agents. A clone taken
        // before keeps the old memo with its old agents.
        self.memo = SharedMemo::default();
    }

    /// One collective folded into a single agent, its members merged in and
    /// its internally-met conditions reduced away.
    ///
    /// A member that names another collective is folded in whole first, so a
    /// collective built from collectives promises everything its nesting
    /// reaches. `visiting` carries the collectives already being folded on the
    /// way down: one that comes back around to itself contributes nothing the
    /// second time through rather than descending forever.
    ///
    /// Returns `None` when nothing declares a collective by that name.
    fn flatten_collective(&self, name: &str, visiting: &mut HashSet<String>) -> Option<Agent> {
        let members: Vec<String> = self
            .available_superagents
            .iter()
            .filter(|sa| sa.get_name() == name)
            .flat_map(|sa| sa.get_agent_names())
            .collect();
        if !self
            .available_superagents
            .iter()
            .any(|sa| sa.get_name() == name)
        {
            return None;
        }
        if !visiting.insert(name.to_string()) {
            return Some(Agent::new(name.to_string()));
        }

        let mut stub = Agent::new(name.to_string());
        for member in members {
            // A collective member first, matching how an unqualified instance
            // base is looked up; a plain agent otherwise.
            match self.flatten_collective(&member, visiting) {
                Some(inner) => stub.merge(&inner),
                None => self
                    .available_agents
                    .iter()
                    .filter(|a| a.get_name() == &member)
                    // `{{!self}}` is the member, not the collective it is
                    // folded into, so the text reads the same unfolded.
                    .for_each(|a| stub.merge(&a.bind_self())),
            }
        }
        // reduce its behaviors to those that are not internally handled
        stub.reduce();

        visiting.remove(name);
        Some(stub)
    }

    /// The collective an instance is built on, when its base names one: a
    /// base qualified as a SuperAgent, or an unqualified base that a
    /// collective is declared under (the lookup [`Tracker::find_base`] makes).
    fn collective_base<'a>(&self, instance: &'a Instance) -> Option<&'a str> {
        let base = instance.get_base();
        let name = base.name();
        let declared = self
            .available_superagents
            .iter()
            .any(|sa| sa.get_name() == name);
        match base.kind() {
            Some(BaseKind::SuperAgent) | None if declared => Some(name.as_str()),
            _ => None,
        }
    }

    /// What an instance is built from.
    ///
    /// A base that names nothing yields an empty agent, so the instance still
    /// carries whatever it declares itself and the rest of the contract keeps
    /// loading; [`Tracker::dangling_instance_bases`] is what reports it.
    fn find_base(&self, instance: &Instance) -> Agent {
        let base = instance.get_base();
        let name = base.name();
        let collective = || self.flatten_collective(name, &mut HashSet::new());
        let plain = || {
            self.available_agents
                .iter()
                .find(|a| a.get_name() == name)
                .cloned()
        };
        match base.kind() {
            Some(BaseKind::SuperAgent) => collective(),
            Some(BaseKind::Agent) => plain(),
            // Unqualified: a collective first, then a plain agent.
            None => collective().or_else(plain),
        }
        .unwrap_or_else(|| Agent::new(name.clone()))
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
        let mut names: Vec<String> = self
            .available_superagents
            .iter()
            .map(|sa| sa.get_name().clone())
            .collect();
        names.sort();
        names.dedup();

        let mut found: BTreeSet<Vec<String>> = BTreeSet::new();
        let mut clean: HashSet<String> = HashSet::new();
        for name in &names {
            let mut visiting: Vec<String> = vec![];
            self.walk_membership(name, &mut visiting, &mut clean, &mut found);
        }
        found.into_iter().collect()
    }

    /// The descent [`Tracker::flatten_collective`] makes over `agents:` lists,
    /// keeping the loops rather than the promises.
    ///
    /// Returns whether the collective's members were walked in full. The
    /// membership graph is finite — its nodes are the collectives declared —
    /// so the guard on the path down is the only bound needed.
    fn walk_membership(
        &self,
        name: &str,
        visiting: &mut Vec<String>,
        clean: &mut HashSet<String>,
        found: &mut BTreeSet<Vec<String>>,
    ) -> bool {
        if let Some(at) = visiting.iter().position(|n| n == name) {
            found.insert(rotate_to_first(&visiting[at..]));
            return false;
        }
        if clean.contains(name) {
            return true;
        }

        let members: Vec<String> = self
            .available_superagents
            .iter()
            .filter(|sa| sa.get_name() == name)
            .flat_map(|sa| sa.get_agent_names())
            .collect();

        visiting.push(name.to_string());
        let mut complete = true;
        for member in members {
            // Only a member that is itself a collective is an edge here; a
            // plain agent is where the nesting ends.
            if self
                .available_superagents
                .iter()
                .any(|sa| sa.get_name() == &member)
            {
                complete &= self.walk_membership(&member, visiting, clean, found);
            }
        }
        visiting.pop();

        if complete {
            clean.insert(name.to_string());
        }
        complete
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
        let mut ret: Vec<UnnamableVariable> = vec![];
        for (agent_name, promise) in &declarations {
            for variable in promise.get_for_some() {
                let mut named = false;
                let mut holders: Vec<HoldsForAny> = vec![];
                for condition in promise.get_condition_patterns() {
                    if !condition.vars().contains(variable.as_str()) {
                        continue;
                    }
                    let found = self.resolved().propose_pattern(condition);
                    named |= found.names(variable);
                    for holder in found.holding_for_any(variable) {
                        if !holders.contains(holder) {
                            holders.push(holder.clone());
                        }
                    }
                }
                if named || holders.is_empty() {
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
    }

    /// Instances whose `base` names nothing loaded here, as
    /// `(instance, base)` pairs.
    ///
    /// This needs every document in play to answer, which is why it lives on
    /// the tracker rather than in the per-contract validation pass: a base may
    /// perfectly well be declared in a different file.
    pub fn dangling_instance_bases(&self) -> Vec<(String, String)> {
        let mut ret: Vec<(String, String)> = self
            .available_instances
            .iter()
            .filter(|i| {
                let name = i.get_base().name();
                let is_collective = self
                    .available_superagents
                    .iter()
                    .any(|sa| sa.get_name() == name);
                let is_agent = self.available_agents.iter().any(|a| a.get_name() == name);
                match i.get_base().kind() {
                    Some(BaseKind::SuperAgent) => !is_collective,
                    Some(BaseKind::Agent) => !is_agent,
                    None => !is_collective && !is_agent,
                }
            })
            .map(|i| (i.get_name().clone(), i.get_base().to_string()))
            .collect();
        ret.sort();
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

    pub fn has_behavior(&self, behavior_name: String) -> bool {
        self.working_agents
            .iter()
            .any(|(_, variants)| variants.iter().any(|a| a.has_behavior(&behavior_name)))
    }

    /// Is `behavior_name` a concrete behavior something here could answer, ask
    /// for, or depend on — matching a plain declaration, or a pattern covering it?
    ///
    /// [`Tracker::has_behavior`] asks the narrower question of whether that
    /// exact text was written down anywhere. Once names can be parameterized
    /// the two answers diverge, and anything guarding a call to
    /// [`Resolved::goal`](crate::resolve::Resolved::goal) wants this one.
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
    /// collectives among them, in declaration order without repeats. None
    /// when nothing declares a collective by that name.
    pub fn collective_members(&self, name: &str) -> Option<Vec<String>> {
        if !self
            .available_superagents
            .iter()
            .any(|sa| sa.get_name() == name)
        {
            return None;
        }
        let mut out: Vec<String> = vec![];
        let mut visiting: HashSet<String> = HashSet::new();
        self.collect_members(name, &mut visiting, &mut out);
        Some(out)
    }

    /// The collectives that stand in for `member` when collectives are
    /// folded: every collective reaching it, through any nesting, that is not
    /// itself folded into another collective or copied by an instance. Sorted;
    /// empty when nothing folds it. Answered the same whether or not the
    /// tracker is folded at the moment, so a view can ask before switching.
    pub fn folding_collectives(&self, member: &str) -> Vec<String> {
        let nested: HashSet<String> = self
            .available_superagents
            .iter()
            .flat_map(|sa| sa.get_agent_names())
            .collect();
        let copied: HashSet<&str> = self
            .available_instances
            .iter()
            .map(|i| i.get_base().name().as_str())
            .collect();
        let mut ret: Vec<String> = self
            .available_superagents
            .iter()
            .map(|sa| sa.get_name())
            .filter(|name| !nested.contains(*name) && !copied.contains(name.as_str()))
            .filter(|name| {
                self.collective_members(name)
                    .is_some_and(|members| members.iter().any(|m| m == member))
            })
            .cloned()
            .collect();
        ret.sort();
        ret.dedup();
        ret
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

    /// Does any working agent make a promise that could keep the concrete
    /// `goal`, whether or not its conditions hold?
    pub fn has_provider(&self, goal: &str) -> bool {
        self.working_agents.values().any(|variants| {
            variants
                .iter()
                .any(|a| a.provides().iter().any(|b| b.match_goal(goal).is_some()))
        })
    }

    fn collect_members(&self, name: &str, visiting: &mut HashSet<String>, out: &mut Vec<String>) {
        if !visiting.insert(name.to_string()) {
            return;
        }
        let members: Vec<String> = self
            .available_superagents
            .iter()
            .filter(|sa| sa.get_name() == name)
            .flat_map(|sa| sa.get_agent_names())
            .collect();
        for member in members {
            let is_collective = self
                .available_superagents
                .iter()
                .any(|sa| sa.get_name() == &member);
            if is_collective {
                self.collect_members(&member, visiting, out);
            } else if !out.contains(&member) {
                out.push(member);
            }
        }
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

    pub fn is_agent_wants_empty(&self, agent_name: String) -> bool {
        let Some(&ref varients) = self.working_agents.get(&agent_name) else {
            todo!()
        };
        varients.iter().all(|a| a.is_wants_empty())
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
                for document in serde_yaml::Deserializer::from_str(text) {
                    items.push(<Item as serde::Deserialize>::deserialize(document).unwrap());
                }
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
            // (compared in name order: working_agents is a HashMap).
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
