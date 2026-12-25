//! Folding rules for the promise graph.
//!
//! The raw graph from [`crate::promise_graph`] draws every promise as its own
//! line. On a contract of any size the lines are mostly the same few patterns
//! repeated: an agent meeting its own conditions, several promises between
//! the same pair. Each rule here takes one pattern off the canvas and says
//! what it took, so the view can show the count and a reader can turn the
//! rule off. The only agents folded together are the ones the reader asked
//! for: a collective the tracker folds, or a scratch group someone drew.
//!
//! The rules never hide a broken promise's status: a folded self promise that
//! is not kept still counts against its node, and a bundle with a broken
//! promise inside is drawn broken.

use crate::display::ViewOptions;
use crate::marks::Marks;
use crate::promise_graph::{PromiseGraphData, PromiseKind, PromiseNodeKind};
use crate::Tracker;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// A group a reader drew around some agents: part of how they are looking,
/// not part of the contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupSpec {
    pub name: String,
    /// Node ids. Names that are not in the graph are ignored.
    pub members: Vec<String>,
    /// Drawn as one node, with the members' lines rerouted to it. Open, the
    /// members keep their own nodes inside a container.
    pub folded: bool,
}

impl GroupSpec {
    /// The node id a folded group draws as, and the container an open one
    /// draws in.
    pub fn node_id(&self) -> String {
        format!("group:{}", self.name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FoldedNodeKind {
    Agent,
    Collective,
    Missing,
    /// A reader's group, folded to one node.
    Group,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoldedNode {
    pub id: String,
    pub label: String,
    pub kind: FoldedNodeKind,
    /// A collective's members, flattened through nested collectives; a
    /// folded group's member nodes.
    pub members: Vec<String>,
    /// The open group this node is drawn inside, by its container id.
    pub group: Option<String>,
    /// Promises this node makes to itself, folded inside.
    pub own: usize,
    /// How many of those are not kept.
    pub own_unsatisfied: usize,
    /// Promises other agents lean on this node for.
    pub incoming: usize,
}

/// One promise inside a line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoldedPromise {
    pub behavior: String,
    pub kind: PromiseKind,
    pub satisfied: bool,
    /// What to draw in place of `behavior` when substituted values are
    /// marked: `<A1> reads R1`. Set only by [`mark`], and only where it
    /// differs. Never the promise's identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// A line between two agents: one promise, or a bundle of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoldedEdge {
    pub source: String,
    pub target: String,
    pub promises: Vec<FoldedPromise>,
    /// How many of the promises are not kept.
    pub unsatisfied: usize,
    pub label: String,
}

impl FoldedEdge {
    pub fn count(&self) -> usize {
        self.promises.len()
    }
}

/// What the rules took off the canvas, for the panel that controls them.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FoldStats {
    /// Promises in the raw graph.
    pub promises: usize,
    /// Self promises folded into their nodes.
    pub own_folded: usize,
    /// Lines saved by bundling.
    pub bundled_away: usize,
    pub nodes_drawn: usize,
    pub lines_drawn: usize,
}

/// A want nobody keeps, for the status strip above the graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoldedWant {
    pub agent: String,
    pub behavior: String,
    /// What to show in place of `behavior` when substituted values are
    /// marked. Set as [`FoldedPromise::label`] is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FoldedGraph {
    pub nodes: Vec<FoldedNode>,
    pub edges: Vec<FoldedEdge>,
    pub unsatisfied: Vec<FoldedWant>,
    pub stats: FoldStats,
}

impl FoldedGraph {
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

/// The label on a line.
fn edge_label(promises: &[FoldedPromise], unsatisfied: usize) -> String {
    match promises {
        [one] => one.label.clone().unwrap_or_else(|| one.behavior.clone()),
        many if unsatisfied == 0 => format!("\u{00d7}{}", many.len()),
        many => format!("\u{00d7}{} ({}\u{2717})", many.len(), unsatisfied),
    }
}

/// Apply the rules to a raw promise graph.
///
/// The tracker is only consulted for which nodes are collectives and who
/// their members are. Of `options` this reads:
///
/// - `collectives`: a collective's node is marked as one and its members are
///   counted. Whether a collective is folded at all is the tracker's choice
///   ([`Tracker::set_fold_collectives`]); this only labels what it folded.
/// - `fold_self`: promises an agent makes to itself stay inside the node as
///   a count. What they rest on from other agents keeps its line, which starts
///   at the node; and a node with no other lines stays on the canvas.
/// - `bundle`: one line per ordered pair of agents, labelled with the count.
///
/// `groups` are the ones the reader drew. A folded one becomes a node before
/// the other rules run, so its lines bundle like any other node's.
pub fn fold(
    graph: &PromiseGraphData,
    tracker: &Tracker,
    options: ViewOptions,
    groups: &[GroupSpec],
) -> FoldedGraph {
    if graph.is_empty() {
        return FoldedGraph::default();
    }

    let mut stats = FoldStats {
        promises: graph.edges.len(),
        ..FoldStats::default()
    };

    // Nodes, in the raw order.
    let mut nodes: Vec<FoldedNode> = graph
        .nodes
        .iter()
        .map(|n| {
            // An agent or an instance can share its name with a collective
            // that is only a template, and is not that collective.
            let members = if options.collectives
                && n.kind == PromiseNodeKind::Agent
                && tracker.collective_stands_folded(&n.id)
            {
                tracker.collective_members(&n.id).unwrap_or_default()
            } else {
                vec![]
            };
            FoldedNode {
                id: n.id.clone(),
                label: n.label.clone(),
                kind: match n.kind {
                    PromiseNodeKind::Missing => FoldedNodeKind::Missing,
                    PromiseNodeKind::Agent if !members.is_empty() => FoldedNodeKind::Collective,
                    PromiseNodeKind::Agent => FoldedNodeKind::Agent,
                },
                members,
                group: None,
                own: 0,
                own_unsatisfied: 0,
                incoming: 0,
            }
        })
        .collect();

    // Rule: the reader's groups. A folded group replaces its members with
    // one node and reroutes their lines; an open group only marks them.
    // Edge endpoints are mapped through `alias` from here on.
    let mut alias: HashMap<String, String> = HashMap::new();
    for spec in groups {
        let present: Vec<String> = spec
            .members
            .iter()
            .filter(|m| {
                nodes
                    .iter()
                    .any(|n| &n.id == *m && n.kind != FoldedNodeKind::Missing)
            })
            .cloned()
            .collect();
        if present.is_empty() {
            continue;
        }
        let container = spec.node_id();
        if spec.folded {
            nodes.retain(|n| !present.contains(&n.id));
            for m in &present {
                alias.insert(m.clone(), container.clone());
            }
            nodes.push(FoldedNode {
                id: container.clone(),
                label: spec.name.clone(),
                kind: FoldedNodeKind::Group,
                members: present,
                group: None,
                own: 0,
                own_unsatisfied: 0,
                incoming: 0,
            });
        } else {
            for n in nodes.iter_mut() {
                if present.contains(&n.id) {
                    n.group = Some(container.clone());
                }
            }
        }
    }

    let index: HashMap<String, usize> = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id.clone(), i))
        .collect();
    let resolve =
        |id: &String| -> Option<usize> { index.get(alias.get(id).unwrap_or(id)).copied() };

    // Rule: own promises inside. Count every self promise on its node, and
    // drop it from the lines when the rule is on.
    let mut lines: Vec<(usize, usize, FoldedPromise)> = vec![];
    for e in &graph.edges {
        let (Some(s), Some(t)) = (resolve(&e.source), resolve(&e.target)) else {
            continue;
        };
        let promise = FoldedPromise {
            behavior: e.behavior.clone(),
            kind: e.kind,
            satisfied: e.satisfied,
            label: None,
        };
        if s == t {
            nodes[s].own += 1;
            if !e.satisfied {
                nodes[s].own_unsatisfied += 1;
            }
            if options.fold_self {
                stats.own_folded += 1;
                continue;
            }
        } else {
            nodes[t].incoming += 1;
        }
        lines.push((s, t, promise));
    }

    // Rule: bundle parallel promises. Lines are grouped by pair in first-seen
    // order either way, so turning the rule off only splits the groups.
    let mut groups: Vec<((usize, usize), Vec<FoldedPromise>)> = vec![];
    let mut group_index: HashMap<(usize, usize), usize> = HashMap::new();
    for (s, t, p) in lines {
        match group_index.get(&(s, t)) {
            Some(&i) => groups[i].1.push(p),
            None => {
                group_index.insert((s, t), groups.len());
                groups.push(((s, t), vec![p]));
            }
        }
    }
    let mut edges: Vec<FoldedEdge> = vec![];
    for ((s, t), promises) in groups {
        let source = nodes[s].id.clone();
        let target = nodes[t].id.clone();
        if options.bundle {
            let unsatisfied = promises.iter().filter(|p| !p.satisfied).count();
            stats.bundled_away += promises.len() - 1;
            edges.push(FoldedEdge {
                label: edge_label(&promises, unsatisfied),
                source,
                target,
                promises,
                unsatisfied,
            });
        } else {
            for p in promises {
                let unsatisfied = usize::from(!p.satisfied);
                edges.push(FoldedEdge {
                    source: source.clone(),
                    target: target.clone(),
                    label: p.behavior.clone(),
                    promises: vec![p],
                    unsatisfied,
                });
            }
        }
    }

    stats.nodes_drawn = nodes.len();
    stats.lines_drawn = edges.len();

    FoldedGraph {
        nodes,
        edges,
        unsatisfied: graph
            .unsatisfied
            .iter()
            .map(|want| FoldedWant {
                agent: want.agent.clone(),
                behavior: want.behavior.clone(),
                label: None,
            })
            .collect(),
        stats,
    }
}

/// The folded graph with every substituted value marked, for the "Mark:
/// Bound values" option.
///
/// Only what is drawn changes: a promise gains a `label`, a line of one
/// promise is relabelled with it, a missing behavior's node says its marked
/// name, and an unsatisfied want gains a `label` of its own. Ids, `behavior`
/// and everything the canvas selects or looks up by stay as they were. A line
/// shows what either end substituted; an end that is a scratch group stands
/// for every agent ([`Marks::edge`]). An unsatisfied want is shown as its
/// agent wrote it, with nothing a condition of the same agent does with the
/// same text ([`Marks::want`]).
pub fn mark(mut graph: FoldedGraph, marks: &Marks) -> FoldedGraph {
    if marks.is_empty() {
        return graph;
    }
    for node in graph.nodes.iter_mut() {
        if node.kind != FoldedNodeKind::Missing {
            continue;
        }
        if let Some(behavior) = node.id.strip_prefix("missing:") {
            node.label = format!("missing: {}", marks.needed(behavior));
        }
    }
    for edge in graph.edges.iter_mut() {
        for promise in edge.promises.iter_mut() {
            let label = marks.edge(&edge.source, &edge.target, &promise.behavior);
            promise.label = (label != promise.behavior).then_some(label);
        }
        edge.label = edge_label(&edge.promises, edge.unsatisfied);
    }
    for want in graph.unsatisfied.iter_mut() {
        let label = marks.want(&want.agent, &want.behavior);
        want.label = (label != want.behavior).then_some(label);
    }
    graph
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::{Agent, Behavior, SuperAgent};
    use crate::promise_graph::promise_graph;

    /// Every rule on.
    const FOLDED: ViewOptions = ViewOptions {
        bundle: true,
        fold_self: true,
        ..ViewOptions::PLAIN
    };

    fn node<'a>(g: &'a FoldedGraph, id: &str) -> &'a FoldedNode {
        g.nodes
            .iter()
            .find(|n| n.id == id)
            .unwrap_or_else(|| panic!("no node {} in {:#?}", id, g.nodes))
    }

    fn edge<'a>(g: &'a FoldedGraph, source: &str, target: &str) -> &'a FoldedEdge {
        g.edges
            .iter()
            .find(|e| e.source == source && e.target == target)
            .unwrap_or_else(|| panic!("no edge {} -> {} in {:#?}", source, target, g.edges))
    }

    /// Four consumers of one provider, one of them twice, plus a self promise.
    fn sample() -> Tracker {
        let mut t = Tracker::new();
        t.add_agent(Agent::build("p").with_provides(vec![
            Behavior::build("b1"),
            Behavior::build("b2"),
            Behavior::build("own").with_conditions(vec!["b1".into()]),
        ]));
        t.add_agent(Agent::build("q").with_provides(vec![Behavior::build("own2")]));
        for name in ["c1", "c2", "c3"] {
            t.add_agent(Agent::build(name).with_wants(vec![Behavior::build("b1")]));
        }
        t.add_agent(
            Agent::build("c4").with_wants(vec![Behavior::build("b1"), Behavior::build("b2")]),
        );
        t.add_agent(Agent::build("c5").with_wants(vec![Behavior::build("own")]));
        t
    }

    #[test]
    fn empty_graph() {
        let t = Tracker::new();
        let g = fold(&promise_graph(&t), &t, FOLDED, &[]);
        assert!(g.is_empty());
    }

    #[test]
    fn nothing_on_leaves_every_promise_a_line() {
        let t = sample();
        let raw = promise_graph(&t);
        let g = fold(
            &raw,
            &t,
            ViewOptions {
                collectives: false,
                ..ViewOptions::PLAIN
            },
            &[],
        );
        assert_eq!(g.edges.len(), raw.edges.len());
        assert!(g.edges.iter().all(|e| e.count() == 1));
        assert_eq!(g.stats.own_folded, 0);
        assert_eq!(g.stats.bundled_away, 0);
        // The self promise is still counted on its node.
        assert_eq!(node(&g, "p").own, 1);
    }

    #[test]
    fn own_promises_fold_into_the_node() {
        let t = sample();
        let g = fold(
            &promise_graph(&t),
            &t,
            ViewOptions {
                bundle: false,
                ..FOLDED
            },
            &[],
        );
        assert!(g.edges.iter().all(|e| e.source != e.target));
        assert_eq!(g.stats.own_folded, 1);
        let p = node(&g, "p");
        assert_eq!(p.own, 1);
        assert_eq!(p.own_unsatisfied, 0);
        // p is leaned on for b1 x4, b2 x1 and own x1 from others.
        assert_eq!(p.incoming, 6);
    }

    /// a1 wants b1 and keeps it itself, on b2.
    fn keeps_its_own_want() -> Tracker {
        let mut t = Tracker::new();
        t.add_agent(
            Agent::build("a1")
                .with_wants(vec![Behavior::build("b1")])
                .with_provides(vec![
                    Behavior::build("b1").with_conditions(vec!["b2".into()])
                ]),
        );
        t
    }

    #[test]
    fn what_a_folded_own_promise_rests_on_keeps_its_line() {
        let mut t = keeps_its_own_want();
        t.add_agent(Agent::build("a2").with_provides(vec![Behavior::build("b2")]));
        let g = fold(&promise_graph(&t), &t, FOLDED, &[]);
        assert_eq!(node(&g, "a1").own, 1);
        assert_eq!(g.edges.len(), 1);
        assert_eq!(
            edge(&g, "a1", "a2").promises,
            vec![FoldedPromise {
                behavior: "b2".into(),
                kind: PromiseKind::Condition,
                satisfied: true,
                label: None,
            }]
        );
    }

    #[test]
    fn a_want_only_a_broken_own_promise_meets_is_still_said_to_be_unsatisfied() {
        // Nobody promises b2.
        let t = keeps_its_own_want();
        let g = fold(&promise_graph(&t), &t, FOLDED, &[]);
        let ids: Vec<&str> = g.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, vec!["a1", "missing:b2"]);
        let a1 = node(&g, "a1");
        assert_eq!((a1.own, a1.own_unsatisfied), (1, 1));
        assert_eq!(g.edges.len(), 1);
        assert_eq!(edge(&g, "a1", "missing:b2").unsatisfied, 1);
        assert_eq!(
            g.unsatisfied,
            vec![FoldedWant {
                agent: "a1".into(),
                behavior: "b1".into(),
                label: None,
            }]
        );
    }

    #[test]
    fn folding_own_promises_changes_nothing_where_there_are_none() {
        let mut t = Tracker::new();
        t.add_agent(Agent::build("a1").with_wants(vec![Behavior::build("b1")]));
        t.add_agent(Agent::build("a2").with_provides(vec![
            Behavior::build("b1").with_conditions(vec!["b2".into()]),
        ]));
        t.add_agent(Agent::build("a3").with_provides(vec![Behavior::build("b2")]));
        let raw = promise_graph(&t);
        let folding = ViewOptions {
            fold_self: true,
            ..ViewOptions::PLAIN
        };
        // Equal is what keeps the page from laying the graph out again when
        // the switch can change nothing.
        assert_eq!(
            fold(&raw, &t, folding, &[]),
            fold(&raw, &t, ViewOptions::PLAIN, &[])
        );
    }

    #[test]
    fn a_collective_that_only_serves_itself_stays_with_no_line() {
        let mut t = Tracker::new();
        t.add_agent(Agent::build("a1").with_wants(vec![Behavior::build("b1")]));
        t.add_agent(Agent::build("a2").with_provides(vec![Behavior::build("b1")]));
        t.add_superagent(
            SuperAgent::new("sa1".into())
                .with_agent("a1")
                .with_agent("a2"),
        );
        let g = fold(&promise_graph(&t), &t, FOLDED, &[]);
        assert!(g.edges.is_empty());
        assert_eq!(g.nodes.len(), 1);
        assert_eq!(node(&g, "sa1").own, 1);
    }

    #[test]
    fn bundling_makes_one_line_per_pair() {
        let t = sample();
        let g = fold(&promise_graph(&t), &t, FOLDED, &[]);
        let e = edge(&g, "c4", "p");
        assert_eq!(e.count(), 2);
        assert_eq!(e.label, "\u{00d7}2");
        assert_eq!(edge(&g, "c1", "p").label, "b1");
        assert_eq!(g.stats.bundled_away, 1);
    }

    #[test]
    fn a_broken_promise_marks_its_bundle() {
        let mut t = Tracker::new();
        t.add_agent(Agent::build("p").with_provides(vec![
            Behavior::build("ok"),
            Behavior::build("bad").with_conditions(vec!["nothing".into()]),
        ]));
        t.add_agent(
            Agent::build("c").with_wants(vec![Behavior::build("ok"), Behavior::build("bad")]),
        );
        let raw = promise_graph(&t);

        let g = fold(&raw, &t, FOLDED, &[]);
        let e = edge(&g, "c", "p");
        assert_eq!(e.unsatisfied, 1);
        assert_eq!(e.label, "\u{00d7}2 (1\u{2717})");
        // The missing behavior keeps its own line.
        assert_eq!(node(&g, "missing:nothing").kind, FoldedNodeKind::Missing);
        assert!(g.edges.iter().any(|e| e.target == "missing:nothing"));
    }

    #[test]
    fn a_folded_group_is_one_node_with_its_lines_rerouted() {
        let t = sample();
        let group = GroupSpec {
            name: "pair".into(),
            members: vec!["c1".into(), "c4".into(), "nobody".into()],
            folded: true,
        };
        let g = fold(&promise_graph(&t), &t, FOLDED, &[group]);
        assert!(g.nodes.iter().all(|n| n.id != "c1" && n.id != "c4"));
        let pair = node(&g, "group:pair");
        assert_eq!(pair.kind, FoldedNodeKind::Group);
        assert_eq!(pair.members, vec!["c1".to_string(), "c4".to_string()]);
        // c1 -> p (1) and c4 -> p (2) become one bundle from the group.
        let e = edge(&g, "group:pair", "p");
        assert_eq!(e.count(), 3);
        assert!(g.edges.iter().all(|e| e.source != "c1" && e.source != "c4"));
    }

    #[test]
    fn a_folded_group_keeps_inside_lines_as_own() {
        let t = sample();
        let group = GroupSpec {
            name: "providers".into(),
            members: vec!["p".into(), "c5".into()],
            folded: true,
        };
        let g = fold(&promise_graph(&t), &t, FOLDED, &[group]);
        let node_g = node(&g, "group:providers");
        assert_eq!(node_g.kind, FoldedNodeKind::Group);
        // p's self promise plus c5 -> p are now inside the group.
        assert_eq!(node_g.own, 2);
        assert_eq!(g.stats.own_folded, 2);
        // c1 leans on the group now, not on p.
        assert_eq!(edge(&g, "c1", "group:providers").count(), 1);
    }

    #[test]
    fn an_open_group_only_marks_its_members() {
        let t = sample();
        let group = GroupSpec {
            name: "pair".into(),
            members: vec!["c1".into(), "c4".into()],
            folded: false,
        };
        let raw = promise_graph(&t);
        let plain = fold(&raw, &t, FOLDED, &[]);
        let g = fold(&raw, &t, FOLDED, &[group]);
        assert_eq!(g.edges, plain.edges);
        assert_eq!(node(&g, "c1").group.as_deref(), Some("group:pair"));
        assert_eq!(node(&g, "c4").group.as_deref(), Some("group:pair"));
        assert_eq!(node(&g, "c2").group, None);
        assert!(g.nodes.iter().all(|n| n.kind != FoldedNodeKind::Group));
    }

    #[test]
    fn a_collective_is_marked_with_its_members() {
        let mut t = Tracker::new();
        t.add_superagent(
            SuperAgent::new("team".into())
                .with_agent("m1")
                .with_agent("m2"),
        );
        t.add_agent(Agent::build("m1").with_provides(vec![Behavior::build("b1")]));
        t.add_agent(Agent::build("m2").with_provides(vec![Behavior::build("b2")]));
        t.add_agent(Agent::build("c").with_wants(vec![Behavior::build("b1")]));

        let g = fold(&promise_graph(&t), &t, FOLDED, &[]);
        let team = node(&g, "team");
        assert_eq!(team.kind, FoldedNodeKind::Collective);
        assert_eq!(team.members, vec!["m1".to_string(), "m2".to_string()]);

        let g = fold(
            &promise_graph(&t),
            &t,
            ViewOptions {
                collectives: false,
                ..FOLDED
            },
            &[],
        );
        assert_eq!(node(&g, "team").kind, FoldedNodeKind::Agent);
        assert!(node(&g, "team").members.is_empty());

        // Unfolded by the tracker, the members are nodes of their own and
        // there is no collective to mark.
        t.set_fold_collectives(false);
        let g = fold(&promise_graph(&t), &t, FOLDED, &[]);
        assert!(g.nodes.iter().all(|n| n.id != "team"));
        assert_eq!(node(&g, "m1").kind, FoldedNodeKind::Agent);
        assert_eq!(edge(&g, "c", "m1").count(), 1);
    }

    #[test]
    fn an_agent_is_not_marked_as_a_template_of_its_name() {
        let drawn = |t: &Tracker| {
            let g = fold(&promise_graph(t), t, FOLDED, &[]);
            let x = node(&g, "x");
            (x.kind, x.members.clone())
        };
        let mut t = Tracker::new();
        t.add_agent(Agent::build("m").with_provides(vec![Behavior::build("b1")]));
        t.add_agent(Agent::build("x").with_provides(vec![Behavior::build("b2")]));
        t.add_superagent(SuperAgent::new("x".into()).with_agent("m"));
        t.add_agent(Agent::build("c").with_wants(vec![Behavior::build("b2")]));

        // The collective stands, and the agent `x` is merged into it.
        let collective = (FoldedNodeKind::Collective, vec!["m".to_string()]);
        assert_eq!(drawn(&t), collective);

        // Now it is folded into another, and only the agent `x` stands.
        t.add_superagent(SuperAgent::new("top".into()).with_agent("x"));
        for fold in [true, false] {
            t.set_fold_collectives(fold);
            assert_eq!(drawn(&t), (FoldedNodeKind::Agent, vec![]));
        }
    }

    #[test]
    fn mark_relabels_what_is_drawn_and_nothing_else() {
        use crate::promise_graph::promise_graph;
        let tracker = crate::marks::tracker(crate::marks::IAM);
        let marks = Marks::new(&tracker);
        let plain = fold(&promise_graph(&tracker), &tracker, ViewOptions::PLAIN, &[]);
        let marked = mark(plain.clone(), &marks);

        let labels = |g: &FoldedGraph| -> Vec<(String, String, String)> {
            g.edges
                .iter()
                .map(|e| (e.source.clone(), e.target.clone(), e.label.clone()))
                .collect()
        };
        let has = |g: &FoldedGraph, s: &str, t: &str, l: &str| {
            assert!(
                labels(g).contains(&(s.to_string(), t.to_string(), l.to_string())),
                "no {} -> {}: {} in {:#?}",
                s,
                t,
                l,
                labels(g)
            )
        };
        has(&plain, "AWSSM", "appname", "appname has IAM role approle");
        has(
            &marked,
            "appname",
            "AWSSM",
            "Read Secret Contents <appsecret> by <appname>",
        );
        has(
            &marked,
            "AWSSM",
            "appname",
            "<appname> has IAM role <approle>",
        );
        has(
            &marked,
            "AWSSM",
            "infrateam",
            "IAM access granted for reading Secret <appsecret> to <approle>",
        );
        has(
            &marked,
            "infrateam",
            "manager",
            "Design approval access to Secret <appsecret> for <appname>",
        );

        // Identity is untouched: strip the labels and it is the same graph.
        let mut stripped = marked.clone();
        for (edge, was) in stripped.edges.iter_mut().zip(&plain.edges) {
            for promise in edge.promises.iter_mut() {
                assert!(promise.label.is_some());
                promise.label = None;
            }
            edge.label = was.label.clone();
        }
        assert_eq!(stripped, plain);
    }

    #[test]
    fn mark_leaves_a_bundle_count_and_names_a_missing_behavior() {
        use crate::promise_graph::promise_graph;
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("a1").with_wants(vec![
            Behavior::build("{{!self}} is fed"),
            Behavior::build("{{!self}} is up"),
            Behavior::build("{{!self}} is nowhere"),
        ]));
        tracker.add_agent(Agent::build("a2").with_provides(vec![
            Behavior::build("a1 is fed"),
            Behavior::build("a1 is up"),
        ]));
        let marks = Marks::new(&tracker);
        let graph = mark(
            fold(&promise_graph(&tracker), &tracker, FOLDED, &[]),
            &marks,
        );

        let bundle = edge(&graph, "a1", "a2");
        assert_eq!(bundle.label, "\u{00d7}2");
        assert_eq!(
            bundle
                .promises
                .iter()
                .map(|p| (p.behavior.as_str(), p.label.as_deref()))
                .collect::<Vec<_>>(),
            vec![
                ("a1 is fed", Some("<a1> is fed")),
                ("a1 is up", Some("<a1> is up"))
            ]
        );
        let ghost = node(&graph, "missing:a1 is nowhere");
        assert_eq!(ghost.label, "missing: <a1> is nowhere");
        assert_eq!(
            edge(&graph, "a1", "missing:a1 is nowhere").label,
            "<a1> is nowhere"
        );
    }

    #[test]
    fn mark_with_nothing_substituted_changes_nothing() {
        use crate::promise_graph::promise_graph;
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("a1").with_wants(vec![Behavior::build("b1")]));
        tracker.add_agent(Agent::build("a2").with_provides(vec![Behavior::build("b1")]));
        let graph = fold(&promise_graph(&tracker), &tracker, FOLDED, &[]);
        assert_eq!(mark(graph.clone(), &Marks::new(&tracker)), graph);
        assert!(!serde_json::to_string(&graph)
            .unwrap()
            .contains("\"label\":null"));
    }

    /// What two options show together, on the display options' contract.
    #[test]
    fn own_promises_fold_with_alternatives_and_with_bundle() {
        let t = crate::test_contracts::load(crate::test_contracts::DISPLAY_OPTIONS);
        let shown = |fold_alternatives: bool, bundle: bool| -> String {
            let options = ViewOptions {
                fold_alternatives,
                bundle,
                ..FOLDED
            };
            let raw = crate::promise_graph::promise_graph_with(&t, options);
            let g = fold(&raw, &t, options, &[]);
            let nodes = g.nodes.iter().map(|n| format!("{} +{} own", n.id, n.own));
            let edges = g
                .edges
                .iter()
                .map(|e| format!("{} -> {}: {}", e.source, e.target, e.label));
            nodes.chain(edges).collect::<Vec<_>>().join("\n")
        };
        assert_eq!(
            shown(true, false),
            "\
            ann +0 own\n\
            data +0 own\n\
            missing:tape +0 own\n\
            web +1 own\n\
            ann -> missing:tape: tape\n\
            ann -> web: ann page\n\
            web -> data: ann table\n\
            web -> data: file disk\n\
            web -> data: web disk"
        );
        assert_eq!(
            shown(false, true),
            "\
            ann +0 own\n\
            data +0 own\n\
            mirror +0 own\n\
            missing:tape +0 own\n\
            web +1 own\n\
            ann -> missing:tape: tape\n\
            ann -> web: ann page\n\
            mirror -> missing:tape: tape\n\
            web -> data: \u{d7}3\n\
            web -> mirror: templates"
        );
    }
}
