use super::condition::{compare, compared, pieces, varies, Condition};
use super::descent::{
    below, deepest, has_offers, refused, DescentState, Entry, InProgress, Memo, MAX_GOAL_LEN,
};
use super::search::HoldsForAny;
use super::{settle_offer, Gap, Resolution};
use crate::components::{Behavior, Bindings, Pattern};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// How many readings one promise's conditions may be given: the cap on the
/// values tried for one group of conditions tied together by shared
/// variables, and on the offers one promise makes for one goal. Each
/// condition that shares a value multiplies the readings by its matches, so
/// a contract can ask for far more than is worth resolving. When what the
/// cap left unresolved could have kept a goal nothing else keeps, the
/// goal's resolution says so ([`Resolution::is_cut_short`]).
pub const MAX_CONDITION_READINGS: usize = 256;

/// How many partial readings (some shared variables still without a value)
/// one group may explore on the way to its complete ones.
const MAX_PARTIAL_READINGS: usize = MAX_CONDITION_READINGS * 16;

/// A promise's conditions as resolution reads them: split into groups that
/// no shared declared variable ties together, each with its own readings.
pub(super) struct Readings<'a> {
    promise: &'a Behavior,
    /// What the goal gave the variables of the promise's name.
    goal: &'a Bindings,
    /// The declared variables two or more conditions use.
    shared: Vec<&'a String>,
    pub(super) groups: Vec<ReadingGroup>,
}

/// Conditions tied together by shared declared variables, and the ways of
/// reading them.
pub(super) struct ReadingGroup {
    /// The positions of the group's conditions among the promise's.
    conditions: Vec<usize>,
    /// The values each reading gives the group's shared variables. Its
    /// goals are built from them when it is resolved ([`Tracker::reading`]).
    pub(super) values: Vec<Bindings>,
    /// The cap left some of the group's readings unresolved.
    cut: bool,
    /// A candidate search for the group's values ran out of work, so it
    /// may have values the search did not reach.
    searched_out: bool,
    /// What the group reads, whatever its variables are called and wherever
    /// its conditions were written: its conditions' text with open
    /// variables written alike, sorted, each as far as one that can be read
    /// may go ([`compared`]). Groups are put together in this order.
    order: Vec<Vec<u8>>,
}

/// How one condition is to be resolved under one reading of its promise.
pub(super) enum ConditionGoal {
    /// Resolve this goal as it stands.
    Goal(Condition),
    /// Still holding a variable its promise declares (`forSome`), shared with
    /// no other condition: one row gathering every match as alternatives.
    Gathered(Condition),
    /// Still holding a variable nothing supplied a value for, with what the
    /// search said of it when the reading was built.
    Unbound(Condition, Unbound),
}

/// What the candidate search says of a condition left holding a variable,
/// asked as the condition stands when the reading is built.
pub(super) enum Unbound {
    /// Nothing names a value for these variables (in name order); the
    /// promises that held for any value of them.
    Unfound(Vec<String>, Vec<HoldsForAny>),
    /// Something names a value for each of these (all its variables, in
    /// name order): settled with its offer ([`settle_offer`]). And whether
    /// the search ran out of work all the same.
    NamedInFull(Vec<String>, bool),
    /// The search ran out of work ([`crate::MAX_QUESTION_WORK`]) with some
    /// variable not named: what it did not reach could have named it.
    OverWorkLimit,
}

/// A goal's resolution, as the condition or want `reached` came to it: the
/// parts of the name a substitution filled in, and under a gathered row
/// where those and its variables fall in each behavior matched. Display
/// only; the offers are untouched.
pub(super) fn as_reached_by(mut resolved: Resolution, reached: &Pattern) -> Resolution {
    if !reached.is_ground() {
        for offer in resolved.offers_mut() {
            let matched = offer.get_behavior().and_then(|kept| reached.spans_on(kept));
            if let Some(matched) = matched {
                *offer = offer.clone().with_matched(matched);
            }
        }
    }
    resolved.with_bound(reached.bound().to_vec())
}

impl crate::Tracker {
    /// Resolve every group's readings and put them together into the
    /// promise's offers: one list of resolved conditions per offer, in the
    /// promise's condition order. Groups are independent, so an offer is one
    /// reading of each, and the promise is kept exactly when every group has
    /// a reading that holds. Readings that hold come first in each group.
    ///
    /// With more combinations than the cap on offers
    /// (`MAX_CONDITION_READINGS`), the ones shown are chosen so that every
    /// resolved reading of every group is in at least one: offer `i` takes
    /// reading `i mod n` of each group of `n` (the first of these is a kept
    /// combination when there is one), then the remaining combinations of
    /// readings that hold, then the rest, until the cap. Groups are taken in
    /// the order of what they read, so none of this depends on condition
    /// order or variable names.
    ///
    /// Also returns how far below the promise's goal the answers went, `None`
    /// when they do not stand on their own (see [`Tracker::descend`]),
    /// whether the answer is cut short: not
    /// kept, and that only because the cap left a group unresolved — some
    /// cut group has no reading that holds, and every group with no reading
    /// that holds was cut or fails on a condition itself cut short —
    /// whether a candidate search for some group's values ran out of work,
    /// and whether some reading was passed over because the question had.
    /// Groups that read alike are ordered by what their readings came to.
    ///
    /// Once the question has run out of work (`Work::ran_out`) no further
    /// reading is built or resolved. A group may then have fewer readings
    /// than it was given, or none; with none in some group, and more than
    /// one group, there is nothing to put together and no offer is made.
    pub(super) fn resolve_readings(
        &self,
        readings: &Readings,
        state: &mut DescentState,
    ) -> (Vec<Vec<Resolution>>, Option<usize>, bool, bool, bool) {
        let none = Bindings::new();
        let mut height = Some(0);
        let mut passed_over = false;
        let searched_out = readings.groups.iter().any(|g| g.searched_out);
        // Each group's resolved readings, those that hold first; how many
        // hold; whether it was cut; and whether its failure, if it fails, is
        // uncertain (cut, or resting on a condition that was cut short).
        struct Resolved<'a> {
            positions: &'a [usize],
            readings: Vec<Vec<Resolution>>,
            holding: usize,
            cut: bool,
            uncertain: bool,
            order: (&'a [Vec<u8>], Vec<Vec<String>>),
        }
        let mut groups: Vec<Resolved> = vec![];
        for group in &readings.groups {
            let mut held = vec![];
            let mut not_held = vec![];
            for values in &group.values {
                // Out of work: the readings left are not tried, here or in
                // the groups after. A reading under way is finished, each
                // condition left in it refused at once, so no reading is
                // ever short of a condition.
                if state.work.ran_out {
                    passed_over = true;
                    break;
                }
                let reading = self.reading(readings, group, values, &mut state.memo);
                let (resolved, reading_height) = self.resolve_reading(reading, state);
                height = deepest(height, reading_height);
                if resolved.iter().all(|c| c.is_satisfied()) {
                    held.push(resolved);
                } else {
                    not_held.push(resolved);
                }
            }
            let holding = held.len();
            let uncertain = group.cut
                || not_held
                    .iter()
                    .flatten()
                    .any(|c| !c.is_satisfied() && c.is_cut_short());
            held.extend(not_held);
            // Ties on what the group reads are broken by what its readings
            // came to: their conditions' text, open variables written alike.
            // Groups that tie on that too make the same offers either way.
            let came_to: Vec<Vec<String>> = held
                .iter()
                .map(|reading| {
                    let mut texts: Vec<String> = reading
                        .iter()
                        .map(|c| {
                            let name = Pattern::parse_lossy(c.get_behavior_name());
                            pieces(&name, &none, &none).collect()
                        })
                        .collect();
                    texts.sort();
                    texts
                })
                .collect();
            groups.push(Resolved {
                positions: &group.conditions,
                readings: held,
                holding,
                cut: group.cut,
                uncertain,
                order: (&group.order, came_to),
            });
        }
        groups.sort_by(|a, b| a.order.cmp(&b.order));
        // Cut short: some cut group has no reading that holds, and every
        // group with none fails only uncertainly.
        let cut_short = groups.iter().any(|g| g.holding == 0 && g.cut)
            && groups.iter().filter(|g| g.holding == 0).all(|g| g.uncertain);
        // One group over all the conditions in order: its readings are the
        // offers as they stand, nothing to put together or copy.
        // Each offer's conditions are settled ([`settle_offer`]) once they
        // are its own, whole.
        if groups.len() == 1 && groups[0].positions.iter().enumerate().all(|(i, p)| i == *p) {
            let mut readings = groups.pop().unwrap().readings;
            for reading in &mut readings {
                settle_offer(reading);
            }
            return (readings, height, cut_short, searched_out, passed_over);
        }
        let count = readings.promise.get_condition_patterns().len();
        let assemble = |choice: &[usize]| -> Vec<Resolution> {
            let mut out: Vec<Option<Resolution>> = vec![None; count];
            for (group, at) in groups.iter().zip(choice) {
                for (position, condition) in group.positions.iter().zip(&group.readings[*at]) {
                    out[*position] = Some(condition.clone());
                }
            }
            out.into_iter().flatten().collect()
        };
        let holding: Vec<usize> = groups.iter().map(|g| g.holding).collect();
        let all: Vec<usize> = groups.iter().map(|g| g.readings.len()).collect();
        let mut chosen: Vec<Vec<usize>> = vec![];
        let mut taken: HashSet<Vec<usize>> = HashSet::new();
        let mut take = |choice: Vec<usize>, chosen: &mut Vec<Vec<usize>>| -> bool {
            if chosen.len() >= MAX_CONDITION_READINGS {
                return false;
            }
            if taken.insert(choice.clone()) {
                chosen.push(choice);
            }
            true
        };
        // Every reading of every group, at least once.
        let widest = all.iter().copied().max().unwrap_or(0);
        if all.iter().all(|n| *n > 0) {
            for i in 0..widest {
                take(all.iter().map(|n| i % n).collect(), &mut chosen);
            }
        }
        // Then the other kept combinations, then the rest.
        for_each_choice(&holding, |choice| take(choice.to_vec(), &mut chosen));
        for_each_choice(&all, |choice| take(choice.to_vec(), &mut chosen));
        let combinations = chosen
            .iter()
            .map(|choice| {
                let mut conditions = assemble(choice);
                settle_offer(&mut conditions);
                conditions
            })
            .collect();
        (combinations, height, cut_short, searched_out, passed_over)
    }

    /// Resolve the conditions of one reading, and say how far below the
    /// promise's goal they went, `None` when they do not stand on their own
    /// (see [`Tracker::descend`]).
    fn resolve_reading(
        &self,
        reading: Vec<ConditionGoal>,
        state: &mut DescentState,
    ) -> (Vec<Resolution>, Option<usize>) {
        let mut height = Some(0);
        let mut resolved_conditions = Vec::new();
        for goal in reading {
            let (condition, resolved) = match goal {
                ConditionGoal::Goal(sub_goal) => {
                    let (resolved, child) = self.descend(sub_goal.text(), sub_goal.len(), state);
                    height = below(height, child);
                    let resolved = as_reached_by(resolved, sub_goal.pattern());
                    (sub_goal, resolved)
                }
                // The one match this reading stands on, kept under the
                // condition as written.
                ConditionGoal::Gathered(row) => {
                    let (resolved, child) = self.resolve_gathered(&row, state);
                    height = below(height, child);
                    let resolved = as_reached_by(resolved, row.pattern());
                    (row, resolved)
                }
                ConditionGoal::Unbound(source, unbound) => {
                    let left = Resolution::new(source.text())
                        .with_bound(source.pattern().bound().to_vec());
                    let resolved = match unbound {
                        Unbound::Unfound(variables, holds_for_any) => left.with_gap(Gap::Unfound {
                            variables,
                            holds_for_any,
                        }),
                        Unbound::NamedInFull(variables, searched_out) => {
                            let left = left.named_in_full(variables);
                            if searched_out {
                                left.with_not_in_full()
                            } else {
                                left
                            }
                        }
                        Unbound::OverWorkLimit => {
                            left.with_over_work_limit().with_gap(Gap::WorkLimit)
                        }
                    };
                    (source, resolved)
                }
            };
            resolved_conditions.push(if condition.is_short() {
                resolved.with_short_name()
            } else {
                resolved
            });
        }
        (resolved_conditions, height)
    }

    /// The ways a promise's conditions can be read, with what `goal` gave
    /// the variables of its name: by groups of conditions that share
    /// declared variables. The search they call on keeps its answers in
    /// `memo`.
    ///
    /// A declared variable two or more conditions use is shared, and ties
    /// those conditions into one group; conditions no shared variable ties
    /// together are groups of their own, read independently, so values
    /// they find do not multiply against each other. In a group, every set
    /// of candidate values the search proposes for its shared variables is
    /// one reading, with the values filled in throughout. A condition still
    /// holding a declared variable after that is gathered: one row, any
    /// match of which satisfies it. When no candidate is found for a group
    /// there is one reading, its conditions left as written, so the promise
    /// shows as an offer that cannot be kept.
    pub(super) fn readings<'a>(
        &self,
        promise: &'a Behavior,
        goal: &'a Bindings,
        memo: &mut Memo,
    ) -> Readings<'a> {
        let conditions = promise.get_condition_patterns();
        if promise.get_for_some().is_empty() {
            // Nothing declared: one reading, each condition as it stands, as
            // before declared variables existed.
            return Readings {
                promise,
                goal,
                shared: vec![],
                groups: vec![ReadingGroup {
                    conditions: (0..conditions.len()).collect(),
                    values: vec![Bindings::new()],
                    cut: false,
                    searched_out: false,
                    order: vec![],
                }],
            };
        }
        let uses = |i: &usize, v: &str| conditions[*i].vars().contains(v);
        let shared: Vec<&String> = promise
            .get_for_some()
            .iter()
            .filter(|v| !goal.contains_key(*v))
            .filter(|v| (0..conditions.len()).filter(|i| uses(i, v)).count() >= 2)
            .collect();
        // Conditions tied together by a shared variable, by first position.
        let mut group_of: Vec<usize> = (0..conditions.len()).collect();
        fn root(group_of: &mut Vec<usize>, i: usize) -> usize {
            let mut i = i;
            while group_of[i] != i {
                group_of[i] = group_of[group_of[i]];
                i = group_of[i];
            }
            i
        }
        for variable in &shared {
            let tied: Vec<usize> = (0..conditions.len())
                .filter(|i| uses(i, variable))
                .collect();
            for pair in tied.windows(2) {
                let (a, b) = (root(&mut group_of, pair[0]), root(&mut group_of, pair[1]));
                group_of[a.max(b)] = a.min(b);
            }
        }
        let mut members: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for i in 0..conditions.len() {
            let r = root(&mut group_of, i);
            members.entry(r).or_default().push(i);
        }

        let none = Bindings::new();
        let mut groups = vec![];
        for (_, positions) in members {
            let mine: Vec<&Pattern> = positions.iter().map(|i| &conditions[*i]).collect();
            let their_shared: Vec<&String> = shared
                .iter()
                .filter(|v| positions.iter().any(|i| uses(i, v)))
                .copied()
                .collect();
            let (mut values, cut, searched_out) =
                self.candidate_values(&mine, goal, &their_shared, memo);
            if values.is_empty() {
                values.push(Bindings::new());
            }
            let mut order: Vec<Vec<u8>> = mine
                .iter()
                .map(|c| compared(pieces(c, goal, &none)))
                .collect();
            order.sort();
            groups.push(ReadingGroup {
                conditions: positions,
                values,
                cut,
                searched_out,
                order,
            });
        }
        groups.sort_by(|a, b| a.order.cmp(&b.order));
        Readings {
            promise,
            goal,
            shared,
            groups,
        }
    }

    /// One reading of `group`: how each of its conditions is to be resolved
    /// with the reading's `values` filled in. Built when the reading is
    /// resolved, so a reading the question does not get to costs nothing.
    pub(super) fn reading(
        &self,
        readings: &Readings,
        group: &ReadingGroup,
        values: &Bindings,
        memo: &mut Memo,
    ) -> Vec<ConditionGoal> {
        let written = readings.promise.get_condition_patterns();
        let declared = readings.promise.get_for_some();
        let values = with(readings.goal, values);
        group
            .conditions
            .iter()
            .map(|i| {
                let c = Condition::fill(&written[*i], &values);
                if c.is_ground() {
                    ConditionGoal::Goal(c)
                } else if c
                    .vars()
                    .iter()
                    .all(|v| declared.contains(v) && !readings.shared.contains(&v))
                {
                    ConditionGoal::Gathered(c)
                } else {
                    self.unbound(c, memo)
                }
            })
            .collect()
    }

    /// A condition left holding a variable, with what the candidate search
    /// says of it as it stands: the variables no proposal names, with the
    /// promises that held for any value of those, or, when each is named,
    /// that it is named in full. Asked while its reading is built, which
    /// is never once the question has run out of work.
    fn unbound(&self, condition: Condition, memo: &mut Memo) -> ConditionGoal {
        let unbound = self.named_or_not(&condition, memo);
        ConditionGoal::Unbound(condition, unbound)
    }

    /// What the candidate search, asked of `condition` as it stands, names
    /// of its variables ([`Unbound`]). Named in full is that, even when
    /// the search ran out of work; otherwise a search that ran out says so,
    /// in place of the variables it did not name.
    fn named_or_not(&self, condition: &Condition, memo: &mut Memo) -> Unbound {
        let found = self.search(condition, memo);
        let variables: Vec<String> = condition.vars().iter().cloned().collect();
        let unnamed: Vec<String> = variables
            .iter()
            .filter(|v| !found.names(v))
            .cloned()
            .collect();
        if unnamed.is_empty() {
            return Unbound::NamedInFull(variables, found.over_work_limit);
        }
        if found.over_work_limit {
            return Unbound::OverWorkLimit;
        }
        let holders = unnamed
            .iter()
            .flat_map(|v| found.holding_for_any(v))
            .cloned()
            .collect();
        Unbound::Unfound(unnamed, holders)
    }

    /// Every complete set of values for `shared` the conditions propose,
    /// sorted, whether the cap cut any off, and whether any of the
    /// candidate searches ran out of work. `goal` is what the goal gave the
    /// promise's variables. Each condition mentioning a
    /// variable still missing proposes, with what the reading has so far
    /// filled in, and the proposals are pooled; a reading that cannot be
    /// completed is dropped. With nothing shared, the one empty reading.
    ///
    /// Readings are explored nearest to complete first, then in the order
    /// of their values, and a reading's proposals are taken sorted, so
    /// which ones the cap keeps does not depend on the order the conditions
    /// were written in. Only complete readings count towards
    /// `MAX_CONDITION_READINGS`; partial ones have their own, larger cap.
    fn candidate_values(
        &self,
        conditions: &[&Pattern],
        goal: &Bindings,
        shared: &[&String],
        memo: &mut Memo,
    ) -> (Vec<Bindings>, bool, bool) {
        // A reading's place in line: how many shared variables it still
        // misses, then the conditions as it fills them in, sorted, with any
        // variable still open written the same whatever it is called. None
        // of that depends on what a variable is called or where a condition
        // was written, so neither can change which readings the cap keeps.
        // The values themselves only break ties between readings that read
        // the same, and so make the same offer, or that differ only past
        // where their conditions are too long to read.
        //
        // The conditions are held by position and compared as filled in,
        // never copied: there can be thousands of readings. One that reads
        // the same in all of them orders none before another, and is left out.
        // A reading whose texts are short, all together, keeps them joined:
        // two such are compared faster, and in the same order.
        struct Place {
            missing: usize,
            sorted: Vec<usize>,
            joined: Option<Vec<String>>,
            values: Bindings,
        }
        let varying: Vec<&Pattern> = conditions
            .iter()
            .filter(|c| varies(c, goal))
            .copied()
            .collect();
        let by_text = |i: usize, a: &Bindings, j: usize, b: &Bindings| {
            compare(pieces(varying[i], goal, a), pieces(varying[j], goal, b))
        };
        let place = |b: Bindings| -> Place {
            let missing = shared.iter().filter(|v| !b.contains_key(**v)).count();
            let mut sorted: Vec<usize> = (0..varying.len()).collect();
            let text = |c: &&Pattern| pieces(c, goal, &b).collect::<String>();
            let len = |c: &&Pattern| pieces(c, goal, &b).map(str::len).sum::<usize>();
            let joined = (varying.iter().map(len).sum::<usize>() <= MAX_GOAL_LEN).then(|| {
                let mut texts: Vec<String> = varying.iter().map(text).collect();
                sorted.sort_by(|i, j| texts[*i].cmp(&texts[*j]));
                texts.sort();
                texts
            });
            if joined.is_none() {
                sorted.sort_by(|i, j| by_text(*i, &b, *j, &b));
            }
            Place {
                missing,
                sorted,
                joined,
                values: b,
            }
        };
        let in_line = |a: &Place, b: &Place| {
            let texts = || match (&a.joined, &b.joined) {
                (Some(a), Some(b)) => a.cmp(b),
                _ => (a.sorted.iter().zip(&b.sorted))
                    .map(|(i, j)| by_text(*i, &a.values, *j, &b.values))
                    .find(|order| order.is_ne())
                    .unwrap_or(Ordering::Equal),
            };
            (a.missing.cmp(&b.missing))
                .then_with(texts)
                .then_with(|| a.values.cmp(&b.values))
        };
        let mut done: Vec<Place> = vec![];
        let mut seen: BTreeSet<Bindings> = BTreeSet::new();
        // The readings still to look at, the next one last.
        let mut todo: Vec<Place> = vec![place(Bindings::new())];
        let mut cut = false;
        let mut searched_out = false;
        while let Some(next) = todo.pop() {
            if next.missing == 0 {
                if done.len() < MAX_CONDITION_READINGS {
                    done.push(next);
                } else {
                    cut = true;
                }
                continue;
            }
            let reading = next.values;
            let missing: Vec<&String> = shared
                .iter()
                .filter(|v| !reading.contains_key(**v))
                .copied()
                .collect();
            let filled = with(goal, &reading);
            let mut proposed: BTreeSet<Bindings> = BTreeSet::new();
            for condition in conditions {
                let vars = condition.vars();
                if !missing.iter().any(|v| vars.contains(v.as_str())) {
                    continue;
                }
                let found = self.search(&Condition::fill(condition, &filled), memo);
                searched_out |= found.over_work_limit;
                for proposal in found.values {
                    let mut next = reading.clone();
                    let before = next.len();
                    next.extend(proposal.into_iter().filter(|(k, _)| missing.contains(&k)));
                    if next.len() > before && !seen.contains(&next) {
                        proposed.insert(next);
                    }
                }
            }
            let mut next_readings: Vec<Place> = proposed.into_iter().map(place).collect();
            next_readings.sort_by(in_line);
            for next in next_readings {
                if seen.len() >= MAX_PARTIAL_READINGS {
                    cut = true;
                    break;
                }
                seen.insert(next.values.clone());
                let at = todo.partition_point(|p| in_line(p, &next).is_gt());
                todo.insert(at, next);
            }
        }
        done.sort_by(in_line);
        (
            done.into_iter().map(|place| place.values).collect(),
            cut,
            searched_out,
        )
    }

    /// The concrete behaviors a gathered row could be answered by: every
    /// complete filling-in of its variables the search proposes, in the order
    /// found, each once; and whether any of its searches ran out of work,
    /// so that there may be names it did not reach. One too long to read is
    /// not known by its short name, so each filling-in that makes one is
    /// kept.
    fn gathered_names(&self, row: &Condition, memo: &mut Memo) -> (Vec<Condition>, bool) {
        let mut names: Vec<Condition> = vec![];
        let mut seen: BTreeSet<Bindings> = BTreeSet::new();
        let mut todo: std::collections::VecDeque<Bindings> = [Bindings::new()].into();
        let mut searched_out = false;
        while let Some(reading) = todo.pop_front() {
            let goal = Condition::fill(row.pattern(), &reading);
            if goal.is_ground() {
                let same = |n: &Condition| !n.is_short() && n.text() == goal.text();
                if goal.is_short() || !names.iter().any(same) {
                    names.push(goal);
                }
                continue;
            }
            let vars = goal.vars();
            let found = self.search(&goal, memo);
            searched_out |= found.over_work_limit;
            for proposal in found.values {
                let mut next = reading.clone();
                let before = next.len();
                next.extend(proposal.into_iter().filter(|(k, _)| vars.contains(k)));
                if next.len() > before && seen.insert(next.clone()) {
                    todo.push_back(next);
                }
            }
        }
        (names, searched_out)
    }

    /// A gathered row: one resolution under the condition's pattern text,
    /// with the offers of every behavior it could be answered by, each
    /// naming the behavior it keeps. Cached by the pattern text and the
    /// parts filled in ([`gathered_key`]); what depends on how it was
    /// reached is put on by [`as_reached_by`].
    ///
    /// The row sits on the in-progress stack as that same question: only
    /// the same text with the same parts filled in stops it, and a row that
    /// merely reads the same does not. A loop through it is recorded with
    /// its pattern text in it.
    ///
    /// Returns its height, `None` when cut short (see [`Tracker::descend`]).
    fn resolve_gathered(
        &self,
        row: &Condition,
        state: &mut DescentState,
    ) -> (Resolution, Option<usize>) {
        let pattern = row.pattern();
        let text = row.text();
        let key = gathered_key(pattern);
        match state.enter(&key, row.len()) {
            Entry::OutOfWork | Entry::TooLong => return (refused(text), None),
            // A row is stopped only by itself (its text and the parts filled
            // in), and a row in progress has names: it is descending one of
            // them. So it is a loop.
            Entry::Loop(_) => return (Resolution::new(text).with_gap(Gap::Loop), None),
            Entry::TooDeep => {
                // A row nothing can name says so wherever it is met: the
                // reason is the row's own, and only a row with names is too
                // deep. The search never runs once the question is out of
                // work: refused above. A row whose own search ran out is
                // marked, with that reason.
                let r = match self.row_gap_or(row, &mut state.memo, Gap::TooDeep) {
                    Gap::WorkLimit => refused(text),
                    gap => Resolution::new(text).with_gap(gap),
                };
                return (r, None);
            }
            Entry::Settled(known) => return (known.answer.clone(), Some(known.height)),
            Entry::Open => {}
        }
        state.in_progress.push(InProgress::pattern(text, key));
        let plain = Pattern::parse_lossy(text);
        let mut r = Resolution::new(text);
        let mut height = Some(0);
        let mut gathered_cut_short = false;
        let (names, searched_out) = self.gathered_names(row, &mut state.memo);
        // Not kept, the row is marked over the work limit when its search
        // ran out, or when a name it descended is so marked (one too long to
        // read among them).
        let mut over_work_limit = searched_out;
        // Kept or not, a limit stopped something under it.
        let mut not_in_full = searched_out;
        // Why the first name descended has no offers, if it has none.
        let mut first_gap: Option<Option<Gap>> = None;
        for name in &names {
            if state.work.ran_out {
                break;
            }
            let (resolved, child) = self.descend(name.text(), name.len(), state);
            height = below(height, child);
            first_gap.get_or_insert_with(|| resolved.gap().cloned());
            // The row stands for each behavior it gathers: if one of those
            // was cut short, so is the row, unless another keeps it.
            gathered_cut_short |= resolved.is_cut_short();
            over_work_limit |= resolved.is_over_work_limit();
            not_in_full |= resolved.is_not_in_full();
            let name = name.text();
            let matched = plain.spans_on(name).unwrap_or_default();
            for offer in resolved.get_satisfying_offers() {
                r = r.add_satisfying_offer(
                    offer.clone().answering(name).with_matched(matched.clone()),
                );
            }
            for offer in resolved.get_unsatisfying_offers() {
                r = r.add_unsatisfying_offer(
                    offer.clone().answering(name).with_matched(matched.clone()),
                );
            }
        }
        if gathered_cut_short && !r.is_satisfied() {
            r = r.with_cut_short();
        }
        if over_work_limit && !r.is_satisfied() {
            r = r.with_over_work_limit();
        }
        if not_in_full {
            r = r.with_not_in_full();
        }
        if !has_offers(&r) {
            let marked = r.is_over_work_limit();
            r = r.with_gap(if marked {
                Gap::WorkLimit
            } else if names.is_empty() {
                self.unfound_row(row, &mut state.memo)
            } else {
                // The reason the first name met; none descended, the work
                // ran out first. Never `Unpromised`: the search only proposes
                // a name some promise's name unified with, and that promise
                // matches the name (self-explaining-resolution.md).
                first_gap.flatten().unwrap_or(Gap::WorkLimit)
            });
        }
        (state.finish(r, height), height)
    }
}

impl crate::Tracker {
    /// A row stopped at the depth cap: [`Gap::WorkLimit`] when its search
    /// ran out of work, else [`Tracker::unfound_row`] when nothing can name
    /// it, else `otherwise` (`TooDeep`). Its own search, with its own spans,
    /// memoized.
    fn row_gap_or(&self, row: &Condition, memo: &mut Memo, otherwise: Gap) -> Gap {
        let (names, searched_out) = self.gathered_names(row, memo);
        if searched_out {
            Gap::WorkLimit
        } else if names.is_empty() {
            self.unfound_row(row, memo)
        } else {
            otherwise
        }
    }

    /// Why a gathered row no name was found for has no offers: the
    /// variables its search names no value for, with the promises that held
    /// for any value of them; or, when each variable is named somewhere but
    /// no set of values fills them together, all of them and no holders.
    /// The search is the one `gathered_names` started from, memoized.
    fn unfound_row(&self, row: &Condition, memo: &mut Memo) -> Gap {
        match self.named_or_not(row, memo) {
            Unbound::Unfound(variables, holds_for_any) => Gap::Unfound {
                variables,
                holds_for_any,
            },
            // Each variable is named by some proposal, yet `gathered_names`
            // completed no name. No contract reaching this was found: a
            // fuzzer over about 166,000 such rows always completed a name
            // (#26). It is probably unreachable. A proposal naming only some
            // variables rests on a promise that holds for any value of the
            // others, and filling those in keeps that match valid. It is not
            // proven: `unify` keeps only its first match, the cycle guard can
            // cut a node whose key comes to equal an ancestor's, and the
            // depth cap is not checked step by step. It is kept so the row
            // still says which variables it could not fill, as a condition
            // named in full does.
            Unbound::NamedInFull(variables, _) => Gap::Unfound {
                variables,
                holds_for_any: vec![],
            },
            // Not met: this is the search `gathered_names` started from, and
            // a row whose search ran out is not asked here.
            Unbound::OverWorkLimit => Gap::WorkLimit,
        }
    }
}

/// What the goal gave a promise's variables, and what a reading gives the
/// ones its conditions share: no variable has a value in both.
fn with(goal: &Bindings, reading: &Bindings) -> Bindings {
    let both = goal.iter().chain(reading);
    both.map(|(k, v)| (k.clone(), v.clone())).collect()
}

/// The memo's key for a gathered row, kept apart from the concrete goals
/// it otherwise holds, and what the cycle guard knows the row by. What the
/// row could be answered by depends on which of its parts were filled in
/// (the wording rule reads them), so those are part of the key.
fn gathered_key(pattern: &Pattern) -> String {
    format!("\u{0}{}", pattern.key())
}

/// Call `each` with every way of choosing one of `sizes[i]` things for each
/// `i`, the last position varying fastest, until it returns false. Nothing
/// when any size is zero; one empty choice when there are no positions.
fn for_each_choice(sizes: &[usize], mut each: impl FnMut(&[usize]) -> bool) {
    if sizes.iter().any(|n| *n == 0) {
        return;
    }
    let mut choice = vec![0; sizes.len()];
    loop {
        if !each(&choice) {
            return;
        }
        let mut at = sizes.len();
        loop {
            if at == 0 {
                return;
            }
            at -= 1;
            choice[at] += 1;
            if choice[at] < sizes[at] {
                break;
            }
            choice[at] = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::gathered_key;
    use crate::components::{Agent, Behavior, Pattern};
    use crate::resolve::{DescentState, Gap, HoldsForAny, Offer, Resolution};
    use crate::Tracker;

    #[test]
    fn a_gathered_row_taken_from_the_memo_keeps_its_gap() {
        // `w is covered` and `v is covered` share one row, which nothing
        // names but a promise holding for any value: stored the first time,
        // taken from the memo the second.
        let mut t = Tracker::new();
        for who in ["v", "w"] {
            t.add_agent(
                Agent::build(who).with_provides(vec![Behavior::build(&format!(
                    "{} is covered",
                    who
                ))
                .with_for_some(vec!["who".into()])
                .with_conditions(vec![String::from("{{who}} backs up")])]),
            );
        }
        t.add_agent(Agent::build("bk").with_provides(vec![Behavior::build("{{x}} backs up")]));
        let row = |r: &crate::resolve::Resolution| {
            r.get_unsatisfying_offers()[0].get_resolved_conditions()[0].clone()
        };
        let unfound = Gap::Unfound {
            variables: vec!["who".into()],
            holds_for_any: vec![HoldsForAny {
                variable: "who".into(),
                agent: "bk".into(),
                promise: "{{x}} backs up".into(),
            }],
        };

        let mut state = DescentState::default();
        let (w, _) = t.resolve_goal("w is covered", &mut state);
        assert_eq!(row(&w).gap(), Some(&unfound));
        let key = gathered_key(&Pattern::parse_lossy("{{who}} backs up"));
        assert!(state.memo.settled.contains_key(&key));
        let (v, _) = t.resolve_goal("v is covered", &mut state);
        assert_eq!(row(&v).get_behavior_name(), "{{who}} backs up");
        assert_eq!(row(&v).gap(), Some(&unfound));
    }

    #[test]
    fn an_offer_says_when_readings_of_its_promise_were_passed_over() {
        // The contract of issue #83. zlast's readings of `k` are `x = a` and,
        // when `second b` is promised, `x = b`. With K, `x = a` runs the
        // question out inside `second a`, which A keeps outright.
        let conditional = |name: &str, conditions: &[&str]| {
            Behavior::build(name)
                .with_conditions(conditions.iter().map(|c| c.to_string()).collect())
        };
        let ask = |with_k: bool, with_b: bool| {
            let mut t = Tracker::new();
            let mut kept = vec![Behavior::build("second a")];
            if with_b {
                kept.push(Behavior::build("second b"));
            }
            t.add_agent(Agent::build("A").with_provides(kept));
            t.add_agent(
                Agent::build("B").with_provides(vec![conditional("second a", &["c0", "c1", "c3"])]),
            );
            t.add_agent(
                Agent::build("C").with_provides(
                    (0..70)
                        .map(|i| conditional(&format!("c{}", i), &[&format!("c{}", i + 1)]))
                        .collect(),
                ),
            );
            if with_k {
                t.add_agent(
                    Agent::build("K").with_provides(vec![conditional("k", &["c0", "c1", "c2"])]),
                );
            }
            t.add_agent(Agent::build("zlast").with_provides(vec![
                conditional("k", &["first {{x}}", "second {{x}}"]).with_for_some(vec!["x".into()]),
            ]));
            let (k, ran_out) = t.resolved().goal_and_ran_out("k");
            let said: Vec<(String, bool)> = k
                .get_unsatisfying_offers()
                .iter()
                .map(|o| (o.get_agent_name().to_string(), o.has_readings_passed_over()))
                .collect();
            (said, ran_out)
        };
        let said = |offers: &[(&str, bool)]| -> Vec<(String, bool)> {
            offers.iter().map(|(a, p)| (a.to_string(), *p)).collect()
        };
        // `x = b` is passed over. K's one reading was tried.
        assert_eq!(
            ask(true, true),
            (said(&[("K", false), ("zlast", true)]), true)
        );
        // The question runs out on the last reading: all were tried.
        assert_eq!(
            ask(true, false),
            (said(&[("K", false), ("zlast", false)]), true)
        );
        // It does not run out: one offer for each reading.
        assert_eq!(
            ask(false, true),
            (said(&[("zlast", false), ("zlast", false)]), false)
        );

        // In-process only: not compared, printed or serialized.
        let of = |o: Offer| Resolution::new("k").add_unsatisfying_offer(o);
        let plain = of(Offer::new("a"));
        let passed = of(Offer::new("a").with_readings_passed_over(true));
        assert_eq!(plain, passed);
        assert_eq!(format!("{:?}", plain), format!("{:?}", passed));
        assert_eq!(
            serde_json::to_string(&plain).unwrap(),
            serde_json::to_string(&passed).unwrap()
        );
    }
}

/// Searches for the two cases `Unbound::NamedInFull` stands for, over random
/// small contracts (#26): a gathered row named in full that
/// `gathered_names` completes no name for, and a condition named in full
/// with no `Unfound` sibling in its offer. Neither has been found, and each test fails
/// if one is. They are slow, so they are ignored; run them with
/// `cargo test --release -p promise_tracker --lib fuzz_named_in_full -- --ignored --nocapture`.
/// Each contract is checked on its own thread and skipped if it takes over
/// 500 ms; the skips are counted. Each search has a work allowance (#28),
/// but what is stored is not bounded, and a large one can still be slow. A
/// skipped check's thread is not stopped, and runs on until the test ends.
#[cfg(test)]
mod fuzz_named_in_full {
    use super::{ConditionGoal, ReadingGroup, Unbound};
    use crate::components::{Agent, Behavior, Bindings, Pattern, Segment};
    use crate::resolve::condition::Condition;
    use crate::resolve::descent::Memo;
    use crate::Tracker;
    use std::sync::mpsc;
    use std::time::Duration;

    const CONTRACTS: usize = 100_000;
    const TIMEOUT: Duration = Duration::from_millis(500);

    /// A small xorshift generator, so a run is the same every time.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
            &xs[(self.next() % xs.len() as u64) as usize]
        }

        fn chance(&mut self, n: u64) -> bool {
            self.next() % n == 0
        }
    }

    /// Literals that contain the separators of the others, so values can
    /// match across them.
    const LITS: [&str; 10] = [" ", "-", " p ", "1", "2", " p 1", "1 p ", "x", " q ", "1-2"];

    /// A random pattern over `vars`, with a variable between literals, that
    /// holds a `{{v}}` for each of `must` and some alphanumeric literal.
    fn pattern(rng: &mut Rng, vars: &[&str], must: &[&str]) -> String {
        loop {
            let n = 1 + (rng.next() % 5) as usize;
            let mut s = String::new();
            let mut var_next = rng.chance(2);
            for _ in 0..n {
                if var_next && !vars.is_empty() {
                    s.push_str(&format!("{{{{{}}}}}", rng.pick(vars)));
                } else {
                    s.push_str(rng.pick(&LITS));
                }
                var_next = !var_next;
            }
            let has_literal = Pattern::parse_lossy(&s).segments().iter().any(
                |g| matches!(g, Segment::Literal(l) if l.chars().any(|c| c.is_alphanumeric())),
            );
            if must.iter().all(|m| s.contains(&format!("{{{{{m}}}}}")))
                && has_literal
                && Pattern::parse(&s).is_ok()
            {
                return s;
            }
        }
    }

    /// A random contract of two to six agents, each with one promise that
    /// may have variables, a `forSome` and conditions; and a line for each
    /// agent describing it.
    fn contract(rng: &mut Rng) -> (Tracker, Vec<String>) {
        let mut t = Tracker::new();
        let mut desc = vec![];
        let n = 2 + rng.next() % 5;
        for i in 0..n {
            let vars: &[&str] = rng.pick(&[&[][..], &["w"][..], &["w", "v"][..]]);
            let name = pattern(rng, vars, &[]);
            let mut b = Behavior::build(&name);
            let mut d = name.clone();
            if !rng.chance(2) {
                let mut cvars: Vec<&str> = vars.to_vec();
                if rng.chance(2) {
                    cvars.push("u");
                    b = b.with_for_some(vec!["u".into()]);
                    d.push_str(" forSome[u]");
                }
                let conditions: Vec<String> = (0..1 + rng.next() % 2)
                    .map(|_| pattern(rng, &cvars, &[]))
                    .collect();
                d.push_str(&format!(" if {conditions:?}"));
                b = b.with_conditions(conditions);
            }
            desc.push(format!("ag{i}: {d}"));
            t.add_agent(Agent::build(&format!("ag{i}")).with_provides(vec![b]));
        }
        (t, desc)
    }

    /// Runs `check` on its own thread; `None` if it took over `TIMEOUT`.
    fn within_timeout<T: Send + 'static>(check: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(check());
        });
        rx.recv_timeout(TIMEOUT).ok()
    }

    fn report(what: &str, hits: &[String], checked: usize, skipped: usize) {
        println!(
            "{what}: {checked} checked, {skipped} skipped on timeout, {} hits",
            hits.len()
        );
        assert!(
            hits.is_empty(),
            "{} hits, the first {}:\n{}",
            hits.len(),
            hits.len().min(3),
            hits.iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n\n")
        );
    }

    #[test]
    #[ignore]
    fn a_gathered_row_named_in_full_completes() {
        let mut rng = Rng(0x9e3779b97f4a7c15);
        let (mut checked, mut skipped) = (0, 0);
        let mut hits = vec![];
        for _ in 0..CONTRACTS {
            let (t, desc) = contract(&mut rng);
            for _ in 0..4 {
                let goal = pattern(&mut rng, &["a", "b"], &["a", "b"]);
                let text = goal.clone();
                let t = t.clone();
                let found = within_timeout(move || {
                    let p = Condition::fill(&Pattern::parse_lossy(&text), &Bindings::new());
                    let mut memo = Memo::default();
                    match t.named_or_not(&p, &mut memo) {
                        Unbound::NamedInFull(..) => {
                            Some(t.gathered_names(&p, &mut memo).0.is_empty())
                        }
                        _ => None,
                    }
                });
                match found {
                    None => skipped += 1,
                    Some(None) => {}
                    Some(Some(empty)) => {
                        checked += 1;
                        if empty {
                            hits.push(format!("goal {goal:?}\n  {}", desc.join("\n  ")));
                        }
                    }
                }
            }
        }
        report("gathered rows named in full", &hits, checked, skipped);
    }

    #[test]
    #[ignore]
    fn a_condition_named_in_full_has_an_unfound_sibling() {
        let mut rng = Rng(0x1234567);
        let (mut checked, mut skipped) = (0, 0);
        let mut hits = vec![];
        for _ in 0..CONTRACTS {
            let (t, desc) = contract(&mut rng);
            let conditions: Vec<String> = (0..2 + rng.next() % 2)
                .map(|i| {
                    let must: &[&str] = if i == 0 { &["a", "b"] } else { &[] };
                    pattern(&mut rng, &["a", "b"], must)
                })
                .collect();
            let promise = Behavior::build("goal")
                .with_for_some(vec!["a".into(), "b".into()])
                .with_conditions(conditions.clone());
            // As `settle_offer` reads an offer: one reading of each group.
            // A hit is an offer with a condition named in full and no
            // `Unfound` condition: a reading of one group with such a
            // condition and none `Unfound`, and in every other group a
            // reading with none `Unfound`.
            let found = within_timeout(move || {
                let mut memo = Memo::default();
                let none = Bindings::new();
                let readings = t.readings(&promise, &none, &mut memo);
                let mut counts = |g: &ReadingGroup, values: &Bindings| {
                    let reading = t.reading(&readings, g, values, &mut memo);
                    let (mut named, mut unfound) = (0, 0);
                    for c in reading {
                        match c {
                            ConditionGoal::Unbound(_, Unbound::NamedInFull(..)) => named += 1,
                            ConditionGoal::Unbound(_, Unbound::Unfound(..)) => unfound += 1,
                            _ => {}
                        }
                    }
                    (named, unfound)
                };
                let groups: Vec<Vec<(usize, usize)>> = readings
                    .groups
                    .iter()
                    .map(|g| g.values.iter().map(|v| counts(g, v)).collect())
                    .collect();
                let unbound = groups.iter().flatten().any(|(n, u)| n + u > 0);
                let hit = groups.iter().enumerate().any(|(i, group)| {
                    group.iter().any(|(n, u)| *n > 0 && *u == 0)
                        && groups
                            .iter()
                            .enumerate()
                            .all(|(j, other)| j == i || other.iter().any(|(_, u)| *u == 0))
                });
                (unbound, hit)
            });
            match found {
                None => skipped += 1,
                Some((unbound, hit)) => {
                    if unbound {
                        checked += 1;
                    }
                    if hit {
                        hits.push(format!(
                            "conditions {conditions:?}\n  {}",
                            desc.join("\n  ")
                        ));
                    }
                }
            }
        }
        report("condition groups left as written", &hits, checked, skipped);
    }
}
