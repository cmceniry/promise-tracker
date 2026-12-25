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
#[derive(Debug, Clone, Copy)]
pub(crate) struct Declared<'a> {
    pub(crate) agents: &'a [Agent],
    pub(crate) superagents: &'a [SuperAgent],
    pub(crate) instances: &'a [Instance],
}

/// What assembly makes of the declared items.
pub(crate) struct Assembly {
    /// The working agents, by name.
    pub(crate) working_agents: BTreeMap<String, Agent>,
    /// Who wrote what they promise and want.
    pub(crate) written: Written,
    /// Who is in which collective. The fold choice has no part in it.
    pub(crate) membership: Membership,
}

/// The working agents these items give, collectives folded or not.
pub(crate) fn assemble(declared: &Declared, fold: bool) -> Assembly {
    let membership = Membership::of(declared);
    let (declarations, standing) = declared.standing(&membership, fold);
    let (working_agents, sources) = by_name(reduced(&standing));
    Assembly {
        working_agents,
        written: Written {
            declarations,
            sources,
        },
        membership,
    }
}

/// Every promise and every want of every declared Agent and Instance, those
/// that do not stand included, each under the name of the document that wrote
/// it: agents, then instances, in the order declared. `{{!self}}` is that
/// name, and nothing else is changed.
#[derive(Debug, Clone, Default)]
struct Declarations {
    promises: Vec<(String, Behavior)>,
    wants: Vec<(String, Behavior)>,
}

impl Declarations {
    /// Add what one document declares, and say where each came from: itself.
    fn add(&mut self, name: &str, provides: &[Behavior], wants: &[Behavior]) -> AgentSources {
        let add = |to: &mut Vec<(String, Behavior)>, all: &[Behavior]| {
            let first = to.len();
            to.extend(all.iter().map(|b| (name.to_string(), b.bind_self(name))));
            (first..to.len()).map(Sources::declared).collect()
        };
        AgentSources {
            promises: add(&mut self.promises, provides),
            wants: add(&mut self.wants, wants),
        }
    }
}

/// One declaration that something of a working agent came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Source {
    /// Its place among the [`Declarations`]: the promises for a promise, the
    /// wants for a want. Only [`Declarations::add`] gives one out, and nothing
    /// is ever taken out of them.
    declaration: usize,
    /// It came through an Instance's copy of its base. Only things of one name
    /// are merged into one working agent, so that Instance has the working
    /// agent's name.
    copied: bool,
}

/// The declarations one promise or want of a working agent came from.
#[derive(Debug, Clone, Default)]
struct Sources {
    /// Those that made it.
    made: BTreeSet<Source>,
    /// Those `reduce` hoisted into it. None for a want.
    hoisted: BTreeSet<Source>,
}

impl Sources {
    fn declared(declaration: usize) -> Sources {
        let copied = false;
        Sources {
            made: BTreeSet::from([Source {
                declaration,
                copied,
            }]),
            hoisted: BTreeSet::new(),
        }
    }

    fn join(&mut self, other: &Sources) {
        self.made.extend(&other.made);
        self.hoisted.extend(&other.hoisted);
    }
}

/// Where everything one agent promises and wants came from: one entry for each
/// of its promises, and one for each of its wants, in the agent's own order.
#[derive(Debug, Clone, Default)]
struct AgentSources {
    promises: Vec<Sources>,
    wants: Vec<Sources>,
}

/// An agent on its way to being a working agent, and where what it promises
/// and wants came from.
///
/// `sources` has an entry for each promise and each want of `agent`, at the
/// same place. This is the one type that changes either, and it changes both;
/// the places `Agent::merge` and `Agent::reduce` return are places in them.
#[derive(Debug, Clone)]
struct Traced {
    agent: Agent,
    sources: AgentSources,
    /// What a copy's base says of itself, empty for anything else. It is kept
    /// apart from the copy's own comment until everything of one name is
    /// merged, so that it gives way to any of theirs.
    base_comment: String,
}

impl Traced {
    fn new(agent: Agent, sources: AgentSources) -> Traced {
        debug_assert_eq!(agent.provides().len(), sources.promises.len());
        debug_assert_eq!(agent.wants().len(), sources.wants.len());
        let base_comment = String::new();
        Traced {
            agent,
            sources,
            base_comment,
        }
    }

    fn empty(name: &str) -> Traced {
        Traced::new(Agent::new(name.to_string()), AgentSources::default())
    }

    /// `{{!self}}` filled in, which moves nothing.
    fn bind_self(self) -> Traced {
        Traced {
            agent: self.agent.bind_self(),
            ..self
        }
    }

    /// The copy an instance makes of this, its base: everything here, then
    /// what the instance declares itself.
    fn copy_for(self, instance: &Instance, own: AgentSources) -> Traced {
        let agent = instance.materialize(&self.agent);
        let copied = |all: Vec<Sources>| {
            all.into_iter().map(|sources| Sources {
                made: (sources.made.into_iter())
                    .map(|source| Source {
                        copied: true,
                        ..source
                    })
                    .collect(),
                // A base is whole: nothing in it is reduced yet.
                hoisted: sources.hoisted,
            })
        };
        let sources = AgentSources {
            promises: copied(self.sources.promises).chain(own.promises).collect(),
            wants: copied(self.sources.wants).chain(own.wants).collect(),
        };
        Traced {
            base_comment: self.agent.get_comment().to_string(),
            ..Traced::new(agent, sources)
        }
    }

    fn merge(&mut self, other: &Traced) {
        fn join(own: &mut Vec<Sources>, others: &[Sources], places: Vec<usize>) {
            for (sources, at) in others.iter().zip(places) {
                // What was not here yet was added at the end.
                if at == own.len() {
                    own.push(Sources::default());
                }
                own[at].join(sources);
            }
        }
        let (promises, wants) = self.agent.merge(&other.agent);
        join(
            &mut self.sources.promises,
            &other.sources.promises,
            promises,
        );
        join(&mut self.sources.wants, &other.sources.wants, wants);
        if self.base_comment.is_empty() {
            self.base_comment.clone_from(&other.base_comment);
        }
    }

    fn reduce(&mut self, elsewhere: impl Fn(&str, &Behavior) -> bool) {
        let before = std::mem::take(&mut self.sources.promises);
        let reduced = self.agent.reduce(elsewhere).into_iter();
        self.sources.promises = reduced
            .map(|(was, hoisted)| {
                let mut sources = before[was].clone();
                for inner in hoisted {
                    sources.hoisted.extend(&before[inner].made);
                }
                sources
            })
            .collect();
    }
}

/// Who wrote what the working agents promise and want.
#[derive(Debug, Clone, Default)]
pub(crate) struct Written {
    declarations: Declarations,
    /// For each working agent, by name.
    sources: BTreeMap<String, AgentSources>,
}

/// Who wrote a promise of a working agent; see
/// [`crate::Tracker::promise_writers`]. Each declaration is the promise as
/// written, `{{!self}}` filled in, beside the name of the Agent or Instance
/// that wrote it: Agents first, then Instances, each in the order declared.
/// Two documents of one name that write the same promise count once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Writers<'a> {
    /// The declarations that made the promise: several where members of a
    /// collective make the same one.
    pub made: Vec<(&'a str, &'a Behavior)>,
    /// The declarations hoisted into it: the promises whose own conditions
    /// folding put in place of one the collective meets itself.
    pub hoisted: Vec<(&'a str, &'a Behavior)>,
}

impl Written {
    /// Every promise declared, under the name of the document that wrote it.
    pub(crate) fn promises(&self) -> &[(String, Behavior)] {
        &self.declarations.promises
    }

    /// Who wrote this promise of this working agent; see
    /// [`crate::Tracker::promise_writers`].
    pub(crate) fn promise_writers(&self, agent: &Agent, promise: &Behavior) -> Option<Writers<'_>> {
        let sources = &self.sources.get(agent.get_name())?.promises;
        let mut all = Sources::default();
        for (own, sources) in agent.provides().iter().zip(sources) {
            if own == promise {
                all.join(sources);
            }
        }
        // Whatever an agent promises, something made.
        if all.made.is_empty() {
            return None;
        }
        let writers = |sources: BTreeSet<Source>| {
            let mut ret: Vec<(&str, &Behavior)> = vec![];
            for source in sources {
                let (name, promise) = &self.declarations.promises[source.declaration];
                if !ret.contains(&(name, promise)) {
                    ret.push((name, promise));
                }
            }
            ret
        };
        Some(Writers {
            made: writers(all.made),
            hoisted: writers(all.hoisted),
        })
    }

    /// Each want of this working agent, with the names of those who would have
    /// to correct it: the Instance where one copied it from its base, else
    /// whoever wrote it.
    pub(crate) fn wants_to_correct<'a>(
        &'a self,
        agent: &'a Agent,
    ) -> impl Iterator<Item = (&'a Behavior, &'a str)> {
        let sources = self.sources.get(agent.get_name());
        let sources = sources.into_iter().flat_map(|s| &s.wants);
        (agent.wants().iter().zip(sources)).flat_map(move |(want, sources)| {
            sources.made.iter().map(move |source| {
                let name = if source.copied {
                    agent.get_name()
                } else {
                    &self.declarations.wants[source.declaration].0
                };
                (want, name.as_str())
            })
        })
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
        let is_collective = self.is_collective(name);
        let is_agent = self.agents.contains(name);
        match kind {
            Some(BaseKind::SuperAgent) | None if is_collective => Named::Collective,
            Some(BaseKind::Agent) | None if is_agent => Named::Agent,
            _ => Named::Nothing {
                is_instance: self.instances.contains(name),
            },
        }
    }

    /// Is a collective of this name declared?
    fn is_collective(&self, name: &str) -> bool {
        self.collectives.contains_key(name)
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
        self.is_collective(name).then(|| {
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
        self.is_collective(name) && !self.template_collectives.contains(name)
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
struct Standing {
    whole: Traced,
    /// It is a collective, or a copy of one: what it meets itself is to be
    /// reduced away.
    collective: bool,
}

/// Each standing agent, the collectives among them reduced knowing what
/// everything else promises: folding must not change what is kept, so a
/// condition someone outside may keep another way stays for resolution.
fn reduced(standing: &[Standing]) -> Vec<Traced> {
    // Every promise, by the place of what makes it: those under a concrete
    // name by that name, and the parameterized ones.
    let mut concrete: HashMap<&str, Vec<(usize, &Behavior)>> = HashMap::new();
    let mut open: Vec<(usize, &Behavior)> = vec![];
    for (at, one) in standing.iter().enumerate() {
        for promise in one.whole.agent.provides() {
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

/// Working agents by name, those that share one merged, and by the same name
/// where what each promises and wants came from.
fn by_name(agents: Vec<Traced>) -> (BTreeMap<String, Agent>, BTreeMap<String, AgentSources>) {
    let mut merged: BTreeMap<String, Traced> = BTreeMap::new();
    for one in agents {
        match merged.get_mut(one.agent.get_name()) {
            Some(first) => first.merge(&one),
            None => {
                merged.insert(one.agent.get_name().clone(), one);
            }
        }
    }
    (merged.into_iter())
        .map(|(name, one)| {
            let mut agent = one.agent;
            if agent.get_comment().is_empty() {
                agent = agent.with_comment(&one.base_comment);
            }
            ((name.clone(), agent), (name, one.sources))
        })
        .unzip()
}

impl Declared<'_> {
    /// Every promise and want as declared, and everything that stands as a
    /// working agent, whole: a collective with its members merged in, and
    /// nothing reduced yet.
    fn standing(&self, membership: &Membership, fold: bool) -> (Declarations, Vec<Standing>) {
        let mut declarations = Declarations::default();
        let agents: Vec<Traced> = (self.agents.iter())
            .map(|a| {
                let sources = declarations.add(a.get_name(), a.provides(), a.wants());
                Traced::new(a.clone(), sources)
            })
            .collect();
        let mut standing: Vec<Standing> = vec![];
        // Unfolded, no collective stands. An instance of one still copies it
        // whole.
        if fold {
            for name in membership.standing_folded() {
                standing.push(Standing {
                    whole: self.flatten_collective(name, membership, &agents),
                    collective: true,
                });
            }
        }
        for instance in self.instances {
            let name = instance.get_base().name();
            let named = membership.base_of(instance);
            let base = match named {
                Named::Collective => self.flatten_collective(name, membership, &agents),
                Named::Agent => agent_named(name, &agents),
                // The instance still carries what it declares itself, and
                // `dangling_instance_bases` reports the base.
                Named::Nothing { .. } => Traced::empty(name),
            };
            let own = declarations.add(
                instance.get_name(),
                instance.get_provides(),
                instance.get_wants(),
            );
            standing.push(Standing {
                whole: base.copy_for(instance, own),
                collective: named == Named::Collective,
            });
        }
        // A template describes something rather than being it, so it does not
        // stand as a working agent of its own.
        let templates = membership.template_agents(self.instances, fold);
        for a in agents {
            if !templates.contains(a.agent.get_name().as_str()) {
                standing.push(Standing {
                    whole: a.bind_self(),
                    collective: false,
                });
            }
        }
        (declarations, standing)
    }

    /// One collective folded into a single agent, every one of `agents` it
    /// reaches merged in, in the order the walk meets them. Its conditions are
    /// as its members wrote them: reducing it is left to `assemble`, once
    /// everything it is to stand among is known. Its comment is the
    /// collective's own, never a member's.
    fn flatten_collective(&self, name: &str, membership: &Membership, agents: &[Traced]) -> Traced {
        let mut stub = Traced::empty(name);
        for member in membership.reached_from([name]).agents {
            // `{{!self}}` is the member, not the collective it is folded into,
            // so the text reads the same unfolded.
            stub.merge(&agent_named(member, agents).bind_self());
        }
        // Over what merging the members brought along.
        let documents = self.superagents.iter().filter(|sa| sa.get_name() == name);
        let comment = documents
            .map(SuperAgent::get_comment)
            .find(|c| !c.is_empty());
        stub.agent = stub.agent.with_comment(comment.unwrap_or_default());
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

/// The agent of a name as written, `{{!self}}` and all: every document of
/// `agents` that declares it merged, in declaration order.
fn agent_named(name: &str, agents: &[Traced]) -> Traced {
    let documents = agents.iter().filter(|a| a.agent.get_name() == name);
    let merged = documents.cloned().reduce(|mut agent, next| {
        agent.merge(&next);
        agent
    });
    merged.unwrap_or_else(|| Traced::empty(name))
}

#[cfg(test)]
mod tests {
    use super::{assemble, by_name, Declared, Membership, Source};
    use crate::components::{Agent, Behavior, Instance, Item, SuperAgent};
    use crate::contract::UnknownMember;
    use crate::test_contracts::load;
    use crate::Tracker;
    use std::collections::BTreeSet;
    use std::collections::HashSet;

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

    fn working(t: &Tracker) -> Vec<String> {
        let mut names: Vec<String> = t.get_working_agent_names().into_iter().cloned().collect();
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
            let promises = t.working_agent("i").unwrap().provides();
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
    fn test_membership_cycles_reports_two_collectives_containing_each_other() {
        let mut t = Tracker::new();
        t.add_superagent(SuperAgent::new(String::from("sa1")).with_agent("sa2"));
        t.add_superagent(SuperAgent::new(String::from("sa2")).with_agent("sa1"));

        assert_eq!(
            t.membership_cycles(),
            vec![vec!["sa1".to_string(), "sa2".to_string()]]
        );
        // and the reason it is worth saying: neither is left standing
        assert!(t.get_working_agent_names().is_empty());
    }

    #[test]
    fn test_membership_cycles_is_empty_for_plain_nesting() {
        let mut t = Tracker::new();
        t.add_agent(Agent::build("a1").with_provides(vec![Behavior::build("b1")]));
        t.add_agent(Agent::build("a2").with_provides(vec![Behavior::build("b2")]));
        t.add_superagent(SuperAgent::new(String::from("sa1")).with_agent("a1"));
        t.add_superagent(
            SuperAgent::new(String::from("sa2"))
                .with_agent("sa1")
                .with_agent("a2"),
        );

        assert!(t.membership_cycles().is_empty());
        // Two collectives naming the same member is sharing, not a loop.
        t.add_superagent(SuperAgent::new(String::from("sa3")).with_agent("sa1"));
        assert!(t.membership_cycles().is_empty());
    }

    #[test]
    fn test_membership_cycles_reports_a_longer_ring_once() {
        let mut t = Tracker::new();
        t.add_superagent(SuperAgent::new(String::from("sa1")).with_agent("sa2"));
        t.add_superagent(SuperAgent::new(String::from("sa2")).with_agent("sa3"));
        t.add_superagent(SuperAgent::new(String::from("sa3")).with_agent("sa1"));

        // Reachable from all three names; reported as one loop.
        assert_eq!(
            t.membership_cycles(),
            vec![vec![
                "sa1".to_string(),
                "sa2".to_string(),
                "sa3".to_string()
            ]]
        );
    }

    #[test]
    fn test_membership_cycles_from_a_written_contract() {
        let mut t = Tracker::new();
        for item in crate::contract::items(
            "kind: SuperAgent
name: sa1
agents:
  - sa2
---
kind: SuperAgent
name: sa2
agents:
  - sa1
",
        ) {
            t.add_item(item);
        }

        assert_eq!(
            t.membership_cycles(),
            vec![vec!["sa1".to_string(), "sa2".to_string()]]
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
        assert_eq!(t.each_working_agent().count(), 1);
        let wsa = t.working_agent("sa1").unwrap();
        let all_provides = wsa.get_all_provides();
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
        assert_eq!(t.each_working_agent().count(), 2);
        let wsa = t.working_agent("i1").unwrap();
        let all_provides = wsa.get_all_provides();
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
        let wsa = t.working_agent("i2").unwrap();
        let all_provides = wsa.get_all_provides();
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
    fn test_an_uninstantiated_base_stands_on_its_own() {
        let mut t = Tracker::new();
        t.add_agent(Agent::build("api").with_provides(vec![Behavior::build("thing")]));
        // Nothing is built from it, so it is a component rather than a template.
        assert_eq!(t.get_working_agent_names(), vec!["api"]);

        t.add_instance(Instance::new("copy", "api"));
        assert_eq!(t.get_working_agent_names(), vec!["copy"]);
    }

    /// The documented wrinkle: a collective's members keep their own names, so
    /// two instances of it say the same thing unless a binding tells them
    /// apart.
    #[test]
    fn test_self_overlaps_across_instances_of_a_collective() {
        let mut t = Tracker::new();
        t.add_agent(Agent::build("db").with_wants(vec![
            Behavior::build("{{!self}} reads R1"),
            Behavior::build("{{!self}}/{{env}} reads R2"),
        ]));
        t.add_superagent(SuperAgent::new(String::from("site")).with_agent("db"));
        t.add_instance(Instance::new("prod", "SuperAgent/site").with_binding("env", "prod"));
        t.add_instance(Instance::new("staging", "SuperAgent/site").with_binding("env", "staging"));

        assert_eq!(
            t.get_agent_wants(String::from("prod")),
            HashSet::from([String::from("db reads R1"), String::from("db/prod reads R2")])
        );
        assert_eq!(
            t.get_agent_wants(String::from("staging")),
            HashSet::from([
                String::from("db reads R1"),
                String::from("db/staging reads R2")
            ])
        );
    }

    #[test]
    fn test_unfolded_membership_loop_leaves_its_agents_standing() {
        let mut t = Tracker::new();
        t.add_agent(Agent::build("a1").with_provides(vec![Behavior::build("w")]));
        t.add_agent(Agent::build("a2").with_provides(vec![Behavior::build("wa1")]));
        t.add_superagent(
            SuperAgent::new(String::from("sa1"))
                .with_agent("a1")
                .with_agent("sa2"),
        );
        t.add_superagent(
            SuperAgent::new(String::from("sa2"))
                .with_agent("a2")
                .with_agent("sa1"),
        );
        t.set_fold_collectives(false);
        assert_eq!(working(&t), vec!["a1", "a2"]);
    }

    /// An agent that is a plain instance base but also sits in a collective
    /// stands unfolded, as it counts inside that collective folded.
    #[test]
    fn test_unfold_keeps_an_instance_base_another_collective_holds() {
        let mut t = Tracker::new();
        t.add_agent(Agent::build("a1").with_provides(vec![Behavior::build("x")]));
        t.add_superagent(SuperAgent::new(String::from("sa2")).with_agent("a1"));
        t.add_instance(Instance::new("i1", "Agent/a1"));
        t.set_fold_collectives(false);
        assert_eq!(working(&t), vec!["a1", "i1"]);
    }

    #[test]
    fn test_folding_collectives_names_the_outermost_collective() {
        let mut t = Tracker::new();
        t.add_agent(Agent::build("a"));
        t.add_agent(Agent::build("b"));
        t.add_agent(Agent::build("loose"));
        t.add_superagent(SuperAgent::new(String::from("inner")).with_agent("a"));
        t.add_superagent(
            SuperAgent::new(String::from("outer"))
                .with_agent("inner")
                .with_agent("b"),
        );
        t.add_superagent(SuperAgent::new(String::from("other")).with_agent("b"));
        assert_eq!(t.folding_collectives("a"), vec!["outer"]);
        assert_eq!(t.folding_collectives("b"), vec!["other", "outer"]);
        assert!(t.folding_collectives("loose").is_empty());
        // Unfolded, the answer is the same: it says where folding would go.
        t.set_fold_collectives(false);
        assert_eq!(t.folding_collectives("a"), vec!["outer"]);
    }

    #[test]
    fn test_folding_collectives_skips_a_collective_only_copied() {
        let mut t = Tracker::new();
        t.add_agent(Agent::build("a"));
        t.add_superagent(SuperAgent::new(String::from("sa")).with_agent("a"));
        t.add_instance(Instance::new("i", "SuperAgent/sa"));
        assert!(t.folding_collectives("a").is_empty());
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
            let mut agents: Vec<Agent> = vec![];
            let mut superagents: Vec<SuperAgent> = vec![];
            let mut instances: Vec<Instance> = vec![];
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
                agents.push(Agent::build(&format!("a{agent}")).with_provides(provides));
            }
            if below(2) == 0 {
                let conditions = (0..below(2)).map(|_| format!("b{}", below(7))).collect();
                let promise = Behavior::build(&format!("b{}", below(7)));
                agents.push(
                    Agent::build(&format!("s{}", below(2)))
                        .with_provides(vec![promise.with_conditions(conditions)]),
                );
            }
            for sa in 0..1 + below(3) {
                let mut collective = SuperAgent::new(format!("s{sa}"))
                    .with_agent(&format!("a{}", below(5)))
                    .with_agent(&format!("a{}", below(5)));
                if sa > 0 && below(2) == 0 {
                    collective = collective.with_agent(&format!("s{}", sa - 1));
                }
                superagents.push(collective);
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
                        instances.push(i);
                    }
                }
            }

            let mut folded = Tracker::new();
            let items = (agents.iter().cloned().map(Item::Agent))
                .chain(superagents.iter().cloned().map(Item::SuperAgent))
                .chain(instances.iter().cloned().map(Item::Instance));
            folded.add_items(items);
            let mut unfolded = folded.clone();
            unfolded.set_fold_collectives(false);
            // What stands before anything is reduced, loaded as plain agents,
            // which nothing reduces.
            let declared = Declared {
                agents: &agents,
                superagents: &superagents,
                instances: &instances,
            };
            let whole = |fold| {
                let membership = Membership::of(&declared);
                let (_, standing) = declared.standing(&membership, fold);
                let (working_agents, _) = by_name(standing.into_iter().map(|s| s.whole).collect());
                let mut t = Tracker::new();
                t.add_items(working_agents.into_values().map(Item::Agent));
                t
            };
            let all = [whole(true), whole(false), folded, unfolded];
            let conditions = |t: &Tracker| -> BTreeSet<Behavior> {
                (t.each_working_agent())
                    .flat_map(|(_, a)| a.provides())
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
                    serde_yaml::to_string(&(&agents, &superagents, &instances)).unwrap()
                );
            }
        }
        // It is about something: both answers are common, and reduction did
        // something in many of them.
        assert!(kept > 1000 && compared - kept > 1000 && folded_in > 300);
    }

    fn needing(name: &str, conditions: &[&str]) -> Behavior {
        let conditions = conditions.iter().map(|c| c.to_string()).collect();
        Behavior::build(name).with_conditions(conditions)
    }

    /// Who made the promises of this name that a working agent makes, and who
    /// wrote what was hoisted into them: `a: b1 <- c1, c2` for `b1` needing
    /// `c1` and `c2`, written by `a`.
    fn writers(t: &Tracker, agent: &str, promise: &str) -> (Vec<String>, Vec<String>) {
        let promises = t.get_agent_promises(agent).expect("a working agent");
        let mut named = promises.iter().filter(|p| p.get_name() == promise);
        let found = named.next().expect("a promise of that name");
        assert!(named.next().is_none(), "two promises named {promise}");
        let writers = t.promise_writers(agent, found).expect("its writers");
        let show = |all: Vec<(&str, &Behavior)>| -> Vec<String> {
            all.into_iter()
                .map(|(by, p)| {
                    format!(
                        "{by}: {} <- {}",
                        p.get_name(),
                        p.get_conditions().join(", ")
                    )
                })
                .collect()
        };
        (show(writers.made), show(writers.hoisted))
    }

    fn only(made: &[&str], hoisted: &[&str]) -> (Vec<String>, Vec<String>) {
        let strings = |all: &[&str]| all.iter().map(|s| s.to_string()).collect();
        (strings(made), strings(hoisted))
    }

    #[test]
    fn a_promise_folded_two_collectives_deep_is_its_members() {
        let mut t = contracts(&["b"], &[("inner", &["a"]), ("top", &["b", "inner"])]);
        t.add_agent(Agent::build("a").with_provides(vec![needing("{{!self}} up", &["power"])]));
        for (fold, stands) in [(true, "top"), (false, "a")] {
            t.set_fold_collectives(fold);
            assert_eq!(
                writers(&t, stands, "a up"),
                only(&["a: a up <- power"], &[])
            );
        }
        assert_eq!(t.promise_writers("top", &Behavior::build("a up")), None);
        assert_eq!(t.promise_writers("b", &Behavior::build("a up")), None);
    }

    #[test]
    fn a_promise_of_an_instance_is_its_bases_or_its_own() {
        let base = Agent::build("b").with_provides(vec![needing("{{!self}} in {{env}}", &["dns"])]);
        for from in ["b", "s"] {
            let mut t = contracts(&[], &[("s", &["b"])]);
            t.add_agent(base.clone());
            t.add_instance(
                Instance::new("i", from)
                    .with_binding("env", "prod")
                    .with_provides(vec![Behavior::build("{{!self}} extra")]),
            );
            // `{{!self}}` is the copy of an agent, but a member of a copy.
            let copied = if from == "b" {
                "i in prod"
            } else {
                "b in prod"
            };
            for fold in [true, false] {
                t.set_fold_collectives(fold);
                assert_eq!(
                    writers(&t, "i", copied),
                    only(&["b: b in {{env}} <- dns"], &[])
                );
                assert_eq!(writers(&t, "i", "i extra"), only(&["i: i extra <- "], &[]));
            }
        }
    }

    #[test]
    fn a_hoisted_condition_is_the_inner_promises_as_its_member_wrote_it() {
        // Folding renames be's `db`, since fe uses the name too.
        let mut t = load(
            r#"kind: SuperAgent
name: team
agents: [fe, be]
---
kind: Agent
name: fe
provides:
  - name: "web served"
    forSome: [db]
    conditions: ["backend ready", "{{db}} is fast"]
---
kind: Agent
name: be
provides:
  - name: "backend ready"
    forSome: [db]
    conditions: ["{{db}} is primary"]
"#,
        );
        let folded = t.get_agent_promises("team").unwrap();
        assert!(folded.iter().any(|p| p.get_for_some() == ["db", "db_2"]));
        let fe = "fe: web served <- backend ready, {{db}} is fast";
        let be = "be: backend ready <- {{db}} is primary";
        assert_eq!(writers(&t, "team", "web served"), only(&[fe], &[be]));
        assert_eq!(writers(&t, "team", "backend ready"), only(&[be], &[]));

        // An offer's promise is asked about as it is.
        let resolved = t.resolved().goal("web served");
        let offer = &resolved.get_unsatisfying_offers()[0];
        let asked = t.promise_writers("team", offer.promise().unwrap()).unwrap();
        assert_eq!(asked.hoisted[0].0, "be");
        assert_eq!(asked.hoisted[0].1.get_for_some(), ["db"]);

        t.set_fold_collectives(false);
        assert_eq!(writers(&t, "fe", "web served"), only(&[fe], &[]));
    }

    #[test]
    fn what_is_hoisted_through_another_promise_counts_too() {
        let mut t = contracts(&[], &[("s", &["d", "c", "b", "a"])]);
        for (name, promises) in [
            (
                "a",
                vec![needing("top", &["mid"]), needing("ring", &["mid", "round"])],
            ),
            (
                "b",
                vec![
                    needing("mid", &["low", "bare"]),
                    needing("round", &["ring"]),
                ],
            ),
            // Two that read the same meet `low`, and one with no conditions
            // meets `bare`.
            ("c", vec![needing("low", &["out"]), needing("bare", &[])]),
            ("d", vec![needing("low", &["out"])]),
        ] {
            t.add_agent(Agent::build(name).with_provides(promises));
        }
        let top = t.get_agent_promises("s").unwrap();
        assert!(top.contains(&needing("top", &["out"])));
        let low = [
            "b: mid <- low, bare",
            "c: low <- out",
            "c: bare <- ",
            "d: low <- out",
        ];
        assert_eq!(writers(&t, "s", "top"), only(&["a: top <- mid"], &low));
        assert_eq!(
            writers(&t, "s", "low"),
            only(&["c: low <- out", "d: low <- out"], &[])
        );
        // On a loop it is left as written, whatever was met on the way.
        assert_eq!(
            writers(&t, "s", "ring"),
            only(&["a: ring <- mid, round"], &[])
        );
        // And so is a condition someone outside may keep in another way.
        t.add_agent(Agent::build("z").with_provides(vec![Behavior::build("mid")]));
        assert_eq!(writers(&t, "s", "top"), only(&["a: top <- mid"], &[]));
    }

    #[test]
    fn every_promise_that_meets_a_condition_alike_is_hoisted() {
        // The copy promises `low` again just as it copied it. They are not
        // merged, so two places in one agent meet the condition of `top`.
        let mut t = contracts(&[], &[("s", &["a", "b"])]);
        let low = || needing("low", &["out"]);
        t.add_agent(Agent::build("a").with_provides(vec![needing("top", &["low"])]));
        t.add_agent(Agent::build("b").with_provides(vec![low()]));
        t.add_instance(Instance::new("i", "s").with_provides(vec![low()]));
        assert_eq!(
            writers(&t, "i", "top"),
            only(&["a: top <- low"], &["b: low <- out", "i: low <- out"])
        );
    }

    #[test]
    fn a_promise_several_make_alike_has_each_as_its_writer() {
        // In the order declared, not that of the members.
        let mut t = contracts(&["x"], &[("s", &["b", "a"]), ("x", &["m"])]);
        for name in ["a", "b", "m"] {
            t.add_agent(Agent::build(name).with_provides(vec![Behavior::build("x up")]));
        }
        assert_eq!(
            writers(&t, "s", "x up"),
            only(&["a: x up <- ", "b: x up <- "], &[])
        );
        // An agent and a collective of one name are one working agent.
        assert_eq!(
            writers(&t, "x", "x up"),
            only(&["x: x up <- ", "m: x up <- "], &[])
        );

        // Two documents of one agent that write the same are one writer.
        let mut t = contracts(&[], &[]);
        for want in ["w1", "w2"] {
            let document = Agent::build("a").with_provides(vec![Behavior::build("x up")]);
            t.add_agent(document.with_wants(vec![Behavior::build(want)]));
        }
        assert_eq!(writers(&t, "a", "x up"), only(&["a: x up <- "], &[]));

        // An instance can promise again what it copied: one promise.
        let mut t = contracts(&["x"], &[]);
        let own = vec![Behavior::build("x up")];
        t.add_instance(Instance::new("i", "x").with_provides(own));
        assert_eq!(
            writers(&t, "i", "x up"),
            only(&["x: x up <- ", "i: x up <- "], &[])
        );
    }

    #[test]
    fn test_dangling_and_open_wants_are_reported() {
        let mut t = Tracker::new();
        t.add_instance(Instance::new("orphan", "SuperAgent/nowhere"));
        t.add_agent(Agent::build("w").with_wants(vec![Behavior::build("thing/{{v}}")]));

        assert_eq!(
            t.dangling_instance_bases(),
            vec![("orphan".to_string(), "SuperAgent/nowhere".to_string())]
        );
        assert_eq!(
            t.non_ground_wants(),
            vec![("w".to_string(), "thing/{{v}}".to_string())]
        );

        // Binding it from an instance settles it.
        let mut t = Tracker::new();
        t.add_agent(Agent::build("base").with_wants(vec![Behavior::build("thing/{{v}}")]));
        t.add_instance(Instance::new("bound", "base").with_binding("v", "x"));
        assert!(t.non_ground_wants().is_empty());
        assert_eq!(
            t.get_agent_wants(String::from("bound")),
            HashSet::from([String::from("thing/x")])
        );
    }

    #[test]
    fn a_want_that_names_no_one_behavior_is_whose_it_is_to_correct() {
        let wanting = |name: &str| Agent::build(name).with_wants(vec![Behavior::build("{{v}} up")]);
        let named = |t: &Tracker| -> Vec<String> {
            let wants = t.non_ground_wants().into_iter();
            wants.map(|(by, want)| format!("{by}: {want}")).collect()
        };
        let check = |mut t: Tracker, expected: &[&str]| {
            for fold in [true, false] {
                t.set_fold_collectives(fold);
                assert_eq!(named(&t), expected, "fold={fold}");
            }
        };

        // The member, through any nesting; each, if several wrote it.
        let mut t = contracts(&["c"], &[("s", &["c", "a"]), ("top", &["s"])]);
        t.add_agent(wanting("a"));
        check(t.clone(), &["a: {{v}} up"]);
        t.add_agent(wanting("c"));
        check(t, &["a: {{v}} up", "c: {{v}} up"]);

        // Of two copies, the one that leaves out the binding. The base is
        // right for the other.
        for base in ["a", "s"] {
            let mut t = contracts(&[], &[("s", &["a"])]);
            t.add_agent(wanting("a"));
            t.add_instance(Instance::new("bound", base).with_binding("v", "x"));
            t.add_instance(Instance::new("left", base));
            t.add_instance(
                Instance::new("own", base)
                    .with_binding("v", "x")
                    .with_wants(vec![Behavior::build("{{w}} up")]),
            );
            // Copied from the agent, it still stands in the collective.
            let mut expected = vec!["left: {{v}} up", "own: {{w}} up"];
            if base == "a" {
                expected.insert(0, "a: {{v}} up");
            }
            check(t, &expected);
        }
    }

    #[test]
    fn everything_a_working_agent_has_was_written_by_someone() {
        // Random contracts: members, nesting (loops included), copies of both
        // kinds with a binding or without, and an agent that shares a
        // collective's name.
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut below = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 8) as usize % n
        };
        let (mut hoisting, mut copies, mut to_correct) = (0, 0, 0);
        for _ in 0..200 {
            let provides = |most: usize, below: &mut dyn FnMut(usize) -> usize| {
                let promises = 0..below(most + 1);
                let promise = |_| {
                    let name = ["b0", "b1", "b2", "b3", "{{!self}} up", "{{v}} on"][below(6)];
                    let mut conditions: Vec<&str> = (0..below(3))
                        .map(|_| ["b0", "b1", "b2", "b3", "out", "{{!self}} up"][below(6)])
                        .collect();
                    if name == "{{v}} on" {
                        conditions.push("{{v}} near");
                    }
                    needing(name, &conditions)
                };
                promises.map(promise).collect::<Vec<Behavior>>()
            };
            let wants = |below: &mut dyn FnMut(usize) -> usize| -> Vec<Behavior> {
                let names = ["{{v}} disk", "{{!self}} needs {{v}}", "b1", "{{!self}} key"];
                let wants = 0..below(3);
                wants.map(|_| Behavior::build(names[below(4)])).collect()
            };
            let mut agents: Vec<Agent> = vec![];
            for name in ["a0", "a1", "a2", "a3", "s0"] {
                if name != "s0" || below(3) == 0 {
                    let agent = Agent::build(name).with_provides(provides(3, &mut below));
                    agents.push(agent.with_wants(wants(&mut below)));
                }
            }
            let names = ["s0", "s1", "s2", "a0", "a1", "a2", "a3"];
            let superagents: Vec<SuperAgent> = (names[..3].iter())
                .map(|name| {
                    let members = [0; 3].map(|_| names[below(7)]);
                    collective(name, &members[..1 + below(3)])
                })
                .collect();
            let mut instances: Vec<Instance> = vec![];
            for name in ["i0", "i1"] {
                let mut instance = Instance::new(name, names[below(7)])
                    .with_provides(provides(1, &mut below))
                    .with_wants(wants(&mut below));
                if below(2) == 0 {
                    instance = instance.with_binding("v", "x");
                }
                instances.push(instance);
            }

            let mut t = Tracker::new();
            let items = (agents.iter().cloned().map(Item::Agent))
                .chain(superagents.iter().cloned().map(Item::SuperAgent))
                .chain(instances.iter().cloned().map(Item::Instance));
            t.add_items(items);

            let declared = Declared {
                agents: &agents,
                superagents: &superagents,
                instances: &instances,
            };
            // Every document's promises and wants, under its name.
            let list = |of_agent: fn(&Agent) -> &[Behavior],
                        of_instance: fn(&Instance) -> &[Behavior]|
             -> Vec<(String, Behavior)> {
                let agents = agents.iter().map(|a| (a.get_name(), of_agent(a)));
                let instances = instances.iter().map(|i| (i.get_name(), of_instance(i)));
                let documents = agents.chain(instances);
                documents
                    .flat_map(|(by, all)| all.iter().map(|b| (by.clone(), b.bind_self(by))))
                    .collect()
            };
            let promises = list(Agent::provides, Instance::get_provides);
            let wants = list(Agent::wants, Instance::get_wants);
            for fold in [true, false] {
                let assembly = assemble(&declared, fold);
                let written = &assembly.written;
                assert_eq!(written.declarations.promises, promises);
                assert_eq!(written.declarations.wants, wants);
                for (name, agent) in &assembly.working_agents {
                    let sources = &written.sources[name];
                    assert_eq!(sources.promises.len(), agent.provides().len());
                    assert_eq!(sources.wants.len(), agent.wants().len());
                    let instance = instances.iter().find(|i| i.get_name() == name);

                    // What a source declares, as it is to read in this agent.
                    let of = |source: &Source, all: &[(String, Behavior)]| -> Behavior {
                        let (by, b) = &all[source.declaration];
                        if !source.copied {
                            let members = assembly.membership.collective_members(name);
                            assert!(by == name || members.is_some_and(|m| m.contains(by)));
                            return b.clone();
                        }
                        let i = instance.expect("a copy is an Instance's");
                        // Copied from an agent, `{{!self}}` is the copy.
                        let own = if i.get_base().name() == by { name } else { by };
                        let own = |text: &str| text.replace(by.as_str(), own);
                        let conditions = b.get_conditions();
                        Behavior::build(&own(b.get_name()))
                            .with_conditions(conditions.iter().map(|c| own(c)).collect())
                            .instantiate(i.get_bindings())
                    };

                    for (want, sources) in agent.wants().iter().zip(&sources.wants) {
                        assert!(!sources.made.is_empty() && sources.hoisted.is_empty());
                        for source in &sources.made {
                            assert_eq!(of(source, &wants), *want);
                        }
                    }
                    for (promise, sources) in agent.provides().iter().zip(&sources.promises) {
                        assert!(!sources.made.is_empty());
                        let hoisted: Vec<Behavior> =
                            sources.hoisted.iter().map(|s| of(s, &promises)).collect();
                        hoisting += usize::from(!hoisted.is_empty());
                        for source in &sources.made {
                            copies += usize::from(source.copied);
                            let made = of(source, &promises);
                            assert_eq!(made.get_name(), promise.get_name());
                            // Two of one name could come to one promise from
                            // different ones hoisted.
                            if name == "s0" && agents.len() == 5 {
                                continue;
                            }
                            // Putting what was hoisted in its place gives the
                            // promise, and needs all of it.
                            let mut look = made.get_conditions();
                            let (mut seen, mut left) = (BTreeSet::new(), BTreeSet::new());
                            let mut used = 0;
                            while let Some(condition) = look.pop() {
                                if !seen.insert(condition.clone()) {
                                    continue;
                                }
                                let by = hoisted.iter().filter(|h| *h.get_name() == condition);
                                let by: Vec<&Behavior> = by.collect();
                                used += by.len();
                                match by.first() {
                                    Some(inner) => look.extend(inner.get_conditions()),
                                    None => drop(left.insert(condition)),
                                }
                            }
                            assert_eq!(used, hoisted.len(), "{promise:?}: {hoisted:?}");
                            assert_eq!(left, promise.get_conditions().into_iter().collect());
                        }
                    }
                }
            }

            // Whom a want names is who it stands under unfolded, folded or
            // not, but for collectives that contain one another.
            let folded = t.non_ground_wants();
            t.set_fold_collectives(false);
            let mut stands: Vec<(String, String)> = (t.each_working_agent())
                .flat_map(|(name, agent)| agent.wants().iter().map(move |w| (name, w)))
                .filter(|(_, want)| !want.get_name_pattern().is_ground())
                .map(|(name, want)| (name.to_string(), want.get_name().clone()))
                .collect();
            stands.sort();
            stands.dedup();
            assert_eq!(t.non_ground_wants(), stands);
            if t.membership_cycles().is_empty() {
                assert_eq!(folded, stands);
                to_correct += stands.len();
            }
        }
        assert!(
            hoisting > 50 && copies > 500 && to_correct > 100,
            "{hoisting}, {copies} and {to_correct}"
        );
    }

    /// Every working agent with its comment, empty when it has none.
    fn comments(t: &Tracker) -> Vec<(String, String)> {
        let names = t.get_working_agent_names().into_iter();
        names
            .map(|n| (n.clone(), t.get_agent_comment(n).unwrap_or_default()))
            .collect()
    }

    /// `comments` of `yaml`, folded and then unfolded.
    fn assert_comments(yaml: &str, folded: &[(&str, &str)], unfolded: &[(&str, &str)]) {
        let mut t = load(yaml);
        for (fold, expected) in [(true, folded), (false, unfolded)] {
            t.set_fold_collectives(fold);
            let expected: Vec<(String, String)> = (expected.iter())
                .map(|(name, comment)| (name.to_string(), comment.to_string()))
                .collect();
            assert_eq!(comments(&t), expected, "fold: {fold}");
        }
    }

    #[test]
    fn an_agent_an_instance_and_a_collective_show_their_own_comments() {
        assert_comments(
            "kind: Agent
name: a
comment: from-a
provides:
  - name: p
---
kind: Instance
name: i
comment: from-i
base: a
---
kind: SuperAgent
name: s
comment: from-s
agents: [a]
",
            &[("i", "from-i"), ("s", "from-s")],
            &[("a", "from-a"), ("i", "from-i")],
        );
    }

    #[test]
    fn an_instance_without_a_comment_shows_its_bases() {
        let yaml = "kind: Agent
name: a
comment: from-a
---
kind: Agent
name: m
comment: from-m
---
kind: SuperAgent
name: s
comment: from-s
agents: [m]
---
kind: Agent
name: bare
---
kind: SuperAgent
name: bare-s
agents: [m]
---
kind: Instance
name: of-a
base: a
---
kind: Instance
name: of-s
base: s
---
kind: Instance
name: of-bare
base: bare
---
kind: Instance
name: of-bare-s
base: bare-s
---
kind: Instance
name: thrice
base: bare
---
kind: Instance
name: thrice
base: a
---
kind: Instance
name: thrice
base: s
";
        let all = [
            ("of-a", "from-a"),
            ("of-bare", ""),
            ("of-bare-s", ""),
            ("of-s", "from-s"),
            // Of its three bases, the first that has one.
            ("thrice", "from-a"),
        ];
        // Everything else is only copied, so it stands neither way.
        assert_comments(yaml, &all, &all);
    }

    #[test]
    fn a_collective_without_a_comment_shows_none_of_its_members() {
        assert_comments(
            "kind: Agent
name: a
comment: from-a
---
kind: SuperAgent
name: inner
comment: from-inner
agents: [a]
---
kind: SuperAgent
name: outer
agents: [inner, a]
---
kind: SuperAgent
name: copied
agents: [a]
---
kind: Instance
name: i
base: copied
",
            &[("i", ""), ("outer", "")],
            &[("a", "from-a"), ("i", "")],
        );
    }

    #[test]
    fn the_first_document_with_a_comment_gives_it() {
        assert_comments(
            "kind: Agent
name: a
---
kind: Agent
name: a
comment: a-one
---
kind: Agent
name: a
comment: a-two
---
kind: SuperAgent
name: s
agents: [a]
---
kind: SuperAgent
name: s
comment: s-one
agents: [a]
---
kind: SuperAgent
name: s
comment: s-two
agents: [a]
---
kind: Instance
name: i
base: a
---
kind: Instance
name: i
comment: i-one
base: a
---
kind: Instance
name: i
comment: i-two
base: a
---
kind: Instance
name: of-a
base: a
",
            &[("i", "i-one"), ("of-a", "a-one"), ("s", "s-one")],
            &[("a", "a-one"), ("i", "i-one"), ("of-a", "a-one")],
        );
    }

    #[test]
    fn an_instances_own_comment_in_a_later_document_is_shown_over_its_bases() {
        let all = [("i", "from-i")];
        assert_comments(
            "kind: Agent
name: a
comment: from-a
---
kind: Instance
name: i
base: a
---
kind: Instance
name: i
comment: from-i
base: a
",
            &all,
            &all,
        );
    }

    #[test]
    fn an_instance_and_an_agent_of_one_name_show_an_own_comment_before_a_bases() {
        let yaml = |instance: &str, agent: &str| {
            format!(
                "kind: Agent
name: a
comment: from-a
---
kind: Instance
name: x
comment: \"{instance}\"
base: a
---
kind: Agent
name: x
comment: \"{agent}\"
"
            )
        };
        for (instance, agent, shown) in [
            ("from-i", "from-x", "from-i"),
            ("", "from-x", "from-x"),
            ("", "", "from-a"),
        ] {
            let all = [("x", shown)];
            assert_comments(&yaml(instance, agent), &all, &all);
        }
    }

    #[test]
    fn a_collective_of_the_same_name_gives_its_comment_first() {
        assert_comments(
            "kind: Agent
name: m
---
kind: SuperAgent
name: x
comment: from-s
agents: [m]
---
kind: Agent
name: b
---
kind: Instance
name: x
comment: from-i
base: b
---
kind: Agent
name: x
comment: from-a
",
            &[("x", "from-s")],
            &[("m", ""), ("x", "from-i")],
        );
    }
}
