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

/// What a reference names: a collective's member, or an instance's base.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Named {
    Collective,
    Agent,
    /// Nothing the reference could mean. An Instance may be declared under
    /// the name, but nothing is built from one.
    Nothing {
        is_instance: bool,
    },
}

/// Who is in which collective, and what a reference names. Built once from the
/// declared items.
#[derive(Debug, Clone, Default)]
pub(crate) struct Membership {
    /// What each declared collective lists, over every document of its name:
    /// in declaration order, each name once.
    collectives: BTreeMap<String, Vec<(String, Named)>>,
    /// The names of the declared agents, and of the instances.
    agents: HashSet<String>,
    instances: HashSet<String>,
    /// The collectives a member or an instance's base names: templates, so
    /// they do not stand when folded.
    template_collectives: HashSet<String>,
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
        // Every name first, for the members to be looked up among.
        let mut ret = Membership {
            collectives: (declared.superagents.iter())
                .map(|sa| (sa.get_name().clone(), vec![]))
                .collect(),
            agents: (declared.agents.iter())
                .map(|a| a.get_name().clone())
                .collect(),
            instances: (declared.instances.iter())
                .map(|i| i.get_name().clone())
                .collect(),
            template_collectives: HashSet::new(),
        };
        let mut seen: HashSet<(&str, String)> = HashSet::new();
        for sa in declared.superagents {
            for member in sa.get_agent_names() {
                if seen.insert((sa.get_name(), member.clone())) {
                    let named = ret.named(&member, None);
                    let members = ret.collectives.entry(sa.get_name().clone());
                    members.or_default().push((member, named));
                }
            }
        }
        let members = ret.members(Named::Collective);
        let bases = ret.bases(declared.instances, Named::Collective);
        ret.template_collectives = members.chain(bases).map(str::to_string).collect();
        ret
    }

    /// What a reference to `name` names: the one lookup of a member (which
    /// has no `kind`) or a base. With no kind, a collective comes first.
    fn named(&self, name: &str, kind: Option<BaseKind>) -> Named {
        let is_collective = self.collectives.contains_key(name);
        let is_agent = self.agents.contains(name);
        match kind {
            Some(BaseKind::SuperAgent) | None if is_collective => Named::Collective,
            Some(BaseKind::Agent) | None if is_agent => Named::Agent,
            _ => Named::Nothing {
                is_instance: self.instances.contains(name),
            },
        }
    }

    /// What an instance's base names.
    fn base_of(&self, instance: &Instance) -> Named {
        let base = instance.get_base();
        self.named(base.name(), base.kind())
    }

    /// The members, of any collective, that name something of this kind.
    fn members(&self, kind: Named) -> impl Iterator<Item = &str> {
        (self.collectives.values().flatten())
            .filter(move |(_, named)| *named == kind)
            .map(|(member, _)| member.as_str())
    }

    /// The bases of these instances that name something of this kind.
    fn bases<'a>(
        &'a self,
        instances: &'a [Instance],
        kind: Named,
    ) -> impl Iterator<Item = &'a str> {
        (instances.iter())
            .filter(move |i| self.base_of(i) == kind)
            .map(|i| i.get_base().name().as_str())
    }

    /// The agents that are templates, so do not stand.
    ///
    /// Folded, whatever a member or a base names is one. Unfolded, only what
    /// nothing but a copy reaches; see [`crate::Tracker::set_fold_collectives`].
    fn template_agents<'a>(&'a self, instances: &'a [Instance], fold: bool) -> HashSet<&'a str> {
        let mut templates: HashSet<&str> = self.bases(instances, Named::Agent).collect();
        if fold {
            templates.extend(self.members(Named::Agent));
            return templates;
        }
        // First the collectives that exist only to be copied: instance bases,
        // and what is nested inside them.
        let copied = self.reached_from(self.bases(instances, Named::Collective));
        templates.extend(copied.agents);
        // Then everything any other collective reaches stands, copied or
        // not, since folded it would stand inside that collective.
        let others = (self.collectives.keys())
            .map(String::as_str)
            .filter(|name| !copied.done.contains(name));
        for agent in self.reached_from(others).agents {
            templates.remove(agent);
        }
        templates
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
        self.collectives.contains_key(name).then(|| {
            let reached = self.reached_from([name]).agents;
            reached.into_iter().map(str::to_string).collect()
        })
    }

    /// The collectives that stand when folded, by name.
    fn standing_folded(&self) -> impl Iterator<Item = &String> {
        (self.collectives.keys()).filter(|name| self.stands_folded(name))
    }

    /// Is there a collective of this name that stands when folded?
    pub(crate) fn stands_folded(&self, name: &str) -> bool {
        self.collectives.contains_key(name) && !self.template_collectives.contains(name)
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
        let mut standing: Vec<Standing> = vec![];
        // Unfolded, no collective stands. An instance of one still copies it
        // whole.
        if fold {
            for name in membership.standing_folded() {
                standing.push(Standing {
                    whole: self.flatten_collective(name, membership),
                    collective: true,
                });
            }
        }
        for instance in self.instances {
            let name = instance.get_base().name();
            let named = membership.base_of(instance);
            let base = match named {
                Named::Collective => self.flatten_collective(name, membership),
                Named::Agent => self.agent(name),
                // The instance still carries what it declares itself, and
                // `dangling_instance_bases` reports the base.
                Named::Nothing { .. } => Agent::new(name.clone()),
            };
            standing.push(Standing {
                whole: instance.materialize(&base),
                collective: named == Named::Collective,
            });
        }
        // A template describes something rather than being it, so it does not
        // stand as a working agent of its own.
        let templates = membership.template_agents(self.instances, fold);
        for a in self.agents {
            if !templates.contains(a.get_name().as_str()) {
                standing.push(Standing {
                    whole: a.bind_self(),
                    collective: false,
                });
            }
        }
        standing
    }

    /// The agent of a name as written, `{{!self}}` and all: every document
    /// that declares it merged, in declaration order.
    fn agent(&self, name: &str) -> Agent {
        let documents = self.agents.iter().filter(|a| a.get_name() == name);
        let merged = documents.cloned().reduce(|mut agent, next| {
            agent.merge(&next);
            agent
        });
        merged.unwrap_or_else(|| Agent::new(name.to_string()))
    }

    /// One collective folded into a single agent, every agent it reaches
    /// merged in, in the order the walk meets them. Its conditions are as its
    /// members wrote them: reducing it is left to `assemble`, once everything
    /// it is to stand among is known.
    fn flatten_collective(&self, name: &str, membership: &Membership) -> Agent {
        let mut stub = Agent::new(name.to_string());
        for member in membership.reached_from([name]).agents {
            // `{{!self}}` is the member, not the collective it is folded into,
            // so the text reads the same unfolded.
            stub.merge(&self.agent(member).bind_self());
        }
        stub
    }

    /// Instances whose base names nothing; see
    /// [`crate::Tracker::dangling_instance_bases`].
    pub(crate) fn dangling_instance_bases(&self, membership: &Membership) -> Vec<(String, String)> {
        let mut ret: Vec<(String, String)> = (self.instances.iter())
            .filter(|i| matches!(membership.base_of(i), Named::Nothing { .. }))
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

    /// An agent `x` promising `x up`, and a collective `x` of `m`.
    fn agent_and_collective_x() -> Tracker {
        contracts(&["x", "m"], &[("x", &["m"])])
    }

    #[test]
    fn a_base_of_kind_agent_leaves_the_collective_of_its_name_standing() {
        let mut t = agent_and_collective_x();
        t.add_instance(Instance::new("i", "Agent/x"));
        for fold in [true, false] {
            t.set_fold_collectives(fold);
            assert_eq!(promised(&t, "i"), ups(&["x"]));
            let stands = if fold { "x" } else { "m" };
            assert_eq!(t.get_working_agent_names(), ["i", stands]);
            assert_eq!(promised(&t, stands), ups(&["m"]));
            assert_eq!(t.folding_collectives("m"), ["x"]);
            assert!(t.problems().is_empty());
        }
    }

    #[test]
    fn a_reference_to_a_collective_leaves_the_agent_of_its_name_standing() {
        for base in ["SuperAgent/x", "x"] {
            let mut t = agent_and_collective_x();
            t.add_instance(Instance::new("i", base));
            for fold in [true, false] {
                t.set_fold_collectives(fold);
                assert_eq!(t.get_working_agent_names(), ["i", "x"]);
                assert_eq!(promised(&t, "i"), ups(&["m"]));
                assert_eq!(promised(&t, "x"), ups(&["x"]));
                assert!(t.folding_collectives("m").is_empty());
            }
        }

        let mut t = agent_and_collective_x();
        t.add_superagent(collective("s", &["x"]));
        for (fold, stands) in [(true, "s"), (false, "m")] {
            t.set_fold_collectives(fold);
            assert_eq!(t.get_working_agent_names(), [stands, "x"]);
            assert_eq!(promised(&t, stands), ups(&["m"]));
            assert_eq!(promised(&t, "x"), ups(&["x"]));
            assert_eq!(t.folding_collectives("m"), ["s"]);
        }
    }

    #[test]
    fn a_base_that_asks_for_the_other_kind_names_nothing() {
        let mut only_agent = contracts(&["x"], &[]);
        only_agent.add_instance(Instance::new("i", "SuperAgent/x"));
        let mut only_collective = contracts(&["m"], &[("x", &["m"])]);
        only_collective.add_instance(Instance::new("i", "Agent/x"));

        for fold in [true, false] {
            for (t, base, stands, promise) in [
                (&mut only_agent, "SuperAgent/x", "x", "x"),
                (
                    &mut only_collective,
                    "Agent/x",
                    if fold { "x" } else { "m" },
                    "m",
                ),
            ] {
                t.set_fold_collectives(fold);
                assert_eq!(t.dangling_instance_bases(), [("i".into(), base.into())]);
                assert_eq!(t.get_working_agent_names(), ["i", stands]);
                assert_eq!(promised(t, "i"), [""; 0]);
                assert_eq!(promised(t, stands), ups(&[promise]));
            }
        }
    }

    #[test]
    fn a_base_agent_in_two_documents_is_copied_from_both() {
        let document = |own: &str, want: &str| {
            Agent::build("b")
                .with_provides(vec![
                    Behavior::build("{{!self}} in {{env}}"),
                    Behavior::build(own),
                ])
                .with_wants(vec![Behavior::build(want)])
        };
        for base in ["b", "Agent/b"] {
            let mut t = Tracker::new();
            t.add_agent(document("{{env}} one", "{{env}} disk"));
            t.add_agent(document("{{env}} two", "{{!self}} key"));
            t.add_instance(Instance::new("i", base).with_binding("env", "prod"));
            assert_eq!(t.get_working_agent_names(), ["i"]);
            // In the order declared, and what both documents promise once.
            let promises = t.working_agent("i").unwrap()[0].provides();
            let names: Vec<&String> = promises.iter().map(|p| p.get_name()).collect();
            assert_eq!(names, ["i in prod", "prod one", "prod two"]);
            let mut wants: Vec<String> = t.get_agent_wants("i".into()).into_iter().collect();
            wants.sort();
            assert_eq!(wants, ["i key", "prod disk"]);
        }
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
