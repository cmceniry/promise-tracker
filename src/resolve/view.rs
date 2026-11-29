use super::descent::DescentState;
use super::readings::as_reached_by;
use super::Resolution;
use crate::components::Pattern;
use std::collections::BTreeMap;
use std::sync::Arc;

/// The resolved view of a tracker: what its contracts resolve to, asked
/// question by question. Handed out by [`crate::Tracker::resolved`]; every
/// answer comes from the tracker's memo, so asking again costs nothing
/// until the working agents change.
#[derive(Clone, Copy)]
pub struct Resolved<'a> {
    tracker: &'a crate::Tracker,
}

/// One want of one working agent, resolved: an entry of
/// [`Resolved::wants`].
#[derive(Debug, Clone)]
pub struct ResolvedWant {
    agent: String,
    want: String,
    resolution: Resolution,
    /// Every way the agent wrote the want, as its variants declare it, in
    /// declaration order (variant by variant), the same text written twice
    /// kept twice. Two variants can write the same text with different
    /// parts substituted.
    written: Vec<Pattern>,
}

/// One want of one working agent as its agent wrote it, nothing resolved:
/// an entry of [`Resolved::written_wants`].
pub(crate) struct WrittenWant<'a> {
    pub(crate) agent: &'a str,
    pub(crate) want: &'a str,
    /// Every way the agent wrote it, as [`ResolvedWant`] keeps them.
    pub(crate) written: Vec<&'a Pattern>,
}

impl crate::Tracker {
    /// The resolved view of this tracker.
    pub fn resolved(&self) -> Resolved<'_> {
        Resolved { tracker: self }
    }
}

impl<'a> Resolved<'a> {
    /// Every want of every working agent as written, nothing resolved: one
    /// entry per agent and distinct want text, in the order of
    /// [`Resolved::wants`]. Read straight off the working agents, so it
    /// takes no lock and may be asked from under one.
    pub(crate) fn written_wants(&self) -> Vec<WrittenWant<'a>> {
        let working = &self.tracker.working_agents;
        let mut agent_names: Vec<&'a String> = working.keys().collect();
        agent_names.sort();
        let mut ret: Vec<WrittenWant<'a>> = vec![];
        for agent in agent_names {
            let mut by_text: BTreeMap<&'a str, Vec<&'a Pattern>> = BTreeMap::new();
            for variant in &working[agent] {
                for want in variant.wants() {
                    let pattern = want.get_name_pattern();
                    by_text
                        .entry(pattern.source().as_str())
                        .or_default()
                        .push(pattern);
                }
            }
            ret.extend(by_text.into_iter().map(|(want, written)| WrittenWant {
                agent,
                want,
                written,
            }));
        }
        ret
    }

    /// Every want of every working agent, each resolved once: one entry per
    /// agent and distinct want text, by agent name, then by want text.
    ///
    /// Built on first asking and kept in the tracker's memo, so a second
    /// call hands out the same list and resolves nothing; a change to the
    /// working agents (`rebuild`) drops it with the rest of the memo.
    pub fn wants(&self) -> Arc<[ResolvedWant]> {
        let tracker = self.tracker;
        tracker.with_state(|state| {
            if let Some(known) = &state.memo.wants {
                return known.clone();
            }
            let built = tracker.resolve_every_want(state);
            state.memo.wants = Some(built.clone());
            built
        })
    }
}

impl crate::Tracker {
    /// [`Resolved::wants`], built on `state`. Calls the descent only, never
    /// an entry point: it runs under the lock.
    fn resolve_every_want(&self, state: &mut DescentState) -> Arc<[ResolvedWant]> {
        self.resolved()
            .written_wants()
            .into_iter()
            .map(|w| ResolvedWant {
                agent: w.agent.to_string(),
                want: w.want.to_string(),
                resolution: self.resolve_goal(w.want, state).0,
                written: w.written.into_iter().cloned().collect(),
            })
            .collect()
    }
}

impl ResolvedWant {
    /// The working agent that wants it.
    pub fn agent(&self) -> &str {
        &self.agent
    }

    /// The want's text.
    pub fn want(&self) -> &str {
        &self.want
    }

    /// The want resolved, exactly as [`crate::Tracker::resolve`] gives it:
    /// nothing in it depends on how the want was written.
    pub fn resolution(&self) -> &Resolution {
        &self.resolution
    }

    /// The want as its agent wrote it: [`ResolvedWant::resolution`] with
    /// what the agent's `{{!self}}` or Instance binding filled in, as
    /// [`crate::Tracker::resolve_want`] gives it. Made on asking, never
    /// stored.
    pub fn as_written(&self) -> Resolution {
        match self.written.iter().find(|p| p.has_bound()) {
            Some(pattern) => as_reached_by(self.resolution.clone(), pattern),
            None => self.resolution.clone(),
        }
    }

    /// Every way the agent wrote the want, in declaration order (variant by
    /// variant, the same text written twice given twice), each with the
    /// resolution as that writing reaches it. Made on asking, never stored.
    pub fn each_as_written(&self) -> impl Iterator<Item = (&Pattern, Resolution)> + '_ {
        self.written
            .iter()
            .map(|pattern| (pattern, as_reached_by(self.resolution.clone(), pattern)))
    }
}
