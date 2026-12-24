//! Assembling the working agents from the declared items and the fold
//! choice. See `docs/design/assembly.md`.

use crate::components::Agent;
use crate::components::BaseKind;
use crate::components::Behavior;
use crate::components::Instance;
use crate::components::SuperAgent;
use crate::resolve::rotate_to_first;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;

/// The items as they were added, borrowed from the tracker.
#[derive(Clone, Copy)]
pub(crate) struct Declared<'a> {
    pub(crate) agents: &'a [Agent],
    pub(crate) superagents: &'a [SuperAgent],
    pub(crate) instances: &'a [Instance],
}

/// What assembly makes of the declared items.
pub(crate) struct Assembly {
    /// Each working agent's declarations (one per variant), by name.
    pub(crate) working_agents: BTreeMap<String, Vec<Agent>>,
}

/// The working agents these items give, collectives folded or not.
pub(crate) fn assemble(declared: &Declared, fold: bool) -> Assembly {
    Assembly {
        working_agents: by_name(reduced(&declared.standing(fold))),
    }
}

/// One thing that stands as a working agent, before it is reduced.
pub(crate) struct Standing {
    pub(crate) whole: Agent,
    /// It is a collective, or a copy of one: what it meets itself is to be
    /// reduced away.
    collective: bool,
}

/// Each standing agent, the collectives among them reduced knowing what
/// everything else promises: folding must not change what is kept, so a
/// condition someone outside may keep another way stays for resolution.
fn reduced(standing: &[Standing]) -> Vec<Agent> {
    // Every promise, by the place of what makes it: those under a concrete
    // name by that name, and the parameterized ones.
    let mut concrete: HashMap<&str, Vec<(usize, &Behavior)>> = HashMap::new();
    let mut open: Vec<(usize, &Behavior)> = vec![];
    for (at, one) in standing.iter().enumerate() {
        for promise in one.whole.provides() {
            if promise.get_name_pattern().is_ground() {
                let name = promise.get_name().as_str();
                concrete.entry(name).or_default().push((at, promise));
            } else {
                open.push((at, promise));
            }
        }
    }
    let reduce = |(at, one): (usize, &Standing)| {
        let mut agent = one.whole.clone();
        if one.collective {
            // The same promise made twice is kept by both or by neither, so
            // only one that differs from the one inside counts.
            agent.reduce(|condition, inside| {
                let named = concrete.get(condition).into_iter().flatten();
                named.chain(&open).any(|(by, p)| {
                    *by != at && p.match_goal(condition).is_some() && !p.is_same_declaration(inside)
                })
            });
        }
        agent
    };
    standing.iter().enumerate().map(reduce).collect()
}

/// Working agents by name, those that share one merged.
pub(crate) fn by_name(agents: Vec<Agent>) -> BTreeMap<String, Vec<Agent>> {
    let mut ret: BTreeMap<String, Vec<Agent>> = BTreeMap::new();
    for agent in agents {
        match ret.get_mut(agent.get_name()) {
            Some(variants) => variants[0].merge(&agent),
            None => {
                ret.insert(agent.get_name().clone(), vec![agent]);
            }
        }
    }
    ret
}

impl Declared<'_> {
    /// Everything that stands as a working agent, whole: a collective with
    /// its members merged in, and nothing reduced yet.
    pub(crate) fn standing(&self, fold: bool) -> Vec<Standing> {
        // An agent folded into a collective, and anything an instance is built
        // from, are templates: they describe something rather than being it, so
        // they do not stand as working agents of their own.
        let mut templates: HashSet<String> = HashSet::new();
        for instance in self.instances {
            templates.insert(instance.get_base().name().clone());
        }
        if fold {
            for sa in self.superagents {
                templates.extend(sa.get_agent_names());
            }
        } else {
            // Only what nothing but a copy reaches stays a template; see
            // `set_fold_collectives`. First the collectives that exist only
            // to be copied: instance bases, and what is nested inside them.
            let mut copied: HashSet<String> = HashSet::new();
            let mut queue: Vec<String> = self
                .instances
                .iter()
                .filter_map(|i| self.collective_base(i))
                .map(str::to_string)
                .collect();
            while let Some(name) = queue.pop() {
                if !copied.insert(name.clone()) {
                    continue;
                }
                for sa in self.superagents.iter().filter(|sa| sa.get_name() == &name) {
                    for member in sa.get_agent_names() {
                        if self
                            .superagents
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
            for sa in self.superagents {
                if !copied.contains(sa.get_name()) {
                    standing.extend(self.collective_members(sa.get_name()).unwrap_or_default());
                }
            }
            templates.retain(|t| !standing.contains(t));
        }

        // Unfolded, no collective stands, and an instance merges its own base
        // in `find_base`.
        let mut standing: Vec<Standing> = vec![];
        if fold {
            let names: BTreeSet<&String> = (self.superagents.iter())
                .map(|sa| sa.get_name())
                .filter(|name| !templates.contains(*name))
                .collect();
            for name in names {
                if let Some(whole) = self.flatten_collective(name, &mut HashSet::new()) {
                    standing.push(Standing {
                        whole,
                        collective: true,
                    });
                }
            }
        }
        for instance in self.instances {
            standing.push(Standing {
                whole: instance.materialize(&self.find_base(instance)),
                collective: self.collective_base(instance).is_some(),
            });
        }
        for a in self.agents {
            if !templates.contains(a.get_name()) {
                standing.push(Standing {
                    whole: a.bind_self(),
                    collective: false,
                });
            }
        }
        standing
    }

    /// One collective folded into a single agent, its members merged in. Its
    /// conditions are as its members wrote them: reducing it is left to
    /// `assemble`, once everything it is to stand among is known.
    ///
    /// A member that names another collective is folded in whole, so a
    /// collective built from collectives promises everything its nesting
    /// reaches. `visiting` carries the collectives already being folded on the
    /// way down: one that comes back around to itself contributes nothing the
    /// second time through rather than descending forever.
    ///
    /// Returns `None` when nothing declares a collective by that name.
    fn flatten_collective(&self, name: &str, visiting: &mut HashSet<String>) -> Option<Agent> {
        let members: Vec<String> = self
            .superagents
            .iter()
            .filter(|sa| sa.get_name() == name)
            .flat_map(|sa| sa.get_agent_names())
            .collect();
        if !self.superagents.iter().any(|sa| sa.get_name() == name) {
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
                    .agents
                    .iter()
                    .filter(|a| a.get_name() == &member)
                    // `{{!self}}` is the member, not the collective it is
                    // folded into, so the text reads the same unfolded.
                    .for_each(|a| stub.merge(&a.bind_self())),
            }
        }
        visiting.remove(name);
        Some(stub)
    }

    /// The collective an instance is built on, when its base names one: a
    /// base qualified as a SuperAgent, or an unqualified base that a
    /// collective is declared under (the lookup [`Declared::find_base`] makes).
    fn collective_base<'a>(&self, instance: &'a Instance) -> Option<&'a str> {
        let base = instance.get_base();
        let name = base.name();
        let declared = self.superagents.iter().any(|sa| sa.get_name() == name);
        match base.kind() {
            Some(BaseKind::SuperAgent) | None if declared => Some(name.as_str()),
            _ => None,
        }
    }

    /// What an instance is built from.
    ///
    /// A base that names nothing yields an empty agent, so the instance still
    /// carries whatever it declares itself and the rest of the contract keeps
    /// loading; [`crate::Tracker::dangling_instance_bases`] is what reports it.
    fn find_base(&self, instance: &Instance) -> Agent {
        let base = instance.get_base();
        let name = base.name();
        let collective = || self.flatten_collective(name, &mut HashSet::new());
        let plain = || self.agents.iter().find(|a| a.get_name() == name).cloned();
        match base.kind() {
            Some(BaseKind::SuperAgent) => collective(),
            Some(BaseKind::Agent) => plain(),
            // Unqualified: a collective first, then a plain agent.
            None => collective().or_else(plain),
        }
        .unwrap_or_else(|| Agent::new(name.clone()))
    }

    /// The loops among the collectives; see
    /// [`crate::Tracker::membership_cycles`].
    pub(crate) fn membership_cycles(&self) -> Vec<Vec<String>> {
        let mut names: Vec<String> = self
            .superagents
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

    /// The descent [`Declared::flatten_collective`] makes over `agents:` lists,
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
            .superagents
            .iter()
            .filter(|sa| sa.get_name() == name)
            .flat_map(|sa| sa.get_agent_names())
            .collect();

        visiting.push(name.to_string());
        let mut complete = true;
        for member in members {
            // Only a member that is itself a collective is an edge here; a
            // plain agent is where the nesting ends.
            if self.superagents.iter().any(|sa| sa.get_name() == &member) {
                complete &= self.walk_membership(&member, visiting, clean, found);
            }
        }
        visiting.pop();

        if complete {
            clean.insert(name.to_string());
        }
        complete
    }

    /// Instances whose base names nothing; see
    /// [`crate::Tracker::dangling_instance_bases`].
    pub(crate) fn dangling_instance_bases(&self) -> Vec<(String, String)> {
        let mut ret: Vec<(String, String)> = self
            .instances
            .iter()
            .filter(|i| {
                let name = i.get_base().name();
                let is_collective = self.superagents.iter().any(|sa| sa.get_name() == name);
                let is_agent = self.agents.iter().any(|a| a.get_name() == name);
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

    /// A collective's agents; see [`crate::Tracker::collective_members`].
    pub(crate) fn collective_members(&self, name: &str) -> Option<Vec<String>> {
        if !self.superagents.iter().any(|sa| sa.get_name() == name) {
            return None;
        }
        let mut out: Vec<String> = vec![];
        let mut visiting: HashSet<String> = HashSet::new();
        self.collect_members(name, &mut visiting, &mut out);
        Some(out)
    }

    fn collect_members(&self, name: &str, visiting: &mut HashSet<String>, out: &mut Vec<String>) {
        if !visiting.insert(name.to_string()) {
            return;
        }
        let members: Vec<String> = self
            .superagents
            .iter()
            .filter(|sa| sa.get_name() == name)
            .flat_map(|sa| sa.get_agent_names())
            .collect();
        for member in members {
            let is_collective = self.superagents.iter().any(|sa| sa.get_name() == &member);
            if is_collective {
                self.collect_members(&member, visiting, out);
            } else if !out.contains(&member) {
                out.push(member);
            }
        }
    }

    /// The collectives folding `member` in; see
    /// [`crate::Tracker::folding_collectives`].
    pub(crate) fn folding_collectives(&self, member: &str) -> Vec<String> {
        let nested: HashSet<String> = self
            .superagents
            .iter()
            .flat_map(|sa| sa.get_agent_names())
            .collect();
        let copied: HashSet<&str> = self
            .instances
            .iter()
            .map(|i| i.get_base().name().as_str())
            .collect();
        let mut ret: Vec<String> = self
            .superagents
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
}
