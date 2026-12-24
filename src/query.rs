//! The contract's inventory, as data: what an agent provides, who provides
//! and who uses a behavior, which wants are unsatisfied and why, and which
//! promises nobody uses.
//!
//! These are the queries behind the CLI's `provides`, `providers`,
//! `check-unsatisfied --summary` and `unused`, and behind the UI's Inventory
//! tab, so the two read the contract the same way. Nothing here prints.
//!
//! SuperAgent folding is a property of the tracker
//! ([`Tracker::set_fold_collectives`]); the other display options travel in
//! [`QueryOptions`].
//!
//! # Terms
//!
//! - A behavior's **users** are the agents that want it, together with the
//!   agents with a promise conditioned on it (a parameterized condition counts
//!   when it could name the behavior).
//! - A **self-promise** is agent A providing X where A is X's only user. With
//!   [`QueryOptions::fold_self`] on these disappear from every list, and they
//!   are never reported as unused either way: A uses X.
//! - **Bundling** ([`QueryOptions::bundle`]) collapses rows that differ only
//!   by agent into one row whose `agents` lists them all. Unbundled, every
//!   such row names exactly one agent.
//! - An **unneeded alternative** is a promise that is not held, for a
//!   behavior something else keeps. With [`QueryOptions::fold_alternatives`]
//!   on these leave a behavior's providers ([`behavior_use`]) and an agent's
//!   provides ([`agent_provides`]); a behavior nobody keeps still shows every
//!   promise for it. It is the Inventory's reading of
//!   [`Resolution::without_unneeded_alternatives`], and it never touches
//!   [`unsatisfied`] or [`unused`].

use crate::components::Behavior;
use crate::resolve::{AnswerId, Gap, Offer, Resolution};
use crate::{HoldsForAny, Tracker};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// The display options that shape a query's lists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryOptions {
    /// Drop self-promises everywhere; see the module docs.
    pub fold_self: bool,
    /// Collapse rows that differ only by agent; see the module docs.
    pub bundle: bool,
    /// Drop promises that are not kept where the behavior is kept anyway;
    /// see the module docs. Absent from older serialized options, where it
    /// is off.
    #[serde(default)]
    pub fold_alternatives: bool,
}

/// One condition on a promise, resolved against the tracker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConditionStatus {
    /// The behavior the condition needs, with any bindings substituted.
    pub behavior: String,
    /// Someone keeps it.
    pub held: bool,
}

/// One concrete promise an agent makes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvideRow {
    pub behavior: String,
    /// Empty for an unconditional promise.
    pub conditions: Vec<ConditionStatus>,
    /// Every condition holds (always true when there are none).
    pub held: bool,
}

/// One parameterized promise an agent makes. Its conditions name families
/// of behaviors too, so they are listed as written and not resolved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatternProvideRow {
    pub pattern: String,
    pub conditions: Vec<String>,
}

/// What one agent provides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentProvides {
    pub agent: String,
    /// Concrete promises, by behavior. A behavior promised more than once
    /// (say outright and under conditions) has a row for each.
    pub provides: Vec<ProvideRow>,
    /// Parameterized promises, by pattern.
    pub patterns: Vec<PatternProvideRow>,
}

/// Agents offering a behavior the same way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderRow {
    /// One agent, or several when bundled.
    pub agents: Vec<String>,
    /// The parameterized promise the behavior matched, as written; None for a
    /// promise naming the behavior outright.
    pub pattern: Option<String>,
    pub conditions: Vec<ConditionStatus>,
    pub held: bool,
}

/// How a consumer uses a behavior.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ConsumerKind {
    /// The agent wants it.
    Want,
    /// One of the agent's promises is conditioned on it.
    Condition {
        /// That promise, as written.
        provide: String,
    },
}

/// Agents using a behavior the same way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsumerRow {
    /// One agent, or several when bundled.
    pub agents: Vec<String>,
    pub kind: ConsumerKind,
}

/// Who provides a behavior and who uses it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BehaviorUse {
    pub behavior: String,
    /// Someone keeps it.
    pub satisfied: bool,
    /// By agent.
    pub providers: Vec<ProviderRow>,
    /// Wants first, then conditions, each by agent.
    pub consumers: Vec<ConsumerRow>,
}

/// Why a want fails, at the bottom of the chain.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CauseKind {
    /// Nobody promises the behavior.
    Unprovided,
    /// Someone promises it, but only by way of itself: the promise sits on a
    /// dependency loop (or a chain too deep to follow) and so keeps nothing.
    Cycle,
    /// The behavior is not kept, but a reading that could have changed that
    /// was never resolved: a promise for it had a group with more readings
    /// than the cap ([`crate::MAX_CONDITION_READINGS`]) and none of those
    /// tried holds, while every other failing group was cut too or fails on
    /// a condition itself cut short. Reported
    /// for the behavior whose promise was cut, or for a gathered row
    /// standing for it.
    CutShort,
    /// The want is not kept, but it was not resolved in full: resolution
    /// stopped at the work limit ([`crate::MAX_QUESTION_WORK`]), after that
    /// many descents a loop or the depth cap kept it from reusing, or a
    /// candidate search it needed stopped after that many search nodes, or
    /// either met a goal too long to read (`docs/design/resolved-view.md`),
    /// with promises still untried. Reported for the want itself, first; the
    /// other causes are only as far as resolution went.
    WorkLimit,
    /// A condition still holding a declared (`forSome`) variable that no
    /// promise names a value for.
    Unfound {
        /// The variables nothing names a value for, in name order.
        variables: Vec<String>,
        /// The promises that answered them while holding for any value of
        /// them. Empty when nothing answered at all.
        holds_for_any: Vec<HoldsForAny>,
    },
}

/// Where a failing condition sits: the promise that needs it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CauseSite {
    /// The agent making the promise.
    pub agent: String,
    /// The promise, as the want's resolution reached it.
    pub provide: String,
}

/// One leaf cause of an unsatisfied want.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Cause {
    /// The first behavior down the chain that nothing keeps.
    pub behavior: String,
    pub kind: CauseKind,
    /// None when the wanted behavior itself is the cause; otherwise the
    /// promise whose condition it is.
    pub needed_by: Option<CauseSite>,
}

/// A want nobody keeps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnsatisfiedRow {
    /// One agent, or several when bundled.
    pub agents: Vec<String>,
    pub behavior: String,
    /// Sorted, without repeats; a [`CauseKind::WorkLimit`] cause comes
    /// first, then any [`CauseKind::CutShort`].
    pub causes: Vec<Cause>,
}

/// Agents making an unused promise the same way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnusedProvider {
    /// One agent, or several when bundled.
    pub agents: Vec<String>,
    /// The promise's conditions, as written.
    pub conditions: Vec<String>,
}

/// A promised behavior nobody uses, with who promises it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnusedBehavior {
    /// The behavior, or the pattern as written.
    pub behavior: String,
    pub pattern: bool,
    pub providers: Vec<UnusedProvider>,
}

/// What an agent provides. None when the tracker has no such working agent.
pub fn agent_provides(
    tracker: &Tracker,
    agent: &str,
    options: QueryOptions,
) -> Option<AgentProvides> {
    let promises = tracker.get_agent_promises(agent)?;
    let index = Index::new(tracker);

    let mut provides: Vec<ProvideRow> = vec![];
    let mut patterns: Vec<PatternProvideRow> = vec![];
    let mut needed: Option<BTreeSet<String>> = None;
    for promise in &promises {
        if !promise.get_name_pattern().is_ground() {
            // A pattern folds away when everything it keeps that anyone uses
            // is a self-promise of this agent.
            if options.fold_self {
                let kept: Vec<&String> = needed
                    .get_or_insert_with(|| index.needed_names(tracker))
                    .iter()
                    .filter(|n| promise.match_goal(n).is_some())
                    .collect();
                if !kept.is_empty() && kept.iter().all(|n| index.is_self_promise(agent, n)) {
                    continue;
                }
            }
            patterns.push(PatternProvideRow {
                pattern: promise.get_name().clone(),
                conditions: promise.get_conditions(),
            });
            continue;
        }
        if options.fold_self && index.is_self_promise(agent, promise.get_name()) {
            continue;
        }
        let conditions = conditions(tracker, agent, promise, promise.get_name());
        let held = conditions.iter().all(|c| c.held);
        // An unneeded alternative: this promise is not held, so if the
        // behavior is kept at all, some other offer keeps it.
        if options.fold_alternatives && !held && tracker.resolved().goal(promise.get_name()).is_satisfied()
        {
            continue;
        }
        provides.push(ProvideRow {
            behavior: promise.get_name().clone(),
            held,
            conditions,
        });
    }
    provides.sort_by(|a, b| a.behavior.cmp(&b.behavior));
    provides.dedup();
    patterns.sort_by(|a, b| a.pattern.cmp(&b.pattern));
    patterns.dedup();
    Some(AgentProvides {
        agent: agent.to_string(),
        provides,
        patterns,
    })
}

/// Who provides `behavior` and who uses it. None when nothing in the tracker
/// promises, wants or depends on it.
pub fn behavior_use(
    tracker: &Tracker,
    behavior: &str,
    options: QueryOptions,
) -> Option<BehaviorUse> {
    if !tracker.has_ground_behavior(behavior) {
        return None;
    }
    let index = Index::new(tracker);
    // A self-promise folds away the whole behavior: its only user keeps it
    // for itself, so whoever else promises it is not promising it to anyone.
    let folded_away = options.fold_self && {
        let users = index.users(behavior);
        users.len() == 1 && users.iter().all(|a| index.provides(a, behavior))
    };

    let mut providers: Vec<ProviderRow> = vec![];
    for (agent, promise) in index.promises() {
        if promise.match_goal(behavior).is_none() {
            continue;
        }
        if folded_away {
            continue;
        }
        let conditions = conditions(tracker, agent, promise, behavior);
        let pattern = (!promise.get_name_pattern().is_ground()).then(|| promise.get_name().clone());
        let row = ProviderRow {
            agents: vec![agent.clone()],
            pattern,
            held: conditions.iter().all(|c| c.held),
            conditions,
        };
        if !providers.contains(&row) {
            providers.push(row);
        }
    }

    let mut consumers: Vec<ConsumerRow> = index
        .consumers(behavior)
        .into_iter()
        .filter(|(agent, _)| {
            !folded_away && !(options.fold_self && index.provides(agent, behavior))
        })
        .map(|(agent, kind)| ConsumerRow {
            agents: vec![agent],
            kind,
        })
        .collect();
    consumers.sort_by(|a, b| {
        (a.kind != ConsumerKind::Want, &a.agents, &a.kind).cmp(&(
            b.kind != ConsumerKind::Want,
            &b.agents,
            &b.kind,
        ))
    });

    // Unneeded alternatives: where some promise for the behavior is held,
    // the ones that are not go. With none held, every one stays.
    if options.fold_alternatives && providers.iter().any(|r| r.held) {
        providers.retain(|r| r.held);
    }

    if options.bundle {
        providers = bundle(providers, |r| &mut r.agents);
        consumers = bundle(consumers, |r| &mut r.agents);
    }
    Some(BehaviorUse {
        behavior: behavior.to_string(),
        satisfied: tracker.resolved().goal(behavior).is_satisfied(),
        providers,
        consumers,
    })
}

/// Every want nobody keeps, by agent then behavior, each with the leaf
/// causes of its failure.
///
/// Want-level only: a conditional offer that fails while another provider
/// still keeps the want is not listed. A cause is the first behavior down a
/// chain of failing conditions that nothing keeps. Self folding does not
/// change this list: a want an agent keeps for itself is never unsatisfied.
pub fn unsatisfied(tracker: &Tracker, options: QueryOptions) -> Vec<UnsatisfiedRow> {
    let mut rows: Vec<UnsatisfiedRow> = vec![];
    for want in tracker.resolved().wants().iter() {
        let resolution = want.resolution();
        if resolution.is_satisfied() {
            continue;
        }
        let mut causes: BTreeSet<Cause> = BTreeSet::new();
        leaf_causes(resolution, None, &mut HashSet::new(), &mut causes);
        // Where the cap cut resolution short, that is said first: the
        // rest are only as far as resolution went.
        let (cut_short, rest): (Vec<Cause>, Vec<Cause>) = causes
            .into_iter()
            .partition(|c| c.kind == CauseKind::CutShort);
        // And before that, that the want itself was not resolved in full.
        let mut first: Vec<Cause> = vec![];
        if resolution.is_over_work_limit() {
            first.push(Cause {
                behavior: want.want().to_string(),
                kind: CauseKind::WorkLimit,
                needed_by: None,
            });
        }
        first.extend(cut_short);
        first.extend(rest);
        rows.push(UnsatisfiedRow {
            agents: vec![want.agent().to_string()],
            behavior: want.want().to_string(),
            causes: first,
        });
    }
    if options.bundle {
        rows = bundle(rows, |r| &mut r.agents);
    }
    rows
}

/// Every promised behavior nobody uses, by behavior then pattern, each with
/// the agents promising it.
///
/// A concrete behavior is unused when no agent wants it and no condition
/// anywhere needs it; one its own provider uses is used. A pattern is unused
/// when it matches no wanted or conditioned behavior, counting conditions as
/// resolution reaches them with bindings filled in. Self-promises are never
/// reported, with self folding or without: on, they are folded away; off,
/// their provider uses them.
pub fn unused(tracker: &Tracker, options: QueryOptions) -> Vec<UnusedBehavior> {
    let index = Index::new(tracker);
    let needed = index.needed_names(tracker);

    let mut groups: BTreeMap<(bool, String), Vec<UnusedProvider>> = BTreeMap::new();
    for (agent, promise) in index.promises() {
        let name = promise.get_name();
        let pattern = !promise.get_name_pattern().is_ground();
        let used = if pattern {
            needed.iter().any(|n| promise.match_goal(n).is_some())
        } else {
            !index.users(name).is_empty()
        };
        if used {
            continue;
        }
        let row = UnusedProvider {
            agents: vec![agent.clone()],
            conditions: promise.get_conditions(),
        };
        let providers = groups.entry((pattern, name.clone())).or_default();
        if !providers.contains(&row) {
            providers.push(row);
        }
    }

    groups
        .into_iter()
        .map(|((pattern, behavior), providers)| UnusedBehavior {
            behavior,
            pattern,
            providers: if options.bundle {
                bundle(providers, |r| &mut r.agents)
            } else {
                providers
            },
        })
        .collect()
}

/// Descend through an unsatisfied resolution to the behaviors nothing keeps.
/// A goal with no offers is a cause by the reason resolution gives for it
/// ([`Resolution::gap`]); nothing is worked out here. `walked` holds the
/// answers already gone through in this resolution.
fn leaf_causes(
    resolution: &Resolution,
    needed_by: Option<CauseSite>,
    walked: &mut HashSet<AnswerId>,
    out: &mut BTreeSet<Cause>,
) {
    let behavior = resolution.get_behavior_name();
    let offers = resolution.get_unsatisfying_offers();
    if offers.is_empty() && resolution.get_satisfying_offers().is_empty() {
        let kind = match resolution.gap() {
            Some(Gap::Unpromised) => CauseKind::Unprovided,
            Some(Gap::Loop | Gap::TooDeep) => CauseKind::Cycle,
            Some(Gap::Unfound {
                variables,
                holds_for_any,
            }) => CauseKind::Unfound {
                variables: variables.clone(),
                holds_for_any: holds_for_any.clone(),
            },
            // Waiting on a sibling, which is the cause; or never descended,
            // for the work limit or its length, which the want says.
            Some(Gap::Waiting | Gap::WorkLimit) => return,
            // A tree resolution did not make says nothing about why.
            None => return,
        };
        out.insert(Cause {
            behavior: behavior.to_string(),
            kind,
            needed_by,
        });
        return;
    }
    // Not kept as far as resolution went, which was not all the way.
    if resolution.is_cut_short() {
        out.insert(Cause {
            behavior: behavior.to_string(),
            kind: CauseKind::CutShort,
            needed_by: needed_by.clone(),
        });
    }
    // What is under it does not depend on who asked: once is enough.
    if !walked.insert(resolution.answer_id()) {
        return;
    }
    for offer in offers {
        let site = CauseSite {
            agent: offer.get_agent_name().to_string(),
            // under a gathered row, the concrete promise the offer keeps
            provide: resolution.kept_by(offer).to_string(),
        };
        for condition in offer.get_resolved_conditions() {
            if !condition.is_satisfied() {
                leaf_causes(condition, Some(site.clone()), walked, out);
            }
        }
    }
}

/// Merge rows that are equal but for their agents, keeping the order of each
/// group's first row and the agents in the order met.
fn bundle<T: PartialEq>(rows: Vec<T>, agents: fn(&mut T) -> &mut Vec<String>) -> Vec<T> {
    let mut out: Vec<T> = vec![];
    for mut row in rows {
        let moved = std::mem::take(agents(&mut row));
        let at = out.iter_mut().position(|existing| {
            let held = std::mem::take(agents(existing));
            let same = *existing == row;
            *agents(existing) = held;
            same
        });
        match at {
            Some(at) => {
                let into = agents(&mut out[at]);
                for agent in moved {
                    if !into.contains(&agent) {
                        into.push(agent);
                    }
                }
            }
            None => {
                *agents(&mut row) = moved;
                out.push(row);
            }
        }
    }
    out
}

/// Whether each of `agent`'s `promise`'s conditions holds, for the behavior
/// `kept` it keeps. `promise` is as the agent declares it, and each row's
/// text is its condition with what `kept` bound filled in.
///
/// The promise's own offers say it: those in `kept`'s resolution that
/// `agent` made by this promise. All conditions hold if one of them is kept;
/// otherwise the first with the most conditions holding says which do.
fn conditions(
    tracker: &Tracker,
    agent: &str,
    promise: &Behavior,
    kept: &str,
) -> Vec<ConditionStatus> {
    let instantiated;
    let shown = match promise.match_goal(kept) {
        Some(bindings) if !bindings.is_empty() => {
            instantiated = promise.instantiate(&bindings);
            &instantiated
        }
        _ => promise,
    };
    let conditions = shown.get_conditions();
    if conditions.is_empty() {
        return vec![];
    }
    let (resolved, ran_out) = tracker.resolved().goal_and_ran_out(kept);
    let own = |o: &&Offer| {
        o.get_agent_name() == agent && o.promise().is_some_and(|p| p.is_same_declaration(promise))
    };
    let held: Vec<bool> = if resolved.get_satisfying_offers().iter().any(|o| own(&o)) {
        vec![true; conditions.len()]
    } else {
        let offers: Vec<&Offer> = resolved.get_unsatisfying_offers().iter().filter(own).collect();
        // Did the goal's question read this promise in full? Not when the
        // question ran out of work before or while reading it: the promise
        // then has no offer, or its offers say that some of its readings
        // were passed over, or one rests on a condition marked over the
        // work limit. Resolved apart, with an allowance of its own, it may
        // get further. A candidate search that ran out, or a goal too
        // long to read, sets the same mark and is no reason to resolve
        // apart: it stops the same way there, and apart a sibling condition
        // held only by way of `kept` would read as held. With no question
        // running out, only `kept` itself being too long to read leaves the
        // promise with no offer.
        let read_in_full = !offers.is_empty()
            && (!ran_out
                || !offers.iter().any(|o| {
                    o.has_readings_passed_over()
                        || o.get_resolved_conditions()
                            .iter()
                            .any(|c| !c.is_satisfied() && c.is_over_work_limit())
                }));
        let holds = |r: &[Resolution]| r.iter().map(|c| c.is_satisfied()).collect();
        // What its offers show to hold does, however little was read. So
        // these count even where the promise is resolved apart: apart, a
        // condition that needs `kept` is no loop, and can use up the work.
        let mut readings: Vec<Vec<bool>> = offers
            .iter()
            .map(|o| holds(o.get_resolved_conditions()))
            .collect();
        if !read_in_full && shown.get_for_some().is_empty() {
            // The one case where the conditions are resolved here, apart
            // from the goal: each as a question of its own, or, just
            // below, conditions that share a value as one question.
            readings.push(
                conditions
                    .iter()
                    .map(|c| tracker.resolved().goal(c).is_satisfied())
                    .collect(),
            );
        } else if !read_in_full {
            let apart = tracker.resolved().conditions(shown);
            readings.extend(apart.iter().map(|r| holds(r)));
        }
        let count = |r: &Vec<bool>| r.iter().filter(|held| **held).count();
        let mut best: Option<&Vec<bool>> = None;
        for reading in &readings {
            if best.map_or(true, |b| count(reading) > count(b)) {
                best = Some(reading);
            }
        }
        match best {
            Some(reading) => reading.clone(),
            None => vec![false; conditions.len()],
        }
    };
    conditions
        .into_iter()
        .zip(held)
        .map(|(behavior, held)| ConditionStatus { held, behavior })
        .collect()
}

/// Every working agent's promises and wants, read once.
struct Index {
    promises: BTreeMap<String, Vec<Behavior>>,
    /// Every want as (agent, want), by agent then want, nothing resolved.
    wants: Vec<(String, String)>,
}

impl Index {
    fn new(tracker: &Tracker) -> Self {
        let mut promises = BTreeMap::new();
        for agent in tracker.get_working_agent_names() {
            promises.insert(
                agent.clone(),
                tracker.get_agent_promises(agent).unwrap_or_default(),
            );
        }
        let wants = tracker
            .resolved()
            .written_wants()
            .into_iter()
            .map(|w| (w.agent.to_string(), w.want.to_string()))
            .collect();
        Index { promises, wants }
    }

    /// Every promise, by agent, in declaration order within an agent.
    fn promises(&self) -> impl Iterator<Item = (&String, &Behavior)> {
        self.promises
            .iter()
            .flat_map(|(agent, ps)| ps.iter().map(move |p| (agent, p)))
    }

    /// Does `agent` promise something that could keep `behavior`?
    fn provides(&self, agent: &str, behavior: &str) -> bool {
        self.promises
            .get(agent)
            .is_some_and(|ps| ps.iter().any(|p| p.match_goal(behavior).is_some()))
    }

    /// Who uses `behavior`, and how, by agent. A condition is reported once
    /// per promise carrying it.
    fn consumers(&self, behavior: &str) -> Vec<(String, ConsumerKind)> {
        let mut ret: Vec<(String, ConsumerKind)> = vec![];
        for (agent, want) in &self.wants {
            if want == behavior {
                ret.push((agent.clone(), ConsumerKind::Want));
            }
        }
        for (agent, promise) in self.promises() {
            let needs = promise
                .get_condition_patterns()
                .iter()
                .any(|c| c.match_ground(behavior).is_some());
            let kind = ConsumerKind::Condition {
                provide: promise.get_name().clone(),
            };
            if needs && !ret.iter().any(|(a, k)| a == agent && k == &kind) {
                ret.push((agent.clone(), kind));
            }
        }
        ret
    }

    /// The agents that want `behavior` or need it in a condition.
    fn users(&self, behavior: &str) -> BTreeSet<String> {
        self.consumers(behavior)
            .into_iter()
            .map(|(a, _)| a)
            .collect()
    }

    /// `agent` promises `behavior` and is its only user.
    fn is_self_promise(&self, agent: &str, behavior: &str) -> bool {
        if !self.provides(agent, behavior) {
            return false;
        }
        let users = self.users(behavior);
        users.len() == 1 && users.contains(agent)
    }

    /// Every concrete behavior something asks for: the wants, the concrete
    /// conditions, and every condition resolution reaches from a want with
    /// its bindings filled in.
    fn needed_names(&self, tracker: &Tracker) -> BTreeSet<String> {
        let mut needed: BTreeSet<String> = BTreeSet::new();
        for (_, promise) in self.promises() {
            for condition in promise.get_condition_patterns() {
                if condition.is_ground() {
                    needed.insert(condition.source().clone());
                }
            }
        }
        // Each distinct want once, by want.
        let every_want = tracker.resolved().wants();
        let mut wants: BTreeMap<&str, &Resolution> = BTreeMap::new();
        for want in every_want.iter() {
            wants.entry(want.want()).or_insert(want.resolution());
        }
        let mut walked: BTreeSet<String> = BTreeSet::new();
        for resolution in wants.into_values() {
            collect_names(resolution, &mut walked);
        }
        needed.extend(walked);
        needed
    }
}

/// Every behavior a resolution names, down through its conditions. A goal is
/// resolved the same way wherever it is reached, so one seen already is not
/// walked again. The short name of a condition too long to read names no
/// behavior.
fn collect_names(resolution: &Resolution, out: &mut BTreeSet<String>) {
    if resolution.has_short_name() || !out.insert(resolution.get_behavior_name().to_string()) {
        return;
    }
    for offer in resolution
        .get_satisfying_offers()
        .iter()
        .chain(resolution.get_unsatisfying_offers())
    {
        // what a gathered row was answered by is asked for too
        if let Some(kept) = offer.get_behavior() {
            out.insert(kept.to_string());
        }
        for condition in offer.get_resolved_conditions() {
            collect_names(condition, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::{Agent, SuperAgent};

    const PLAIN: QueryOptions = QueryOptions {
        fold_self: false,
        bundle: false,
        fold_alternatives: false,
    };
    const SELF: QueryOptions = QueryOptions {
        fold_self: true,
        bundle: false,
        fold_alternatives: false,
    };
    const BUNDLE: QueryOptions = QueryOptions {
        fold_self: false,
        bundle: true,
        fold_alternatives: false,
    };
    const ALTERNATIVES: QueryOptions = QueryOptions {
        fold_self: false,
        bundle: false,
        fold_alternatives: true,
    };

    fn b(name: &str) -> Behavior {
        Behavior::build(name)
    }

    fn bc(name: &str, conditions: &[&str]) -> Behavior {
        Behavior::build(name).with_conditions(conditions.iter().map(|c| c.to_string()).collect())
    }

    fn agent(name: &str, provides: Vec<Behavior>, wants: &[&str]) -> Agent {
        Agent::build(name)
            .with_provides(provides)
            .with_wants(wants.iter().map(|w| b(w)).collect())
    }

    fn tracker(agents: Vec<Agent>) -> Tracker {
        let mut t = Tracker::new();
        for a in agents {
            t.add_agent(a);
        }
        t
    }

    fn cond(behavior: &str, held: bool) -> ConditionStatus {
        ConditionStatus {
            behavior: behavior.to_string(),
            held,
        }
    }

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn unused_names(t: &Tracker, options: QueryOptions) -> Vec<String> {
        unused(t, options).into_iter().map(|u| u.behavior).collect()
    }

    // --- Declared variables ---------------------------------------------

    fn bfs(name: &str, for_some: &[&str], conditions: &[&str]) -> Behavior {
        bc(name, conditions).with_for_some(for_some.iter().map(|v| v.to_string()).collect())
    }

    #[test]
    fn a_promise_met_through_a_declared_variable_is_used() {
        let t = tracker(vec![
            agent("op", vec![bfs("configured", &["doc"], &["{{doc}} shows usage"])], &["configured"]),
            agent("d1", vec![b("d1 shows usage")], &[]),
            agent("w", vec![bfs("w is covered", &["who"], &["{{who}} backs up"])], &["w is covered"]),
            agent("bk", vec![b("bk backs up")], &[]),
            agent("idle", vec![b("nothing asks for this")], &[]),
        ]);
        assert_eq!(unused_names(&t, PLAIN), names(&["nothing asks for this"]));
        assert!(unsatisfied(&t, PLAIN).is_empty());

        // the condition that found it shows among the behavior's consumers
        let used = behavior_use(&t, "bk backs up", PLAIN).unwrap();
        assert_eq!(
            used.consumers,
            vec![ConsumerRow {
                agents: names(&["w"]),
                kind: ConsumerKind::Condition {
                    provide: "w is covered".into()
                }
            }]
        );
    }

    #[test]
    fn a_gathered_row_only_a_parameterized_promise_answers_names_it() {
        // bk backs anything up, so it names no one; the row says so.
        let t = tracker(vec![
            agent("w", vec![bfs("w is covered", &["who"], &["{{who}} backs up"])], &["w is covered"]),
            agent("bk", vec![b("{{x}} backs up")], &[]),
        ]);
        assert_eq!(
            unsatisfied(&t, PLAIN),
            vec![UnsatisfiedRow {
                agents: names(&["w"]),
                behavior: "w is covered".into(),
                causes: vec![Cause {
                    behavior: "{{who}} backs up".into(),
                    kind: CauseKind::Unfound {
                        variables: names(&["who"]),
                        holds_for_any: vec![crate::HoldsForAny {
                            variable: "who".into(),
                            agent: "bk".into(),
                            promise: "{{x}} backs up".into(),
                        }],
                    },
                    needed_by: Some(CauseSite {
                        agent: "w".into(),
                        provide: "w is covered".into()
                    }),
                }],
            }]
        );
    }

    #[test]
    fn every_condition_waiting_on_a_shared_value_is_a_cause() {
        // There is no binder any more: each condition that could have named
        // `thing` is a cause, naming the variable.
        let mut t = Tracker::new();
        t.add_agent(
            Agent::build("o1")
                .with_provides(vec![Behavior::build("configured")
                    .with_for_some(vec!["thing".into()])
                    .with_conditions(vec![
                        String::from("will support {{thing}}"),
                        String::from("{{thing}} does stuff"),
                    ])])
                .with_wants(vec![Behavior::build("configured")]),
        );
        let rows = unsatisfied(&t, PLAIN);
        let causes: Vec<(&str, &CauseKind)> = rows
            .iter()
            .flat_map(|r| r.causes.iter().map(|c| (c.behavior.as_str(), &c.kind)))
            .collect();
        let unfound = CauseKind::Unfound {
            variables: names(&["thing"]),
            holds_for_any: vec![],
        };
        assert_eq!(
            causes,
            vec![("will support {{thing}}", &unfound), ("{{thing}} does stuff", &unfound)]
        );
    }

    #[test]
    fn a_row_with_a_value_waiting_on_a_sibling_is_not_a_cause() {
        // `1 is ok` names `a`, but nothing names `b`: the rows that could
        // have are the causes, and the `ok` row waits on them.
        let t = tracker(vec![
            agent(
                "o",
                vec![bfs(
                    "paired",
                    &["a", "b"],
                    &["{{a}} is ok", "{{a}} pairs with {{b}}", "{{b}} is fine"],
                )],
                &["paired"],
            ),
            agent("k", vec![b("1 is ok")], &[]),
        ]);
        let rows = unsatisfied(&t, PLAIN);
        let causes: Vec<(&str, &CauseKind)> = rows[0]
            .causes
            .iter()
            .map(|c| (c.behavior.as_str(), &c.kind))
            .collect();
        assert_eq!(
            causes,
            vec![
                (
                    "{{a}} pairs with {{b}}",
                    &CauseKind::Unfound {
                        variables: names(&["a", "b"]),
                        holds_for_any: vec![]
                    }
                ),
                (
                    "{{b}} is fine",
                    &CauseKind::Unfound {
                        variables: names(&["b"]),
                        holds_for_any: vec![]
                    }
                ),
            ]
        );
    }

    #[test]
    fn a_cause_reads_what_was_filled_in_as_resolution_did() {
        // `web` comes from `{{!self}}`, so R's `{{who}}` may take it: the
        // row names `web/prod reads R1`, the want itself, so it is cut short
        // by the loop and keeps nothing. Read as resolution reads it, the
        // cause is that loop, not a value nothing names.
        let t = crate::marks::tracker(
            r#"kind: Agent
name: web
wants:
  - name: web/prod reads R1
provides:
  - name: "{{!self}} is served"
    forSome: [env]
    conditions:
      - "{{!self}}/{{env}} reads R1"
---
kind: Agent
name: R
provides:
  - name: "{{who}}/prod reads R1"
    conditions: ["web is served"]
"#,
        );
        assert!(!t.resolved().goal("web/prod reads R1").is_satisfied());
        assert_eq!(
            unsatisfied(&t, PLAIN)[0].causes,
            vec![Cause {
                behavior: "web/{{env}} reads R1".into(),
                kind: CauseKind::Cycle,
                needed_by: Some(CauseSite {
                    agent: "web".into(),
                    provide: "web is served".into()
                }),
            }]
        );
    }

    #[test]
    fn the_provides_listing_reads_what_was_filled_in_too() {
        let t = crate::marks::tracker(
            r#"kind: Agent
name: web
provides:
  - name: "{{!self}} is served"
    forSome: [env]
    conditions:
      - "{{!self}}/{{env}} reads R1"
---
kind: Agent
name: R
provides:
  - name: "{{who}}/prod reads R1"
"#,
        );
        let provides = agent_provides(&t, "web", PLAIN).unwrap().provides;
        assert_eq!(provides[0].behavior, "web is served");
        assert!(provides[0].held);
    }

    #[test]
    fn a_gathered_row_cut_short_by_a_loop_is_a_cycle() {
        // `{{x}} is ready` names `a`, whose only promise needs itself.
        let t = tracker(vec![agent(
            "a",
            vec![bfs("a is ready", &["x"], &["{{x}} is ready"])],
            &["a is ready"],
        )]);
        let rows = unsatisfied(&t, PLAIN);
        assert_eq!(
            rows[0].causes,
            vec![Cause {
                behavior: "{{x}} is ready".into(),
                kind: CauseKind::Cycle,
                needed_by: Some(CauseSite {
                    agent: "a".into(),
                    provide: "a is ready".into()
                }),
            }]
        );
    }

    #[test]
    fn a_goal_the_work_limit_refused_is_not_a_cause() {
        use crate::resolve::{Gap, Offer};
        let causes_of = |condition: Resolution, promise: &str| {
            let r = Resolution::new(promise)
                .add_unsatisfying_offer(Offer::new_conditional("p", vec![condition]));
            let mut out = BTreeSet::new();
            leaf_causes(&r, None, &mut HashSet::new(), &mut out);
            out.into_iter().map(|c| (c.behavior, c.kind)).collect::<Vec<_>>()
        };
        // A goal, and a row, that resolution says were cut by a loop are
        // each a cycle.
        assert_eq!(
            causes_of(Resolution::new("c").with_gap(Gap::Loop), "w"),
            vec![("c".to_string(), CauseKind::Cycle)]
        );
        assert_eq!(
            causes_of(Resolution::new("{{x}} is ready").with_gap(Gap::Loop), "a is ready"),
            vec![("{{x}} is ready".to_string(), CauseKind::Cycle)]
        );
        // Refused at the work limit, it was never descended: no cause.
        assert_eq!(causes_of(Resolution::new("c").with_over_work_limit(), "w"), vec![]);
        assert_eq!(
            causes_of(
                Resolution::new("{{x}} is ready").with_over_work_limit(),
                "a is ready"
            ),
            vec![]
        );
    }

    #[test]
    fn a_want_out_of_work_says_so_first_and_names_no_goal_never_tried() {
        // Every name needs two longer ones, each down to the depth cap.
        let t = tracker(vec![agent(
            "grower",
            vec![bc("{{x}}", &["{{x}}x", "{{x}}y"])],
            &["a"],
        )]);
        let rows = unsatisfied(&t, PLAIN);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].causes[0],
            Cause {
                behavior: "a".into(),
                kind: CauseKind::WorkLimit,
                needed_by: None,
            }
        );
        // The rest are as far as resolution went: goals that reached the
        // depth cap. A goal refused at the limit is not among them.
        let want = t.resolved().goal("a");
        fn refused(r: &Resolution, out: &mut Vec<String>) {
            let offers = r.get_unsatisfying_offers();
            if offers.is_empty() && r.is_over_work_limit() {
                out.push(r.get_behavior_name().to_string());
            }
            for condition in offers.iter().flat_map(|o| o.get_resolved_conditions()) {
                refused(condition, out);
            }
        }
        let mut never_tried = vec![];
        refused(&want, &mut never_tried);
        assert!(!never_tried.is_empty());
        for cause in &rows[0].causes[1..] {
            assert_eq!(cause.kind, CauseKind::Cycle);
            assert!(!never_tried.contains(&cause.behavior), "{}", cause.behavior);
        }
    }

    #[test]
    fn conditions_sharing_a_value_are_judged_together() {
        let mut t = Tracker::new();
        t.add_agent(Agent::build("o1").with_provides(vec![Behavior::build(
            "configured",
        )
        .with_for_some(vec!["thing".into()])
        .with_conditions(vec![
            String::from("will support {{thing}}"),
            String::from("{{thing}} does stuff"),
        ])]));
        t.add_agent(Agent::build("s1").with_provides(vec![
            Behavior::build("will support t1"),
            Behavior::build("will support t2"),
        ]));
        let held = |t: &Tracker| -> Vec<bool> {
            agent_provides(t, "o1", PLAIN).unwrap().provides[0]
                .conditions
                .iter()
                .map(|c| c.held)
                .collect()
        };
        assert_eq!(held(&t), vec![true, false]);
        t.add_agent(Agent::build("t2").with_provides(vec![Behavior::build("t2 does stuff")]));
        assert_eq!(held(&t), vec![true, true]);
    }

    #[test]
    fn a_failing_gathered_row_names_the_promise_it_matched() {
        let t = tracker(vec![
            agent("op", vec![bfs("configured", &["doc"], &["{{doc}} shows usage"])], &["configured"]),
            agent("d1", vec![bc("d1 shows usage", &["d1 is approved"])], &[]),
        ]);
        let rows = unsatisfied(&t, PLAIN);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].causes,
            vec![Cause {
                behavior: "d1 is approved".into(),
                kind: CauseKind::Unprovided,
                needed_by: Some(CauseSite {
                    agent: "d1".into(),
                    provide: "d1 shows usage".into()
                }),
            }]
        );
    }

    // --- Agents -----------------------------------------------------------

    /// `op` serves an app on some `node` it runs on and that serves it.
    /// (The names end in literal text: matched two-sided, a condition that
    /// ends in a variable also meets any promise that starts with one, like
    /// `{{app}} is served`.)
    fn serving(with_host: bool) -> Tracker {
        let mut agents = vec![
            agent("w", vec![b("web is built")], &["web is served"]),
            agent(
                "op",
                vec![bc("{{app}} is served", &["{{app}} runs on {{node}} node", "{{node}} node serves {{app}}"])
                    .with_for_some(vec!["node".into()])],
                &[],
            ),
        ];
        if with_host {
            agents.push(agent(
                "host",
                vec![bc("{{app}} runs on {{node}} node", &["{{app}} is built"])],
                &[],
            ));
        }
        tracker(agents)
    }

    #[test]
    fn a_cause_names_the_variable_nothing_found_a_value_for() {
        let site = Some(CauseSite {
            agent: "op".into(),
            provide: "web is served".into(),
        });
        // host's promise holds for any node, and nothing names one
        assert_eq!(
            unsatisfied(&serving(true), PLAIN),
            vec![UnsatisfiedRow {
                agents: names(&["w"]),
                behavior: "web is served".into(),
                causes: vec![
                    Cause {
                        behavior: "web runs on {{node}} node".into(),
                        kind: CauseKind::Unfound {
                            variables: names(&["node"]),
                            holds_for_any: vec![crate::HoldsForAny {
                                variable: "node".into(),
                                agent: "host".into(),
                                promise: "{{app}} runs on {{node}} node".into(),
                            }],
                        },
                        needed_by: site.clone(),
                    },
                    Cause {
                        behavior: "{{node}} node serves web".into(),
                        kind: CauseKind::Unfound {
                            variables: names(&["node"]),
                            holds_for_any: vec![],
                        },
                        needed_by: site.clone(),
                    },
                ]
                .into_iter()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            }]
        );
        // nothing answers at all: the same, with no promise holding for any
        let rows = unsatisfied(&serving(false), PLAIN);
        assert!(rows[0].causes.iter().all(|c| matches!(
            &c.kind,
            CauseKind::Unfound { variables, holds_for_any }
                if variables == &names(&["node"]) && holds_for_any.is_empty()
        )));
    }

    #[test]
    fn a_gathered_row_nothing_answers_is_a_cause_naming_its_variable() {
        let t = tracker(vec![agent(
            "op",
            vec![bc("configured", &["{{doc}} shows usage"]).with_for_some(vec!["doc".into()])],
            &["configured"],
        )]);
        let rows = unsatisfied(&t, PLAIN);
        assert_eq!(
            rows[0].causes,
            vec![Cause {
                behavior: "{{doc}} shows usage".into(),
                kind: CauseKind::Unfound {
                    variables: names(&["doc"]),
                    holds_for_any: vec![],
                },
                needed_by: Some(CauseSite {
                    agent: "op".into(),
                    provide: "configured".into(),
                }),
            }]
        );
        // and it serializes with the variable
        let json = serde_json::to_string(&rows[0].causes[0].kind).unwrap();
        assert_eq!(json, r#"{"unfound":{"variables":["doc"],"holds_for_any":[]}}"#);
    }

    #[test]
    fn a_gathered_row_nothing_names_is_unfound_at_the_depth_cap_too() {
        // Each `{{x}} on` needs a longer one and a row nothing names. The
        // row says so wherever it is met, at the cap as above it.
        let t = tracker(vec![agent(
            "grower",
            vec![bfs(
                "{{x}} on",
                &["y"],
                &["{{x}}x on", "{{y}} pairs with {{x}}"],
            )],
            &["a on"],
        )]);
        let rows = unsatisfied(&t, PLAIN);
        let unfound = CauseKind::Unfound {
            variables: names(&["y"]),
            holds_for_any: vec![],
        };
        let deepest = format!("a{}", "x".repeat(crate::resolve::MAX_RESOLVE_DEPTH - 1));
        let at_cap = format!("{{{{y}}}} pairs with {}", deepest);
        for row in [at_cap, "{{y}} pairs with a".to_string()] {
            let found: Vec<&Cause> = rows[0]
                .causes
                .iter()
                .filter(|c| c.behavior == row)
                .collect();
            assert_eq!(found.len(), 1, "{}", row);
            assert_eq!(found[0].kind, unfound, "{}", row);
        }
    }

    #[test]
    fn a_gathered_row_with_names_at_the_depth_cap_is_a_cycle() {
        // Each `{{x}} g` needs a longer one and the row `{{y}} is ready`,
        // which names the want (in progress) and `second is ready`. The
        // two deepest rows keep nothing: one at the cap, one whose names
        // met the want's loop and the cap.
        let t = tracker(vec![
            agent(
                "a1",
                vec![bc("first is ready", &["s0 g"])],
                &["first is ready"],
            ),
            agent(
                "g",
                vec![bfs("{{x}} g", &["y"], &["{{x}}x g", "{{y}} is ready"])],
                &[],
            ),
        ]);
        let rows = unsatisfied(&t, PLAIN);
        let cap = crate::resolve::MAX_RESOLVE_DEPTH;
        let goal_at = |level: usize| format!("s0{} g", "x".repeat(level - 1));
        let row_cause = |level: usize| Cause {
            behavior: "{{y}} is ready".into(),
            kind: CauseKind::Cycle,
            needed_by: Some(CauseSite {
                agent: "g".into(),
                provide: goal_at(level),
            }),
        };
        assert!(rows[0].causes.contains(&row_cause(cap - 1)));
        assert!(rows[0].causes.contains(&row_cause(cap - 2)));
    }

    #[test]
    fn a_row_at_the_depth_cap_is_read_with_its_own_parts_filled_in() {
        // The row `web/{{env}} reads R1` has `web` from `{{!self}}`, a value
        // P's `{{who}}/prod reads R1` can take, so it has a name. Read as
        // plain text it would have none. At the cap it is a cycle, not a row
        // nothing names.
        let t = crate::test_contracts::load(
            r#"
kind: Agent
name: web
provides:
  - name: "{{x}} g"
    forSome: [env]
    conditions: ["{{x}}x g", "{{!self}}/{{env}} reads R1"]
wants:
  - name: s g
---
kind: Agent
name: P
provides:
  - name: "{{who}}/prod reads R1"
    conditions: [nothing-here]
"#,
        );
        let rows = unsatisfied(&t, PLAIN);
        let at_cap = format!("s{} g", "x".repeat(crate::resolve::MAX_RESOLVE_DEPTH - 1));
        assert!(rows[0].causes.contains(&Cause {
            behavior: "web/{{env}} reads R1".into(),
            kind: CauseKind::Cycle,
            needed_by: Some(CauseSite {
                agent: "web".into(),
                provide: at_cap,
            }),
        }));
        assert!(!rows[0]
            .causes
            .iter()
            .any(|c| matches!(c.kind, CauseKind::Unfound { .. })));
    }

    #[test]
    fn a_gathered_row_named_in_two_steps_whose_name_is_on_a_loop_is_a_cycle() {
        // The row's search names `a` (1) and `b` (2) apart, never together;
        // filled in a step at a time they make `1 pairs with 2`, the want
        // itself, in progress: a loop.
        let t = tracker(vec![
            agent(
                "p1",
                vec![bfs(
                    "1 pairs with {{z}}",
                    &["a", "b"],
                    &["{{a}} pairs with {{b}}"],
                )],
                &[],
            ),
            agent(
                "p2",
                vec![bfs(
                    "{{w}} pairs with 2",
                    &["a", "b"],
                    &["{{a}} pairs with {{b}}"],
                )],
                &[],
            ),
            agent("u", vec![], &["1 pairs with 2"]),
        ]);
        let rows = unsatisfied(&t, PLAIN);
        let cause = |agent: &str| Cause {
            behavior: "{{a}} pairs with {{b}}".into(),
            kind: CauseKind::Cycle,
            needed_by: Some(CauseSite {
                agent: agent.into(),
                provide: "1 pairs with 2".into(),
            }),
        };
        assert_eq!(
            rows,
            vec![UnsatisfiedRow {
                agents: names(&["u"]),
                behavior: "1 pairs with 2".into(),
                causes: vec![cause("p1"), cause("p2")],
            }]
        );
    }

    #[test]
    fn a_goal_nobody_promises_at_the_depth_cap_is_unprovided() {
        // `{{x}} gone` is promised by nobody, at the cap as above it.
        let t = tracker(vec![agent(
            "grower",
            vec![bc("{{x}} on", &["{{x}}x on", "{{x}} gone"])],
            &["a on"],
        )]);
        let rows = unsatisfied(&t, PLAIN);
        let cap = crate::resolve::MAX_RESOLVE_DEPTH;
        for cause in &rows[0].causes {
            let expected = if cause.behavior.ends_with(" gone") {
                CauseKind::Unprovided
            } else {
                CauseKind::Cycle
            };
            assert_eq!(cause.kind, expected, "{}", cause.behavior);
        }
        let gone_at_cap = format!("a{} gone", "x".repeat(cap - 1));
        assert!(rows[0].causes.iter().any(|c| c.behavior == gone_at_cap));
    }

    #[test]
    fn a_row_out_of_work_after_a_loop_is_not_a_cause() {
        // The row names `a is ready` (a loop), then `b is ready`, which runs
        // out of work: the want says so, and the row is not a cause.
        let t = tracker(vec![
            agent(
                "grower",
                vec![bc("{{x}} grows", &["{{x}}x grows", "{{x}}y grows"])],
                &[],
            ),
            agent(
                "a",
                vec![bfs("a is ready", &["x"], &["{{x}} is ready"])],
                &["a is ready"],
            ),
            agent(
                "b",
                vec![bfs("b is ready", &["v"], &["a grows", "zzz"])],
                &[],
            ),
        ]);
        let rows = unsatisfied(&t, PLAIN);
        assert_eq!(
            rows[0].causes,
            vec![Cause {
                behavior: "a is ready".into(),
                kind: CauseKind::WorkLimit,
                needed_by: None,
            }]
        );
    }

    #[test]
    fn agent_provides_lists_conditions_held_and_broken() {
        let t = tracker(vec![
            agent("a", vec![b("z"), bc("y", &["held", "broken"]), b("x")], &[]),
            agent("p", vec![b("held")], &[]),
        ]);
        let got = agent_provides(&t, "a", PLAIN).unwrap();
        assert_eq!(got.agent, "a");
        assert_eq!(
            got.provides,
            vec![
                ProvideRow {
                    behavior: "x".into(),
                    conditions: vec![],
                    held: true
                },
                ProvideRow {
                    behavior: "y".into(),
                    conditions: vec![cond("held", true), cond("broken", false)],
                    held: false
                },
                ProvideRow {
                    behavior: "z".into(),
                    conditions: vec![],
                    held: true
                },
            ]
        );
        assert!(got.patterns.is_empty());
    }

    #[test]
    fn agent_provides_lists_patterns_apart() {
        let t = tracker(vec![agent(
            "a",
            vec![b("plain"), bc("db-{{n}}", &["disk-{{n}}"])],
            &[],
        )]);
        let got = agent_provides(&t, "a", PLAIN).unwrap();
        assert_eq!(got.provides.len(), 1);
        assert_eq!(got.provides[0].behavior, "plain");
        assert_eq!(
            got.patterns,
            vec![PatternProvideRow {
                pattern: "db-{{n}}".into(),
                conditions: names(&["disk-{{n}}"]),
            }]
        );
    }

    #[test]
    fn agent_provides_is_none_for_an_unknown_agent() {
        let t = tracker(vec![agent("a", vec![b("x")], &[])]);
        assert_eq!(agent_provides(&t, "nobody", PLAIN), None);
    }

    #[test]
    fn agent_provides_drops_self_promises_when_folding_self() {
        // a uses x alone (self-promise); y is used by a and c (not one);
        // z is unused (not a self-promise either).
        let t = tracker(vec![
            agent("a", vec![b("x"), b("y"), b("z")], &["x", "y"]),
            agent("c", vec![], &["y"]),
        ]);
        let all: Vec<String> = agent_provides(&t, "a", PLAIN)
            .unwrap()
            .provides
            .into_iter()
            .map(|r| r.behavior)
            .collect();
        assert_eq!(all, names(&["x", "y", "z"]));
        let folded: Vec<String> = agent_provides(&t, "a", SELF)
            .unwrap()
            .provides
            .into_iter()
            .map(|r| r.behavior)
            .collect();
        assert_eq!(folded, names(&["y", "z"]));
    }

    #[test]
    fn a_condition_on_its_own_promise_is_a_self_promise() {
        // a keeps x on y, which it keeps itself; c wants x.
        let t = tracker(vec![
            agent("a", vec![bc("x", &["y"]), b("y")], &[]),
            agent("c", vec![], &["x"]),
        ]);
        let folded: Vec<String> = agent_provides(&t, "a", SELF)
            .unwrap()
            .provides
            .into_iter()
            .map(|r| r.behavior)
            .collect();
        assert_eq!(folded, names(&["x"]));
    }

    // --- Behaviors --------------------------------------------------------

    #[test]
    fn behavior_use_lists_providers_and_consumers() {
        let t = tracker(vec![
            agent("p1", vec![b("x")], &[]),
            agent("p2", vec![bc("x", &["gone"])], &[]),
            agent("w", vec![], &["x"]),
            agent("n", vec![bc("y", &["x"]), bc("z", &["x"])], &[]),
        ]);
        let got = behavior_use(&t, "x", PLAIN).unwrap();
        assert!(got.satisfied);
        assert_eq!(
            got.providers,
            vec![
                ProviderRow {
                    agents: names(&["p1"]),
                    pattern: None,
                    conditions: vec![],
                    held: true
                },
                ProviderRow {
                    agents: names(&["p2"]),
                    pattern: None,
                    conditions: vec![cond("gone", false)],
                    held: false
                },
            ]
        );
        assert_eq!(
            got.consumers,
            vec![
                ConsumerRow {
                    agents: names(&["w"]),
                    kind: ConsumerKind::Want
                },
                ConsumerRow {
                    agents: names(&["n"]),
                    kind: ConsumerKind::Condition {
                        provide: "y".into()
                    }
                },
                ConsumerRow {
                    agents: names(&["n"]),
                    kind: ConsumerKind::Condition {
                        provide: "z".into()
                    }
                },
            ]
        );
    }

    #[test]
    fn behavior_use_resolves_a_pattern_providers_conditions_with_bindings() {
        let t = tracker(vec![
            agent("db", vec![bc("db-{{n}}", &["disk-{{n}}"])], &[]),
            agent("store", vec![b("disk-a")], &[]),
            agent("app", vec![], &["db-a", "db-b"]),
        ]);
        let a = behavior_use(&t, "db-a", PLAIN).unwrap();
        assert_eq!(
            a.providers,
            vec![ProviderRow {
                agents: names(&["db"]),
                pattern: Some("db-{{n}}".into()),
                conditions: vec![cond("disk-a", true)],
                held: true
            }]
        );
        let b_ = behavior_use(&t, "db-b", PLAIN).unwrap();
        assert!(!b_.satisfied);
        assert_eq!(b_.providers[0].conditions, vec![cond("disk-b", false)]);
        // A parameterized condition counts as needing what it could name.
        let disk = behavior_use(&t, "disk-a", PLAIN).unwrap();
        assert_eq!(
            disk.consumers,
            vec![ConsumerRow {
                agents: names(&["db"]),
                kind: ConsumerKind::Condition {
                    provide: "db-{{n}}".into()
                }
            }]
        );
    }

    #[test]
    fn behavior_use_is_none_for_an_unknown_behavior() {
        let t = tracker(vec![agent("a", vec![b("x")], &[])]);
        assert_eq!(behavior_use(&t, "nope", PLAIN), None);
        // Wanted but unprovided is still present.
        let t = tracker(vec![agent("a", vec![], &["x"])]);
        let got = behavior_use(&t, "x", PLAIN).unwrap();
        assert!(!got.satisfied);
        assert!(got.providers.is_empty());
        assert_eq!(got.consumers.len(), 1);
    }

    #[test]
    fn behavior_use_with_self_folding_hides_own_use() {
        // a provides and wants x; c wants x too, so x is not a self-promise.
        let t = tracker(vec![
            agent("a", vec![b("x")], &["x"]),
            agent("c", vec![], &["x"]),
        ]);
        let plain = behavior_use(&t, "x", PLAIN).unwrap();
        assert_eq!(plain.providers.len(), 1);
        assert_eq!(plain.consumers.len(), 2);
        let folded = behavior_use(&t, "x", SELF).unwrap();
        assert_eq!(folded.providers[0].agents, names(&["a"]));
        assert_eq!(
            folded.consumers,
            vec![ConsumerRow {
                agents: names(&["c"]),
                kind: ConsumerKind::Want
            }]
        );
    }

    #[test]
    fn behavior_use_with_self_folding_shows_nothing_for_a_self_promise() {
        let t = tracker(vec![agent("a", vec![b("x")], &["x"])]);
        let folded = behavior_use(&t, "x", SELF).unwrap();
        assert!(folded.providers.is_empty());
        assert!(folded.consumers.is_empty());
        let plain = behavior_use(&t, "x", PLAIN).unwrap();
        assert_eq!(plain.providers.len(), 1);
        assert_eq!(plain.consumers.len(), 1);
    }

    #[test]
    fn behavior_use_with_self_folding_hides_other_providers_of_a_self_promise() {
        // a is x's only user and keeps it itself; b's promise of x is to nobody.
        let t = tracker(vec![
            agent("a", vec![b("x")], &["x"]),
            agent("b", vec![b("x")], &[]),
        ]);
        let folded = behavior_use(&t, "x", SELF).unwrap();
        assert!(folded.providers.is_empty());
        assert!(folded.consumers.is_empty());
        assert_eq!(behavior_use(&t, "x", PLAIN).unwrap().providers.len(), 2);
    }

    #[test]
    fn agent_provides_folds_a_pattern_used_only_by_its_provider() {
        let t = tracker(vec![agent("a", vec![b("disk-{{d}}")], &["disk-a"])]);
        assert!(agent_provides(&t, "a", SELF).unwrap().patterns.is_empty());
        assert_eq!(agent_provides(&t, "a", PLAIN).unwrap().patterns.len(), 1);
        // Used by someone else too: kept.
        let t = tracker(vec![
            agent("a", vec![b("disk-{{d}}")], &["disk-a"]),
            agent("c", vec![], &["disk-b"]),
        ]);
        assert_eq!(agent_provides(&t, "a", SELF).unwrap().patterns.len(), 1);
    }

    #[test]
    fn behavior_use_bundles_rows_that_differ_only_by_agent() {
        let t = tracker(vec![
            agent("p1", vec![b("x")], &[]),
            agent("p2", vec![bc("x", &["c"])], &[]),
            agent("p3", vec![b("x")], &[]),
            agent("p4", vec![b("x")], &[]),
            agent("w1", vec![], &["x"]),
            agent("w2", vec![], &["x"]),
            agent("n1", vec![bc("y", &["x"])], &[]),
            agent("n2", vec![bc("y", &["x"])], &[]),
            agent("n3", vec![bc("z", &["x"])], &[]),
        ]);
        let got = behavior_use(&t, "x", BUNDLE).unwrap();
        assert_eq!(
            got.providers
                .iter()
                .map(|r| r.agents.clone())
                .collect::<Vec<_>>(),
            vec![names(&["p1", "p3", "p4"]), names(&["p2"])]
        );
        assert_eq!(
            got.consumers,
            vec![
                ConsumerRow {
                    agents: names(&["w1", "w2"]),
                    kind: ConsumerKind::Want
                },
                ConsumerRow {
                    agents: names(&["n1", "n2"]),
                    kind: ConsumerKind::Condition {
                        provide: "y".into()
                    }
                },
                ConsumerRow {
                    agents: names(&["n3"]),
                    kind: ConsumerKind::Condition {
                        provide: "z".into()
                    }
                },
            ]
        );
        // Unbundled, one agent per row.
        let plain = behavior_use(&t, "x", PLAIN).unwrap();
        assert_eq!(plain.providers.len(), 4);
        assert_eq!(plain.consumers.len(), 5);
        assert!(plain.consumers.iter().all(|r| r.agents.len() == 1));
    }

    // --- Unsatisfied ------------------------------------------------------

    #[test]
    fn unsatisfied_reports_a_missing_want() {
        let t = tracker(vec![
            agent("a", vec![], &["x", "ok"]),
            agent("p", vec![b("ok")], &[]),
        ]);
        assert_eq!(
            unsatisfied(&t, PLAIN),
            vec![UnsatisfiedRow {
                agents: names(&["a"]),
                behavior: "x".into(),
                causes: vec![Cause {
                    behavior: "x".into(),
                    kind: CauseKind::Unprovided,
                    needed_by: None
                }],
            }]
        );
    }

    #[test]
    fn unsatisfied_descends_to_the_first_missing_behavior() {
        // a wants x; p keeps x on c1; q keeps c1 on c2 (missing) and c3 (held).
        let t = tracker(vec![
            agent("a", vec![], &["x"]),
            agent("p", vec![bc("x", &["c1"])], &[]),
            agent("q", vec![bc("c1", &["c2", "c3"])], &[]),
            agent("r", vec![b("c3")], &[]),
        ]);
        assert_eq!(
            unsatisfied(&t, PLAIN),
            vec![UnsatisfiedRow {
                agents: names(&["a"]),
                behavior: "x".into(),
                causes: vec![Cause {
                    behavior: "c2".into(),
                    kind: CauseKind::Unprovided,
                    needed_by: Some(CauseSite {
                        agent: "q".into(),
                        provide: "c1".into()
                    }),
                }],
            }]
        );
    }

    #[test]
    fn unsatisfied_is_want_level_only() {
        // p's offer fails, but q still keeps x: nothing to report.
        let t = tracker(vec![
            agent("a", vec![], &["x"]),
            agent("p", vec![bc("x", &["gone"])], &[]),
            agent("q", vec![b("x")], &[]),
        ]);
        assert!(unsatisfied(&t, PLAIN).is_empty());
    }

    #[test]
    fn unsatisfied_lists_every_failing_offer_cause() {
        let t = tracker(vec![
            agent("a", vec![], &["x"]),
            agent("p", vec![bc("x", &["m1"])], &[]),
            agent("q", vec![bc("x", &["m2"])], &[]),
        ]);
        let rows = unsatisfied(&t, PLAIN);
        assert_eq!(
            rows[0]
                .causes
                .iter()
                .map(|c| c.behavior.clone())
                .collect::<Vec<_>>(),
            names(&["m1", "m2"])
        );
    }

    #[test]
    fn unsatisfied_marks_a_loop_as_a_cycle() {
        // x rests on y rests on x: both are promised, neither kept.
        let t = tracker(vec![
            agent("a", vec![], &["x"]),
            agent("p", vec![bc("x", &["y"])], &[]),
            agent("q", vec![bc("y", &["x"])], &[]),
        ]);
        let rows = unsatisfied(&t, PLAIN);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].causes,
            vec![Cause {
                behavior: "x".into(),
                kind: CauseKind::Cycle,
                needed_by: Some(CauseSite {
                    agent: "q".into(),
                    provide: "y".into()
                }),
            }]
        );
    }

    #[test]
    fn unsatisfied_bundles_agents_sharing_a_want() {
        let t = tracker(vec![
            agent("a1", vec![], &["x", "y"]),
            agent("a2", vec![], &["x"]),
            agent("a3", vec![], &["x"]),
        ]);
        let plain = unsatisfied(&t, PLAIN);
        assert_eq!(plain.len(), 4);
        let bundled = unsatisfied(&t, BUNDLE);
        assert_eq!(
            bundled
                .iter()
                .map(|r| (r.agents.clone(), r.behavior.clone()))
                .collect::<Vec<_>>(),
            vec![
                (names(&["a1", "a2", "a3"]), "x".to_string()),
                (names(&["a1"]), "y".to_string()),
            ]
        );
    }

    #[test]
    fn unsatisfied_ignores_self_folding() {
        let t = tracker(vec![
            agent("a", vec![b("x")], &["x", "gone"]),
            agent("c", vec![], &["gone"]),
        ]);
        assert_eq!(unsatisfied(&t, PLAIN), unsatisfied(&t, SELF));
        assert_eq!(unsatisfied(&t, PLAIN).len(), 2);
    }

    // --- Unused -----------------------------------------------------------

    #[test]
    fn unused_reports_what_nobody_wants_or_needs() {
        let t = tracker(vec![
            agent("p", vec![b("wanted"), b("conditioned"), b("spare")], &[]),
            agent("q", vec![bc("other", &["conditioned"]), b("spare")], &[]),
            agent("w", vec![], &["wanted"]),
        ]);
        assert_eq!(
            unused(&t, PLAIN),
            vec![
                UnusedBehavior {
                    behavior: "other".into(),
                    pattern: false,
                    providers: vec![UnusedProvider {
                        agents: names(&["q"]),
                        conditions: names(&["conditioned"]),
                    }],
                },
                UnusedBehavior {
                    behavior: "spare".into(),
                    pattern: false,
                    providers: vec![
                        UnusedProvider {
                            agents: names(&["p"]),
                            conditions: vec![],
                        },
                        UnusedProvider {
                            agents: names(&["q"]),
                            conditions: vec![],
                        },
                    ],
                },
            ]
        );
    }

    #[test]
    fn unused_counts_self_use_as_used_when_self_folding_is_off() {
        // a wants what it provides; a's own condition needs y.
        let t = tracker(vec![agent(
            "a",
            vec![b("x"), bc("z", &["y"]), b("y")],
            &["x"],
        )]);
        assert_eq!(unused_names(&t, PLAIN), names(&["z"]));
    }

    #[test]
    fn unused_does_not_report_self_promises_when_self_folding_is_on() {
        let t = tracker(vec![
            agent("a", vec![b("x"), bc("z", &["y"]), b("y")], &["x"]),
            agent("c", vec![b("w")], &[]),
        ]);
        assert_eq!(unused_names(&t, SELF), names(&["w", "z"]));
        assert_eq!(unused(&t, SELF), unused(&t, PLAIN));
    }

    #[test]
    fn unused_patterns_match_wants_and_reached_conditions() {
        let t = tracker(vec![
            agent("db", vec![bc("db-{{n}}", &["disk-{{n}}"])], &[]),
            agent("store", vec![b("disk-{{d}}")], &[]),
            agent("cache", vec![b("cache-{{n}}")], &[]),
            agent("app", vec![], &["db-a"]),
        ]);
        // db-{{n}} matches the want; disk-{{d}} matches disk-a, the condition
        // resolution reaches; cache-{{n}} matches nothing.
        assert_eq!(
            unused(&t, PLAIN),
            vec![UnusedBehavior {
                behavior: "cache-{{n}}".into(),
                pattern: true,
                providers: vec![UnusedProvider {
                    agents: names(&["cache"]),
                    conditions: vec![],
                }],
            }]
        );
    }

    #[test]
    fn unused_pattern_matches_a_ground_condition() {
        let t = tracker(vec![
            agent("n", vec![bc("y", &["port-80"])], &[]),
            agent("p", vec![b("port-{{n}}")], &[]),
        ]);
        assert_eq!(unused_names(&t, PLAIN), names(&["y"]));
    }

    #[test]
    fn unused_bundles_providers_that_differ_only_by_agent() {
        let t = tracker(vec![
            agent("p1", vec![b("x")], &[]),
            agent("p2", vec![b("x")], &[]),
            agent("p3", vec![bc("x", &["c"])], &[]),
        ]);
        let plain = unused(&t, PLAIN);
        assert_eq!(plain[0].providers.len(), 3);
        let bundled = unused(&t, BUNDLE);
        assert_eq!(
            bundled[0].providers,
            vec![
                UnusedProvider {
                    agents: names(&["p1", "p2"]),
                    conditions: vec![],
                },
                UnusedProvider {
                    agents: names(&["p3"]),
                    conditions: names(&["c"]),
                },
            ]
        );
    }

    // --- SuperAgents ------------------------------------------------------

    /// a1 keeps b1 on b2, which a2 promises; both sit in sa1, and c wants b1.
    fn collective() -> Tracker {
        let mut t = tracker(vec![
            agent("a1", vec![bc("b1", &["b2"])], &[]),
            agent("a2", vec![b("b2")], &[]),
            agent("c", vec![], &["b1"]),
        ]);
        t.add_superagent(
            SuperAgent::new("sa1".to_string())
                .with_agent("a1")
                .with_agent("a2"),
        );
        t
    }

    #[test]
    fn folded_collectives_answer_as_one_agent() {
        let t = collective();
        assert_eq!(agent_provides(&t, "a1", PLAIN), None);
        let sa = agent_provides(&t, "sa1", PLAIN).unwrap();
        // The internal condition is reduced away.
        assert_eq!(
            sa.provides,
            vec![
                ProvideRow {
                    behavior: "b1".into(),
                    conditions: vec![],
                    held: true
                },
                ProvideRow {
                    behavior: "b2".into(),
                    conditions: vec![],
                    held: true
                },
            ]
        );
        let b1 = behavior_use(&t, "b1", PLAIN).unwrap();
        assert_eq!(b1.providers[0].agents, names(&["sa1"]));
        // Folded, nothing outside the collective needs b2.
        assert_eq!(unused_names(&t, PLAIN), names(&["b2"]));
    }

    #[test]
    fn unfolded_collectives_answer_member_by_member() {
        let mut t = collective();
        t.set_fold_collectives(false);
        assert_eq!(agent_provides(&t, "sa1", PLAIN), None);
        let a1 = agent_provides(&t, "a1", PLAIN).unwrap();
        assert_eq!(a1.provides[0].conditions, vec![cond("b2", true)]);
        let b2 = behavior_use(&t, "b2", PLAIN).unwrap();
        assert_eq!(
            b2.consumers,
            vec![ConsumerRow {
                agents: names(&["a1"]),
                kind: ConsumerKind::Condition {
                    provide: "b1".into()
                }
            }]
        );
        assert!(unused_names(&t, PLAIN).is_empty());
    }

    #[test]
    fn results_serialize() {
        let t = collective();
        let got = behavior_use(&t, "b1", PLAIN).unwrap();
        let json = serde_json::to_string(&got).unwrap();
        assert!(json.contains("\"kind\":\"want\""), "{}", json);
        let back: BehaviorUse = serde_json::from_str(&json).unwrap();
        assert_eq!(back, got);
    }

    // --- Fold: Unneeded alternatives ---------------------------------------

    fn alternatives() -> Tracker {
        tracker(vec![
            agent("x", vec![], &["b1", "b2", "top"]),
            agent("good", vec![b("b1")], &[]),
            // b1 is kept by good, so this offer of it is not needed; b2 it
            // keeps; top nobody keeps
            agent(
                "alt",
                vec![bc("b1", &["c", "d"]), bc("b2", &["c"]), bc("top", &["d"])],
                &[],
            ),
            agent("other", vec![bc("top", &["c", "d"])], &[]),
            agent("cprov", vec![b("c")], &[]),
        ])
    }

    #[test]
    fn behavior_use_drops_providers_not_held_when_another_is() {
        let t = alternatives();
        let plain = behavior_use(&t, "b1", PLAIN).unwrap();
        assert_eq!(plain.providers.len(), 2);

        let folded = behavior_use(&t, "b1", ALTERNATIVES).unwrap();
        assert_eq!(
            folded.providers,
            vec![ProviderRow {
                agents: names(&["good"]),
                pattern: None,
                conditions: vec![],
                held: true,
            }]
        );
        assert!(folded.satisfied);
        assert_eq!(folded.consumers, plain.consumers);
    }

    #[test]
    fn behavior_use_keeps_every_provider_when_none_is_held() {
        let t = alternatives();
        let plain = behavior_use(&t, "top", PLAIN).unwrap();
        assert_eq!(plain.providers.len(), 2);
        assert!(!plain.satisfied);
        assert_eq!(behavior_use(&t, "top", ALTERNATIVES).unwrap(), plain);
        // and every one that is held
        assert_eq!(
            behavior_use(&t, "b2", ALTERNATIVES).unwrap(),
            behavior_use(&t, "b2", PLAIN).unwrap()
        );
    }

    #[test]
    fn behavior_use_folds_alternatives_before_bundling() {
        let t = tracker(vec![
            agent("x", vec![], &["b1"]),
            agent("g1", vec![b("b1")], &[]),
            agent("g2", vec![b("b1")], &[]),
            agent("n1", vec![bc("b1", &["d"])], &[]),
            agent("n2", vec![bc("b1", &["d"])], &[]),
        ]);
        let both = QueryOptions {
            bundle: true,
            ..ALTERNATIVES
        };
        let got = behavior_use(&t, "b1", both).unwrap();
        assert_eq!(got.providers.len(), 1);
        assert_eq!(got.providers[0].agents, names(&["g1", "g2"]));
    }

    #[test]
    fn agent_provides_drops_a_row_only_when_the_behavior_is_kept_elsewhere() {
        let t = alternatives();
        let plain = agent_provides(&t, "alt", PLAIN).unwrap();
        assert_eq!(
            plain
                .provides
                .iter()
                .map(|r| (r.behavior.as_str(), r.held))
                .collect::<Vec<_>>(),
            vec![("b1", false), ("b2", true), ("top", false)]
        );

        let folded = agent_provides(&t, "alt", ALTERNATIVES).unwrap();
        // b1 is kept by good: gone. b2 is held: stays. top nobody keeps:
        // stays, broken as it is.
        assert_eq!(
            folded.provides,
            vec![
                ProvideRow {
                    behavior: "b2".to_string(),
                    conditions: vec![cond("c", true)],
                    held: true,
                },
                ProvideRow {
                    behavior: "top".to_string(),
                    conditions: vec![cond("d", false)],
                    held: false,
                },
            ]
        );
        // an agent with nothing unneeded reads the same
        assert_eq!(
            agent_provides(&t, "good", ALTERNATIVES),
            agent_provides(&t, "good", PLAIN)
        );
        assert_eq!(
            agent_provides(&t, "other", ALTERNATIVES),
            agent_provides(&t, "other", PLAIN)
        );
    }

    #[test]
    fn agent_provides_drops_its_own_broken_row_beside_its_own_held_one() {
        // promised outright and under a condition nobody keeps: the agent
        // itself keeps the behavior, so its broken row is the alternative
        let t = tracker(vec![
            agent("x", vec![], &["b1"]),
            agent("a", vec![b("b1"), bc("b1", &["d"])], &[]),
        ]);
        assert_eq!(agent_provides(&t, "a", PLAIN).unwrap().provides.len(), 2);
        let folded = agent_provides(&t, "a", ALTERNATIVES).unwrap();
        assert_eq!(folded.provides.len(), 1);
        assert!(folded.provides[0].held);
    }

    #[test]
    fn unsatisfied_and_unused_ignore_alternative_folding() {
        let mut agents_tracker = alternatives();
        agents_tracker.add_agent(agent("idle", vec![b("unasked"), bc("unasked", &["d"])], &[]));
        let t = agents_tracker;
        assert_eq!(unsatisfied(&t, ALTERNATIVES), unsatisfied(&t, PLAIN));
        assert_eq!(unsatisfied(&t, PLAIN).len(), 1);
        assert_eq!(unused(&t, ALTERNATIVES), unused(&t, PLAIN));
        assert_eq!(unused_names(&t, PLAIN), names(&["unasked"]));
        assert_eq!(unused(&t, PLAIN)[0].providers.len(), 2);
        let bundled = QueryOptions {
            bundle: true,
            ..ALTERNATIVES
        };
        assert_eq!(unsatisfied(&t, bundled), unsatisfied(&t, BUNDLE));
        assert_eq!(unused(&t, bundled), unused(&t, BUNDLE));
    }

    #[test]
    fn options_without_the_field_read_as_off() {
        let old: QueryOptions =
            serde_json::from_str(r#"{"fold_self":true,"bundle":false}"#).unwrap();
        assert_eq!(old, SELF);
    }

    #[test]
    fn providers_and_provides_resolve_no_want() {
        // They read the wants' names only: every want resolved is never
        // built for them, whatever the options.
        let mut t = Tracker::new();
        t.add_agent(agent("a", vec![b("b1"), bc("b2", &["b3"])], &["b2", "b4"]));
        t.add_agent(agent("c", vec![b("{{x}} up"), b("b4")], &["b1", "z up"]));
        for options in [PLAIN, SELF, BUNDLE, ALTERNATIVES] {
            assert!(behavior_use(&t, "b1", options).is_some());
            assert!(behavior_use(&t, "b2", options).is_some());
            assert!(agent_provides(&t, "a", options).is_some());
        }
        assert!(!t.memo().holds_wants());
        // A question about every want builds it.
        unsatisfied(&t, PLAIN);
        assert!(t.memo().holds_wants());
    }

    // --- A promise judged by its own offer ---------------------------------

    /// `q` is kept outright by Q1, and by Q2 if `p`; `p` is kept by P1 if
    /// `q`. Q2's offer reaches `q` again on the way down, so in `q`'s
    /// resolution its `p` is not kept, though `p` asked on its own is.
    fn kept_only_through_itself() -> Tracker {
        tracker(vec![
            agent("w", vec![], &["q"]),
            agent("Q1", vec![b("q")], &[]),
            agent("Q2", vec![bc("q", &["p"])], &[]),
            agent("P1", vec![bc("p", &["q"])], &[]),
        ])
    }

    #[test]
    fn a_promise_held_only_by_way_of_what_it_keeps_is_not_held() {
        let t = kept_only_through_itself();
        // The chain: Q2's offer for `q` is not kept, its `p` not kept.
        let q = t.resolved().goal("q");
        assert!(q.is_satisfied());
        let q2 = &q.get_unsatisfying_offers()[0];
        assert_eq!(q2.get_agent_name(), "Q2");
        assert!(!q2.get_resolved_conditions()[0].is_satisfied());
        assert!(t.resolved().goal("p").is_satisfied());

        // The inventory says the same.
        let providers = behavior_use(&t, "q", PLAIN).unwrap().providers;
        assert_eq!(
            providers,
            vec![
                ProviderRow {
                    agents: names(&["Q1"]),
                    pattern: None,
                    conditions: vec![],
                    held: true,
                },
                ProviderRow {
                    agents: names(&["Q2"]),
                    pattern: None,
                    conditions: vec![cond("p", false)],
                    held: false,
                },
            ]
        );
        assert_eq!(
            agent_provides(&t, "Q2", PLAIN).unwrap().provides,
            vec![ProvideRow {
                behavior: "q".into(),
                conditions: vec![cond("p", false)],
                held: false,
            }]
        );
        // So folding alternatives drops Q2's row, as it drops Q2's offer.
        let folded = behavior_use(&t, "q", ALTERNATIVES).unwrap().providers;
        assert_eq!(folded.len(), 1);
        assert_eq!(folded[0].agents, names(&["Q1"]));
        assert_eq!(
            q.clone()
                .without_unneeded_alternatives()
                .get_unsatisfying_offers()
                .len(),
            0
        );
        assert!(agent_provides(&t, "Q2", ALTERNATIVES)
            .unwrap()
            .provides
            .is_empty());
        // P1's own promise is judged in `p`'s resolution, where `q` is kept.
        assert_eq!(
            agent_provides(&t, "P1", PLAIN).unwrap().provides,
            vec![ProvideRow {
                behavior: "p".into(),
                conditions: vec![cond("q", true)],
                held: true,
            }]
        );
    }

    #[test]
    fn two_promises_of_one_name_are_each_judged_by_their_own_offer() {
        let t = tracker(vec![
            agent("a", vec![bc("s", &["c1"]), bc("s", &["c2"])], &[]),
            agent("cprov", vec![b("c1")], &[]),
            agent("w", vec![], &["s"]),
        ]);
        // The declarations the inventory holds are the ones on the offers.
        let declared = t.get_agent_promises("a").unwrap();
        let s = t.resolved().goal("s");
        assert_eq!(s.get_satisfying_offers()[0].promise(), Some(&declared[0]));
        assert_eq!(s.get_unsatisfying_offers()[0].promise(), Some(&declared[1]));

        let rows = agent_provides(&t, "a", PLAIN).unwrap().provides;
        assert_eq!(
            rows,
            vec![
                ProvideRow {
                    behavior: "s".into(),
                    conditions: vec![cond("c1", true)],
                    held: true,
                },
                ProvideRow {
                    behavior: "s".into(),
                    conditions: vec![cond("c2", false)],
                    held: false,
                },
            ]
        );
        let providers = behavior_use(&t, "s", PLAIN).unwrap().providers;
        assert_eq!(
            providers
                .iter()
                .map(|r| (r.conditions.clone(), r.held))
                .collect::<Vec<_>>(),
            vec![
                (vec![cond("c1", true)], true),
                (vec![cond("c2", false)], false),
            ]
        );
    }

    #[test]
    fn a_promise_the_work_ran_out_before_is_judged_on_its_own() {
        // `c on` runs out of work (issue #23's contract); zlast comes last
        // in name order, so its conditional promise is never tried.
        let mut t = crate::test_contracts::load(crate::test_contracts::EVER_LONGER_NAMES);
        t.add_agent(agent("zlast", vec![bc("c on", &["zfed"])], &[]));
        t.add_agent(agent("zz", vec![b("zfed")], &[]));
        let (c_on, ran_out) = t.resolved().goal_and_ran_out("c on");
        assert!(ran_out);
        assert!(c_on.is_over_work_limit());
        assert!(!c_on
            .get_satisfying_offers()
            .iter()
            .chain(c_on.get_unsatisfying_offers())
            .any(|o| o.get_agent_name() == "zlast"));

        // With no offer to read, its conditions are resolved for it.
        let row = ProvideRow {
            behavior: "c on".into(),
            conditions: vec![cond("zfed", true)],
            held: true,
        };
        assert_eq!(agent_provides(&t, "zlast", PLAIN).unwrap().provides, vec![row]);
        let providers = behavior_use(&t, "c on", PLAIN).unwrap().providers;
        let zlast = providers
            .iter()
            .find(|r| r.agents == names(&["zlast"]))
            .unwrap();
        assert_eq!(zlast.conditions, vec![cond("zfed", true)]);
        assert!(zlast.held);
    }

    #[test]
    fn a_promise_the_work_ran_out_on_is_judged_on_its_own() {
        // C's chain is deeper than the depth cap, so nothing on it is
        // stored, and K's five conditions use up the work. zlast's promise
        // is then read, but its condition is refused: the offer is there,
        // resting on a goal the limit stopped.
        let chain: Vec<Behavior> = (0..70)
            .map(|i| bc(&format!("c{}", i), &[&format!("c{}", i + 1)]))
            .collect();
        let t = tracker(vec![
            agent("C", chain, &[]),
            agent("K", vec![bc("k", &["c0", "c1", "c2", "c3", "c4"])], &[]),
            agent("zlast", vec![bc("k", &["zfed"])], &[]),
            agent("zz", vec![b("zfed")], &[]),
        ]);
        let (k, ran_out) = t.resolved().goal_and_ran_out("k");
        assert!(ran_out);
        let offer = k
            .get_unsatisfying_offers()
            .iter()
            .find(|o| o.get_agent_name() == "zlast")
            .unwrap();
        let zfed = &offer.get_resolved_conditions()[0];
        assert!(!zfed.is_satisfied());
        assert!(zfed.is_over_work_limit());

        // Its conditions are resolved for it: `zfed` is kept outright.
        let row = ProvideRow {
            behavior: "k".into(),
            conditions: vec![cond("zfed", true)],
            held: true,
        };
        assert_eq!(agent_provides(&t, "zlast", PLAIN).unwrap().provides, vec![row]);
        let providers = behavior_use(&t, "k", PLAIN).unwrap().providers;
        let zlast = providers
            .iter()
            .find(|r| r.agents == names(&["zlast"]))
            .unwrap();
        assert_eq!(zlast.conditions, vec![cond("zfed", true)]);
        assert!(zlast.held);
    }

    #[test]
    fn a_promise_with_readings_the_work_ran_out_before_is_judged_on_its_own() {
        // zlast's `k` holds with `x = b`. With K, the question runs out on
        // the reading before, `x = a`: inside `second a`, which A keeps
        // outright, so no condition of zlast's is marked.
        let contract = |with_k: bool| {
            let chain: Vec<Behavior> = (0..70)
                .map(|i| bc(&format!("c{}", i), &[&format!("c{}", i + 1)]))
                .collect();
            let mut agents = vec![
                agent("A", vec![b("second a"), b("second b"), b("first b")], &[]),
                agent("B", vec![bc("second a", &["c0", "c1", "c3"])], &[]),
                agent("C", chain, &[]),
                agent(
                    "zlast",
                    vec![bfs("k", &["x"], &["first {{x}}", "second {{x}}"])],
                    &[],
                ),
            ];
            if with_k {
                agents.push(agent("K", vec![bc("k", &["c0", "c1", "c2"])], &[]));
            }
            tracker(agents)
        };
        let t = contract(true);
        let (k, ran_out) = t.resolved().goal_and_ran_out("k");
        assert!(ran_out);
        let offers: Vec<&Offer> = k
            .get_unsatisfying_offers()
            .iter()
            .filter(|o| o.get_agent_name() == "zlast")
            .collect();
        assert_eq!(offers.len(), 1);
        let conditions = offers[0].get_resolved_conditions();
        assert_eq!(conditions[0].get_behavior_name(), "first a");
        assert!(conditions.iter().all(|c| !c.is_over_work_limit()));

        // The inventory says the same of zlast with K and without.
        let conditions = vec![cond("first {{x}}", true), cond("second {{x}}", true)];
        for with_k in [true, false] {
            let t = contract(with_k);
            let provides = agent_provides(&t, "zlast", PLAIN).unwrap().provides;
            assert_eq!(provides[0].conditions, conditions, "K: {}", with_k);
            assert!(provides[0].held);
            let providers = behavior_use(&t, "k", PLAIN).unwrap().providers;
            let zlast = providers
                .iter()
                .find(|r| r.agents == names(&["zlast"]))
                .unwrap();
            assert_eq!(zlast.conditions, conditions, "K: {}", with_k);
            assert!(zlast.held);
        }
    }

    #[test]
    fn a_promise_judged_apart_keeps_what_its_own_offers_show() {
        // zlast's `k` is read for `x = a` only, and its offer shows `p a`
        // held. Resolved apart `q a` needs all of `k`, where in the chain it
        // was a loop, and the work runs out before `p a`.
        let chain: Vec<Behavior> = (0..70)
            .map(|i| bc(&format!("c{}", i), &[&format!("c{}", i + 1)]))
            .collect();
        let t = tracker(vec![
            agent("A", vec![b("p a"), b("p b")], &[]),
            agent("B", vec![bc("p a", &["c0", "c1", "c3"])], &[]),
            agent("C", chain, &[]),
            agent("K", vec![bc("k", &["c0", "c1", "c2"])], &[]),
            agent("Q", vec![bc("q a", &["k"])], &[]),
            agent(
                "zlast",
                vec![bfs("k", &["x"], &["q {{x}}", "p {{x}}"])],
                &[],
            ),
        ]);
        let row = &agent_provides(&t, "zlast", PLAIN).unwrap().provides[0];
        assert_eq!(
            row.conditions,
            vec![cond("q {{x}}", false), cond("p {{x}}", true)]
        );
        assert!(!row.held);
    }

    #[test]
    fn a_promise_read_in_full_before_the_work_ran_out_is_judged_by_its_own_offers() {
        // `k` is kept outright by z. A keeps it on `side`, which s keeps
        // only by way of `k`; both its readings are tried before K's
        // conditions use up the work.
        let chain: Vec<Behavior> = (0..70)
            .map(|i| bc(&format!("c{}", i), &[&format!("c{}", i + 1)]))
            .collect();
        let t = tracker(vec![
            agent(
                "A",
                vec![bfs("k", &["x"], &["side", "on {{x}}", "up {{x}}"])],
                &[],
            ),
            agent("B", vec![b("on a"), b("up a"), b("on b"), b("up b")], &[]),
            agent("C", chain, &[]),
            agent(
                "K",
                vec![bc("k", &["c0", "c1", "c2", "c3", "c4", "c5"])],
                &[],
            ),
            agent("s", vec![bc("side", &["k"])], &[]),
            agent("z", vec![b("k")], &[]),
        ]);
        let (k, ran_out) = t.resolved().goal_and_ran_out("k");
        assert!(ran_out);
        let own = k
            .get_unsatisfying_offers()
            .iter()
            .filter(|o| o.get_agent_name() == "A");
        assert_eq!(own.count(), 2);

        // Asked on its own `side` is kept. The inventory says what A's own
        // offers say.
        assert!(t.resolved().goal("side").is_satisfied());
        let row = &agent_provides(&t, "A", PLAIN).unwrap().provides[0];
        assert_eq!(
            row.conditions,
            vec![
                cond("side", false),
                cond("on {{x}}", true),
                cond("up {{x}}", true)
            ]
        );
        assert!(!row.held);
    }

    /// `goal` is kept outright by `z`. `o` and `o2` keep it too, each on a
    /// condition whose candidate search runs out of nodes (`o`'s own row,
    /// and `mid`, which rests on such a row) and on `side`, which `s` keeps
    /// only by way of `goal`. No question runs out of work.
    fn beside_a_search_out_of_work() -> Tracker {
        let yaml = crate::test_contracts::SEARCH_OUT_OF_NODES.replace(
            r#"conditions: ["1 p {{a}}"]"#,
            r#"conditions: ["1 p {{a}}", "side"]
  - name: mid
    forSome: [a]
    conditions: ["1 p {{a}}"]"#,
        );
        let mut t = crate::test_contracts::load(&yaml);
        t.add_agent(agent("o2", vec![bc("goal", &["mid", "side"])], &[]));
        t.add_agent(agent("s", vec![bc("side", &["goal"])], &[]));
        t.add_agent(agent("z", vec![b("goal")], &[]));
        t
    }

    #[test]
    fn a_promise_a_search_ran_out_on_is_judged_by_its_own_offer() {
        // The chain: both offers were read in full. The first condition is
        // marked, by a search, and `side` is on a loop, though `side` asked
        // on its own is kept.
        let t = beside_a_search_out_of_work();
        let (goal, ran_out) = t.resolved().goal_and_ran_out("goal");
        assert!(goal.is_satisfied());
        assert!(!ran_out);
        for (maker, first) in [("o", "1 p {{a}}"), ("o2", "mid")] {
            let offers: Vec<&Offer> = goal
                .get_unsatisfying_offers()
                .iter()
                .filter(|o| o.get_agent_name() == maker)
                .collect();
            assert_eq!(offers.len(), 1);
            let conditions = offers[0].get_resolved_conditions();
            assert_eq!(conditions[0].get_behavior_name(), first);
            assert!(!conditions[0].is_satisfied());
            assert!(conditions[0].is_over_work_limit());
            assert_eq!(conditions[1].get_behavior_name(), "side");
            assert!(!conditions[1].is_satisfied());
        }
        // `mid`, marked by its search, is stored by now, and the question
        // does not run out warm either.
        assert!(t.memo().holds("mid"));
        assert!(!t.resolved().goal_and_ran_out("goal").1);
        assert!(t.resolved().goal("side").is_satisfied());

        // The inventory says the same, cold and after other questions.
        let warm = beside_a_search_out_of_work();
        for name in ["1 p 2", "side", "mid", "goal"] {
            warm.resolved().goal(name);
        }
        warm.resolved().over_work_limit();
        for t in [&beside_a_search_out_of_work(), &warm] {
            let providers = behavior_use(t, "goal", PLAIN).unwrap().providers;
            for (maker, first) in [("o", "1 p {{a}}"), ("o2", "mid")] {
                let conditions = vec![cond(first, false), cond("side", false)];
                let provides = agent_provides(t, maker, PLAIN).unwrap().provides;
                let row = provides.iter().find(|r| r.behavior == "goal").unwrap();
                assert_eq!(row.conditions, conditions, "{}", maker);
                assert!(!row.held);
                let row = providers
                    .iter()
                    .find(|r| r.agents == names(&[maker]))
                    .unwrap();
                assert_eq!(row.conditions, conditions, "{}", maker);
                assert!(!row.held);
            }
        }
    }

    #[test]
    fn a_promise_whose_own_name_is_too_long_is_judged_apart() {
        // The behavior is refused by its length, so it has no offers, with
        // no question run out. Its condition is kept all the same.
        let long = "x".repeat(4097);
        let t = tracker(vec![
            agent("a", vec![bc(&long, &["c"])], &[]),
            agent("z", vec![b("c")], &[]),
        ]);
        let (goal, ran_out) = t.resolved().goal_and_ran_out(&long);
        assert!(!goal.is_satisfied());
        assert!(!ran_out);
        let provides = agent_provides(&t, "a", PLAIN).unwrap().provides;
        assert_eq!(provides[0].conditions, vec![cond("c", true)]);
    }

    #[test]
    fn the_short_name_of_a_condition_too_long_is_not_needed() {
        // `go-x...` needs a name of 6,001 bytes with no space in it. Its
        // short name has one, and would match u's pattern.
        let go = format!("go-{}", "x".repeat(3000));
        let t = tracker(vec![
            agent("a", vec![bc("go-{{w}}", &["{{w}}-{{w}}"])], &[&go]),
            agent("u", vec![b("{{p}} {{q}}")], &[]),
        ]);
        let want = t.resolved().goal(&go);
        let refused = &want.get_unsatisfying_offers()[0].get_resolved_conditions()[0];
        assert!(refused.get_behavior_name().ends_with("… (6001 bytes)"));
        let rows = unused(&t, PLAIN);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].behavior, "{{p}} {{q}}");
    }

    #[test]
    fn a_name_written_two_ways_is_judged_by_the_declaration_listed() {
        // `web` writes one name outright and through `{{!self}}`. The two
        // read alike, but only the second has `web` as a value R's
        // `{{who}}/prod reads R1` can take, so only its offer is kept. The
        // inventory lists the first, and judges it by its own offer.
        let t = crate::test_contracts::load(
            r#"
kind: Agent
name: web
provides:
  - name: "web is served"
    forSome: [env]
    conditions: ["web/{{env}} reads R1"]
  - name: "{{!self}} is served"
    forSome: [env]
    conditions: ["{{!self}}/{{env}} reads R1"]
---
kind: Agent
name: R
provides:
  - name: "{{who}}/prod reads R1"
"#,
        );
        let served = t.resolved().goal("web is served");
        assert_eq!(served.get_satisfying_offers().len(), 1);
        assert_eq!(served.get_unsatisfying_offers().len(), 1);
        assert_eq!(t.get_agent_promises("web").unwrap().len(), 1);

        let rows = agent_provides(&t, "web", PLAIN).unwrap().provides;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].behavior, "web is served");
        assert!(!rows[0].held);
    }

    #[test]
    fn a_promise_whose_own_conditions_use_up_the_work_is_judged_condition_by_condition() {
        // K's first five conditions use up the work, so `zfed` is refused
        // in `k`'s resolution. Asked on its own it is kept outright.
        let chain: Vec<Behavior> = (0..70)
            .map(|i| bc(&format!("c{}", i), &[&format!("c{}", i + 1)]))
            .collect();
        let t = tracker(vec![
            agent("C", chain, &[]),
            agent("K", vec![bc("k", &["c0", "c1", "c2", "c3", "c4", "zfed"])], &[]),
            agent("zz", vec![b("zfed")], &[]),
        ]);
        let k = t.resolved().goal("k");
        let refused = &k.get_unsatisfying_offers()[0].get_resolved_conditions()[5];
        assert_eq!(refused.get_behavior_name(), "zfed");
        assert!(!refused.is_satisfied());
        assert!(refused.is_over_work_limit());

        let rows = agent_provides(&t, "K", PLAIN).unwrap().provides;
        assert_eq!(
            rows[0].conditions,
            vec![
                cond("c0", false),
                cond("c1", false),
                cond("c2", false),
                cond("c3", false),
                cond("c4", false),
                cond("zfed", true),
            ]
        );
    }

    #[test]
    fn two_promises_alike_but_for_a_conditions_filled_in_part_are_told_apart() {
        // Both promises read `web is served` if `web/{{env}} reads R1`. Only
        // the second has `web` in its condition as a value, which R's
        // `{{who}}/prod reads R1` can take; the first is listed.
        let t = crate::test_contracts::load(
            r#"
kind: Agent
name: web
provides:
  - name: "web is served"
    forSome: [env]
    conditions: ["web/{{env}} reads R1"]
  - name: "web is served"
    forSome: [env]
    conditions: ["{{!self}}/{{env}} reads R1"]
---
kind: Agent
name: R
provides:
  - name: "{{who}}/prod reads R1"
"#,
        );
        let served = t.resolved().goal("web is served");
        assert_eq!(served.get_satisfying_offers().len(), 1);
        assert_eq!(served.get_unsatisfying_offers().len(), 1);
        let rows = agent_provides(&t, "web", PLAIN).unwrap().provides;
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].held);
    }

    #[test]
    fn the_declarations_compared_are_the_ones_resolution_wrapped() {
        // A SuperAgent's members, an Instance and `{{!self}}`, folded and
        // unfolded: every promise the inventory holds for an agent is the
        // one on that agent's offers, filled-in parts and all.
        let yaml = r#"
kind: SuperAgent
name: sa1
agents: [m1, m2]
---
kind: Agent
name: m1
provides:
  - name: "{{!self}} is up"
    conditions: ["{{!self}} is fed"]
---
kind: Agent
name: m2
provides:
  - name: "{{!self}} is fed"
---
kind: Agent
name: base
provides:
  - name: "{{!self}} serves {{x}}"
    conditions: ["{{x}} is up"]
---
kind: Instance
name: inst
base: base
bindings:
  x: m1
---
kind: Agent
name: w
wants:
  - name: "inst serves m1"
  - name: "m1 is up"
  - name: "sa1 is up"
"#;
        for fold in [true, false] {
            let mut t = crate::test_contracts::load(yaml);
            t.set_fold_collectives(fold);
            let mut checked: BTreeSet<String> = BTreeSet::new();
            let agents: Vec<String> = t.get_working_agent_names().into_iter().cloned().collect();
            for agent in agents {
                for promise in t.get_agent_promises(&agent).unwrap() {
                    if !promise.get_name_pattern().is_ground() {
                        continue;
                    }
                    let r = t.resolved().goal(promise.get_name());
                    let mine: Vec<&Offer> = r
                        .get_satisfying_offers()
                        .iter()
                        .chain(r.get_unsatisfying_offers())
                        .filter(|o| o.get_agent_name() == agent)
                        .collect();
                    assert!(!mine.is_empty(), "{} {}", agent, promise.get_name());
                    checked.insert(format!("{}: {}", agent, promise.get_name()));
                    assert!(
                        mine.iter().any(|o| o
                            .promise()
                            .is_some_and(|p| p.is_same_declaration(&promise))),
                        "{} {}",
                        agent,
                        promise.get_name()
                    );
                }
            }
            let expected: &[&str] = if fold {
                &["inst: inst serves m1", "sa1: m1 is up", "sa1: m2 is fed"]
            } else {
                &["inst: inst serves m1", "m1: m1 is up", "m2: m2 is fed"]
            };
            for e in expected {
                assert!(checked.contains(*e), "{:?} lacks {}", checked, e);
            }
        }
    }

    /// What two options show together, on the display options' contract.
    #[test]
    fn self_folding_with_alternatives_and_with_bundling() {
        let t = crate::test_contracts::load(crate::test_contracts::DISPLAY_OPTIONS);
        let shown = |options: QueryOptions| -> String {
            let provides = |agent: &str| {
                let p = agent_provides(&t, agent, options).unwrap();
                let rows = p.provides.into_iter().map(|r| r.behavior);
                let rows: Vec<String> = rows
                    .chain(p.patterns.into_iter().map(|r| r.pattern))
                    .collect();
                format!("{} provides {}", agent, rows.join(", "))
            };
            let providers = |behavior: &str| {
                let rows = behavior_use(&t, behavior, options).unwrap().providers;
                let rows: Vec<String> = rows.into_iter().map(|r| r.agents.join("+")).collect();
                format!("{} by {}", behavior, rows.join(", "))
            };
            let lines = [
                provides("web"),
                provides("mirror"),
                providers("templates"),
                providers("status"),
            ];
            lines.join("\n")
        };
        let fold_self = QueryOptions {
            fold_self: true,
            ..QueryOptions::default()
        };
        assert_eq!(
            shown(QueryOptions {
                fold_alternatives: true,
                ..fold_self
            }),
            "\
            web provides {{who}} page\n\
            mirror provides mirror copy, status\n\
            templates by \n\
            status by data, mirror"
        );
        assert_eq!(
            shown(QueryOptions {
                bundle: true,
                ..fold_self
            }),
            "\
            web provides {{who}} page\n\
            mirror provides mirror copy, status, templates\n\
            templates by \n\
            status by data+mirror"
        );
    }
}
