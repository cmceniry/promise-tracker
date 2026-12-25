//! The rows the Text view draws, as plain data: a resolution tree as nested
//! lines, each with the CSS class it is shown under. Drawing them is left to
//! the caller.

use crate::resolve::{Offer, Resolution};

/// One line of the resolution tree, with whatever hangs under it.
///
/// The shape is worked out as plain data first so that what the view shows can
/// be reasoned about and tested without a browser.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub class: &'static str,
    pub label: String,
    pub children: Vec<Row>,
    /// The provider, on a row that stands for an offer.
    pub agent: Option<String>,
    /// On an offer's row, the behavior the offer keeps when the need above
    /// it still holds a declared variable and so names none itself, as the
    /// row shows it.
    pub kept: Option<String>,
}

impl Row {
    fn new(class: &'static str, label: String, children: Vec<Row>) -> Row {
        Row {
            class,
            label,
            children,
            agent: None,
            kept: None,
        }
    }

    fn leaf(class: &'static str, label: String) -> Row {
        Row::new(class, label, vec![])
    }
}

/// Whether every offer for a behavior comes from the agent that needs it.
///
/// When that is so and self promises are hidden, the behavior itself has
/// nothing left to show: naming the need while its only answer is hidden would
/// be showing the self-fulfilling promise that was turned off.
fn only_self_offers(
    requirer: &str,
    satisfying: &[Offer],
    unsatisfying: &[Offer],
    show_self: bool,
) -> bool {
    !show_self
        && satisfying
            .iter()
            .chain(unsatisfying.iter())
            .all(|offer| offer.get_agent_name() == requirer)
}

/// What an offer's row says after `OPTION:`, `POSSIBLE:` or `ERROR:`: the
/// provider, and `kept` — the behavior it keeps — when the need it answers
/// is open and names none: `appname — appname has IAM role approle`.
fn offer_name(agent: &str, kept: Option<&str>) -> String {
    match kept {
        Some(kept) => format!("{} \u{2014} {}", agent, kept),
        None => agent.to_string(),
    }
}

/// The rows contributed by a single offer for `resolution`.
///
/// A hidden self-fulfilling promise contributes its conditions to the caller's
/// list instead of a row of its own, so whatever the hidden provider needs from
/// other agents stays visible.
///
/// Under a gathered need the row also names the behavior the offer keeps, which
/// the need's own text does not; with `mark`, as
/// [`Resolution::marked_offer`] has it. Any other offer's row is the
/// provider alone.
fn offer_rows(
    requirer: &str,
    resolution: &Resolution,
    offer: &Offer,
    is_satisfied: bool,
    show_self: bool,
    mark: bool,
) -> Vec<Row> {
    let agent_name = offer.get_agent_name().to_string();
    let conditions = offer.get_resolved_conditions();
    let kept: Option<String> = offer.get_behavior().map(|kept| {
        if mark {
            resolution.marked_offer(offer)
        } else {
            kept.to_string()
        }
    });
    let named = offer_name(&agent_name, kept.as_deref());

    if !show_self && agent_name == requirer {
        return conditions
            .iter()
            .flat_map(|c| resolution_rows(&agent_name, c, show_self, mark))
            .collect();
    }

    // An offer that satisfies nothing and asks for nothing is an error case
    if !is_satisfied && conditions.is_empty() {
        return vec![Row::leaf(
            "contract-text-error",
            format!("ERROR: {}", named),
        )];
    }

    let class = if is_satisfied {
        "contract-text-option"
    } else {
        "contract-text-possible"
    };

    let label = if is_satisfied {
        format!("OPTION: {}", named)
    } else {
        format!("POSSIBLE: {}", named)
    };

    // The requirer one level down is this offer's agent: it is the one that
    // needs the conditions.
    let children: Vec<Row> = conditions
        .iter()
        .flat_map(|c| resolution_rows(&agent_name, c, show_self, mark))
        .collect();

    vec![Row {
        agent: Some(agent_name),
        kept,
        ..Row::new(class, label, children)
    }]
}

/// The rows for every offer for `resolution`, satisfying ones first.
fn option_rows(requirer: &str, resolution: &Resolution, show_self: bool, mark: bool) -> Vec<Row> {
    let mut options: Vec<Row> = resolution
        .get_satisfying_offers()
        .iter()
        .flat_map(|offer| offer_rows(requirer, resolution, offer, true, show_self, mark))
        .collect();

    options.extend(
        resolution
            .get_unsatisfying_offers()
            .iter()
            .flat_map(|offer| offer_rows(requirer, resolution, offer, false, show_self, mark)),
    );

    options
}

/// The rows for a behavior and whoever offers it.
///
/// Yields nothing when the behavior was only ever self-provided; whatever that
/// hidden provider needed from other agents rises to the caller's list.
///
/// With `mark`, the name is shown with every substituted value in `<>`: what
/// the requirer filled in, and what a provider names through a variable.
fn resolution_rows(
    requirer: &str,
    resolution: &Resolution,
    show_self: bool,
    mark: bool,
) -> Vec<Row> {
    let behavior_name = if mark {
        resolution.marked_name_with_offers()
    } else {
        resolution.get_behavior_name().to_string()
    };
    let satisfying = resolution.get_satisfying_offers();
    let unsatisfying = resolution.get_unsatisfying_offers();

    // If no offers at all, render as unsatisfied
    if satisfying.is_empty() && unsatisfying.is_empty() {
        return vec![Row::leaf(
            "contract-text-possible",
            format!("{} UNSATISFIED", behavior_name),
        )];
    }

    let options = option_rows(requirer, resolution, show_self, mark);

    if only_self_offers(requirer, satisfying, unsatisfying, show_self) {
        // Drop the behavior itself, hand its downstream needs upwards
        return options;
    }

    // Determine the CSS class based on whether there are any satisfying offers
    let class = if !satisfying.is_empty() {
        "contract-text-option"
    } else {
        "contract-text-possible"
    };

    vec![Row::new(class, behavior_name, options)]
}

/// The rows for the root resolution, `component --> behavior`.
///
/// Empty when the selected behavior is entirely self-provided and self promises
/// are hidden; the caller says so instead of showing a bare heading.
#[cfg(test)]
fn contract_rows(component: &str, resolution: &Resolution, show_self: bool) -> Vec<Row> {
    contract_rows_with(component, resolution, show_self, false)
}

/// The rows for the root resolution, `component --> behavior`, with
/// substituted values marked when `mark` is set. The heading shows the want as
/// the component wrote it, so the resolution should come from `Resolved::want`.
///
/// Empty when the selected behavior is entirely self-provided and `show_self`
/// is off.
pub fn contract_rows_with(
    component: &str,
    resolution: &Resolution,
    show_self: bool,
    mark: bool,
) -> Vec<Row> {
    let behavior_name = if mark {
        resolution.marked_name()
    } else {
        resolution.get_behavior_name().to_string()
    };
    let satisfying = resolution.get_satisfying_offers();
    let unsatisfying = resolution.get_unsatisfying_offers();

    // If no offers at all, render as unsatisfied
    if satisfying.is_empty() && unsatisfying.is_empty() {
        return vec![Row::leaf(
            "contract-text-possible",
            format!("{} --> {} UNSATISFIED", component, behavior_name),
        )];
    }

    let options = option_rows(component, resolution, show_self, mark);

    if options.is_empty() {
        return vec![];
    }

    // Determine the CSS class based on whether there are any satisfying offers
    let class = if !satisfying.is_empty() {
        "contract-text-option"
    } else {
        "contract-text-possible"
    };

    // The heading stays even when everything under it was rearranged: it is
    // the question being asked, not a promise.
    vec![Row::new(
        class,
        format!("{} --> {}", component, behavior_name),
        options,
    )]
}

/// A behavior row with a single offer under it: the provider, the
/// behavior, whether it is held, what the offer rests on, and the behavior
/// the offer keeps when the need is open.
fn sole_provider(row: &Row) -> Option<(&str, &str, bool, &[Row], Option<&str>)> {
    if row.agent.is_some() {
        return None;
    }
    match row.children.as_slice() {
        [offer] => offer.agent.as_deref().map(|agent| {
            (
                agent,
                row.label.as_str(),
                offer.class == "contract-text-option",
                offer.children.as_slice(),
                offer.kept.as_deref(),
            )
        }),
        _ => None,
    }
}

/// A need inside a grouped row. A gathered need is followed by the behavior
/// its provider keeps for it, which its own text does not say.
fn grouped_need(behavior: &str, kept: Option<&str>) -> String {
    match kept {
        Some(kept) => format!("{} \u{2192} {}", behavior, kept),
        None => behavior.to_string(),
    }
}

/// The tree with sibling needs met by the same provider grouped into one
/// row per provider, at every level.
///
/// Only a need with a single offer is grouped: a need with alternatives
/// keeps its own row, so the choice between providers stays readable. The
/// grouped row is held only when every need in it is, names the ones that
/// are not, and carries everything the grouped offers rest on.
pub fn bundle_rows(rows: Vec<Row>) -> Vec<Row> {
    let rows: Vec<Row> = rows
        .into_iter()
        .map(|row| Row {
            children: bundle_rows(row.children),
            ..row
        })
        .collect();

    // Providers with more than one distinct sole-provider need in this list.
    // The tree repeats a shared condition under each need that rests on it,
    // so the same behavior can come up twice; it is still one promise.
    let mut seen: Vec<(&str, &str)> = vec![];
    for row in &rows {
        if let Some((agent, behavior, ..)) = sole_provider(row) {
            if !seen.contains(&(agent, behavior)) {
                seen.push((agent, behavior));
            }
        }
    }
    let counts: Vec<(String, usize)> =
        seen.iter()
            .fold(Vec::<(String, usize)>::new(), |mut acc, (agent, _)| {
                match acc.iter_mut().find(|(a, _)| a == agent) {
                    Some((_, n)) => *n += 1,
                    None => acc.push((agent.to_string(), 1)),
                }
                acc
            });
    if counts.iter().all(|(_, n)| *n < 2) {
        return rows;
    }

    /// One provider's needs, held in place of the first one grouped. A need
    /// is the behavior, what the group calls it, and whether it is held.
    struct Group {
        agent: String,
        needs: Vec<(String, String, bool)>,
        rests_on: Vec<Row>,
    }

    let mut out: Vec<Result<Row, Group>> = vec![];
    for row in rows {
        let grouped = sole_provider(&row)
            .filter(|(agent, ..)| counts.iter().any(|(a, n)| a == agent && *n > 1))
            .map(|(agent, behavior, held, rests_on, kept)| {
                (
                    agent.to_string(),
                    behavior.to_string(),
                    held,
                    rests_on.to_vec(),
                    grouped_need(behavior, kept),
                )
            });
        let Some((agent, behavior, held, rests_on, named)) = grouped else {
            out.push(Ok(row));
            continue;
        };
        let existing = out.iter_mut().find_map(|r| match r {
            Err(g) if g.agent == agent => Some(g),
            _ => None,
        });
        match existing {
            Some(g) => match g.needs.iter_mut().find(|(b, _, _)| *b == behavior) {
                // The same promise reached again: held only if it always is,
                // and what it rests on is already there.
                Some((_, _, h)) => *h &= held,
                None => {
                    g.needs.push((behavior, named, held));
                    // A condition two grouped needs share is shown once.
                    for row in rests_on {
                        if !g.rests_on.contains(&row) {
                            g.rests_on.push(row);
                        }
                    }
                }
            },
            None => out.push(Err(Group {
                agent,
                needs: vec![(behavior, named, held)],
                rests_on,
            })),
        }
    }

    out.into_iter()
        .map(|r| match r {
            Ok(row) => row,
            Err(Group {
                agent,
                needs,
                rests_on,
            }) => {
                let held = needs.iter().all(|(_, _, h)| *h);
                let names = needs
                    .iter()
                    .map(|(_, b, h)| {
                        if *h {
                            b.clone()
                        } else {
                            format!("{} \u{2717}", b)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                Row {
                    class: if held {
                        "contract-text-option"
                    } else {
                        "contract-text-possible"
                    },
                    label: format!(
                        "{}: {} \u{2014} {} \u{00d7}{}",
                        if held { "OPTION" } else { "POSSIBLE" },
                        agent,
                        names,
                        needs.len()
                    ),
                    // What the grouped offers rest on may group again.
                    children: bundle_rows(rests_on),
                    agent: Some(agent),
                    kept: None,
                }
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::{Agent, Behavior};
    use crate::Tracker;

    /// The rows as indented text, the way the view nests them.
    fn outline(rows: &[Row]) -> String {
        fn walk(rows: &[Row], depth: usize, out: &mut String) {
            for row in rows {
                out.push_str(&"    ".repeat(depth));
                out.push_str(&row.label);
                out.push('\n');
                walk(&row.children, depth + 1, out);
            }
        }
        let mut out = String::new();
        walk(rows, 0, &mut out);
        out
    }

    fn behavior_with(name: &str, conditions: &[&str]) -> Behavior {
        Behavior::build(name).with_conditions(conditions.iter().map(|c| c.to_string()).collect())
    }

    /// b wants pa; a offers it but needs paa, which a provides for itself,
    /// and that in turn needs pc from c.
    fn self_condition_tracker() -> Tracker {
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("b").with_wants(vec![Behavior::build("pa")]));
        tracker.add_agent(Agent::build("a").with_provides(vec![
            behavior_with("pa", &["paa"]),
            behavior_with("paa", &["pc"]),
        ]));
        tracker.add_agent(Agent::build("c").with_provides(vec![Behavior::build("pc")]));
        tracker
    }

    #[test]
    fn shows_the_self_fulfilled_behavior_when_enabled() {
        let tracker = self_condition_tracker();
        let rows = contract_rows("b", &tracker.resolved().goal("pa"), true);

        assert_eq!(
            outline(&rows),
            "b --> pa\n\
             \x20   OPTION: a\n\
             \x20       paa\n\
             \x20           OPTION: a\n\
             \x20               pc\n\
             \x20                   OPTION: c\n"
        );
    }

    #[test]
    fn hides_the_self_fulfilled_behavior_and_keeps_what_is_downstream() {
        let tracker = self_condition_tracker();
        let rows = contract_rows("b", &tracker.resolved().goal("pa"), false);

        // `paa` is what a promises itself, so neither it nor its OPTION row is
        // shown; pc, which a needs from c, still is.
        assert_eq!(
            outline(&rows),
            "b --> pa\n\
             \x20   OPTION: a\n\
             \x20       pc\n\
             \x20           OPTION: c\n"
        );
    }

    #[test]
    fn hidden_self_promise_with_no_conditions_leaves_nothing_behind() {
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("a").with_provides(vec![behavior_with("pa", &["paa"])]));
        tracker.add_agent(Agent::build("a2").with_provides(vec![Behavior::build("paa")]));
        // a provides paa for itself too, unconditionally.
        tracker.add_agent(Agent::build("a").with_provides(vec![Behavior::build("paa")]));

        let rows = contract_rows("b", &tracker.resolved().goal("pa"), false);

        // paa survives because a2 offers it; only a's own offer disappears.
        assert_eq!(
            outline(&rows),
            "b --> pa\n\
             \x20   OPTION: a\n\
             \x20       paa\n\
             \x20           OPTION: a2\n"
        );
    }

    #[test]
    fn root_that_is_only_self_provided_yields_no_rows() {
        let mut tracker = Tracker::new();
        tracker.add_agent(
            Agent::build("s")
                .with_wants(vec![Behavior::build("foo")])
                .with_provides(vec![Behavior::build("foo")]),
        );

        let resolution = tracker.resolved().goal("foo");
        assert_eq!(
            outline(&contract_rows("s", &resolution, true)),
            "s --> foo\n    OPTION: s\n"
        );
        assert!(contract_rows("s", &resolution, false).is_empty());
    }

    #[test]
    fn root_keeps_its_heading_when_a_hidden_offer_has_downstream() {
        let mut tracker = Tracker::new();
        tracker.add_agent(
            Agent::build("s")
                .with_wants(vec![Behavior::build("x")])
                .with_provides(vec![behavior_with("x", &["y"])]),
        );
        tracker.add_agent(Agent::build("helper").with_provides(vec![Behavior::build("y")]));

        let rows = contract_rows("s", &tracker.resolved().goal("x"), false);

        assert_eq!(
            outline(&rows),
            "s --> x\n\
             \x20   y\n\
             \x20       OPTION: helper\n"
        );
    }

    #[test]
    fn other_providers_are_untouched() {
        let mut tracker = Tracker::new();
        tracker.add_agent(
            Agent::build("s")
                .with_wants(vec![Behavior::build("x")])
                .with_provides(vec![Behavior::build("x")]),
        );
        tracker.add_agent(Agent::build("other").with_provides(vec![Behavior::build("x")]));

        let rows = contract_rows("s", &tracker.resolved().goal("x"), false);

        assert_eq!(outline(&rows), "s --> x\n    OPTION: other\n");
    }

    #[test]
    fn unsatisfied_and_error_rows_are_unaffected() {
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("b").with_wants(vec![Behavior::build("pa")]));
        tracker.add_agent(Agent::build("a").with_provides(vec![behavior_with("pa", &["nope"])]));

        for show_self in [true, false] {
            let rows = contract_rows("b", &tracker.resolved().goal("pa"), show_self);
            assert_eq!(
                outline(&rows),
                "b --> pa\n\
                 \x20   POSSIBLE: a\n\
                 \x20       nope UNSATISFIED\n",
                "show_self={}",
                show_self
            );
        }
    }
}
