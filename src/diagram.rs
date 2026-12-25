//! Sequence diagram generation for Mermaid visualization.
//!
//! Generates Mermaid sequence diagram DSL showing promise resolution flows
//! between components and behaviors.

use crate::components::mark_spans_with;
use crate::display::{self, is_self_offer, ChainView, Name, ViewOptions};
use crate::resolve::{Offer, Resolution};

/// The sequence diagram of one resolution, as the tree of steps it is before
/// it is written out as Mermaid.
#[derive(Debug, Clone, PartialEq)]
pub struct Sequence {
    /// Who needs the behavior; None when it is shown for no one agent.
    component: Option<String>,
    /// The behavior resolved, with what whoever needs it filled in.
    behavior: Name,
    steps: Vec<Step>,
}

#[derive(Debug, Clone, PartialEq)]
enum Step {
    /// A group of offers. With a color it is drawn inside a rect, green when
    /// `held`; without one its body is spliced in where the rect would be.
    /// The arrows directly in it are the offers; what each rests on follows
    /// it, in groups of its own.
    Group { rect: Option<bool>, body: Vec<Step> },
    /// One arrow, carrying one promise or a bundle of them.
    Arrow {
        from: Option<String>,
        to: String,
        promises: Vec<Promise>,
    },
    /// Nobody provides the behavior.
    Missing { who: Option<String>, behavior: Name },
}

/// One promise on an arrow.
#[derive(Debug, Clone, PartialEq)]
struct Promise {
    behavior: Name,
    held: bool,
}

/// `name` as the diagram says it.
///
/// Mermaid reads `<` and `>` in a message as markup, so the marks are written
/// as its entity codes, which it draws as the characters themselves. Only the
/// marks are: the name's own text goes out as it always has.
fn label(name: &Name, marking: bool) -> String {
    if marking {
        mark_spans_with(&name.text, &name.spans, "#lt;", "#gt;")
    } else {
        name.text.clone()
    }
}

/// Whoever needs a behavior, as a participant.
fn participant(who: &Option<String>) -> &str {
    who.as_deref().unwrap_or("anyone")
}

const HELD: &str = "rgb(0,255,0)";
const BROKEN: &str = "rgb(255,0,0)";

impl Step {
    fn is_empty_group(&self) -> bool {
        matches!(self, Step::Group { body, .. } if body.is_empty())
    }

    /// Whether this is the arrow of a self promise. Told before bundling,
    /// while an arrow carries one promise.
    fn is_self_offer(&self) -> bool {
        matches!(self, Step::Arrow { from, to, .. } if is_self_offer(from.as_deref(), to))
    }

    /// Lines at this depth; a group's body is always indented one step,
    /// whether or not its rect is drawn.
    fn render(&self, indent: usize, marking: bool, out: &mut Vec<String>) {
        let pad = " ".repeat(indent);
        match self {
            Step::Group { rect, body } => {
                if let Some(held) = rect {
                    out.push(format!("{}rect {}", pad, if *held { HELD } else { BROKEN }));
                }
                for step in body {
                    step.render(indent + 4, marking, out);
                }
                if rect.is_some() {
                    out.push(format!("{}end", pad));
                }
            }
            Step::Arrow { from, to, promises } => {
                out.push(format!(
                    "{}{} ->> {}: {}",
                    pad,
                    participant(from),
                    to,
                    arrow_label(promises, marking)
                ));
            }
            Step::Missing { who, behavior } => {
                let who = participant(who);
                out.push(format!(
                    "{}{} -X {}: {}",
                    pad,
                    who,
                    who,
                    label(behavior, marking)
                ));
            }
        }
    }
}

/// One promise names itself; a bundle names them all, marks the broken
/// ones, and counts.
fn arrow_label(promises: &[Promise], marking: bool) -> String {
    match promises {
        [one] => label(&one.behavior, marking),
        many => format!(
            "{} \u{00d7}{}",
            many.iter()
                .map(|p| {
                    let name = label(&p.behavior, marking);
                    if p.held {
                        name
                    } else {
                        format!("{} \u{2717}", name)
                    }
                })
                .collect::<Vec<_>>()
                .join(", "),
            many.len()
        ),
    }
}

/// The steps for one offer: its arrow, then its conditions.
fn offer_steps(
    component: Option<&str>,
    resolution: &Resolution,
    offer: &Offer,
    held: bool,
) -> Vec<Step> {
    let agent_name = offer.get_agent_name();
    let mut ret = vec![Step::Arrow {
        from: component.map(str::to_string),
        to: agent_name.to_string(),
        promises: vec![Promise {
            // An offer answering a gathered row is drawn under the concrete
            // behavior it keeps.
            behavior: Name::new(
                resolution.kept_by(offer),
                offer.kept_spans(resolution.get_bound()),
            ),
            held,
        }],
    }];
    // Recursively process nested conditions
    for condition in offer.get_resolved_conditions() {
        ret.extend(resolution_steps(Some(agent_name), condition));
    }
    ret
}

/// Recursively generate the steps for a resolution: the offers that keep it
/// and those that do not, each lot in a colored rect.
fn resolution_steps(component: Option<&str>, resolution: &Resolution) -> Vec<Step> {
    let lots = [
        (resolution.get_satisfying_offers(), true),
        (resolution.get_unsatisfying_offers(), false),
    ];
    let mut ret: Vec<Step> = lots
        .into_iter()
        .filter(|(offers, _)| !offers.is_empty())
        .map(|(offers, held)| Step::Group {
            rect: Some(held),
            body: offers
                .iter()
                .flat_map(|offer| offer_steps(component, resolution, offer, held))
                .collect(),
        })
        .collect();

    // Handle case with no offers (error state - red rectangle with X).
    if ret.is_empty() {
        ret.push(Step::Group {
            rect: Some(false),
            body: vec![Step::Missing {
                who: component.map(str::to_string),
                behavior: Name::new(
                    resolution.get_behavior_name(),
                    resolution.get_bound().to_vec(),
                ),
            }],
        });
    }
    ret
}

/// Drop the arrow of every self promise. Its conditions stay where they are,
/// so whatever the hidden provider needs from other agents is still drawn.
///
/// A group whose offers were all hidden loses its rect, rather than drawing a
/// box where the hidden promise used to be. One that says nobody provides
/// the behavior never had an offer, and keeps it: that is a different
/// statement from "the only offer was hidden", and its line's matching names
/// are notation rather than a self promise.
fn fold_self(steps: &mut Vec<Step>) {
    for step in steps.iter_mut() {
        let Step::Group { rect, body } = step else {
            continue;
        };
        let mut offers = body
            .iter()
            .filter(|s| matches!(s, Step::Arrow { .. }))
            .peekable();
        if offers.peek().is_some() && offers.all(Step::is_self_offer) {
            *rect = None;
        }
        body.retain(|s| !s.is_self_offer());
        fold_self(body);
    }
    prune(steps);
}

/// Drop groups left with nothing inside, innermost first, so a rect is never
/// opened around nothing.
fn prune(steps: &mut Vec<Step>) {
    for step in steps.iter_mut() {
        if let Step::Group { body, .. } = step {
            prune(body);
        }
    }
    steps.retain(|s| !s.is_empty_group());
}

/// Every promise from one participant to another, merged into the first
/// arrow between them, each distinct behavior once.
///
/// The later arrows go, and whatever their conditions led to stays where it
/// was. A bundle with a broken promise inside never sits in a green rect
/// looking held: it gets a red rect of its own there. A promise reached more
/// than once has the marks of every time.
fn bundle(steps: &mut Vec<Step>) {
    /// A pair of participants, and every promise between them in order.
    type Pair = ((Option<String>, String), Vec<Promise>);

    fn collect(steps: &[Step], into: &mut Vec<Pair>) {
        for step in steps {
            match step {
                Step::Group { body, .. } => collect(body, into),
                Step::Arrow {
                    from, to, promises, ..
                } => {
                    let key = (from.clone(), to.clone());
                    let at = match into.iter().position(|(k, _)| *k == key) {
                        Some(at) => at,
                        None => {
                            into.push((key, vec![]));
                            into.len() - 1
                        }
                    };
                    // The tree repeats a shared condition under each step
                    // that needs it; it is still one promise, held only if
                    // every time it is reached it is.
                    let all = &mut into[at].1;
                    for promise in promises {
                        match all
                            .iter_mut()
                            .find(|p| p.behavior.text == promise.behavior.text)
                        {
                            Some(p) => {
                                p.held &= promise.held;
                                p.behavior.merge_marks(&promise.behavior);
                            }
                            None => all.push(promise.clone()),
                        }
                    }
                }
                Step::Missing { .. } => {}
            }
        }
    }

    fn rewrite(
        steps: &mut Vec<Step>,
        in_held_rect: bool,
        bundles: &[Pair],
        placed: &mut Vec<(Option<String>, String)>,
    ) {
        let old = std::mem::take(steps);
        for step in old {
            match step {
                Step::Group { rect, mut body } => {
                    let held = rect.unwrap_or(in_held_rect);
                    rewrite(&mut body, held, bundles, placed);
                    steps.push(Step::Group { rect, body });
                }
                Step::Arrow { from, to, .. } => {
                    let key = (from.clone(), to.clone());
                    if placed.contains(&key) {
                        continue;
                    }
                    let promises = bundles
                        .iter()
                        .find(|(k, _)| *k == key)
                        .map(|(_, p)| p.clone())
                        .unwrap_or_default();
                    let broken = promises.iter().any(|p| !p.held);
                    placed.push(key);
                    let arrow = Step::Arrow { from, to, promises };
                    if broken && in_held_rect {
                        steps.push(Step::Group {
                            rect: Some(false),
                            body: vec![arrow],
                        });
                    } else {
                        steps.push(arrow);
                    }
                }
                missing => steps.push(missing),
            }
        }
    }

    let mut bundles = vec![];
    collect(steps, &mut bundles);
    rewrite(steps, false, &bundles, &mut vec![]);
    prune(steps);
}

impl ChainView for Sequence {
    /// The complete Mermaid sequence diagram DSL.
    type Shown = String;

    fn walk(agent: Option<&str>, resolution: &Resolution) -> Sequence {
        Sequence {
            component: agent.map(str::to_string),
            behavior: Name::new(
                resolution.get_behavior_name(),
                resolution.get_bound().to_vec(),
            ),
            steps: resolution_steps(agent, resolution),
        }
    }

    fn without_self_promises(mut self) -> Sequence {
        fold_self(&mut self.steps);
        self
    }

    fn bundled(mut self) -> Sequence {
        bundle(&mut self.steps);
        self
    }

    fn shown(&self, marking: bool) -> String {
        // Build the final diagram with proper indentation
        let mut result = vec!["sequenceDiagram".to_string()];
        if self.steps.is_empty() {
            // Only reachable with self promises hidden: every offer came from
            // the requirer itself and none of them had conditions. A bare
            // "sequenceDiagram" renders as a blank with no explanation.
            result.push(format!(
                "    Note over {}: {} is self-provided and hidden",
                participant(&self.component),
                label(&self.behavior, marking)
            ));
        } else {
            for step in &self.steps {
                step.render(4, marking, &mut result);
            }
        }
        result.join("\n")
    }
}

/// Generate a Mermaid sequence diagram DSL string from resolution data.
///
/// # Arguments
/// * `component` - The component (agent) requesting the behavior
/// * `behavior` - The behavior being resolved
/// * `resolution` - The resolution data from the tracker
///
/// # Returns
/// A string containing the complete Mermaid sequence diagram DSL.
pub fn diagram(component: &str, behavior: &str, resolution: &Resolution) -> String {
    diagram_with(component, behavior, resolution, ViewOptions::PLAIN)
}

/// Generate a Mermaid sequence diagram DSL string, choosing what to draw.
///
/// See [`diagram`] for the default rendering, and [`display::shown`], which
/// this is for a [`Sequence`], for what the options do. `behavior` is the
/// resolution's own name.
pub fn diagram_with(
    component: &str,
    behavior: &str,
    resolution: &Resolution,
    options: ViewOptions,
) -> String {
    debug_assert_eq!(behavior, resolution.get_behavior_name());
    display::shown::<Sequence>(Some(component), resolution, options)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::{Agent, Behavior};
    use crate::Tracker;

    /// Mermaid will not render a rect that was opened around nothing.
    fn assert_no_empty_rect(dsl: &str) {
        let lines: Vec<&str> = dsl.lines().map(str::trim).collect();
        for pair in lines.windows(2) {
            assert!(
                !(pair[0].starts_with("rect ") && pair[1] == "end"),
                "empty rect in:\n{}",
                dsl
            );
        }
    }

    fn hide_self() -> ViewOptions {
        ViewOptions {
            fold_self: true,
            ..ViewOptions::PLAIN
        }
    }

    #[test]
    fn test_empty_resolution() {
        let resolution = Resolution::new("b1");
        let result = diagram("c1", "b1", &resolution);

        assert!(result.contains("sequenceDiagram"));
        assert!(result.contains("rect rgb(255,0,0)"));
        assert!(result.contains("c1 -X c1: b1"));
        assert!(result.contains("end"));
        assert_no_empty_rect(&result);
    }

    #[test]
    fn test_satisfied_resolution() {
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("a1").with_provides(vec![Behavior::build("b1")]));

        let resolution = tracker.resolved().goal("b1");
        let result = diagram("c1", "b1", &resolution);

        assert!(result.contains("sequenceDiagram"));
        assert!(result.contains("rect rgb(0,255,0)"));
        assert!(result.contains("c1 ->> a1: b1"));
        assert!(result.contains("end"));
        // Should not contain red rectangle or X
        assert!(!result.contains("rgb(255,0,0)"));
        assert!(!result.contains("-X"));
        assert_no_empty_rect(&result);
    }

    #[test]
    fn test_unsatisfied_resolution() {
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("a1").with_provides(vec![
            Behavior::build("b1").with_conditions(vec!["b2".to_string()]),
        ]));

        let resolution = tracker.resolved().goal("b1");
        let result = diagram("c1", "b1", &resolution);

        assert!(result.contains("sequenceDiagram"));
        // Should have red rectangle for unsatisfied
        assert!(result.contains("rect rgb(255,0,0)"));
        assert!(result.contains("c1 ->> a1: b1"));
        // Nested unmet condition should show as error
        assert!(result.contains("a1 -X a1: b2"));
        assert_no_empty_rect(&result);
    }

    #[test]
    fn test_mixed_resolution() {
        let mut tracker = Tracker::new();
        // a1 provides b1 unconditionally
        tracker.add_agent(Agent::build("a1").with_provides(vec![Behavior::build("b1")]));
        // a2 provides b1 with condition b2 (unsatisfied)
        tracker.add_agent(Agent::build("a2").with_provides(vec![
            Behavior::build("b1").with_conditions(vec!["b2".to_string()]),
        ]));

        let resolution = tracker.resolved().goal("b1");
        let result = diagram("c1", "b1", &resolution);

        // Should have both green and red sections
        assert!(result.contains("rect rgb(0,255,0)"));
        assert!(result.contains("rect rgb(255,0,0)"));
        assert!(result.contains("c1 ->> a1: b1")); // satisfied
        assert!(result.contains("c1 ->> a2: b1")); // unsatisfied path
        assert_no_empty_rect(&result);
    }

    #[test]
    fn test_nested_satisfied_conditions() {
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("a1").with_provides(vec![
            Behavior::build("b1").with_conditions(vec!["b2".to_string()]),
        ]));
        tracker.add_agent(Agent::build("a2").with_provides(vec![Behavior::build("b2")]));

        let resolution = tracker.resolved().goal("b1");
        let result = diagram("c1", "b1", &resolution);

        // All satisfied, should only have green
        assert!(result.contains("rect rgb(0,255,0)"));
        assert!(result.contains("c1 ->> a1: b1"));
        assert!(result.contains("a1 ->> a2: b2")); // nested condition
        assert_no_empty_rect(&result);
    }

    #[test]
    fn test_default_options_match_the_plain_diagram() {
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("a1").with_provides(vec![
            Behavior::build("b1").with_conditions(vec!["b2".to_string()]),
        ]));
        tracker.add_agent(Agent::build("a2").with_provides(vec![Behavior::build("b2")]));

        let resolution = tracker.resolved().goal("b1");

        // Exact output, so the restructuring cannot drift from what shipped.
        assert_eq!(
            diagram("c1", "b1", &resolution),
            concat!(
                "sequenceDiagram\n",
                "    rect rgb(0,255,0)\n",
                "        c1 ->> a1: b1\n",
                "        rect rgb(0,255,0)\n",
                "            a1 ->> a2: b2\n",
                "        end\n",
                "    end",
            )
        );
        assert_eq!(
            diagram("c1", "b1", &resolution),
            diagram_with("c1", "b1", &resolution, ViewOptions::PLAIN)
        );
    }

    #[test]
    fn test_hide_self_drops_the_arrow_and_keeps_conditions() {
        let mut tracker = Tracker::new();
        // a1 provides b1 for itself, but only if a2 provides b2.
        tracker.add_agent(Agent::build("a1").with_provides(vec![
            Behavior::build("b1").with_conditions(vec!["b2".to_string()]),
        ]));
        tracker.add_agent(Agent::build("a2").with_provides(vec![Behavior::build("b2")]));

        let resolution = tracker.resolved().goal("b1");
        let result = diagram_with("a1", "b1", &resolution, hide_self());

        assert!(!result.contains("a1 ->> a1: b1"), "{}", result);
        assert!(result.contains("a1 ->> a2: b2"), "{}", result);
        assert_no_empty_rect(&result);
    }

    #[test]
    fn test_hide_self_with_no_conditions_leaves_a_note() {
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("a1").with_provides(vec![Behavior::build("b1")]));

        let resolution = tracker.resolved().goal("b1");
        let result = diagram_with("a1", "b1", &resolution, hide_self());

        assert_eq!(
            result,
            "sequenceDiagram\n    Note over a1: b1 is self-provided and hidden"
        );
        assert!(!result.contains("rect"));
        assert!(!result.contains("->>"));
    }

    #[test]
    fn test_hide_self_keeps_the_unresolvable_marker() {
        // The -X line names the same participant twice, but it means "nobody
        // provides this", not "an agent provides it to itself".
        let resolution = Resolution::new("b1");
        let result = diagram_with("c1", "b1", &resolution, hide_self());

        assert!(result.contains("rect rgb(255,0,0)"), "{}", result);
        assert!(result.contains("c1 -X c1: b1"), "{}", result);
        assert_no_empty_rect(&result);
    }

    #[test]
    fn test_hide_self_keeps_other_providers() {
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("a1").with_provides(vec![Behavior::build("b1")]));
        tracker.add_agent(Agent::build("a2").with_provides(vec![Behavior::build("b1")]));

        let resolution = tracker.resolved().goal("b1");
        let result = diagram_with("a1", "b1", &resolution, hide_self());

        assert!(!result.contains("a1 ->> a1: b1"), "{}", result);
        assert!(result.contains("a1 ->> a2: b1"), "{}", result);
        assert_eq!(result.matches("rect rgb(0,255,0)").count(), 1);
        assert_no_empty_rect(&result);
    }

    #[test]
    fn test_hide_self_keeps_a_rect_whose_head_is_hidden() {
        let mut tracker = Tracker::new();
        // The self offer is unsatisfying, and its unmet condition still has
        // something to say, so the red rect stays open around it.
        tracker.add_agent(Agent::build("a1").with_provides(vec![
            Behavior::build("b1").with_conditions(vec!["b2".to_string()]),
        ]));

        let resolution = tracker.resolved().goal("b1");
        let result = diagram_with("a1", "b1", &resolution, hide_self());

        assert!(!result.contains("a1 ->> a1: b1"), "{}", result);
        assert!(result.contains("a1 -X a1: b2"), "{}", result);
        assert_no_empty_rect(&result);
    }

    #[test]
    fn test_hide_self_drops_the_group_it_emptied() {
        let mut tracker = Tracker::new();
        // a keeps its promise to b by meeting its own condition paa, which in
        // turn needs pc from c.
        tracker.add_agent(Agent::build("a").with_provides(vec![
            Behavior::build("pa").with_conditions(vec!["paa".to_string()]),
            Behavior::build("paa").with_conditions(vec!["pc".to_string()]),
        ]));
        tracker.add_agent(Agent::build("c").with_provides(vec![Behavior::build("pc")]));

        let resolution = tracker.resolved().goal("pa");
        let result = diagram_with("b", "pa", &resolution, hide_self());

        // No arrow for paa, and no box left standing where its group was.
        assert!(!result.contains("paa"), "{}", result);
        assert!(result.contains("b ->> a: pa"), "{}", result);
        assert!(result.contains("a ->> c: pc"), "{}", result);
        assert_eq!(result.matches("rect ").count(), 2);
        assert_eq!(result.matches("end").count(), 2);
        assert_no_empty_rect(&result);
    }

    #[test]
    fn test_hide_self_on_a_nested_condition() {
        let mut tracker = Tracker::new();
        // a1 keeps its promise to c1 by meeting its own condition.
        tracker.add_agent(Agent::build("a1").with_provides(vec![
            Behavior::build("b1").with_conditions(vec!["b2".to_string()]),
            Behavior::build("b2"),
        ]));

        let resolution = tracker.resolved().goal("b1");
        let result = diagram_with("c1", "b1", &resolution, hide_self());

        assert!(result.contains("c1 ->> a1: b1"), "{}", result);
        assert!(!result.contains("a1 ->> a1: b2"), "{}", result);
        assert_no_empty_rect(&result);
    }

    fn marked_options() -> ViewOptions {
        ViewOptions {
            mark_bound: true,
            ..ViewOptions::PLAIN
        }
    }

    #[test]
    fn test_marking_wraps_substituted_values_in_entity_codes() {
        let tracker = crate::marks::tracker(crate::marks::IAM);
        let want = "Read Secret Contents appsecret by appname";
        let resolution = tracker.resolved().want("appname", want);

        // Off: exactly what it was, however the resolution was made.
        let off = diagram("appname", want, &resolution);
        assert_eq!(off, diagram("appname", want, &tracker.resolved().goal(want)));
        assert!(!off.contains("#lt;") && !off.contains('<'), "{}", off);
        assert!(off.contains("AWSSM ->> appname: appname has IAM role approle"));

        let on = diagram_with("appname", want, &resolution, marked_options());
        // Never a raw `<`, which Mermaid would read as markup.
        assert!(!on.contains('<') && !on.contains("&lt;"), "{}", on);
        for line in [
            "appname ->> AWSSM: Read Secret Contents #lt;appsecret#gt; by #lt;appname#gt;",
            "AWSSM ->> appname: #lt;appname#gt; has IAM role #lt;approle#gt;",
            "AWSSM ->> infrateam: IAM access granted for reading Secret #lt;appsecret#gt; to #lt;approle#gt;",
            "infrateam ->> manager: Design approval access to Secret #lt;appsecret#gt; for #lt;appname#gt;",
        ] {
            assert!(on.contains(line), "no `{}` in:\n{}", line, on);
        }
        // The shape is the same; only labels differ.
        assert_eq!(on.replace("#lt;", "").replace("#gt;", ""), off);
    }

    #[test]
    fn test_marking_a_missing_behavior_and_a_bundle() {
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("a1").with_wants(vec![Behavior::build("b1")]));
        tracker.add_agent(Agent::build("a2").with_provides(vec![
            Behavior::build("b1").with_conditions(vec![
                "{{!self}} is fed".to_string(),
                "{{!self}} is up".to_string(),
                "{{!self}} is nowhere".to_string(),
            ]),
        ]));
        tracker.add_agent(Agent::build("a3").with_provides(vec![
            Behavior::build("a2 is fed"),
            Behavior::build("a2 is up"),
        ]));
        let resolution = tracker.resolved().goal("b1");

        let on = diagram_with("a1", "b1", &resolution, marked_options());
        assert!(on.contains("a2 -X a2: #lt;a2#gt; is nowhere"), "{}", on);

        let both = ViewOptions {
            bundle: true,
            ..marked_options()
        };
        let on = diagram_with("a1", "b1", &resolution, both);
        assert!(
            on.contains("a2 ->> a3: #lt;a2#gt; is fed, #lt;a2#gt; is up \u{00d7}2"),
            "{}",
            on
        );
        let off = diagram_with("a1", "b1", &resolution, bundled());
        assert!(
            off.contains("a2 ->> a3: a2 is fed, a2 is up \u{00d7}2"),
            "{}",
            off
        );
    }

    fn bundled() -> ViewOptions {
        ViewOptions {
            bundle: true,
            ..ViewOptions::PLAIN
        }
    }

    /// a1 keeps b1 on b2 and b3, both from a2; b3 rests on b4 from a3.
    fn two_promises_one_pair() -> Tracker {
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("a1").with_provides(vec![
            Behavior::build("b1").with_conditions(vec!["b2".to_string(), "b3".to_string()]),
        ]));
        tracker.add_agent(Agent::build("a2").with_provides(vec![
            Behavior::build("b2"),
            Behavior::build("b3").with_conditions(vec!["b4".to_string()]),
        ]));
        tracker.add_agent(Agent::build("a3").with_provides(vec![Behavior::build("b4")]));
        tracker
    }

    #[test]
    fn test_bundle_merges_arrows_between_one_pair() {
        let resolution = two_promises_one_pair().resolved().goal("b1");
        let plain = diagram("c1", "b1", &resolution);
        assert!(plain.contains("a1 ->> a2: b2"), "{}", plain);
        assert!(plain.contains("a1 ->> a2: b3"), "{}", plain);

        let result = diagram_with("c1", "b1", &resolution, bundled());
        assert_eq!(
            result,
            concat!(
                "sequenceDiagram\n",
                "    rect rgb(0,255,0)\n",
                "        c1 ->> a1: b1\n",
                "        rect rgb(0,255,0)\n",
                "            a1 ->> a2: b2, b3 \u{00d7}2\n",
                "        end\n",
                "        rect rgb(0,255,0)\n",
                "            rect rgb(0,255,0)\n",
                "                a2 ->> a3: b4\n",
                "            end\n",
                "        end\n",
                "    end",
            )
        );
        assert_no_empty_rect(&result);
    }

    #[test]
    fn test_bundle_with_nothing_to_merge_matches_the_plain_diagram() {
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("a1").with_provides(vec![
            Behavior::build("b1").with_conditions(vec!["b2".to_string()]),
        ]));
        tracker.add_agent(Agent::build("a2").with_provides(vec![Behavior::build("b2")]));
        let resolution = tracker.resolved().goal("b1");
        assert_eq!(
            diagram_with("c1", "b1", &resolution, bundled()),
            diagram("c1", "b1", &resolution)
        );
    }

    #[test]
    fn test_bundle_never_shows_a_broken_promise_as_held() {
        // a1 keeps b1 on b2 and b3 from a2, but b3 rests on b4 which nobody
        // promises: the a1 -> a2 bundle is green for b2 and red for b3.
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("a1").with_provides(vec![
            Behavior::build("b1").with_conditions(vec!["b2".to_string(), "b3".to_string()]),
        ]));
        tracker.add_agent(Agent::build("a2").with_provides(vec![
            Behavior::build("b2"),
            Behavior::build("b3").with_conditions(vec!["b4".to_string()]),
        ]));
        let resolution = tracker.resolved().goal("b1");
        let result = diagram_with("c1", "b1", &resolution, bundled());

        assert!(
            result.contains("a1 ->> a2: b2, b3 \u{2717} \u{00d7}2"),
            "{}",
            result
        );
        assert_eq!(result.matches("->> a2").count(), 1, "{}", result);
        // The bundle sits where b2's green rect was, so it gets a red one.
        let lines: Vec<&str> = result.lines().map(str::trim).collect();
        let at = lines
            .iter()
            .position(|l| l.starts_with("a1 ->> a2"))
            .unwrap();
        assert_eq!(lines[at - 1], "rect rgb(255,0,0)", "{}", result);
        // The unmet condition is still drawn.
        assert!(result.contains("a2 -X a2: b4"), "{}", result);
        assert_no_empty_rect(&result);
    }

    #[test]
    fn test_bundle_keeps_directions_apart() {
        // c1 -> a1 for b1, a1 -> c1 for b2: two pairs, not one.
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("a1").with_provides(vec![
            Behavior::build("b1").with_conditions(vec!["b2".to_string()]),
        ]));
        tracker.add_agent(Agent::build("c1").with_provides(vec![Behavior::build("b2")]));
        let resolution = tracker.resolved().goal("b1");
        let result = diagram_with("c1", "b1", &resolution, bundled());
        assert!(result.contains("c1 ->> a1: b1"), "{}", result);
        assert!(result.contains("a1 ->> c1: b2"), "{}", result);
    }

    /// a1's b1 rests on b3 and b4 from a2; both rest on b5 from a3. The tree
    /// reaches a2 -> a3: b5 twice, but it is one promise.
    #[test]
    fn test_bundle_counts_a_shared_condition_once() {
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("a1").with_provides(vec![
            Behavior::build("b1").with_conditions(vec!["b3".to_string(), "b4".to_string()]),
        ]));
        tracker.add_agent(Agent::build("a2").with_provides(vec![
            Behavior::build("b3").with_conditions(vec!["b5".to_string()]),
            Behavior::build("b4").with_conditions(vec!["b5".to_string()]),
        ]));
        tracker.add_agent(Agent::build("a3").with_provides(vec![Behavior::build("b5")]));
        let resolution = tracker.resolved().goal("b1");
        let result = diagram_with("c1", "b1", &resolution, bundled());

        assert!(result.contains("a1 ->> a2: b3, b4 \u{00d7}2"), "{}", result);
        assert!(result.contains("a2 ->> a3: b5\n"), "{}", result);
        assert!(!result.contains("b5, b5"), "{}", result);
        assert_eq!(result.matches("->> a3").count(), 1, "{}", result);
        assert_no_empty_rect(&result);
    }

    /// What two options show together, on the display options' contract.
    #[test]
    fn test_self_promises_fold_with_alternatives_and_with_bundle() {
        let tracker = crate::test_contracts::load(crate::test_contracts::DISPLAY_OPTIONS);
        let page = tracker.resolved().want("ann", "ann page");
        let shown = |resolution: &Resolution, bundle: bool| {
            let options = ViewOptions {
                fold_self: true,
                bundle,
                ..ViewOptions::PLAIN
            };
            diagram_with("ann", "ann page", resolution, options)
        };
        assert_eq!(
            shown(&page.clone().without_unneeded_alternatives(), false),
            "\
            sequenceDiagram\n\
            \x20   rect rgb(0,255,0)\n\
            \x20       ann ->> web: ann page\n\
            \x20       rect rgb(0,255,0)\n\
            \x20           web ->> data: ann table\n\
            \x20       end\n\
            \x20           rect rgb(0,255,0)\n\
            \x20               web ->> data: file disk\n\
            \x20           end\n\
            \x20       rect rgb(0,255,0)\n\
            \x20           web ->> data: web disk\n\
            \x20       end\n\
            \x20   end"
        );
        assert_eq!(
            shown(&page, true),
            "\
            sequenceDiagram\n\
            \x20   rect rgb(0,255,0)\n\
            \x20       ann ->> web: ann page\n\
            \x20       rect rgb(0,255,0)\n\
            \x20           web ->> data: ann table, file disk, web disk \u{d7}3\n\
            \x20       end\n\
            \x20       rect rgb(255,0,0)\n\
            \x20           web ->> mirror: templates\n\
            \x20           rect rgb(255,0,0)\n\
            \x20               mirror -X mirror: tape\n\
            \x20           end\n\
            \x20       end\n\
            \x20   end"
        );
    }

    #[test]
    fn test_bundle_shows_a_promise_marked_two_ways_once_with_both_marks() {
        let tracker = crate::test_contracts::load(crate::test_contracts::REACHED_TWICE);
        let page = tracker.resolved().want("w", "page");
        for fold_self in [false, true] {
            let shown = |mark_bound: bool| {
                let options = ViewOptions {
                    fold_self,
                    mark_bound,
                    ..bundled()
                };
                diagram_with("w", "page", &page, options)
            };
            let on = shown(true);
            assert!(
                on.contains("web ->> z: #lt;z#gt; is up, #lt;z#gt; is ok \u{00d7}2\n"),
                "{}",
                on
            );
            assert_eq!(on.replace("#lt;", "").replace("#gt;", ""), shown(false));
        }
    }
}
