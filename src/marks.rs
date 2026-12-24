//! Where substituted values sit in the behavior names a contract resolves to,
//! so a view can draw them wrapped in `<>`: `<A1> reads R1`.
//!
//! This is the one place the "Mark: Bound values" display option reads from.
//! The graph, trail and inventory rows keep plain names — a name is a
//! behavior's identity, and the key every lookup and selection uses — and a
//! view that is asked to mark looks the label up here by the same plain name.
//! Nothing a [`Marks`] returns is ever a behavior name.
//!
//! A value counts as substituted when it took the place of a variable:
//!
//! - `{{!self}}`, replaced by the declaring agent's name;
//! - an Instance `bindings:` value;
//! - what a parameterized promise name took from the goal it keeps
//!   (`{{agent}} reads R1` keeping `A1 reads R1`), and the same value where
//!   it went on into the promise's conditions;
//! - the value a declared (`forSome`) variable took, where conditions use it;
//! - the part of a promised behavior a gathered row's variables matched.
//!
//! The same text can be reached with different parts substituted — one agent
//! writes `{{!self}} is up`, another spells the name out — so marks are kept
//! by who is looking: the agent that needs the behavior, and the agent that
//! promises it. A line between the two shows both.
//!
//! One agent can also reach the same text two ways itself: one promise names
//! a condition outright, another finds it through a declared variable. So
//! there are two grains. The Overview's lines and nodes stand for an agent
//! and a name, and read the coarse one ([`Marks::need`], [`Marks::promise`], [`Marks::edge`]).
//! A listing whose row is one want, one promise or one condition of one
//! promise reads the fine one ([`Marks::want`], [`Marks::made`],
//! [`Marks::condition`]), so a row shows only what its own declaration
//! substituted. A trail reads neither: it carries its own spans
//! ([`crate::trace::Trail::labels`]).

use crate::components::{mark_spans, merge_spans, Behavior, Pattern};
use crate::resolve::{is_too_long, Resolution, Spans};
use crate::Tracker;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// The substituted parts of every behavior name in a tracker, by who needs
/// it and who promises it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Marks {
    /// (agent, name) — the name as that agent needs it: its want, or a
    /// condition on one of its promises as resolution reached it. For a
    /// gathered row this holds both the pattern and each behavior it matched.
    need: BTreeMap<(String, String), Spans>,
    /// (agent, name) — the name as that agent promises it.
    offer: BTreeMap<(String, String), Spans>,
    /// `need` over every agent.
    needed: BTreeMap<String, Spans>,
    /// `offer` over every agent.
    offered: BTreeMap<String, Spans>,
    /// (agent, want) — a want as that agent wrote it, and nothing its
    /// promises' conditions say about the same text.
    want: BTreeMap<(String, String), Spans>,
    /// (agent, promise kept, condition) — a condition of one promise, under
    /// the behavior that promise keeps: as written, with a goal's values
    /// filled in, as resolution reached it, and each behavior an open
    /// condition matched.
    condition: BTreeMap<(String, String, String), Spans>,
    /// (agent, promise as written, behavior kept) — what one promise names
    /// through a variable in a behavior it keeps. As written and kept are
    /// the same text for the declaration itself.
    made: BTreeMap<(String, String, String), Spans>,
    agents: BTreeSet<String>,
}

/// Who holds the need [`Marks::walk`] is recording.
#[derive(Clone, Copy)]
enum Holder<'a> {
    /// A want of `agent`.
    Want { agent: &'a str },
    /// A condition on the promise by which `agent` keeps `promise`.
    Condition { agent: &'a str, promise: &'a str },
}

impl<'a> Holder<'a> {
    fn agent(&self) -> &'a str {
        match self {
            Holder::Want { agent } | Holder::Condition { agent, .. } => agent,
        }
    }
}

/// What [`Marks::walk`] has already been through.
#[derive(Default)]
struct Walked {
    /// By goal, the promises (agent, declaration) whose offers for it have
    /// had the promise's name and conditions recorded.
    promises: HashMap<String, Vec<(String, Behavior)>>,
    /// A goal, with the offers that answered it: what hangs under those has
    /// been recorded.
    answers: HashSet<(String, Vec<String>)>,
}

impl Marks {
    /// Read every declaration and every resolution in the tracker.
    pub fn new(tracker: &Tracker) -> Marks {
        let mut marks = Marks::default();

        // What each agent wrote: `{{!self}}` and Instance bindings, fixed
        // when the working agents were built.
        for (agent, variants) in tracker.each_working_agent() {
            marks.agents.insert(agent.to_string());
            for variant in variants {
                for promise in variant.provides() {
                    let name = promise.get_name_pattern();
                    marks.add_offer(agent, name.source(), name.bound());
                    marks.add_made(agent, name.source(), name.source(), name.bound());
                    for condition in promise.get_condition_patterns() {
                        marks.add_need(agent, condition.source(), condition.bound());
                        marks.add_condition(
                            agent,
                            name.source(),
                            condition.source(),
                            condition.bound(),
                        );
                    }
                }
                for want in variant.wants() {
                    let name = want.get_name_pattern();
                    marks.add_need(agent, name.source(), name.bound());
                    marks.add_want(agent, name.source(), name.bound());
                }
            }
        }

        // What resolution filled in on the way down from every want, and
        // from every behavior that is named outright.
        // Each want as every one of its agent's variants wrote it, by agent,
        // then by want, then in declaration order.
        let mut walked = Walked::default();
        for want in tracker.resolved().wants().iter() {
            for (written, resolved) in want.each_as_written() {
                if !written.is_ground() {
                    continue;
                }
                marks.walk(
                    Some(Holder::Want {
                        agent: want.agent(),
                    }),
                    &resolved,
                    &mut walked,
                );
            }
        }
        let mut behaviors: Vec<String> = tracker.get_working_behaviors().into_iter().collect();
        behaviors.sort();
        for behavior in behaviors {
            if !Pattern::parse_lossy(&behavior).is_ground() {
                continue;
            }
            let resolved = tracker.resolved().goal(&behavior);
            marks.walk(None, &resolved, &mut walked);
        }
        marks
    }

    fn add_need(&mut self, agent: &str, name: &str, spans: &[(usize, usize)]) {
        if spans.is_empty() {
            return;
        }
        let held = self
            .need
            .entry((agent.to_string(), name.to_string()))
            .or_default();
        *held = merge_spans(held, spans);
        let held = self.needed.entry(name.to_string()).or_default();
        *held = merge_spans(held, spans);
    }

    fn add_offer(&mut self, agent: &str, name: &str, spans: &[(usize, usize)]) {
        if spans.is_empty() {
            return;
        }
        let held = self
            .offer
            .entry((agent.to_string(), name.to_string()))
            .or_default();
        *held = merge_spans(held, spans);
        let held = self.offered.entry(name.to_string()).or_default();
        *held = merge_spans(held, spans);
    }

    fn add_want(&mut self, agent: &str, name: &str, spans: &[(usize, usize)]) {
        if spans.is_empty() {
            return;
        }
        let held = self
            .want
            .entry((agent.to_string(), name.to_string()))
            .or_default();
        *held = merge_spans(held, spans);
    }

    fn add_condition(&mut self, agent: &str, promise: &str, name: &str, spans: &[(usize, usize)]) {
        if spans.is_empty() {
            return;
        }
        let held = self
            .condition
            .entry((agent.to_string(), promise.to_string(), name.to_string()))
            .or_default();
        *held = merge_spans(held, spans);
    }

    fn add_made(&mut self, agent: &str, written: &str, kept: &str, spans: &[(usize, usize)]) {
        if spans.is_empty() {
            return;
        }
        let held = self
            .made
            .entry((agent.to_string(), written.to_string(), kept.to_string()))
            .or_default();
        *held = merge_spans(held, spans);
    }

    /// `name`, under `holder`, with `spans` substituted.
    fn add_held(&mut self, holder: Holder, name: &str, spans: &[(usize, usize)]) {
        self.add_need(holder.agent(), name, spans);
        match holder {
            // Only the want's own text is kept by want.
            Holder::Want { agent } => self.add_want(agent, name, spans),
            Holder::Condition { agent, promise } => {
                self.add_condition(agent, promise, name, spans)
            }
        }
    }

    /// Record a resolution `holder` needs, and everything under it.
    fn walk(&mut self, holder: Option<Holder>, resolution: &Resolution, walked: &mut Walked) {
        let name = resolution.get_behavior_name();
        if let Some(holder) = holder {
            self.add_held(holder, name, resolution.get_bound());
        }
        let offers = || {
            resolution
                .get_satisfying_offers()
                .iter()
                .chain(resolution.get_unsatisfying_offers())
        };
        // The conditions of every promise that made an offer for this goal,
        // with only the goal's values filled in. Resolution reads on from
        // there — the declared variables are found next — but the inventory
        // lists a promise's conditions at this stage, so it is recorded too.
        // An offer under a gathered row is left to the walk of the behavior
        // it keeps. Each promise once per goal.
        for offer in offers() {
            if offer.get_behavior().is_some() {
                continue;
            }
            let Some(promise) = offer.promise() else {
                continue;
            };
            let agent = offer.get_agent_name();
            let seen = walked.promises.get(name).is_some_and(|seen| {
                seen.iter()
                    .any(|(a, p)| a == agent && p.is_same_declaration(promise))
            });
            if seen {
                continue;
            }
            walked
                .promises
                .entry(name.to_string())
                .or_default()
                .push((agent.to_string(), promise.clone()));
            let Some(bindings) = promise.match_goal(name) else {
                continue;
            };
            // What this one promise names through a variable in the goal.
            // A promise that names it outright has that from its
            // declaration already.
            let written = promise.get_name_pattern();
            if !written.is_ground() {
                let kept = written.substitute(&bindings);
                self.add_made(agent, written.source(), name, kept.bound());
            }
            for condition in promise.get_condition_patterns() {
                // One too long to read is not built, here either.
                if is_too_long(condition, &bindings) {
                    continue;
                }
                let condition = condition.substitute(&bindings);
                self.add_need(agent, condition.source(), condition.bound());
                self.add_condition(agent, name, condition.source(), condition.bound());
            }
        }
        let mut kept_names: Vec<String> = vec![];
        for offer in offers() {
            let kept = resolution.kept_by(offer);
            self.add_offer(offer.get_agent_name(), kept, offer.get_bound());
            match (holder, offer.get_behavior()) {
                (Some(Holder::Want { agent }), Some(kept)) => {
                    self.add_need(agent, kept, offer.get_matched());
                }
                (Some(holder @ Holder::Condition { .. }), Some(kept)) => {
                    self.add_held(holder, kept, offer.get_matched());
                }
                _ => {}
            }
            kept_names.push(format!("{}\u{0}{}", offer.get_agent_name(), kept));
        }
        // What hangs under the offers depends only on the goal and on which
        // matches were kept, not on who asked: once is enough.
        if !walked.answers.insert((name.to_string(), kept_names)) {
            return;
        }
        for offer in offers() {
            // Its conditions are conditions of the promise keeping what the
            // offer keeps.
            let holder = Holder::Condition {
                agent: offer.get_agent_name(),
                promise: resolution.kept_by(offer),
            };
            for condition in offer.get_resolved_conditions() {
                self.walk(Some(holder), condition, walked);
            }
        }
    }

    fn spans<'a>(
        map: &'a BTreeMap<(String, String), Spans>,
        agent: &str,
        name: &str,
    ) -> &'a [(usize, usize)] {
        map.get(&(agent.to_string(), name.to_string()))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    fn all<'a>(map: &'a BTreeMap<String, Spans>, name: &str) -> &'a [(usize, usize)] {
        map.get(name).map(Vec::as_slice).unwrap_or(&[])
    }

    fn spans3<'a>(
        map: &'a BTreeMap<(String, String, String), Spans>,
        agent: &str,
        of: &str,
        name: &str,
    ) -> &'a [(usize, usize)] {
        map.get(&(agent.to_string(), of.to_string(), name.to_string()))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Nothing in the tracker was substituted.
    pub fn is_empty(&self) -> bool {
        self.need.is_empty()
            && self.offer.is_empty()
            && self.want.is_empty()
            && self.condition.is_empty()
            && self.made.is_empty()
    }

    /// `name` as `agent` wants it: what the agent's own `{{!self}}` or
    /// Instance binding filled in. Nothing from a condition of the agent's
    /// that reaches the same text. The plain name when the agent wrote the
    /// want out, or does not want it.
    pub fn want(&self, agent: &str, name: &str) -> String {
        mark_spans(name, Self::spans(&self.want, agent, name))
    }

    /// [`Marks::want`] for a row standing for several agents: what any of
    /// those substituted.
    pub fn want_by<S: AsRef<str>>(&self, agents: &[S], name: &str) -> String {
        let spans = agents.iter().fold(vec![], |acc, agent| {
            merge_spans(&acc, Self::spans(&self.want, agent.as_ref(), name))
        });
        mark_spans(name, &spans)
    }

    /// `name` as a condition of the promise by which `agent` keeps
    /// `promise`: as the condition is written, with the values of the goal
    /// `promise` filled in, as resolution reached it with a sibling's value,
    /// or a behavior the condition's declared variables matched. `promise` is the
    /// behavior kept — for a parameterized promise listed on its own, the
    /// pattern as written.
    ///
    /// Another promise of the same agent with a condition of the same text
    /// adds nothing. Two promises of one agent that keep the same behavior
    /// and carry a condition of the same text are not told apart.
    pub fn condition(&self, agent: &str, promise: &str, name: &str) -> String {
        mark_spans(name, Self::spans3(&self.condition, agent, promise, name))
    }

    /// [`Marks::condition`] for a row standing for several agents.
    pub fn condition_by<S: AsRef<str>>(&self, agents: &[S], promise: &str, name: &str) -> String {
        let spans = agents.iter().fold(vec![], |acc, agent| {
            merge_spans(
                &acc,
                Self::spans3(&self.condition, agent.as_ref(), promise, name),
            )
        });
        mark_spans(name, &spans)
    }

    /// `kept` as the promise `agent` wrote as `written` names it: what that
    /// one promise substituted. For the promise as it stands in the
    /// contract, pattern or not, `written` and `kept` are the same text.
    /// Another promise of the same agent keeping the same behavior adds
    /// nothing: an outright `x is up` stays plain beside `{{who}} is up`.
    pub fn made(&self, agent: &str, written: &str, kept: &str) -> String {
        mark_spans(kept, Self::spans3(&self.made, agent, written, kept))
    }

    /// [`Marks::made`] for a row standing for several agents.
    pub fn made_by<S: AsRef<str>>(&self, agents: &[S], written: &str, kept: &str) -> String {
        let spans = agents.iter().fold(vec![], |acc, agent| {
            merge_spans(
                &acc,
                Self::spans3(&self.made, agent.as_ref(), written, kept),
            )
        });
        mark_spans(kept, &spans)
    }

    /// `name` as `agent` needs it: its want, or a condition on any of its
    /// promises. The plain name when the agent substituted nothing.
    ///
    /// By agent and name only, for a line or node that stands for both. A
    /// row for one want or one promise's condition reads [`Marks::want`] or
    /// [`Marks::condition`].
    pub fn need(&self, agent: &str, name: &str) -> String {
        mark_spans(name, Self::spans(&self.need, agent, name))
    }

    /// [`Marks::need`] for a row standing for several agents: what any of
    /// them substituted.
    pub fn need_by<S: AsRef<str>>(&self, agents: &[S], name: &str) -> String {
        let spans = agents.iter().fold(vec![], |acc, agent| {
            merge_spans(&acc, Self::spans(&self.need, agent.as_ref(), name))
        });
        mark_spans(name, &spans)
    }

    /// `name` as `agent` promises it: a concrete behavior, or a
    /// parameterized promise as written. Every promise of the agent that
    /// keeps the name counts; [`Marks::made`] reads one of them.
    pub fn promise(&self, agent: &str, name: &str) -> String {
        mark_spans(name, Self::spans(&self.offer, agent, name))
    }

    /// [`Marks::promise`] for a row standing for several agents.
    pub fn promise_by<S: AsRef<str>>(&self, agents: &[S], name: &str) -> String {
        let spans = agents.iter().fold(vec![], |acc, agent| {
            merge_spans(&acc, Self::spans(&self.offer, agent.as_ref(), name))
        });
        mark_spans(name, &spans)
    }

    /// `name` on the line from `consumer` to `provider`: what either end
    /// substituted. An end that is not an agent of the tracker — a scratch
    /// group, a missing behavior's ghost — stands for every agent.
    pub fn edge(&self, consumer: &str, provider: &str, name: &str) -> String {
        let need = if self.agents.contains(consumer) {
            Self::spans(&self.need, consumer, name)
        } else {
            Self::all(&self.needed, name)
        };
        let offer = if self.agents.contains(provider) {
            Self::spans(&self.offer, provider, name)
        } else {
            Self::all(&self.offered, name)
        };
        mark_spans(name, &merge_spans(need, offer))
    }

    /// `name` as anyone needs it, for a behavior nobody promises.
    pub fn needed(&self, name: &str) -> String {
        mark_spans(name, Self::all(&self.needed, name))
    }

    /// `name` with everything any agent substituted, for a listing that
    /// belongs to no one agent.
    pub fn any(&self, name: &str) -> String {
        mark_spans(
            name,
            &merge_spans(
                Self::all(&self.needed, name),
                Self::all(&self.offered, name),
            ),
        )
    }
}

/// A tracker from contract YAML, for tests here and in the renderers.
#[cfg(test)]
pub(crate) fn tracker(yaml: &str) -> Tracker {
    let mut t = Tracker::new();
    for item in crate::contract::items(yaml) {
        t.add_item(item);
    }
    t
}

/// The IAM chain: a goal binds a parameterized promise, which declares
/// `approle` for its two conditions to find together; one step down,
/// `application` is declared for one condition alone.
#[cfg(test)]
pub(crate) const IAM: &str = r#"
kind: Agent
name: AWSSM
provides:
- name: Read Secret Contents {{secret_name}} by {{application}}
  forSome: [approle]
  conditions:
    - "{{application}} has IAM role {{approle}}"
    - "IAM access granted for reading Secret {{secret_name}} to {{approle}}"
---
kind: Agent
name: infrateam
provides:
- name: "IAM access granted for reading Secret {{secret_name}} to {{approle}}"
  forSome: [application]
  conditions:
  - "Design approval access to Secret {{secret_name}} for {{application}}"
---
kind: Agent
name: manager
provides:
- name: "Design approval access to Secret appsecret for appname"
---
kind: Agent
name: appname
wants:
- name: "Read Secret Contents appsecret by {{!self}}"
provides:
- name: "{{!self}} has IAM role approle"
"#;

#[cfg(test)]
mod tests {
    use super::*;

    const WANT: &str = "Read Secret Contents appsecret by appname";
    const ROLE: &str = "appname has IAM role approle";
    const OPEN_ROLE: &str = "appname has IAM role {{approle}}";
    const GRANT: &str = "IAM access granted for reading Secret appsecret to approle";
    const APPROVAL: &str = "Design approval access to Secret appsecret for appname";
    const OPEN_APPROVAL: &str = "Design approval access to Secret appsecret for {{application}}";

    #[test]
    fn a_want_is_marked_as_its_agent_wrote_it() {
        let m = Marks::new(&tracker(IAM));
        assert_eq!(
            m.need("appname", WANT),
            "Read Secret Contents appsecret by <appname>"
        );
        // Nobody else wants it.
        assert_eq!(m.need("manager", WANT), WANT);
    }

    #[test]
    fn a_parameterized_promise_marks_what_the_goal_bound() {
        let m = Marks::new(&tracker(IAM));
        assert_eq!(
            m.promise("AWSSM", WANT),
            "Read Secret Contents <appsecret> by <appname>"
        );
        assert_eq!(
            m.edge("appname", "AWSSM", WANT),
            "Read Secret Contents <appsecret> by <appname>"
        );
    }

    #[test]
    fn a_goal_bound_condition_is_marked() {
        let m = Marks::new(&tracker(IAM));
        // The value came down from the goal ...
        assert_eq!(
            m.need("AWSSM", OPEN_ROLE),
            "<appname> has IAM role {{approle}}"
        );
        // ... and sideways from the value found for the declared `approle`.
        assert_eq!(
            m.need("AWSSM", GRANT),
            "IAM access granted for reading Secret <appsecret> to <approle>"
        );
        assert_eq!(
            m.need("infrateam", OPEN_APPROVAL),
            "Design approval access to Secret <appsecret> for {{application}}"
        );
    }

    #[test]
    fn a_condition_waiting_on_a_sibling_is_marked_with_what_the_goal_bound() {
        let m = Marks::new(&tracker(IAM));
        // As the inventory lists AWSSM's promise for this goal: the goal's
        // values in, the sibling's not yet.
        assert_eq!(
            m.need(
                "AWSSM",
                "IAM access granted for reading Secret appsecret to {{approle}}"
            ),
            "IAM access granted for reading Secret <appsecret> to {{approle}}"
        );
    }

    #[test]
    fn what_an_open_variable_matched_is_marked_on_the_behavior_kept() {
        let m = Marks::new(&tracker(IAM));
        // As AWSSM needs it: the goal's own value, and the open match.
        assert_eq!(m.need("AWSSM", ROLE), "<appname> has IAM role <approle>");
        // As appname promises it: only its own name.
        assert_eq!(m.promise("appname", ROLE), "<appname> has IAM role approle");
        assert_eq!(
            m.edge("AWSSM", "appname", ROLE),
            "<appname> has IAM role <approle>"
        );
        // manager wrote its promise out in full; infrateam's condition is
        // what filled it in.
        assert_eq!(m.promise("manager", APPROVAL), APPROVAL);
        assert_eq!(
            m.edge("infrateam", "manager", APPROVAL),
            "Design approval access to Secret <appsecret> for <appname>"
        );
    }

    #[test]
    fn an_end_that_is_no_agent_stands_for_everyone() {
        let m = Marks::new(&tracker(IAM));
        assert_eq!(
            m.edge("group:mine", "appname", ROLE),
            "<appname> has IAM role <approle>"
        );
        assert_eq!(
            m.edge("AWSSM", "group:mine", ROLE),
            "<appname> has IAM role <approle>"
        );
        assert_eq!(m.any(ROLE), "<appname> has IAM role <approle>");
        assert_eq!(m.needed(OPEN_ROLE), "<appname> has IAM role {{approle}}");
    }

    #[test]
    fn rows_for_several_agents_show_what_any_of_them_substituted() {
        let m = Marks::new(&tracker(
            r#"
kind: Agent
name: a1
wants:
- name: "{{!self}} is up"
- name: a2 is up
---
kind: Agent
name: a2
wants:
- name: a1 is up
provides:
- name: "{{!self}} is up"
"#,
        ));
        assert_eq!(m.need("a1", "a1 is up"), "<a1> is up");
        assert_eq!(m.need("a2", "a1 is up"), "a1 is up");
        assert_eq!(m.need_by(&["a1", "a2"], "a1 is up"), "<a1> is up");
        assert_eq!(m.promise_by(&["a1", "a2"], "a2 is up"), "<a2> is up");
        assert_eq!(m.need_by::<&str>(&[], "a1 is up"), "a1 is up");
    }

    /// x keeps p1 on a condition written out, and p2 on one holding a
    /// declared variable that matches the same behavior.
    const TWO_WAYS: &str = r#"
kind: Agent
name: x
provides:
- name: p1
  conditions: ["é1 is up"]
- name: p2
  forSome: [w]
  conditions: ["{{w}} is up"]
---
kind: Agent
name: "é1"
provides:
- name: "é1 is up"
"#;

    #[test]
    fn a_condition_written_out_is_not_marked_by_a_sibling_promise_that_matched_it() {
        let m = Marks::new(&tracker(TWO_WAYS));
        // p1 names it outright; only p2 found it through a variable.
        assert_eq!(m.condition("x", "p1", "\u{e9}1 is up"), "\u{e9}1 is up");
        assert_eq!(m.condition("x", "p2", "\u{e9}1 is up"), "<\u{e9}1> is up");
        assert_eq!(m.condition("x", "p2", "{{w}} is up"), "{{w}} is up");
        assert_eq!(
            m.condition_by(&["x", "\u{e9}1"], "p1", "\u{e9}1 is up"),
            "\u{e9}1 is up"
        );
        assert_eq!(
            m.condition_by(&["\u{e9}1", "x"], "p2", "\u{e9}1 is up"),
            "<\u{e9}1> is up"
        );
        // By agent and name alone the two cannot be told apart: the
        // Overview's one line from x for this behavior shows both.
        assert_eq!(m.need("x", "\u{e9}1 is up"), "<\u{e9}1> is up");
        // x wants nothing.
        assert_eq!(m.want("x", "\u{e9}1 is up"), "\u{e9}1 is up");
    }

    #[test]
    fn a_want_is_not_marked_by_a_condition_of_the_same_text() {
        let m = Marks::new(&tracker(
            r#"
kind: Agent
name: a1
wants:
- name: a2 is up
- name: "{{!self}} is fed"
provides:
- name: p
  forSome: [who]
  conditions: ["{{who}} is up"]
---
kind: Agent
name: a2
wants:
- name: "{{!self}} is up"
provides:
- name: a2 is up
"#,
        ));
        // a1 wrote the want out; its promise's declared `who` found the same text.
        assert_eq!(m.want("a1", "a2 is up"), "a2 is up");
        assert_eq!(m.condition("a1", "p", "a2 is up"), "<a2> is up");
        assert_eq!(m.need("a1", "a2 is up"), "<a2> is up");
        assert_eq!(m.want("a2", "a2 is up"), "<a2> is up");
        assert_eq!(m.want("a1", "a1 is fed"), "<a1> is fed");
        // A row for both wanters shows what either wrote.
        assert_eq!(m.want_by(&["a1", "a2"], "a2 is up"), "<a2> is up");
        assert_eq!(m.want_by(&["a1"], "a2 is up"), "a2 is up");
        assert_eq!(m.want_by::<&str>(&[], "a2 is up"), "a2 is up");
    }

    #[test]
    fn a_promise_written_out_is_not_marked_by_a_pattern_keeping_the_same_behavior() {
        let m = Marks::new(&tracker(
            r#"
kind: Agent
name: s
provides:
- name: x is up
- name: "{{who}} is up"
  conditions: ["{{who}} is fed"]
---
kind: Agent
name: t
provides:
- name: "{{!self}} is up"
---
kind: Agent
name: w
wants:
- name: x is up
"#,
        ));
        assert_eq!(m.made("s", "x is up", "x is up"), "x is up");
        assert_eq!(m.made("s", "{{who}} is up", "x is up"), "<x> is up");
        assert_eq!(m.made("s", "{{who}} is up", "{{who}} is up"), "{{who}} is up");
        // The condition under the behavior the pattern keeps, and as written.
        assert_eq!(m.condition("s", "x is up", "x is fed"), "<x> is fed");
        assert_eq!(
            m.condition("s", "{{who}} is up", "{{who}} is fed"),
            "{{who}} is fed"
        );
        // A promise naming its own agent is marked from its declaration.
        assert_eq!(m.made("t", "t is up", "t is up"), "<t> is up");
        assert_eq!(m.made_by(&["s", "t"], "t is up", "t is up"), "<t> is up");
        assert_eq!(m.made_by(&["s", "t"], "x is up", "x is up"), "x is up");
        // By agent and name alone, s's two promises are one.
        assert_eq!(m.promise("s", "x is up"), "<x> is up");
    }

    #[test]
    fn the_finer_marks_cover_the_iam_chain() {
        let m = Marks::new(&tracker(IAM));
        assert_eq!(
            m.want("appname", WANT),
            "Read Secret Contents appsecret by <appname>"
        );
        assert_eq!(m.want("AWSSM", WANT), WANT);
        let pattern = "Read Secret Contents {{secret_name}} by {{application}}";
        assert_eq!(
            m.made("AWSSM", pattern, WANT),
            "Read Secret Contents <appsecret> by <appname>"
        );
        assert_eq!(m.made("AWSSM", pattern, pattern), pattern);
        assert_eq!(m.made("appname", ROLE, ROLE), "<appname> has IAM role approle");
        // AWSSM's conditions, under the behavior its promise keeps: with the
        // goal's values, with the sibling's too, and the behavior matched.
        assert_eq!(
            m.condition("AWSSM", WANT, OPEN_ROLE),
            "<appname> has IAM role {{approle}}"
        );
        assert_eq!(
            m.condition(
                "AWSSM",
                WANT,
                "IAM access granted for reading Secret appsecret to {{approle}}"
            ),
            "IAM access granted for reading Secret <appsecret> to {{approle}}"
        );
        assert_eq!(
            m.condition("AWSSM", WANT, GRANT),
            "IAM access granted for reading Secret <appsecret> to <approle>"
        );
        assert_eq!(
            m.condition("AWSSM", WANT, ROLE),
            "<appname> has IAM role <approle>"
        );
        assert_eq!(
            m.condition("infrateam", GRANT, APPROVAL),
            "Design approval access to Secret <appsecret> for <appname>"
        );
        // Under another promise the same text says nothing.
        assert_eq!(m.condition("AWSSM", GRANT, ROLE), ROLE);
        assert_eq!(m.condition("infrateam", WANT, APPROVAL), APPROVAL);
    }

    #[test]
    fn a_contract_with_no_variables_has_no_marks() {
        let m = Marks::new(&tracker(
            r#"
kind: Agent
name: a1
wants:
- name: b1
---
kind: Agent
name: a2
provides:
- name: b1
  conditions: [b2]
"#,
        ));
        assert!(m.is_empty());
        assert_eq!(m.edge("a1", "a2", "b1"), "b1");
        assert_eq!(m.any("b2"), "b2");
    }

    #[test]
    fn an_unprovided_parameterized_promise_keeps_its_declared_marks() {
        let m = Marks::new(&tracker(
            r#"
kind: Agent
name: S1
provides:
- name: "{{agent}} reads R1"
  conditions:
    - "{{!self}} configured for {{agent}}"
"#,
        ));
        assert_eq!(m.promise("S1", "{{agent}} reads R1"), "{{agent}} reads R1");
        assert_eq!(
            m.need("S1", "S1 configured for {{agent}}"),
            "<S1> configured for {{agent}}"
        );
    }

    #[test]
    fn a_gathered_rows_offers_are_marked_under_the_behavior_each_keeps() {
        let m = Marks::new(&tracker(
            r#"
kind: Agent
name: x
provides:
- name: p
  forSome: [w]
  conditions: ["{{w}} is up"]
---
kind: Agent
name: e1
provides:
- name: "{{!self}} is up"
---
kind: Agent
name: s
provides:
- name: "{{who}} is up"
  conditions: ["{{who}} is fed"]
"#,
        ));
        // Under `e1 is up`: as e1 promises it, as x's row matched it, and
        // on the line between them.
        assert_eq!(m.promise("e1", "e1 is up"), "<e1> is up");
        assert_eq!(m.condition("x", "p", "e1 is up"), "<e1> is up");
        assert_eq!(m.need("x", "e1 is up"), "<e1> is up");
        assert_eq!(m.edge("x", "e1", "e1 is up"), "<e1> is up");
        // Nothing under the row's own text: it is no behavior anyone keeps.
        assert_eq!(m.promise("e1", "{{w}} is up"), "{{w}} is up");
        assert_eq!(m.made("s", "{{who}} is up", "{{w}} is up"), "{{w}} is up");
        assert_eq!(m.condition("s", "{{w}} is up", "{{w}} is fed"), "{{w}} is fed");
        assert_eq!(m.need("s", "{{w}} is fed"), "{{w}} is fed");
    }

    #[test]
    fn a_goal_first_met_refused_is_marked_where_it_is_later_met_with_offers() {
        // a's want grows one `x` a step down to the depth cap, where
        // `far` is refused; b, walked after a, wants `far` itself.
        let far = format!("s{}", "x".repeat(64));
        let t = tracker(&format!(
            r#"
kind: Agent
name: a
wants:
- name: s
---
kind: Agent
name: b
wants:
- name: {far}
---
kind: Agent
name: grower
provides:
- name: "{{{{x}}}}"
  conditions: ["{{{{x}}}}x"]
"#
        ));
        // The walk meets `far` first under a's want, with no offers.
        let mut r = t.resolved().want("a", "s");
        while r.get_behavior_name() != far {
            let next = r.get_unsatisfying_offers()[0].get_resolved_conditions()[0].clone();
            r = next;
        }
        assert!(r.get_satisfying_offers().is_empty());
        assert!(r.get_unsatisfying_offers().is_empty());
        assert!(!t.resolved().want("b", &far).get_unsatisfying_offers().is_empty());

        let m = Marks::new(&t);
        assert_eq!(m.made("grower", "{{x}}", &far), format!("<{}>", far));
        assert_eq!(
            m.condition("grower", &far, &format!("{}x", far)),
            format!("<{}>x", far)
        );
    }

    #[test]
    fn a_condition_too_long_to_read_is_left_out() {
        let value = "x".repeat(3000);
        let go = format!("go {}", value);
        let t = tracker(&format!(
            r#"
kind: Agent
name: a
provides:
- name: "go {{{{w}}}}"
  conditions: ["{{{{w}}}}-{{{{w}}}}", "{{{{w}}}} is up"]
wants:
- name: {go}
"#
        ));
        let m = Marks::new(&t);
        let long = format!("{}-{}", value, value);
        assert_eq!(m.condition("a", &go, &long), long);
        assert_eq!(
            m.condition("a", &go, &format!("{} is up", value)),
            format!("<{}> is up", value)
        );
        assert!(m.need.keys().all(|(_, name)| name.len() < 4096));
    }
}
