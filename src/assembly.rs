//! Assembling the working agents from the declared items and the fold
//! choice. See `docs/design/assembly.md`.

use crate::components::Agent;
use crate::components::BaseKind;
use crate::components::Behavior;
use crate::components::Instance;
use crate::components::SuperAgent;
use crate::contract::UnknownMember;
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
    /// Who is in which collective. The fold choice has no part in it.
    pub(crate) membership: Membership,
}

/// The working agents these items give, collectives folded or not.
pub(crate) fn assemble(declared: &Declared, fold: bool) -> Assembly {
    let membership = Membership::of(declared);
    let standing = declared.standing(&membership, fold);
    Assembly {
        working_agents: by_name(reduced(&standing)),
        membership,
    }
}

/// What a collective's member names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Named {
    /// A collective, even when an agent is declared under the name too.
    Collective,
    Agent,
    /// No collective and no agent, so it is not a member. An Instance may be
    /// declared under the name, but a collective takes in none.
    Nothing {
        is_instance: bool,
    },
}

/// Who is in which collective, built once from the declared items.
#[derive(Debug, Clone, Default)]
pub(crate) struct Membership {
    /// What each declared collective lists, over every document of its name:
    /// in declaration order, each name once.
    collectives: BTreeMap<String, Vec<(String, Named)>>,
    /// The names that are templates when collectives are folded: whatever a
    /// member or an instance's base names.
    folded_templates: HashSet<String>,
}

/// What a walk down the membership graph has met.
#[derive(Default)]
struct Walk<'a> {
    /// Whether every loop is to be found, and `loops` filled.
    every_loop: bool,
    /// The collectives on the way down to here.
    path: Vec<&'a str>,
    /// The collectives not to be walked again. Unless every loop is wanted,
    /// once the walk is over these are all it reached, those it began from
    /// included.
    done: HashSet<&'a str>,
    /// The agents reached, each once, where it was first met.
    agents: Vec<&'a str>,
    /// What `agents` holds.
    met: HashSet<&'a str>,
    loops: BTreeSet<Vec<String>>,
}

impl Membership {
    fn of(declared: &Declared) -> Membership {
        let agents: HashSet<&str> = (declared.agents.iter())
            .map(|a| a.get_name().as_str())
            .collect();
        let instances: HashSet<&str> = (declared.instances.iter())
            .map(|i| i.get_name().as_str())
            .collect();
        let mut listed: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for sa in declared.superagents {
            let members = listed.entry(sa.get_name().clone()).or_default();
            members.extend(sa.get_agent_names());
        }

        let mut folded_templates: HashSet<String> = (declared.instances.iter())
            .map(|i| i.get_base().name().clone())
            .collect();
        folded_templates.extend(listed.values().flatten().cloned());

        let named = |member: &str| {
            if listed.contains_key(member) {
                Named::Collective
            } else if agents.contains(member) {
                Named::Agent
            } else {
                Named::Nothing {
                    is_instance: instances.contains(member),
                }
            }
        };
        let collectives = (listed.iter())
            .map(|(name, members)| {
                let mut seen: HashSet<&str> = HashSet::new();
                let members = (members.iter())
                    .filter(|m| seen.insert(m.as_str()))
                    .map(|m| (m.clone(), named(m)))
                    .collect();
                (name.clone(), members)
            })
            .collect();
        Membership {
            collectives,
            folded_templates,
        }
    }

    /// Does anything declare a collective by this name?
    fn is_collective(&self, name: &str) -> bool {
        self.collectives.contains_key(name)
    }

    /// What these collectives reach, through any nesting, depth first in
    /// declaration order.
    fn reached_from<'a, 'n>(&'a self, from: impl IntoIterator<Item = &'n str>) -> Walk<'a> {
        let mut walk = Walk::default();
        for name in from {
            self.walk(name, &mut walk);
        }
        walk
    }

    /// The one descent over `agents:` lists. A collective on the path down is
    /// a loop, and is not entered again.
    ///
    /// Returns whether no loop was met on the way. The collectives declared
    /// are finite, so the guard on the path is the only bound needed.
    fn walk<'a>(&'a self, name: &str, walk: &mut Walk<'a>) -> bool {
        let Some((name, members)) = self.collectives.get_key_value(name) else {
            return true;
        };
        if walk.done.contains(name.as_str()) {
            return true;
        }
        if let Some(at) = walk.path.iter().position(|n| n == name) {
            if walk.every_loop {
                let ring: Vec<String> = walk.path[at..].iter().map(|n| n.to_string()).collect();
                walk.loops.insert(rotate_to_first(&ring));
            }
            return false;
        }

        walk.path.push(name);
        let mut no_loop = true;
        for (member, named) in members {
            match named {
                Named::Collective => no_loop &= self.walk(member, walk),
                Named::Agent => {
                    if walk.met.insert(member) {
                        walk.agents.push(member);
                    }
                }
                Named::Nothing { .. } => {}
            }
        }
        walk.path.pop();

        // Another way in may close another loop, so when every loop is wanted
        // only a collective with none under it is done. Otherwise each is:
        // every collective it lists is done or on the path, so walking it
        // again could only reach agents already listed.
        if no_loop || !walk.every_loop {
            walk.done.insert(name);
        }
        no_loop
    }

    /// The loops among the collectives; see
    /// [`crate::Tracker::membership_cycles`].
    pub(crate) fn cycles(&self) -> Vec<Vec<String>> {
        let mut walk = Walk {
            every_loop: true,
            ..Walk::default()
        };
        for name in self.collectives.keys() {
            self.walk(name, &mut walk);
        }
        walk.loops.into_iter().collect()
    }

    /// The members that name no agent and no collective; see
    /// [`crate::Tracker::unknown_members`].
    pub(crate) fn unknown_members(&self) -> Vec<UnknownMember> {
        let mut ret: Vec<UnknownMember> = vec![];
        for (collective, members) in &self.collectives {
            for (member, named) in members {
                if let Named::Nothing { is_instance } = *named {
                    ret.push(UnknownMember {
                        collective: collective.clone(),
                        member: member.clone(),
                        is_instance,
                    });
                }
            }
        }
        ret.sort();
        ret
    }

    /// A collective's agents; see [`crate::Tracker::collective_members`].
    pub(crate) fn collective_members(&self, name: &str) -> Option<Vec<String>> {
        if !self.is_collective(name) {
            return None;
        }
        let reached = self.reached_from([name]).agents;
        Some(reached.into_iter().map(str::to_string).collect())
    }

    /// The collectives that stand when folded, by name.
    fn standing_folded(&self) -> impl Iterator<Item = &String> {
        (self.collectives.keys()).filter(|name| !self.folded_templates.contains(*name))
    }

    /// The collectives folding `member` in; see
    /// [`crate::Tracker::folding_collectives`].
    pub(crate) fn folding_collectives(&self, member: &str) -> Vec<String> {
        self.standing_folded()
            .filter(|name| self.reached_from([name.as_str()]).met.contains(member))
            .cloned()
            .collect()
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
    pub(crate) fn standing(&self, membership: &Membership, fold: bool) -> Vec<Standing> {
        // An agent folded into a collective, and anything an instance is built
        // from, are templates: they describe something rather than being it, so
        // they do not stand as working agents of their own.
        let unfolded_templates: HashSet<String>;
        let templates = if fold {
            &membership.folded_templates
        } else {
            unfolded_templates = self.unfolded_templates(membership);
            &unfolded_templates
        };

        // Unfolded, no collective stands, and an instance merges its own base
        // in `find_base`.
        let mut standing: Vec<Standing> = vec![];
        if fold {
            for name in membership.standing_folded() {
                if let Some(whole) = self.flatten_collective(name, membership) {
                    standing.push(Standing {
                        whole,
                        collective: true,
                    });
                }
            }
        }
        for instance in self.instances {
            standing.push(Standing {
                whole: instance.materialize(&self.find_base(instance, membership)),
                collective: self.collective_base(instance, membership).is_some(),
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

    /// The templates when no collective is folded: only what nothing but a
    /// copy reaches; see `set_fold_collectives`.
    fn unfolded_templates(&self, membership: &Membership) -> HashSet<String> {
        // First the collectives that exist only to be copied: instance bases,
        // and what is nested inside them.
        let bases = (self.instances.iter()).filter_map(|i| self.collective_base(i, membership));
        let copied = membership.reached_from(bases);
        let mut templates: HashSet<String> = (self.instances.iter())
            .map(|i| i.get_base().name().clone())
            .collect();
        templates.extend(copied.agents.iter().map(|a| a.to_string()));
        // Then everything any other collective reaches stands, copied or
        // not, since folded it would stand inside that collective.
        let others = (membership.collectives.keys())
            .map(String::as_str)
            .filter(|name| !copied.done.contains(name));
        for agent in membership.reached_from(others).agents {
            templates.remove(agent);
        }
        templates
    }

    /// One collective folded into a single agent, every agent it reaches
    /// merged in, in the order the walk meets them. Its conditions are as its
    /// members wrote them: reducing it is left to `assemble`, once everything
    /// it is to stand among is known.
    ///
    /// Returns `None` when nothing declares a collective by that name.
    fn flatten_collective(&self, name: &str, membership: &Membership) -> Option<Agent> {
        if !membership.is_collective(name) {
            return None;
        }
        let mut stub = Agent::new(name.to_string());
        for member in membership.reached_from([name]).agents {
            for agent in self.agents.iter().filter(|a| a.get_name() == member) {
                // `{{!self}}` is the member, not the collective it is folded
                // into, so the text reads the same unfolded.
                stub.merge(&agent.bind_self());
            }
        }
        Some(stub)
    }

    /// The collective an instance is built on, when its base names one: a
    /// base qualified as a SuperAgent, or an unqualified base that a
    /// collective is declared under (the lookup [`Declared::find_base`] makes).
    fn collective_base<'a>(
        &self,
        instance: &'a Instance,
        membership: &Membership,
    ) -> Option<&'a str> {
        let base = instance.get_base();
        let name = base.name();
        let declared = membership.is_collective(name);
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
    fn find_base(&self, instance: &Instance, membership: &Membership) -> Agent {
        let base = instance.get_base();
        let name = base.name();
        let collective = || self.flatten_collective(name, membership);
        let plain = || self.agents.iter().find(|a| a.get_name() == name).cloned();
        match base.kind() {
            Some(BaseKind::SuperAgent) => collective(),
            Some(BaseKind::Agent) => plain(),
            // Unqualified: a collective first, then a plain agent.
            None => collective().or_else(plain),
        }
        .unwrap_or_else(|| Agent::new(name.clone()))
    }

    /// Instances whose base names nothing; see
    /// [`crate::Tracker::dangling_instance_bases`].
    pub(crate) fn dangling_instance_bases(&self, membership: &Membership) -> Vec<(String, String)> {
        let mut ret: Vec<(String, String)> = self
            .instances
            .iter()
            .filter(|i| {
                let name = i.get_base().name();
                let is_collective = membership.is_collective(name);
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
}

#[cfg(test)]
mod tests {
    use crate::components::{Agent, Behavior, Instance, Item, SuperAgent};
    use crate::contract::UnknownMember;
    use crate::Tracker;

    /// An agent promising `NAME up`.
    fn agent(name: &str) -> Agent {
        Agent::build(name).with_provides(vec![Behavior::build(&up(name))])
    }

    fn up(name: &str) -> String {
        format!("{name} up")
    }

    fn collective(name: &str, members: &[&str]) -> SuperAgent {
        let new = SuperAgent::new(name.to_string());
        members.iter().fold(new, |sa, m| sa.with_agent(m))
    }

    /// These collectives, and an agent for each of `agents`.
    fn contracts(agents: &[&str], collectives: &[(&str, &[&str])]) -> Tracker {
        let mut t = Tracker::new();
        for name in agents {
            t.add_agent(agent(name));
        }
        for (name, members) in collectives {
            t.add_superagent(collective(name, members));
        }
        t
    }

    /// The names of what a working agent promises, sorted.
    fn promised(t: &Tracker, name: &str) -> Vec<String> {
        let promises = t.get_agent_promises(name).expect("a working agent");
        let mut names: Vec<String> = promises.iter().map(|p| p.get_name().clone()).collect();
        names.sort();
        names
    }

    fn ups(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| up(n)).collect()
    }

    #[test]
    fn a_member_that_names_no_agent_and_no_collective_is_not_a_member() {
        // `gone` is declared nowhere, and `i` is an Instance.
        let mut t = contracts(&["a", "b"], &[("s", &["i", "a", "gone"]), ("t", &["gone"])]);
        t.add_instance(Instance::new("i", "Agent/b"));
        let unknown = |collective: &str, member: &str, is_instance| UnknownMember {
            collective: collective.into(),
            member: member.into(),
            is_instance,
        };
        for fold in [true, false] {
            t.set_fold_collectives(fold);
            assert_eq!(t.collective_members("s").unwrap(), ["a"]);
            assert_eq!(t.collective_members("t").unwrap(), [""; 0]);
            assert_eq!(t.collective_members("gone"), None);
            assert_eq!(t.folding_collectives("a"), ["s"]);
            for member in ["gone", "i"] {
                assert!(t.folding_collectives(member).is_empty());
            }
            // The Instance stands as itself, and is folded into nothing.
            assert_eq!(promised(&t, "i"), ups(&["b"]));
            assert_eq!(promised(&t, if fold { "s" } else { "a" }), ups(&["a"]));
            assert!(!t.has_agent("gone".into()));
            assert_eq!(
                t.unknown_members(),
                [
                    unknown("s", "gone", false),
                    unknown("s", "i", true),
                    unknown("t", "gone", false),
                ]
            );
        }
    }

    #[test]
    fn a_name_that_is_an_instance_and_something_else_is_that_something() {
        let mut t = contracts(&["x", "b"], &[("s", &["x"])]);
        t.add_instance(Instance::new("x", "Agent/b"));
        assert_eq!(t.collective_members("s").unwrap(), ["x"]);
        assert!(t.unknown_members().is_empty());
    }

    #[test]
    fn a_member_that_is_a_collective_and_an_agent_is_the_collective() {
        let mut t = contracts(&["a", "x"], &[("x", &["a"]), ("s", &["x"])]);
        for fold in [true, false] {
            t.set_fold_collectives(fold);
            assert_eq!(t.collective_members("s").unwrap(), ["a"]);
            assert_eq!(t.folding_collectives("a"), ["s"]);
            assert!(t.folding_collectives("x").is_empty());
        }
        t.set_fold_collectives(true);
        assert_eq!(promised(&t, "s"), ups(&["a"]));
    }

    #[test]
    fn a_member_missing_from_two_documents_of_a_collective_is_reported_once() {
        let t = contracts(&["a", "b"], &[("s", &["gone", "a"]), ("s", &["b", "gone"])]);
        assert_eq!(t.collective_members("s").unwrap(), ["a", "b"]);
        assert_eq!(t.unknown_members().len(), 1);
        assert_eq!(t.problems().len(), 1);
    }

    #[test]
    fn collectives_that_contain_one_another_reach_the_same_agents() {
        let mut t = contracts(
            &["a", "b", "c"],
            &[("x", &["a", "y"]), ("y", &["b", "z"]), ("z", &["c", "x"])],
        );
        assert_eq!(t.collective_members("x").unwrap(), ["a", "b", "c"]);
        assert_eq!(t.collective_members("y").unwrap(), ["b", "c", "a"]);
        assert_eq!(t.collective_members("z").unwrap(), ["c", "a", "b"]);
        for base in ["x", "y", "z"] {
            let copy = format!("copy of {base}");
            t.add_instance(Instance::new(&copy, base));
            assert_eq!(promised(&t, &copy), ups(&["a", "b", "c"]));
        }
        assert_eq!(t.membership_cycles(), [["x", "y", "z"]]);
    }

    #[test]
    fn each_loop_is_reported_once_wherever_it_is_met() {
        // One loop below `top` and `other`, which are on none.
        let side: &[(&str, &[&str])] = &[
            ("other", &["y"]),
            ("top", &["a", "x"]),
            ("x", &["b", "y"]),
            ("y", &["x"]),
        ];
        let t = contracts(&["a", "b"], side);
        assert_eq!(t.membership_cycles(), [["x", "y"]]);
        assert_eq!(t.collective_members("top").unwrap(), ["a", "b"]);
        assert_eq!(t.folding_collectives("b"), ["other", "top"]);

        // Three through `hub`, two of them through `p` and two through `q`.
        let several: &[(&str, &[&str])] =
            &[("hub", &["p", "q"]), ("p", &["hub"]), ("q", &["hub", "p"])];
        assert_eq!(
            contracts(&[], several).membership_cycles(),
            [vec!["hub", "p"], vec!["hub", "q"], vec!["hub", "q", "p"]]
        );
    }

    #[test]
    fn a_collective_reached_two_ways_gives_its_members_once() {
        let mut t = contracts(
            &["a", "b", "c", "d"],
            &[
                ("top", &["left", "b", "right", "a"]),
                ("left", &["c", "shared"]),
                ("right", &["shared", "d"]),
                ("shared", &["a", "c"]),
            ],
        );
        assert_eq!(t.collective_members("top").unwrap(), ["c", "a", "b", "d"]);
        assert_eq!(promised(&t, "top"), ups(&["a", "b", "c", "d"]));
        assert!(t.membership_cycles().is_empty());
        t.set_fold_collectives(false);
        assert_eq!(t.get_working_agent_names(), ["a", "b", "c", "d"]);
    }

    #[test]
    fn folding_collectives_are_those_that_stand_folded_and_promise_it() {
        // Random contracts: collectives nested any way, loops included, some
        // members naming nothing, and instances of both kinds.
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut below = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 8) as usize % n
        };
        let agents = ["a0", "a1", "a2", "a3"];
        let collectives = ["s0", "s1", "s2", "s3", "s4"];
        let (mut some, mut none) = (0, 0);
        for _ in 0..300 {
            let mut folded = contracts(&agents, &[]);
            for name in collectives {
                let members: Vec<&str> = (0..1 + below(3))
                    .map(|_| match below(10) {
                        0 => "gone",
                        1..=3 => collectives[below(5)],
                        _ => agents[below(4)],
                    })
                    .collect();
                folded.add_superagent(collective(name, &members));
            }
            for copy in 0..below(3) {
                let base = match below(3) {
                    0 => agents[below(4)],
                    _ => collectives[below(5)],
                };
                folded.add_instance(Instance::new(&format!("i{copy}"), base));
            }
            let mut unfolded = folded.clone();
            unfolded.set_fold_collectives(false);
            for member in agents {
                let expected: Vec<&str> = (collectives.into_iter())
                    .filter(|c| folded.has_agent(c.to_string()))
                    .filter(|c| promised(&folded, c).contains(&up(member)))
                    .collect();
                assert_eq!(folded.folding_collectives(member), expected);
                assert_eq!(unfolded.folding_collectives(member), expected);
                *(if expected.is_empty() {
                    &mut none
                } else {
                    &mut some
                }) += 1;
            }
        }
        assert!(some > 200 && none > 200, "{some} and {none}");
    }

    #[test]
    fn many_collectives_that_all_contain_one_another_come_at_once() {
        // The paths among them are far too many to walk, and so are the
        // loops, so `membership_cycles` is not asked.
        let named =
            |prefix: &str| -> Vec<String> { (0..30).map(|n| format!("{prefix}{n:02}")).collect() };
        let (agents, collectives) = (named("a"), named("s"));
        let mut items: Vec<Item> = vec![];
        for (own, name) in agents.iter().zip(&collectives) {
            let mut members: Vec<&str> = vec![own];
            members.extend(
                collectives
                    .iter()
                    .filter(|c| *c != name)
                    .map(String::as_str),
            );
            items.push(Item::Agent(agent(own)));
            items.push(Item::SuperAgent(collective(name, &members)));
        }
        let mut t = Tracker::new();
        t.add_items(items);
        t.add_superagent(collective("top", &["s00"]));
        t.add_instance(Instance::new("i", "s07"));

        let every: Vec<String> = agents.iter().map(|a| up(a)).collect();
        for fold in [true, false] {
            t.set_fold_collectives(fold);
            for name in &collectives {
                let mut members = t.collective_members(name).unwrap();
                members.sort();
                assert_eq!(members, agents);
            }
            assert_eq!(t.folding_collectives("a05"), ["top"]);
            assert_eq!(promised(&t, "i"), every);
        }
        // Unfolded, `top` is not a copy, so all it reaches stands.
        assert_eq!(t.get_working_agent_names().len(), 1 + agents.len());
        t.set_fold_collectives(true);
        assert_eq!(t.get_working_agent_names(), ["i", "top"]);
        assert_eq!(promised(&t, "top"), every);
    }
}
