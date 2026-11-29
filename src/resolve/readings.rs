use super::descent::{
    below, deepest, rotate_to_first, DescentState, Memo, Stored, MAX_RESOLVE_DEPTH,
};
use super::Resolution;
use crate::components::{self, Behavior, Bindings, Pattern};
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
pub(super) struct Readings {
    pub(super) groups: Vec<ReadingGroup>,
}

/// Conditions tied together by shared declared variables, and the ways of
/// reading them: one list of goals per reading, in the order of
/// `conditions`.
pub(super) struct ReadingGroup {
    /// The positions of the group's conditions among the promise's.
    conditions: Vec<usize>,
    pub(super) readings: Vec<Vec<ConditionGoal>>,
    /// The cap left some of the group's readings unresolved.
    cut: bool,
    /// What the group reads, whatever its variables are called and wherever
    /// its conditions were written: its conditions' text with open
    /// variables written alike, sorted. Groups are put together in this
    /// order.
    order: Vec<String>,
}

/// How one condition is to be resolved under one reading of its promise.
pub(super) enum ConditionGoal {
    /// Resolve this goal as it stands.
    Goal(Pattern),
    /// Still holding a variable its promise declares (`forSome`), shared with
    /// no other condition: one row gathering every match as alternatives.
    Gathered(Pattern),
    /// Still holding a variable nothing supplied a value for.
    Unbound(Pattern),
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
    /// when they do not stand on their own (see [`Tracker::descend`]), and
    /// whether the answer is cut short: not
    /// kept, and that only because the cap left a group unresolved — some
    /// cut group has no reading that holds, and every group with no reading
    /// that holds was cut or fails on a condition itself cut short. Groups
    /// that read alike are ordered by what their readings came to.
    ///
    /// Once the question has run out of work (`DescentState::ran_out`) no
    /// further reading is resolved. A group may then have fewer readings
    /// than it was given, or none; with none in some group, and more than
    /// one group, there is nothing to put together and no offer is made.
    pub(super) fn resolve_readings(
        &self,
        readings: Readings,
        count: usize,
        state: &mut DescentState,
    ) -> (Vec<Vec<Resolution>>, Option<usize>, bool) {
        let mut height = Some(0);
        // Each group's resolved readings, those that hold first; how many
        // hold; whether it was cut; and whether its failure, if it fails, is
        // uncertain (cut, or resting on a condition that was cut short).
        struct Resolved {
            positions: Vec<usize>,
            readings: Vec<Vec<Resolution>>,
            holding: usize,
            cut: bool,
            uncertain: bool,
            order: (Vec<String>, Vec<Vec<String>>),
        }
        let mut groups: Vec<Resolved> = vec![];
        for group in readings.groups {
            let mut held = vec![];
            let mut not_held = vec![];
            for reading in group.readings {
                // Out of work: the readings left are not tried, here or in
                // the groups after. A reading under way is finished, each
                // condition left in it refused at once, so no reading is
                // ever short of a condition.
                if state.ran_out {
                    break;
                }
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
                        .map(|c| unnamed_text(&Pattern::parse_lossy(c.get_behavior_name())))
                        .collect();
                    texts.sort();
                    texts
                })
                .collect();
            groups.push(Resolved {
                positions: group.conditions,
                readings: held,
                holding,
                cut: group.cut,
                uncertain,
                order: (group.order, came_to),
            });
        }
        groups.sort_by(|a, b| a.order.cmp(&b.order));
        // Cut short: some cut group has no reading that holds, and every
        // group with none fails only uncertainly.
        let cut_short = groups.iter().any(|g| g.holding == 0 && g.cut)
            && groups.iter().filter(|g| g.holding == 0).all(|g| g.uncertain);
        // One group over all the conditions in order: its readings are the
        // offers as they stand, nothing to put together or copy.
        if groups.len() == 1 && groups[0].positions.iter().enumerate().all(|(i, p)| i == *p) {
            let readings = groups.pop().unwrap().readings;
            return (readings, height, cut_short);
        }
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
        let combinations = chosen.iter().map(|choice| assemble(choice)).collect();
        (combinations, height, cut_short)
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
        for condition in reading {
            match condition {
                ConditionGoal::Goal(sub_goal) => {
                    let (resolved, child) = self.descend(sub_goal.source(), state);
                    height = below(height, child);
                    resolved_conditions.push(as_reached_by(resolved, &sub_goal));
                }
                // The one match this reading stands on, kept under the
                // condition as written.
                ConditionGoal::Gathered(pattern) => {
                    let (resolved, child) = self.resolve_gathered(&pattern, state);
                    height = below(height, child);
                    resolved_conditions.push(as_reached_by(resolved, &pattern));
                }
                ConditionGoal::Unbound(source) => {
                    resolved_conditions.push(
                        Resolution::new(source.source()).with_bound(source.bound().to_vec()),
                    );
                }
            }
        }
        (resolved_conditions, height)
    }

    /// The ways a promise's conditions can be read: by groups of conditions
    /// that share declared variables (`declared_readings`). The search they
    /// call on keeps its answers in `memo`.
    pub(super) fn readings(
        &self,
        promise: &Behavior,
        conditions: &[Pattern],
        memo: &mut Memo,
    ) -> Readings {
        if promise.get_for_some().is_empty() {
            // Nothing declared: one reading, each condition as it stands, as
            // before declared variables existed.
            let reading = conditions
                .iter()
                .map(|c| {
                    if c.is_ground() {
                        ConditionGoal::Goal(c.clone())
                    } else {
                        ConditionGoal::Unbound(c.clone())
                    }
                })
                .collect();
            return Readings {
                groups: vec![ReadingGroup {
                    conditions: (0..conditions.len()).collect(),
                    readings: vec![reading],
                    cut: false,
                    order: vec![],
                }],
            };
        }
        self.declared_readings(conditions, promise.get_for_some(), memo)
    }

    /// The readings of conditions holding variables their promise declares.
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
    fn declared_readings(
        &self,
        conditions: &[Pattern],
        declared: &[String],
        memo: &mut Memo,
    ) -> Readings {
        let uses = |c: &Pattern, v: &str| c.vars().contains(v);
        let shared: Vec<String> = declared
            .iter()
            .filter(|v| conditions.iter().filter(|c| uses(c, v)).count() >= 2)
            .cloned()
            .collect();
        let read = |c: Pattern| {
            if c.is_ground() {
                ConditionGoal::Goal(c)
            } else if c.vars().iter().all(|v| declared.iter().any(|d| d == v))
                && !shared.iter().any(|v| uses(&c, v))
            {
                ConditionGoal::Gathered(c)
            } else {
                ConditionGoal::Unbound(c)
            }
        };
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
                .filter(|i| uses(&conditions[*i], variable))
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

        let mut groups = vec![];
        for (_, positions) in members {
            let mine: Vec<Pattern> = positions.iter().map(|i| conditions[*i].clone()).collect();
            let their_shared: Vec<String> = shared
                .iter()
                .filter(|v| mine.iter().any(|c| uses(c, v)))
                .cloned()
                .collect();
            let (values, cut) = self.candidate_values(&mine, &their_shared, memo);
            let mut order: Vec<String> = mine.iter().map(unnamed_text).collect();
            order.sort();
            let readings = if values.is_empty() {
                vec![mine.iter().cloned().map(read).collect()]
            } else {
                values
                    .iter()
                    .map(|value| mine.iter().map(|c| read(c.substitute(value))).collect())
                    .collect()
            };
            groups.push(ReadingGroup {
                conditions: positions,
                readings,
                cut,
                order,
            });
        }
        groups.sort_by(|a, b| a.order.cmp(&b.order));
        Readings { groups }
    }

    /// Every complete set of values for `shared` the conditions propose,
    /// sorted, and whether the cap cut any off. Each condition mentioning a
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
        conditions: &[Pattern],
        shared: &[String],
        memo: &mut Memo,
    ) -> (Vec<Bindings>, bool) {
        // A reading's place in line: how many shared variables it still
        // misses, then the conditions as it fills them in, sorted, with any
        // variable still open written the same whatever it is called. None
        // of that depends on what a variable is called or where a condition
        // was written, so neither can change which readings the cap keeps.
        // The values themselves only break ties between readings that read
        // the same, and so make the same offer.
        type Place = (usize, Vec<String>, Bindings);
        let place = |b: Bindings| -> Place {
            let missing = shared.iter().filter(|v| !b.contains_key(*v)).count();
            let mut texts: Vec<String> = conditions
                .iter()
                .map(|c| unnamed_text(&c.substitute(&b)))
                .collect();
            texts.sort();
            (missing, texts, b)
        };
        let mut done: BTreeSet<(Vec<String>, Bindings)> = BTreeSet::new();
        let mut seen: BTreeSet<Bindings> = BTreeSet::new();
        let mut todo: BTreeSet<Place> = BTreeSet::new();
        todo.insert(place(Bindings::new()));
        let mut cut = false;
        while let Some((missing_count, texts, reading)) = todo.pop_first() {
            if missing_count == 0 {
                if done.len() < MAX_CONDITION_READINGS {
                    done.insert((texts, reading));
                } else {
                    cut = true;
                }
                continue;
            }
            let missing: Vec<&String> = shared
                .iter()
                .filter(|v| !reading.contains_key(*v))
                .collect();
            let mut next_readings: BTreeSet<Place> = BTreeSet::new();
            for condition in conditions {
                let vars = condition.vars();
                if !missing.iter().any(|v| vars.contains(v.as_str())) {
                    continue;
                }
                let goal = condition.substitute(&reading);
                let (found, _) = self.search(&goal, &mut vec![], memo);
                for proposal in found.values {
                    let mut next = reading.clone();
                    let before = next.len();
                    next.extend(proposal.into_iter().filter(|(k, _)| missing.contains(&k)));
                    if next.len() > before && !seen.contains(&next) {
                        next_readings.insert(place(next));
                    }
                }
            }
            for next in next_readings {
                if seen.len() >= MAX_PARTIAL_READINGS {
                    cut = true;
                    break;
                }
                seen.insert(next.2.clone());
                todo.insert(next);
            }
        }
        (done.into_iter().map(|(_, b)| b).collect(), cut)
    }

    /// The concrete behaviors a gathered row could be answered by: every
    /// complete filling-in of its variables the search proposes, in the order
    /// found, each once.
    fn gathered_names(&self, pattern: &Pattern, memo: &mut Memo) -> Vec<String> {
        let mut names: Vec<String> = vec![];
        let mut seen: BTreeSet<Bindings> = BTreeSet::new();
        let mut todo: std::collections::VecDeque<Bindings> = [Bindings::new()].into();
        while let Some(reading) = todo.pop_front() {
            let goal = pattern.substitute(&reading);
            if goal.is_ground() {
                if !names.contains(goal.source()) {
                    names.push(goal.source().clone());
                }
                continue;
            }
            let vars = goal.vars();
            let (found, _) = self.search(&goal, &mut vec![], memo);
            for proposal in found.values {
                let mut next = reading.clone();
                let before = next.len();
                next.extend(proposal.into_iter().filter(|(k, _)| vars.contains(k.as_str())));
                if next.len() > before && seen.insert(next.clone()) {
                    todo.push_back(next);
                }
            }
        }
        names
    }

    /// A gathered row: one resolution under the condition's pattern text,
    /// with the offers of every behavior it could be answered by, each
    /// naming the behavior it keeps. Cached by the pattern text, like a
    /// concrete goal; what depends on how it was reached is put on by
    /// [`as_reached_by`].
    ///
    /// The row sits on the in-progress stack under its pattern text, so a
    /// loop through it is recorded with that text in it.
    ///
    /// Returns its height, `None` when cut short (see [`Tracker::descend`]).
    fn resolve_gathered(
        &self,
        pattern: &Pattern,
        state: &mut DescentState,
    ) -> (Resolution, Option<usize>) {
        let text = pattern.source();
        // Out of work: refused first, as a goal is (`Tracker::descend`).
        if state.refuses() {
            return (Resolution::new(text).with_over_work_limit(), None);
        }
        if let Some(at) = state.in_progress.iter().position(|g| g == text) {
            state
                .loops
                .insert(rotate_to_first(&state.in_progress[at..]));
            return (Resolution::new(text), None);
        }
        let depth = state.in_progress.len();
        if depth >= MAX_RESOLVE_DEPTH {
            return (Resolution::new(text), None);
        }
        let key = gathered_key(pattern);
        if let Some(known) = state.memo.settled_at(&key, depth) {
            return (known.answer.clone(), Some(known.height));
        }
        state.in_progress.push(text.clone());
        let plain = Pattern::parse_lossy(text);
        let mut r = Resolution::new(text);
        let mut height = Some(0);
        let mut gathered_cut_short = false;
        for name in self.gathered_names(pattern, &mut state.memo) {
            if state.ran_out {
                break;
            }
            let (resolved, child) = self.descend(&name, state);
            height = below(height, child);
            // The row stands for each behavior it gathers: if one of those
            // was cut short, so is the row, unless another keeps it.
            gathered_cut_short |= resolved.is_cut_short();
            let matched = plain.spans_on(&name).unwrap_or_default();
            for offer in resolved.get_satisfying_offers() {
                r = r.add_satisfying_offer(
                    offer.clone().answering(&name).with_matched(matched.clone()),
                );
            }
            for offer in resolved.get_unsatisfying_offers() {
                r = r.add_unsatisfying_offer(
                    offer.clone().answering(&name).with_matched(matched.clone()),
                );
            }
        }
        if gathered_cut_short && !r.is_satisfied() {
            r = r.with_cut_short();
        }
        state.in_progress.pop();
        r = state.finish(r, height);
        if let Some(height) = height {
            state.memo.settled.insert(
                key,
                Stored {
                    answer: r.clone(),
                    height,
                },
            );
        }
        (r, height)
    }
}

/// The memo's key for a gathered row, kept apart from the concrete goals
/// it otherwise holds. What the row could be answered by
/// depends on which of its parts were filled in (the wording rule reads
/// them), so those are part of the key.
fn gathered_key(pattern: &Pattern) -> String {
    format!("\u{0}{}", pattern.key())
}

/// `pattern`'s text with every variable written `{{}}`, whatever it is
/// called: for ordering readings without regard to variable names.
fn unnamed_text(pattern: &Pattern) -> String {
    pattern
        .segments()
        .iter()
        .map(|s| match s {
            components::Segment::Literal(l) => l.as_str(),
            components::Segment::Var(_) => "{{}}",
        })
        .collect()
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
