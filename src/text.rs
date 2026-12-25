//! The Text view: a resolution tree as nested lines, each saying what it is.
//! [`Tree`] is what the view is until its labels are written, [`Row`] what is
//! drawn. Drawing is left to the caller. The CLI prints the same tree in a
//! notation of its own ([`Tree::colorized`]). A tree is asked for through
//! [`crate::display`], which has the options and their order.

use crate::display::{is_self_offer, ChainView, Name};
use crate::marks::Marks;
use crate::resolve::{Offer, Resolution};
use colored::{ColoredString, Colorize};

/// How a row stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    Held,
    NotHeld,
    /// An offer that is not held though it asks for nothing.
    Error,
}

/// One line of the resolution tree as it is shown, with whatever hangs
/// under it.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub kind: RowKind,
    pub label: String,
    pub children: Vec<Row>,
}

/// The resolution tree with nothing written yet: plain names, with the parts
/// that were substituted beside them.
#[derive(Debug, Clone, PartialEq)]
pub struct Tree {
    /// Who needs the behavior at the top; None when it is shown for no one
    /// agent.
    component: Option<String>,
    /// The heading, a need. None when it is entirely self-provided, with
    /// nothing under it that comes from anyone else, and self promises are
    /// folded; the caller says so instead of showing a bare heading.
    top: Option<Node>,
}

#[derive(Debug, Clone, PartialEq)]
struct Node {
    what: What,
    /// As resolution had it, whatever was folded away since.
    held: bool,
    children: Vec<Node>,
}

/// What a row stands for.
#[derive(Debug, Clone, PartialEq)]
enum What {
    /// A behavior someone needs, over the offers for it. `offered` is false
    /// when it never had one, which is not the same as having every offer
    /// folded away.
    Need { behavior: Name, offered: bool },
    /// One offer, over what it rests on.
    Offer {
        agent: String,
        /// The behavior it keeps, when the need above it still holds a
        /// declared variable and so names none itself.
        kept: Option<Name>,
        /// Whether all its conditions are held. None when it has none.
        conditions_held: Option<bool>,
    },
    /// Several needs met by one agent, over what those offers rest on.
    Bundle { agent: String, needs: Vec<Grouped> },
}

/// A need inside a bundle.
#[derive(Debug, Clone, PartialEq)]
struct Grouped {
    behavior: Name,
    /// The behavior its offer keeps, as in [`What::Offer`].
    kept: Option<Name>,
    held: bool,
}

/// The row for one offer. The agent it comes from is the one that needs what
/// hangs under it.
fn offer_node(offer: &Offer, held: bool) -> Node {
    let conditions = offer.get_resolved_conditions();
    Node {
        what: What::Offer {
            agent: offer.get_agent_name().to_string(),
            // An offer with a behavior of its own carries both sides' marks.
            kept: offer
                .get_behavior()
                .map(|kept| Name::new(kept, offer.kept_spans(&[]))),
            conditions_held: (!conditions.is_empty())
                .then(|| conditions.iter().all(Resolution::is_satisfied)),
        },
        held,
        children: conditions
            .iter()
            .map(|c| {
                let behavior = Name::new(c.get_behavior_name(), c.spans_with_offers());
                need_node(behavior, c)
            })
            .collect(),
    }
}

/// The row for a behavior, named `behavior`, and whoever offers it,
/// satisfying offers first.
fn need_node(behavior: Name, resolution: &Resolution) -> Node {
    let satisfying = resolution.get_satisfying_offers().iter();
    let unsatisfying = resolution.get_unsatisfying_offers().iter();
    let children: Vec<Node> = satisfying
        .map(|offer| offer_node(offer, true))
        .chain(unsatisfying.map(|offer| offer_node(offer, false)))
        .collect();
    Node {
        what: What::Need {
            behavior,
            offered: !children.is_empty(),
        },
        held: resolution.is_satisfied(),
        children,
    }
}

/// One offer for something `needed_by` needs, with the self promises under
/// it folded; or, when it is a self promise, what it rests on instead.
fn fold_offer(needed_by: Option<&str>, offer: Node) -> Result<Node, Vec<Node>> {
    let What::Offer { agent, .. } = &offer.what else {
        return Ok(offer);
    };
    let children = fold_needs(agent, offer.children);
    if is_self_offer(needed_by, agent) {
        Err(children)
    } else {
        Ok(Node { children, ..offer })
    }
}

/// What `needed_by` needs, without the promises it makes to itself.
///
/// What a folded offer rests on moves to this list, since it is `needed_by`
/// that needs it: in the need's place when no other offer is left for it,
/// right after it otherwise. A need nobody else offers would only name the
/// promise that was folded away.
fn fold_needs(needed_by: &str, needs: Vec<Node>) -> Vec<Node> {
    let mut out = vec![];
    for need in needs {
        if !matches!(need.what, What::Need { offered: true, .. }) {
            out.push(need);
            continue;
        }
        let mut offers = vec![];
        let mut lifted = vec![];
        for offer in need.children {
            match fold_offer(Some(needed_by), offer) {
                Ok(offer) => offers.push(offer),
                Err(rests_on) => lifted.extend(rests_on),
            }
        }
        if !offers.is_empty() {
            out.push(Node {
                children: offers,
                ..need
            });
        }
        out.extend(lifted);
    }
    out
}

/// A need with a single offer under it: the provider, the behavior, and the
/// offer.
fn sole_provider(node: &Node) -> Option<(&str, &Name, &Node)> {
    let What::Need { behavior, .. } = &node.what else {
        return None;
    };
    match node.children.as_slice() {
        [offer] if offer.kind() != RowKind::Error => match &offer.what {
            What::Offer { agent, .. } => Some((agent, behavior, offer)),
            _ => None,
        },
        _ => None,
    }
}

/// The tree with sibling needs met by the same provider grouped into one
/// row per provider, at every level.
///
/// Only a need with a single offer is grouped: a need with alternatives
/// keeps its own row, so the choice between providers stays readable. The
/// grouped row is held only when every need in it is, names the ones that
/// are not, and carries everything the grouped offers rest on.
///
/// Everything here goes by plain names. What is counted or shown once for
/// several has the marks of all of them.
fn bundle(nodes: Vec<Node>) -> Vec<Node> {
    let nodes: Vec<Node> = nodes
        .into_iter()
        .map(|node| Node {
            children: bundle(node.children),
            ..node
        })
        .collect();

    // Providers with more than one distinct sole-provider need in this list.
    // The tree repeats a shared condition under each need that rests on it,
    // so the same behavior can come up twice; it is still one promise. A
    // gathered need kept another way each time is not: its text is the same,
    // the promise that keeps it is not.
    let mut seen: Vec<(&str, &Name, Option<&Name>)> = vec![];
    for node in &nodes {
        if let Some((agent, behavior, offer)) = sole_provider(node) {
            let kept = offer.kept();
            let again = |(a, b, k): &(&str, &Name, Option<&Name>)| {
                *a == agent && b.text == behavior.text && same_kept(*k, kept)
            };
            if !seen.iter().any(again) {
                seen.push((agent, behavior, kept));
            }
        }
    }
    let counts: Vec<(String, usize)> =
        seen.iter()
            .fold(Vec::<(String, usize)>::new(), |mut acc, (agent, ..)| {
                match acc.iter_mut().find(|(a, _)| a == agent) {
                    Some((_, n)) => *n += 1,
                    None => acc.push((agent.to_string(), 1)),
                }
                acc
            });
    if counts.iter().all(|(_, n)| *n < 2) {
        return nodes;
    }

    /// One provider's needs, held in place of the first one grouped.
    struct Group {
        agent: String,
        needs: Vec<Grouped>,
        rests_on: Vec<Node>,
    }

    let mut out: Vec<Result<Node, Group>> = vec![];
    for node in nodes {
        let grouped = sole_provider(&node)
            .filter(|(agent, ..)| counts.iter().any(|(a, n)| a == agent && *n > 1))
            .map(|(agent, behavior, offer)| {
                let need = Grouped {
                    behavior: behavior.clone(),
                    kept: offer.kept().cloned(),
                    held: offer.held,
                };
                (agent.to_string(), need, offer.children.clone())
            });
        let Some((agent, need, rests_on)) = grouped else {
            out.push(Ok(node));
            continue;
        };
        let existing = out.iter_mut().find_map(|r| match r {
            Err(g) if g.agent == agent => Some(g),
            _ => None,
        });
        let Some(group) = existing else {
            out.push(Err(Group {
                agent,
                needs: vec![need],
                rests_on,
            }));
            continue;
        };
        let again = group
            .needs
            .iter_mut()
            .find(|g| g.is_same_need(&need));
        // The same promise reached again is held only if it always is. What
        // it rests on is what it did the first time: in a loop that can
        // differ from one time to the next, and what only a later one rests
        // on is not added.
        let is_new = again.is_none();
        match again {
            Some(known) => {
                known.held &= need.held;
                known.merge_marks(&need);
            }
            None => group.needs.push(need),
        }
        // A condition two grouped needs share is shown once.
        for node in rests_on {
            match group.rests_on.iter_mut().find(|n| n.reads_as(&node)) {
                Some(known) => known.merge_marks(&node),
                None if is_new => group.rests_on.push(node),
                None => {}
            }
        }
    }

    out.into_iter()
        .map(|r| match r {
            Ok(node) => node,
            Err(Group {
                agent,
                needs,
                rests_on,
            }) => Node {
                held: needs.iter().all(|n| n.held),
                what: What::Bundle { agent, needs },
                // What the grouped offers rest on may group again.
                children: bundle(rests_on),
            },
        })
        .collect()
}

/// Merge the marks of a name only some rows have. Only for two that are
/// [`same_kept`].
fn merge_kept(into: &mut Option<Name>, from: &Option<Name>) {
    if let (Some(into), Some(from)) = (into, from) {
        into.merge_marks(from);
    }
}

fn same_kept(a: Option<&Name>, b: Option<&Name>) -> bool {
    a.map(|n| &n.text) == b.map(|n| &n.text)
}

impl Grouped {
    /// Whether the two are one promise, held or not: the same need, kept by
    /// the same behavior.
    fn is_same_need(&self, other: &Grouped) -> bool {
        self.behavior.text == other.behavior.text
            && same_kept(self.kept.as_ref(), other.kept.as_ref())
    }

    fn reads_as(&self, other: &Grouped) -> bool {
        self.held == other.held && self.is_same_need(other)
    }

    fn merge_marks(&mut self, other: &Grouped) {
        self.behavior.merge_marks(&other.behavior);
        merge_kept(&mut self.kept, &other.kept);
    }

    /// The need as the bundle's row names it. A gathered need is followed by
    /// the behavior its provider keeps for it, which its own text does not
    /// say.
    fn label(&self, marking: bool) -> String {
        let behavior = self.behavior.label(marking);
        let named = match &self.kept {
            Some(kept) => format!("{} \u{2192} {}", behavior, kept.label(marking)),
            None => behavior,
        };
        if self.held {
            named
        } else {
            format!("{} \u{2717}", named)
        }
    }
}

impl What {
    /// Whether the two say the same, marks aside.
    fn reads_as(&self, other: &What) -> bool {
        match (self, other) {
            (
                What::Need { behavior, offered },
                What::Need {
                    behavior: b,
                    offered: o,
                },
            ) => behavior.text == b.text && offered == o,
            (
                What::Offer { agent, kept, .. },
                What::Offer {
                    agent: a, kept: k, ..
                },
            ) => agent == a && same_kept(kept.as_ref(), k.as_ref()),
            (What::Bundle { agent, needs }, What::Bundle { agent: a, needs: n }) => {
                agent == a
                    && needs.len() == n.len()
                    && needs.iter().zip(n).all(|(x, y)| x.reads_as(y))
            }
            _ => false,
        }
    }
}

impl Node {
    fn kind(&self) -> RowKind {
        match &self.what {
            _ if self.held => RowKind::Held,
            What::Offer {
                conditions_held: None,
                ..
            } => RowKind::Error,
            _ => RowKind::NotHeld,
        }
    }

    /// The behavior an offer's row names; see [`What::Offer`].
    fn kept(&self) -> Option<&Name> {
        match &self.what {
            What::Offer { kept, .. } => kept.as_ref(),
            _ => None,
        }
    }

    /// Whether the two rows, and all that hangs under them, say the same,
    /// marks aside.
    fn reads_as(&self, other: &Node) -> bool {
        self.kind() == other.kind()
            && self.what.reads_as(&other.what)
            && self.children.len() == other.children.len()
            && (self.children.iter())
                .zip(&other.children)
                .all(|(a, b)| a.reads_as(b))
    }

    /// Add the marks of a row that reads as this one, and of all that hangs
    /// under it.
    fn merge_marks(&mut self, other: &Node) {
        match (&mut self.what, &other.what) {
            (What::Need { behavior, .. }, What::Need { behavior: b, .. }) => {
                behavior.merge_marks(b)
            }
            (What::Offer { kept, .. }, What::Offer { kept: k, .. }) => merge_kept(kept, k),
            (What::Bundle { needs, .. }, What::Bundle { needs: n, .. }) => {
                for (into, from) in needs.iter_mut().zip(n) {
                    into.merge_marks(from);
                }
            }
            _ => {}
        }
        for (into, from) in self.children.iter_mut().zip(&other.children) {
            into.merge_marks(from);
        }
    }

    /// What the row says.
    ///
    /// Under a gathered need an offer's row also names the behavior the offer
    /// keeps, which the need's own text does not. Any other offer's row is
    /// the provider alone.
    fn label(&self, marking: bool) -> String {
        let said = match &self.what {
            What::Need { behavior, offered } => {
                let behavior = behavior.label(marking);
                return if *offered {
                    behavior
                } else {
                    format!("{} UNSATISFIED", behavior)
                };
            }
            What::Offer { agent, kept, .. } => match kept {
                Some(kept) => format!("{} \u{2014} {}", agent, kept.label(marking)),
                None => agent.clone(),
            },
            What::Bundle { agent, needs } => {
                let names: Vec<String> = needs.iter().map(|n| n.label(marking)).collect();
                format!(
                    "{} \u{2014} {} \u{00d7}{}",
                    agent,
                    names.join(", "),
                    needs.len()
                )
            }
        };
        let kind = match self.kind() {
            RowKind::Held => "OPTION",
            RowKind::NotHeld => "POSSIBLE",
            RowKind::Error => "ERROR",
        };
        format!("{}: {}", kind, said)
    }

    /// The row as it is shown.
    fn row(&self, marking: bool) -> Row {
        Row {
            kind: self.kind(),
            label: self.label(marking),
            children: self.children.iter().map(|c| c.row(marking)).collect(),
        }
    }

    /// The lines of [`Tree::colorized`] for this row, under the name `name`.
    ///
    /// An offer has two colors: its arrow says whether it is held, its name
    /// whether its conditions are.
    fn colorized(&self, name: &str, compressed: bool, marking: bool) -> Vec<String> {
        let paint = |text: &str, held: bool| -> ColoredString {
            if held {
                text.green()
            } else {
                text.red()
            }
        };
        let good = match &self.what {
            What::Offer {
                conditions_held, ..
            } => conditions_held.unwrap_or(true),
            _ => self.held,
        };
        // Each thing under this one: whether it is held, its arrow, and its
        // own lines.
        let mut under: Vec<(bool, &str, Vec<String>)> = vec![];
        if let What::Need { offered: false, .. } = &self.what {
            under.push((false, "|->", vec!["?".red().to_string()]));
        }
        for child in &self.children {
            let (arrow, name) = match &child.what {
                What::Need { behavior, .. } => ("&->", behavior.label(marking)),
                What::Offer { agent, .. } | What::Bundle { agent, .. } => ("|->", agent.clone()),
            };
            let lines = child.colorized(&name, compressed, marking);
            under.push((child.held, arrow, lines));
        }

        let first = paint(name, good);
        if !compressed {
            let mut out = vec![first.to_string()];
            for (held, arrow, lines) in under {
                for (i, line) in lines.iter().enumerate() {
                    out.push(if i == 0 {
                        format!("  {} {}", paint(arrow, held), line)
                    } else {
                        format!("  {}", line)
                    });
                }
            }
            return out;
        }
        if under.is_empty() {
            return vec![first.to_string()];
        }
        let spacer = paint(&" ".repeat(name.len()), good);
        let mut out: Vec<String> = vec![];
        for (held, arrow, lines) in under {
            for (i, line) in lines.iter().enumerate() {
                let lead = if out.is_empty() { &first } else { &spacer };
                let arrow = if i == 0 { arrow } else { "   " };
                out.push(format!("{} {} {}", lead, paint(arrow, held), line));
            }
        }
        out
    }
}

impl ChainView for Tree {
    /// The heading, or nothing when there is nothing to show under it.
    type Shown = Vec<Row>;

    /// The heading shows the want as the component wrote it, so the
    /// resolution should come from `Resolved::want`; every need under it also
    /// shows what the offers for it name through a variable.
    fn walk(agent: Option<&str>, resolution: &Resolution) -> Tree {
        let behavior = Name::new(
            resolution.get_behavior_name(),
            resolution.get_bound().to_vec(),
        );
        Tree {
            component: agent.map(str::to_string),
            top: Some(need_node(behavior, resolution)),
        }
    }

    /// The heading stays, and so does what a folded offer for it rests on,
    /// under it: it is the question being asked, not a promise. Everywhere
    /// else [`fold_needs`] has the rule.
    fn without_self_promises(self) -> Tree {
        let Tree { component, top } = self;
        let top = top.and_then(|top| {
            if let What::Need { offered: false, .. } = &top.what {
                return Some(top);
            }
            let children: Vec<Node> = top
                .children
                .into_iter()
                .flat_map(|offer| match fold_offer(component.as_deref(), offer) {
                    Ok(offer) => vec![offer],
                    Err(rests_on) => rests_on,
                })
                .collect();
            (!children.is_empty()).then_some(Node { children, ..top })
        });
        Tree { component, top }
    }

    fn bundled(self) -> Tree {
        Tree {
            top: self.top.map(|top| Node {
                children: bundle(top.children),
                ..top
            }),
            ..self
        }
    }

    fn shown(&self, marking: bool) -> Vec<Row> {
        let Some(top) = &self.top else {
            return vec![];
        };
        let mut row = top.row(marking);
        if let Some(component) = &self.component {
            row.label = format!("{} --> {}", component, row.label);
        }
        vec![row]
    }
}

impl Tree {
    /// The tree as the CLI prints it, what is held in green and what is not
    /// in red: a line per path (`b1 |-> a1 &-> c1 |-> ?`) when `compressed`,
    /// a line per name otherwise. An offer is its agent alone.
    ///
    /// With `marks` the substituted values of every need are marked. The
    /// one at the top is printed for whichever agents want it, so it has what
    /// any agent substituted ([`Marks::any`]).
    pub fn colorized(&self, compressed: bool, marks: Option<&Marks>) -> Vec<String> {
        let Some(top) = &self.top else {
            return vec![];
        };
        let What::Need { behavior, .. } = &top.what else {
            return vec![];
        };
        let name = match marks {
            Some(marks) => marks.any(&behavior.text),
            None => behavior.text.clone(),
        };
        top.colorized(&name, compressed, marks.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::{Agent, Behavior};
    use crate::display::{self, ViewOptions};
    use crate::Tracker;

    /// The rows of the view for `resolution`, as `component` needs it.
    fn view_rows(component: &str, resolution: &Resolution, options: ViewOptions) -> Vec<Row> {
        display::shown::<Tree>(Some(component), resolution, options)
    }

    const FOLD_SELF: ViewOptions = ViewOptions {
        fold_self: true,
        ..ViewOptions::PLAIN
    };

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
        let rows = view_rows("b", &tracker.resolved().goal("pa"), ViewOptions::PLAIN);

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
        let rows = view_rows("b", &tracker.resolved().goal("pa"), FOLD_SELF);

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

        let rows = view_rows("b", &tracker.resolved().goal("pa"), FOLD_SELF);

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
            outline(&view_rows("s", &resolution, ViewOptions::PLAIN)),
            "s --> foo\n    OPTION: s\n"
        );
        assert!(view_rows("s", &resolution, FOLD_SELF).is_empty());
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

        let rows = view_rows("s", &tracker.resolved().goal("x"), FOLD_SELF);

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

        let rows = view_rows("s", &tracker.resolved().goal("x"), FOLD_SELF);

        assert_eq!(outline(&rows), "s --> x\n    OPTION: other\n");
    }

    #[test]
    fn unsatisfied_and_error_rows_are_unaffected() {
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("b").with_wants(vec![Behavior::build("pa")]));
        tracker.add_agent(Agent::build("a").with_provides(vec![behavior_with("pa", &["nope"])]));

        for options in [ViewOptions::PLAIN, FOLD_SELF] {
            let rows = view_rows("b", &tracker.resolved().goal("pa"), options);
            assert_eq!(
                outline(&rows),
                "b --> pa\n\
                 \x20   POSSIBLE: a\n\
                 \x20       nope UNSATISFIED\n",
                "fold_self={}",
                options.fold_self
            );
        }
    }

    fn bundled_options() -> ViewOptions {
        ViewOptions {
            bundle: true,
            ..ViewOptions::PLAIN
        }
    }

    /// b wants pa from a, which rests on p1, p2 and p3 from c and on pd,
    /// which d and e both offer; p3 rests on px, which nobody offers.
    fn one_provider_tracker() -> Tracker {
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("b").with_wants(vec![Behavior::build("pa")]));
        tracker.add_agent(
            Agent::build("a").with_provides(vec![behavior_with("pa", &["p1", "p2", "pd", "p3"])]),
        );
        tracker.add_agent(Agent::build("c").with_provides(vec![
            Behavior::build("p1"),
            behavior_with("p2", &["pe"]),
            behavior_with("p3", &["px"]),
        ]));
        tracker.add_agent(Agent::build("d").with_provides(vec![Behavior::build("pd")]));
        tracker.add_agent(
            Agent::build("e").with_provides(vec![Behavior::build("pd"), Behavior::build("pe")]),
        );
        tracker
    }

    #[test]
    fn bundling_groups_sibling_needs_per_provider() {
        let tracker = one_provider_tracker();
        let rows = view_rows("b", &tracker.resolved().goal("pa"), bundled_options());
        assert_eq!(
            outline(&rows),
            "b --> pa\n\
             \x20   POSSIBLE: a\n\
             \x20       POSSIBLE: c \u{2014} p1, p2, p3 \u{2717} \u{00d7}3\n\
             \x20           pe\n\
             \x20               OPTION: e\n\
             \x20           px UNSATISFIED\n\
             \x20       pd\n\
             \x20           OPTION: d\n\
             \x20           OPTION: e\n"
        );
        // The group is marked as not held, because p3 is not.
        assert_eq!(rows[0].children[0].children[0].kind, RowKind::NotHeld);
    }

    #[test]
    fn bundling_off_leaves_the_tree_alone() {
        let tracker = one_provider_tracker();
        let resolution = tracker.resolved().goal("pa");
        let plain = Tree::walk(Some("b"), &resolution).shown(false);
        let off = view_rows(
            "b",
            &resolution,
            ViewOptions {
                bundle: false,
                ..bundled_options()
            },
        );
        assert_eq!(off, plain);
        // A tree with nothing to group comes out the same with it on.
        let tracker = self_condition_tracker();
        let resolution = tracker.resolved().goal("pa");
        assert_eq!(
            view_rows("b", &resolution, bundled_options()),
            view_rows("b", &resolution, ViewOptions::PLAIN)
        );
    }

    /// a's pa rests on p3 and p4 from c; both rest on p5 from d. Grouped
    /// under c, p5 is one need, not two.
    #[test]
    fn bundling_counts_a_shared_condition_once() {
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("b").with_wants(vec![Behavior::build("pa")]));
        tracker
            .add_agent(Agent::build("a").with_provides(vec![behavior_with("pa", &["p3", "p4"])]));
        tracker.add_agent(Agent::build("c").with_provides(vec![
            behavior_with("p3", &["p5"]),
            behavior_with("p4", &["p5"]),
        ]));
        tracker.add_agent(Agent::build("d").with_provides(vec![Behavior::build("p5")]));

        let rows = view_rows("b", &tracker.resolved().goal("pa"), bundled_options());
        assert_eq!(
            outline(&rows),
            "b --> pa\n\
             \x20   OPTION: a\n\
             \x20       OPTION: c \u{2014} p3, p4 \u{00d7}2\n\
             \x20           p5\n\
             \x20               OPTION: d\n"
        );
    }

    fn iam_tracker() -> Tracker {
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("AWSSM").with_provides(vec![behavior_with(
            "Read Secret Contents {{secret_name}} by {{application}}",
            &[
                "{{application}} has IAM role {{approle}}",
                "IAM access granted for reading Secret {{secret_name}} to {{approle}}",
            ],
        )
        .with_for_some(vec!["approle".into()])]));
        tracker.add_agent(Agent::build("infrateam").with_provides(vec![behavior_with(
            "IAM access granted for reading Secret {{secret_name}} to {{approle}}",
            &["Design approval access to Secret {{secret_name}} for {{application}}"],
        )
        .with_for_some(vec!["application".into()])]));
        tracker.add_agent(Agent::build("manager").with_provides(vec![Behavior::build(
            "Design approval access to Secret appsecret for appname",
        )]));
        tracker.add_agent(
            Agent::build("appname")
                .with_wants(vec![Behavior::build(
                    "Read Secret Contents appsecret by {{!self}}",
                )])
                .with_provides(vec![Behavior::build("{{!self}} has IAM role approle")]),
        );
        tracker
    }

    #[test]
    fn marking_wraps_substituted_values_and_changes_nothing_else() {
        let tracker = iam_tracker();
        let want = "Read Secret Contents appsecret by appname";
        let resolution = tracker.resolved().want("appname", want);
        let off = ViewOptions::PLAIN;
        let on = ViewOptions {
            mark_bound: true,
            ..off
        };

        let plain = outline(&view_rows("appname", &resolution, off));
        assert!(!plain.contains('<'), "{}", plain);
        assert_eq!(
            plain,
            outline(&view_rows("appname", &tracker.resolved().goal(want), off))
        );

        let marked = outline(&view_rows("appname", &resolution, on));
        for line in [
            "appname --> Read Secret Contents appsecret by <appname>",
            "<appname> has IAM role <approle>",
            "IAM access granted for reading Secret <appsecret> to <approle>",
            "Design approval access to Secret <appsecret> for {{application}}",
        ] {
            assert!(marked.contains(line), "no `{}` in:\n{}", line, marked);
        }
        // Take the marks away (sparing the heading's arrow) and it is the
        // same tree.
        let unmarked = marked
            .replace("-->", "\u{1}")
            .replace(['<', '>'], "")
            .replace('\u{1}', "-->");
        assert_eq!(unmarked, plain);
    }

    const IAM_WANT: &str = "Read Secret Contents appsecret by appname";

    fn iam_options(bundle: bool, mark_bound: bool) -> ViewOptions {
        ViewOptions {
            bundle,
            mark_bound,
            ..ViewOptions::PLAIN
        }
    }

    #[test]
    fn an_offer_for_an_open_need_names_the_behavior_it_keeps() {
        let tracker = iam_tracker();
        let resolution = tracker.resolved().want("appname", IAM_WANT);
        // Nothing in this tree groups, so bundling leaves it as it is.
        for bundle in [false, true] {
            assert_eq!(
                outline(&view_rows("appname", &resolution, iam_options(bundle, false))),
                "appname --> Read Secret Contents appsecret by appname\n\
                 \x20   OPTION: AWSSM\n\
                 \x20       appname has IAM role approle\n\
                 \x20           OPTION: appname\n\
                 \x20       IAM access granted for reading Secret appsecret to approle\n\
                 \x20           OPTION: infrateam\n\
                 \x20               Design approval access to Secret appsecret for {{application}}\n\
                 \x20                   OPTION: manager \u{2014} Design approval access to Secret appsecret for appname\n",
                "bundle={}",
                bundle
            );
            assert_eq!(
                outline(&view_rows("appname", &resolution, iam_options(bundle, true))),
                "appname --> Read Secret Contents appsecret by <appname>\n\
                 \x20   OPTION: AWSSM\n\
                 \x20       <appname> has IAM role <approle>\n\
                 \x20           OPTION: appname\n\
                 \x20       IAM access granted for reading Secret <appsecret> to <approle>\n\
                 \x20           OPTION: infrateam\n\
                 \x20               Design approval access to Secret <appsecret> for {{application}}\n\
                 \x20                   OPTION: manager \u{2014} Design approval access to Secret <appsecret> for <appname>\n",
                "bundle={}",
                bundle
            );
        }
    }

    #[test]
    fn an_offer_that_cannot_be_kept_names_the_behavior_too() {
        // w's gathered row matches a promise resting on something nobody
        // offers.
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("w").with_provides(vec![
            behavior_with("w is fine", &["{{who}} is up"]).with_for_some(vec!["who".into()]),
        ]));
        tracker.add_agent(
            Agent::build("d1").with_provides(vec![behavior_with("{{!self}} is up", &["nope"])]),
        );
        let fine = tracker.resolved().goal("w is fine");
        let resolution = fine.get_unsatisfying_offers()[0].get_resolved_conditions()[0].clone();
        assert_eq!(
            outline(&view_rows("w", &resolution, iam_options(false, false))),
            "w --> {{who}} is up\n\
             \x20   POSSIBLE: d1 \u{2014} d1 is up\n\
             \x20       nope UNSATISFIED\n"
        );
        assert_eq!(
            outline(&view_rows("w", &resolution, iam_options(false, true))),
            "w --> {{who}} is up\n\
             \x20   POSSIBLE: d1 \u{2014} <d1> is up\n\
             \x20       nope UNSATISFIED\n"
        );

        // An offer with no conditions that is not held is the error row.
        let broken = Resolution::new("{{who}} is up").add_unsatisfying_offer(
            Offer::new("d1")
                .answering("d1 is up")
                .with_bound(vec![(0, 2)]),
        );
        assert_eq!(
            outline(&view_rows("w", &broken, iam_options(false, false))),
            "w --> {{who}} is up\n    ERROR: d1 \u{2014} d1 is up\n"
        );
        assert_eq!(
            outline(&view_rows("w", &broken, iam_options(false, true))),
            "w --> {{who}} is up\n    ERROR: d1 \u{2014} <d1> is up\n"
        );
    }

    #[test]
    fn a_grouped_open_need_still_names_the_behavior_kept() {
        // c meets both of a's conditions, one of them through `{{doc}}`.
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("b").with_wants(vec![Behavior::build("pa")]));
        tracker.add_agent(
            Agent::build("a")
                .with_provides(vec![behavior_with("pa", &["p1", "{{doc}} shows usage"])
                    .with_for_some(vec!["doc".into()])]),
        );
        tracker.add_agent(Agent::build("c").with_provides(vec![
            Behavior::build("p1"),
            Behavior::build("{{!self}} shows usage"),
        ]));
        let resolution = tracker.resolved().want("b", "pa");

        assert_eq!(
            outline(&view_rows("b", &resolution, iam_options(false, false))),
            "b --> pa\n\
             \x20   OPTION: a\n\
             \x20       p1\n\
             \x20           OPTION: c\n\
             \x20       {{doc}} shows usage\n\
             \x20           OPTION: c \u{2014} c shows usage\n"
        );
        assert_eq!(
            outline(&view_rows("b", &resolution, iam_options(true, false))),
            "b --> pa\n\
             \x20   OPTION: a\n\
             \x20       OPTION: c \u{2014} p1, {{doc}} shows usage \u{2192} c shows usage \u{00d7}2\n"
        );
        assert_eq!(
            outline(&view_rows("b", &resolution, iam_options(true, true))),
            "b --> pa\n\
             \x20   OPTION: a\n\
             \x20       OPTION: c \u{2014} p1, {{doc}} shows usage \u{2192} <c> shows usage \u{00d7}2\n"
        );
    }

    #[test]
    fn a_contract_without_open_variables_reads_as_it_always_did() {
        // No offer keeps a behavior of its own, so no row gains anything,
        // marking on or off.
        let tracker = one_provider_tracker();
        let resolution = tracker.resolved().want("b", "pa");
        for bundle in [false, true] {
            let off = view_rows("b", &resolution, iam_options(bundle, false));
            assert_eq!(off, view_rows("b", &resolution, iam_options(bundle, true)));
            fn none_kept(nodes: &[Node]) -> bool {
                nodes.iter().all(|n| {
                    n.kept().is_none()
                        && !n.label(false).contains('\u{2192}')
                        && none_kept(&n.children)
                })
            }
            let options = iam_options(bundle, false);
            let tree: Tree = display::folded(Tree::walk(Some("b"), &resolution), options);
            assert!(none_kept(&tree.top.unwrap().children));
        }
        assert_eq!(
            outline(&view_rows("b", &resolution, iam_options(false, false))),
            "b --> pa\n\
             \x20   POSSIBLE: a\n\
             \x20       p1\n\
             \x20           OPTION: c\n\
             \x20       p2\n\
             \x20           OPTION: c\n\
             \x20               pe\n\
             \x20                   OPTION: e\n\
             \x20       pd\n\
             \x20           OPTION: d\n\
             \x20           OPTION: e\n\
             \x20       p3\n\
             \x20           POSSIBLE: c\n\
             \x20               px UNSATISFIED\n"
        );
    }

    #[test]
    fn unneeded_alternatives_fold_out_of_the_rows() {
        // x wants b1: good keeps it, alt offers it on c (kept) and d
        // (nobody's). top is nobody's: p offers it on z1, which az1 keeps
        // and ay1 only offers, and on z2.
        let mut tracker = Tracker::new();
        tracker.add_agent(
            Agent::build("x").with_wants(vec![Behavior::build("b1"), Behavior::build("top")]),
        );
        tracker.add_agent(Agent::build("good").with_provides(vec![Behavior::build("b1")]));
        tracker.add_agent(Agent::build("alt").with_provides(vec![behavior_with("b1", &["c", "d"])]));
        tracker.add_agent(Agent::build("cprov").with_provides(vec![Behavior::build("c")]));
        tracker.add_agent(Agent::build("p").with_provides(vec![behavior_with("top", &["z1", "z2"])]));
        tracker.add_agent(Agent::build("az1").with_provides(vec![Behavior::build("z1")]));
        tracker.add_agent(Agent::build("ay1").with_provides(vec![behavior_with("z1", &["y1"])]));

        let off = iam_options(false, false);
        let on = ViewOptions {
            fold_alternatives: true,
            ..off
        };

        let b1 = tracker.resolved().want("x", "b1");
        let full = outline(&view_rows("x", &b1, off));
        assert!(full.contains("alt"), "{}", full);
        assert!(full.contains("cprov"), "{}", full);
        let folded = view_rows("x", &b1, on);
        // exactly the rows of the folded tree, so the view and its export
        // (both made from these rows) agree
        assert_eq!(
            folded,
            view_rows("x", &b1.clone().without_unneeded_alternatives(), off)
        );
        let text = outline(&folded);
        assert!(text.starts_with("x --> b1\n"), "{}", text);
        assert!(text.contains("good"), "{}", text);
        for gone in ["alt", "cprov", "UNSATISFIED"] {
            assert!(!text.contains(gone), "`{}` in:\n{}", gone, text);
        }
        assert_eq!(text.lines().count(), 2, "{}", text);

        // An unsatisfied want keeps its offers; the kept condition inside
        // it loses the offer that fails.
        let top = tracker.resolved().want("x", "top");
        let full = outline(&view_rows("x", &top, off));
        assert!(full.contains("ay1"), "{}", full);
        let text = outline(&view_rows("x", &top, on));
        assert!(!text.contains("ay1"), "{}", text);
        assert!(!text.contains("y1"), "{}", text);
        for kept in ["POSSIBLE: p", "az1", "z2 UNSATISFIED"] {
            assert!(text.contains(kept), "no `{}` in:\n{}", kept, text);
        }
        assert_eq!(text.lines().count(), full.lines().count() - 2, "{}", full);

        // Bundling runs on what is left.
        let bundled = ViewOptions { bundle: true, ..on };
        assert_eq!(
            view_rows("x", &b1, bundled),
            view_rows(
                "x",
                &b1.clone().without_unneeded_alternatives(),
                ViewOptions { bundle: true, ..off }
            )
        );
    }

    /// a keeps `x` for itself, on `y` from c; b offers `x` too, on `tape`
    /// which nobody offers, and `after` from d comes after it. `x` is also
    /// what a wants itself.
    fn self_offer_beside_another() -> Tracker {
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("w").with_wants(vec![Behavior::build("top")]));
        tracker.add_agent(
            Agent::build("a")
                .with_wants(vec![Behavior::build("x")])
                .with_provides(vec![
                    behavior_with("top", &["x", "after"]),
                    behavior_with("x", &["y"]),
                ]),
        );
        tracker.add_agent(Agent::build("b").with_provides(vec![behavior_with("x", &["tape"])]));
        tracker.add_agent(Agent::build("c").with_provides(vec![Behavior::build("y")]));
        tracker.add_agent(Agent::build("d").with_provides(vec![Behavior::build("after")]));
        tracker
    }

    #[test]
    fn what_a_folded_offer_rests_on_comes_right_after_a_need_others_offer() {
        let tracker = self_offer_beside_another();
        let rows = view_rows("w", &tracker.resolved().goal("top"), FOLD_SELF);
        assert_eq!(
            outline(&rows),
            "w --> top\n\
             \x20   OPTION: a\n\
             \x20       x\n\
             \x20           POSSIBLE: b\n\
             \x20               tape UNSATISFIED\n\
             \x20       y\n\
             \x20           OPTION: c\n\
             \x20       after\n\
             \x20           OPTION: d\n"
        );
        // Held as it was, though the offer still shown does not keep it.
        let x = &rows[0].children[0].children[0];
        assert_eq!(x.kind, RowKind::Held);
        assert_eq!(x.children[0].kind, RowKind::NotHeld);
    }

    #[test]
    fn at_the_top_what_a_folded_offer_rests_on_stays_under_the_heading() {
        let tracker = self_offer_beside_another();
        let rows = view_rows("a", &tracker.resolved().want("a", "x"), FOLD_SELF);
        assert_eq!(
            outline(&rows),
            "a --> x\n\
             \x20   y\n\
             \x20       OPTION: c\n\
             \x20   POSSIBLE: b\n\
             \x20       tape UNSATISFIED\n"
        );
    }

    #[test]
    fn a_chain_of_self_promises_is_folded_to_the_last() {
        // a keeps x on y, y on z and gone, all for itself; b offers y too.
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("a").with_provides(vec![
            behavior_with("top", &["x"]),
            behavior_with("x", &["y"]),
            behavior_with("y", &["z", "gone"]),
            Behavior::build("z"),
        ]));
        tracker.add_agent(Agent::build("b").with_provides(vec![Behavior::build("y")]));
        let rows = view_rows("w", &tracker.resolved().goal("top"), FOLD_SELF);
        assert_eq!(
            outline(&rows),
            "w --> top\n\
             \x20   OPTION: a\n\
             \x20       y\n\
             \x20           OPTION: b\n\
             \x20       gone UNSATISFIED\n"
        );
    }

    #[test]
    fn a_need_marked_two_ways_is_counted_once_with_both_marks() {
        let tracker = crate::test_contracts::load(crate::test_contracts::REACHED_TWICE);
        let page = tracker.resolved().want("w", "page");
        let shown = |fold_self: bool, mark_bound: bool| {
            let options = ViewOptions {
                fold_self,
                ..iam_options(true, mark_bound)
            };
            outline(&view_rows("w", &page, options))
        };
        assert_eq!(
            shown(true, false),
            "w --> page\n\
             \x20   OPTION: web\n\
             \x20       OPTION: z \u{2014} z is up, z is ok \u{00d7}2\n"
        );
        assert_eq!(
            shown(true, true),
            "w --> page\n\
             \x20   OPTION: web\n\
             \x20       OPTION: z \u{2014} <z> is up, <z> is ok \u{00d7}2\n"
        );
        // Not folded, the two stand in lists of their own and stay apart.
        assert_eq!(
            shown(false, true),
            "w --> page\n\
             \x20   OPTION: web\n\
             \x20       z is up\n\
             \x20           OPTION: z\n\
             \x20       inner\n\
             \x20           OPTION: web\n\
             \x20               OPTION: z \u{2014} <z> is up, <z> is ok \u{00d7}2\n"
        );
    }

    #[test]
    fn what_grouped_needs_share_is_shown_once_with_the_marks_of_each() {
        // c's p1 names d outright and p2 finds it, so what they rest on
        // differs by its marks alone: two needs, then a group of two.
        for (other, plain, marked) in [
            (
                "checked",
                "d is on\n                OPTION: d\n            \
                 d is checked\n                OPTION: e",
                "<d> is on\n                OPTION: d\n            \
                 <d> is checked\n                OPTION: e",
            ),
            (
                "off",
                "OPTION: d \u{2014} d is on, d is off \u{00d7}2",
                "OPTION: d \u{2014} <d> is on, <d> is off \u{00d7}2",
            ),
        ] {
            let of = |v: &str| [format!("{} is on", v), format!("{} is {}", v, other)];
            let mut tracker = Tracker::new();
            tracker.add_agent(
                Agent::build("a").with_provides(vec![behavior_with("pa", &["p1", "p2"])]),
            );
            tracker.add_agent(Agent::build("c").with_provides(vec![
                Behavior::build("p1").with_conditions(of("d").to_vec()),
                Behavior::build("p2")
                    .with_conditions(of("{{v}}").to_vec())
                    .with_for_some(vec!["v".into()]),
            ]));
            tracker.add_agent(Agent::build("d").with_provides(vec![
                Behavior::build("d is on"),
                Behavior::build("d is off"),
            ]));
            tracker
                .add_agent(Agent::build("e").with_provides(vec![Behavior::build("d is checked")]));
            let resolution = tracker.resolved().goal("pa");
            let shown = |mark| outline(&view_rows("b", &resolution, iam_options(true, mark)));
            let expected = |under: &str| {
                format!(
                    "b --> pa\n    OPTION: a\n        OPTION: c \u{2014} p1, p2 \u{00d7}2\n            {}\n",
                    under
                )
            };
            assert_eq!(shown(false), expected(plain));
            assert_eq!(shown(true), expected(marked));
        }
    }

    /// The printed lines without the codes that color them.
    fn uncolored(lines: Vec<String>) -> Vec<String> {
        lines
            .iter()
            .map(|line| {
                let mut parts = line.split('\u{1b}');
                let start = parts.next().unwrap().to_string();
                let rest = parts.map(|part| part.split_once('m').unwrap().1);
                start + &rest.collect::<String>()
            })
            .collect()
    }

    #[test]
    fn a_printed_tree_is_folded_as_the_rows_are_and_lines_up_with_its_marks() {
        let tracker = crate::test_contracts::load(crate::test_contracts::DISPLAY_OPTIONS);
        let marks = Marks::new(&tracker);
        let page = tracker.resolved().want("ann", "ann page");
        let tree: Tree = display::folded(display::walked(None, &page, FOLD_SELF), FOLD_SELF);
        assert_eq!(
            uncolored(tree.colorized(true, Some(&marks))),
            vec![
                "<ann> page |-> web &-> <ann> table |-> data",
                "                   &-> templates |-> mirror &-> tape |-> ?",
                "                   &-> file disk |-> data",
                "                   &-> <web> disk |-> data",
            ]
        );
        assert_eq!(
            uncolored(tree.colorized(false, None)),
            vec![
                "ann page",
                "  |-> web",
                "    &-> ann table",
                "      |-> data",
                "    &-> templates",
                "      |-> mirror",
                "        &-> tape",
                "          |-> ?",
                "    &-> file disk",
                "      |-> data",
                "    &-> web disk",
                "      |-> data",
            ]
        );
    }

    #[test]
    fn a_gathered_need_kept_two_ways_is_two_promises() {
        // web's inner1 and inner2 are folded away, and each leaves a
        // `{{v}} is up` that z keeps by another promise: under inner1 the
        // one that needs inner1 is a loop, and so for inner2.
        let tracker = crate::test_contracts::load(
            r#"kind: Agent
name: w
wants: [{name: page}]
---
kind: Agent
name: web
provides:
- name: page
  conditions: [inner1, inner2, z is ok]
- name: inner1
  forSome: [v]
  conditions: ["{{v}} is up"]
- name: inner2
  forSome: [v]
  conditions: ["{{v}} is up"]
---
kind: Agent
name: o
provides: [{name: inner1}, {name: inner2}]
---
kind: Agent
name: z
provides:
- name: z is ok
- name: abc is up
  conditions: [inner1]
- name: b is up
  conditions: [inner2]
"#,
        );
        let page = tracker.resolved().want("w", "page");
        let options = |mark_bound| ViewOptions {
            fold_self: true,
            fold_alternatives: true,
            ..iam_options(true, mark_bound)
        };
        let group = |mark| {
            let rows = view_rows("w", &page, options(mark));
            let web = &rows[0].children[0];
            let group = web.children.iter().find(|r| r.label.contains(": z"));
            group.unwrap().label.clone()
        };
        assert_eq!(
            group(false),
            "OPTION: z \u{2014} {{v}} is up \u{2192} b is up, \
             {{v}} is up \u{2192} abc is up, z is ok \u{00d7}3"
        );
        assert_eq!(
            group(true),
            "OPTION: z \u{2014} {{v}} is up \u{2192} <b> is up, \
             {{v}} is up \u{2192} <abc> is up, z is ok \u{00d7}3"
        );
        let sequence = display::shown::<crate::diagram::Sequence>(Some("w"), &page, options(false));
        assert!(
            sequence.contains("web ->> z: b is up, abc is up, z is ok \u{00d7}3\n"),
            "{}",
            sequence
        );
    }

    /// `name` with `offer` alone for it, held or not.
    fn sole(name: &str, held: bool, offer: Offer) -> Resolution {
        let need = Resolution::new(name);
        if held {
            need.add_satisfying_offer(offer)
        } else {
            need.add_unsatisfying_offer(offer)
        }
    }

    /// The rows, bundled, for a behavior a offers on `conditions`.
    fn bundled_under_a(conditions: Vec<Resolution>, mark_bound: bool) -> String {
        let top = sole("top", true, Offer::new_conditional("a", conditions));
        let text = outline(&view_rows("w", &top, iam_options(true, mark_bound)));
        let under = text.strip_prefix("w --> top\n    OPTION: a\n").unwrap();
        under.to_string()
    }

    #[test]
    fn a_repeated_row_takes_the_marks_of_what_hangs_far_under_it() {
        // p1 and p2 rest on what reads the same, marked only the second time.
        let twice = |rests_on: &dyn Fn(bool) -> Vec<Resolution>| {
            let p = |name, marked| sole(name, true, Offer::new_conditional("c", rests_on(marked)));
            bundled_under_a(vec![p("p1", false), p("p2", true)], true)
        };
        let spans = |marked: bool| if marked { vec![(0, 1)] } else { vec![] };

        // A name two levels down.
        let deep = |marked: bool| {
            let n = sole("n on", true, Offer::new("f")).with_bound(spans(marked));
            vec![sole("k", true, Offer::new_conditional("e", vec![n]))]
        };
        assert_eq!(
            twice(&deep),
            "\x20       OPTION: c \u{2014} p1, p2 \u{00d7}2\n\
             \x20           k\n\
             \x20               OPTION: e\n\
             \x20                   <n> on\n\
             \x20                       OPTION: f\n"
        );

        // The behavior an offer keeps, on the offer's row.
        let gathered = |marked: bool| {
            let offer = Offer::new("z").answering("b on").with_matched(spans(marked));
            sole("{{v}} on", true, offer)
        };
        assert_eq!(
            twice(&|marked| vec![gathered(marked)]),
            "\x20       OPTION: c \u{2014} p1, p2 \u{00d7}2\n\
             \x20           {{v}} on\n\
             \x20               OPTION: z \u{2014} <b> on\n"
        );

        // The same behavior, on a need of a group.
        let ok = || sole("ok", true, Offer::new("z"));
        let group = "OPTION: z \u{2014} {{v}} on \u{2192} <b> on, ok \u{00d7}2\n";
        assert_eq!(
            twice(&|marked| vec![gathered(marked), ok()]),
            format!(
                "        OPTION: c \u{2014} p1, p2 \u{00d7}2\n            {}",
                group
            )
        );
        assert_eq!(
            bundled_under_a(vec![gathered(false), gathered(true), ok()], true),
            format!("        {}", group)
        );
    }

    #[test]
    fn rows_that_say_different_things_are_not_the_same_row() {
        let name = |text: &str| Name::new(text, vec![]);
        let node = |what: What, held: bool, children: Vec<Node>| Node {
            what,
            held,
            children,
        };
        let need = |text: &str, offered: bool| What::Need {
            behavior: name(text),
            offered,
        };
        let offer = |agent: &str, kept: Option<&str>| What::Offer {
            agent: agent.to_string(),
            kept: kept.map(name),
            conditions_held: Some(true),
        };
        let group = |held: bool, kept: Option<&str>| What::Bundle {
            agent: String::from("z"),
            needs: vec![Grouped {
                behavior: name("x"),
                kept: kept.map(name),
                held,
            }],
        };
        let leaf = |text: &str| node(need(text, false), false, vec![]);
        let pairs = [
            // What the row is.
            (leaf("x"), leaf("y")),
            (
                node(need("x", true), false, vec![]),
                node(need("x", false), false, vec![]),
            ),
            (
                node(offer("z", None), true, vec![]),
                node(offer("y", None), true, vec![]),
            ),
            (
                node(offer("z", Some("b")), true, vec![]),
                node(offer("z", Some("c")), true, vec![]),
            ),
            (
                node(offer("z", Some("b")), true, vec![]),
                node(offer("z", None), true, vec![]),
            ),
            (
                node(group(true, Some("b")), true, vec![]),
                node(group(true, Some("c")), true, vec![]),
            ),
            (
                node(group(true, None), true, vec![]),
                node(group(false, None), true, vec![]),
            ),
            // Whether it is held.
            (
                node(need("x", true), true, vec![]),
                node(need("x", true), false, vec![]),
            ),
            // What hangs under it.
            (
                node(need("x", true), true, vec![leaf("n")]),
                node(need("x", true), true, vec![leaf("m")]),
            ),
            (
                node(need("x", true), true, vec![leaf("n")]),
                node(need("x", true), true, vec![leaf("n"), leaf("m")]),
            ),
        ];
        for (a, b) in &pairs {
            assert!(!a.reads_as(b) && !b.reads_as(a), "{:?}\n{:?}", a, b);
            assert!(a.reads_as(a) && b.reads_as(b));
        }
    }

    #[test]
    fn gathered_needs_kept_two_ways_are_a_group_by_themselves() {
        let gathered = |kept: &str| {
            let offer = Offer::new("z").answering(kept).with_matched(vec![(0, 1)]);
            sole("{{v}} on", true, offer)
        };
        assert_eq!(
            bundled_under_a(vec![gathered("b on"), gathered("c on")], true),
            "\x20       OPTION: z \u{2014} {{v}} on \u{2192} <b> on, \
             {{v}} on \u{2192} <c> on \u{00d7}2\n"
        );
    }

    #[test]
    fn a_need_reached_again_is_held_only_if_it_always_is() {
        let kept = || sole("p1", true, Offer::new("c"));
        let broken = || {
            let gone = vec![Resolution::new("gone")];
            sole("p1", false, Offer::new_conditional("c", gone))
        };
        let p2 = || sole("p2", true, Offer::new("c"));
        let group = "        POSSIBLE: c \u{2014} p1 \u{2717}, p2 \u{00d7}2\n";
        // What it rests on is what it did the first time.
        assert_eq!(bundled_under_a(vec![kept(), broken(), p2()], false), group);
        assert_eq!(
            bundled_under_a(vec![broken(), kept(), p2()], false),
            format!("{}            gone UNSATISFIED\n", group)
        );
    }

    #[test]
    fn what_a_group_rests_on_is_grouped_again() {
        let p = |name: &str, on: &str| {
            let rests_on = vec![sole(on, true, Offer::new("d"))];
            sole(name, true, Offer::new_conditional("c", rests_on))
        };
        assert_eq!(
            bundled_under_a(vec![p("p1", "x1"), p("p2", "x2")], false),
            "\x20       OPTION: c \u{2014} p1, p2 \u{00d7}2\n\
             \x20           OPTION: d \u{2014} x1, x2 \u{00d7}2\n"
        );
    }

    #[test]
    fn an_error_stays_out_of_a_group() {
        let kept = |name: &str| sole(name, true, Offer::new("c"));
        let error = || sole("p3", false, Offer::new("c"));
        assert_eq!(
            bundled_under_a(vec![kept("p1"), error()], false),
            "\x20       p1\n\
             \x20           OPTION: c\n\
             \x20       p3\n\
             \x20           ERROR: c\n"
        );
        assert_eq!(
            bundled_under_a(vec![kept("p1"), error(), kept("p2")], false),
            "\x20       OPTION: c \u{2014} p1, p2 \u{00d7}2\n\
             \x20       p3\n\
             \x20           ERROR: c\n"
        );
    }

    /// Set for the process that prints in color.
    const COLORED: &str = "PRINTED_TREE_COLORED";

    /// Whether this process prints in color, for the test `name` of this
    /// module. That is one setting for the whole process, so the test runs in
    /// one of its own: this test binary, started again for that test alone.
    /// Where this is false, that has run and passed.
    fn in_color(name: &str) -> bool {
        if std::env::var(COLORED).is_ok() {
            colored::control::set_override(true);
            return true;
        }
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg(format!("text::tests::{}", name))
            .env(COLORED, "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&child.stdout);
        let failed = String::from_utf8_lossy(&child.stderr);
        assert!(child.status.success(), "{}\n{}", said, failed);
        assert!(said.contains("1 passed"), "the test did not run: {}", said);
        false
    }

    /// `text` in green, for what is held.
    fn g(text: &str) -> String {
        format!("\u{1b}[32m{}\u{1b}[0m", text)
    }

    /// `text` in red, for what is not.
    fn r(text: &str) -> String {
        format!("\u{1b}[31m{}\u{1b}[0m", text)
    }

    /// `resolution` as the CLI prints it, with nothing folded.
    fn printed(resolution: &Resolution, compressed: bool) -> Vec<String> {
        Tree::walk(None, resolution).colorized(compressed, None)
    }

    #[test]
    fn a_printed_tree_is_green_where_it_is_held_and_red_where_it_is_not() {
        if !in_color("a_printed_tree_is_green_where_it_is_held_and_red_where_it_is_not") {
            return;
        }

        // An offer's arrow says whether it is held, its name whether its
        // conditions are: a1 is not held with nothing wrong under it.
        let c1 = || sole("c1", true, Offer::new("p"));
        let b1 = Resolution::new("b1")
            .add_unsatisfying_offer(Offer::new_conditional("a1", vec![c1()]))
            .add_unsatisfying_offer(Offer::new_conditional(
                "a2",
                vec![c1(), Resolution::new("c2")],
            ));
        assert_eq!(
            printed(&b1, false),
            vec![
                r("b1"),
                format!("  {} {}", r("|->"), g("a1")),
                format!("    {} {}", g("&->"), g("c1")),
                format!("      {} {}", g("|->"), g("p")),
                format!("  {} {}", r("|->"), r("a2")),
                format!("    {} {}", g("&->"), g("c1")),
                format!("      {} {}", g("|->"), g("p")),
                format!("    {} {}", r("&->"), r("c2")),
                format!("      {} {}", r("|->"), r("?")),
            ]
        );
        let c1_line = format!("{} {} {}", g("c1"), g("|->"), g("p"));
        let c2_line = format!("{} {} {}", r("c2"), r("|->"), r("?"));
        assert_eq!(
            printed(&b1, true),
            vec![
                format!("{} {} {} {} {}", r("b1"), r("|->"), g("a1"), g("&->"), c1_line),
                format!("{} {} {} {} {}", r("  "), r("|->"), r("a2"), g("&->"), c1_line),
                format!("{} {} {} {} {}", r("  "), r("   "), r("  "), r("&->"), c2_line),
            ]
        );

        // a keeps top on x, which b keeps and a itself does not, for want of
        // y. Folded, y stands beside x; a's conditions held all the same.
        let y = vec![Resolution::new("y")];
        let x = sole("x", true, Offer::new("b"))
            .add_unsatisfying_offer(Offer::new_conditional("a", y));
        let top = sole("top", true, Offer::new_conditional("a", vec![x]));
        let tree: Tree = display::folded(Tree::walk(None, &top), FOLD_SELF);
        assert_eq!(
            tree.colorized(false, None),
            vec![
                g("top"),
                format!("  {} {}", g("|->"), g("a")),
                format!("    {} {}", g("&->"), g("x")),
                format!("      {} {}", g("|->"), g("b")),
                format!("    {} {}", r("&->"), r("y")),
                format!("      {} {}", r("|->"), r("?")),
            ]
        );
    }

    #[test]
    fn a_printed_tree_has_a_line_per_path_when_compressed() {
        if !in_color("a_printed_tree_has_a_line_per_path_when_compressed") {
            return;
        }
        // One offer that asks for nothing, and none at all.
        assert_eq!(
            printed(&sole("b1", true, Offer::new("a1")), true),
            vec![format!("{} {} {}", g("b1"), g("|->"), g("a1"))]
        );
        assert_eq!(
            printed(&Resolution::new("b1"), true),
            vec![format!("{} {} {}", r("b1"), r("|->"), r("?"))]
        );

        // An offer on one condition, not held and held.
        let unmet = Offer::new_conditional("a1", vec![Resolution::new("b2")]);
        assert_eq!(
            printed(&sole("b1", false, unmet), true),
            vec![format!(
                "{} {} {} {} {} {} {}",
                r("b1"),
                r("|->"),
                r("a1"),
                r("&->"),
                r("b2"),
                r("|->"),
                r("?")
            )]
        );
        let b2 = || sole("b2", true, Offer::new("a2"));
        assert_eq!(
            printed(
                &sole("b1", true, Offer::new_conditional("a1", vec![b2()])),
                true
            ),
            vec![format!(
                "{} {} {} {} {} {} {}",
                g("b1"),
                g("|->"),
                g("a1"),
                g("&->"),
                g("b2"),
                g("|->"),
                g("a2")
            )]
        );

        // On one of each: the second line has blanks for what the first says.
        let mixed = Offer::new_conditional("a1", vec![b2(), Resolution::new("b3")]);
        assert_eq!(
            printed(&sole("b1", false, mixed), true),
            vec![
                format!(
                    "{} {} {} {} {} {} {}",
                    r("b1"),
                    r("|->"),
                    r("a1"),
                    g("&->"),
                    g("b2"),
                    g("|->"),
                    g("a2")
                ),
                format!(
                    "{} {} {} {} {} {} {}",
                    r("  "),
                    r("   "),
                    r("  "),
                    r("&->"),
                    r("b3"),
                    r("|->"),
                    r("?")
                ),
            ]
        );
    }

    #[test]
    fn a_printed_tree_has_a_line_per_name_otherwise() {
        if !in_color("a_printed_tree_has_a_line_per_name_otherwise") {
            return;
        }
        assert_eq!(
            printed(&sole("b1", true, Offer::new("a1")), false),
            vec![g("b1"), format!("  {} {}", g("|->"), g("a1"))]
        );
        assert_eq!(
            printed(&Resolution::new("b1"), false),
            vec![r("b1"), format!("  {} {}", r("|->"), r("?"))]
        );

        let a1_on = |conditions: Vec<Resolution>| {
            let offer = Offer::new_conditional("a1", conditions);
            printed(&sole("b1", false, offer), false)
        };
        assert_eq!(
            a1_on(vec![Resolution::new("b2")]),
            vec![
                r("b1"),
                format!("  {} {}", r("|->"), r("a1")),
                format!("    {} {}", r("&->"), r("b2")),
                format!("      {} {}", r("|->"), r("?")),
            ]
        );
        assert_eq!(
            a1_on(vec![Resolution::new("b2"), Resolution::new("b3")]),
            vec![
                r("b1"),
                format!("  {} {}", r("|->"), r("a1")),
                format!("    {} {}", r("&->"), r("b2")),
                format!("      {} {}", r("|->"), r("?")),
                format!("    {} {}", r("&->"), r("b3")),
                format!("      {} {}", r("|->"), r("?")),
            ]
        );
        assert_eq!(
            a1_on(vec![
                sole("b2", true, Offer::new("a2")),
                Resolution::new("b3")
            ]),
            vec![
                r("b1"),
                format!("  {} {}", r("|->"), r("a1")),
                format!("    {} {}", g("&->"), g("b2")),
                format!("      {} {}", g("|->"), g("a2")),
                format!("    {} {}", r("&->"), r("b3")),
                format!("      {} {}", r("|->"), r("?")),
            ]
        );
    }
}
