//! PromiseGraphView component - edge-as-promise graph rendered with Cytoscape + dagre.
//!
//! Agents are nodes; every promise is an agent-to-agent edge labeled with its
//! behavior. Unresolvable behaviors appear as dashed "missing" ghost nodes.
//! The folding rules in `promise_tracker::fold` run between the walk and the
//! canvas: collectives and scratch groups are marked, parallel promises become
//! one line, and self promises stay inside their node. `promise_tracker::display`
//! has the stages in their order; [`graph_stages`] memoizes them.

use leptos::prelude::*;
use promise_tracker::display::{graph_folded, graph_labelled, graph_walked, marks_for};
use promise_tracker::fold::{FoldedEdge, FoldedGraph, FoldedNode, FoldedWant, GroupSpec};
use promise_tracker::Tracker;
use serde::Serialize;
use wasm_bindgen::prelude::*;
use web_sys::CustomEvent;

#[cfg(test)]
use super::display_options::shared_tests::ran;
use super::display_options::ViewOptions;
use super::view_frame::ViewFrame;
use crate::utils::{generated_at, slugify};

// JS interop for the cytoscape glue in index.html
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_name = create_promise_graph)]
    fn js_create_promise_graph(container_id: &str, nodes: JsValue, edges: JsValue);

    #[wasm_bindgen(js_name = destroy_promise_graph)]
    fn js_destroy_promise_graph(container_id: &str);

    #[wasm_bindgen(js_name = focus_promise_graph)]
    fn js_focus_promise_graph(container_id: &str, agent: &str, behavior: &str);

    #[wasm_bindgen(js_name = reset_promise_graph)]
    fn js_reset_promise_graph(container_id: &str);

    #[wasm_bindgen(js_name = export_promise_graph)]
    fn js_export_promise_graph(container_id: &str, meta: JsValue) -> JsValue;

    #[wasm_bindgen(js_name = refit_promise_graph)]
    fn js_refit_promise_graph(container_id: &str);

    #[wasm_bindgen(js_name = selected_promise_graph_nodes)]
    fn js_selected_promise_graph_nodes(container_id: &str) -> JsValue;

    #[wasm_bindgen(js_name = unselect_promise_graph_nodes)]
    fn js_unselect_promise_graph_nodes(container_id: &str);
}

/// What the exported page shows above the graph. The unsatisfied list is
/// passed rather than re-derived in JS: it comes from `resolution.is_satisfied()`
/// per want, which is not the same as filtering edges by `satisfied`.
#[derive(Serialize)]
struct GraphExportMeta {
    title: String,
    subtitle: String,
    unsatisfied: Vec<FoldedWant>,
}

/// What an unsatisfied want's chip says on the status strip. A click looks
/// for the plain behavior on the canvas, whatever the chip says.
fn chip_text(want: &FoldedWant) -> String {
    format!(
        "{} ✗ {}",
        want.agent,
        want.label.as_deref().unwrap_or(&want.behavior)
    )
}

/// What the view reads of [`graph_stages`].
#[derive(Clone, Copy)]
struct GraphStages {
    /// The graph after the last stage. The status strip reads it.
    labelled: Memo<FoldedGraph>,
    /// The nodes and lines of `labelled`: all that the canvas is given.
    drawn: Memo<(Vec<FoldedNode>, Vec<FoldedEdge>)>,
}

/// One simulation's Overview, with a memo for each stage. Each reads the
/// switches it needs and no other, so that one that is flipped repeats nothing
/// before it; and a stage that comes out the same as it was repeats nothing
/// after it.
fn graph_stages(
    tracker: Signal<Option<Tracker>>,
    options: Signal<ViewOptions>,
    groups: Signal<Vec<GroupSpec>>,
) -> GraphStages {
    let walk_options = Memo::new(move |_| options.get().for_walk());
    let fold_options = Memo::new(move |_| options.get().for_fold());
    let label_options = Memo::new(move |_| options.get().for_labels());

    // The walk is the expensive half. Of the display options only "Unneeded
    // alternatives" reaches into it, since that one folds the resolution
    // before it is drawn.
    let walked = Memo::new(move |_| {
        #[cfg(test)]
        ran("walk");
        let options = walk_options.get();
        tracker
            .get()
            .map(|t| graph_walked(&t, options))
            .unwrap_or_default()
    });
    let folded = Memo::new(move |_| {
        #[cfg(test)]
        ran("fold");
        tracker
            .get()
            .map(|t| walked.with(|g| graph_folded(g, &t, fold_options.get(), &groups.get())))
            .unwrap_or_default()
    });

    // The marks are read from the whole tracker and not from the graph, so
    // they have a memo of their own: folding another way does not read them
    // again.
    let marks = Memo::new(move |_| {
        #[cfg(test)]
        ran("marks");
        let options = label_options.get();
        tracker.with(|t| t.as_ref().and_then(|t| marks_for(t, options)))
    });
    let labelled = Memo::new(move |_| {
        #[cfg(test)]
        ran("label");
        marks.with(|marks| graph_labelled(folded.get(), marks.as_ref()))
    });

    // PartialEq on what is drawn gates the canvas: a rule that changes
    // nothing on it, or a label that changes only on the status strip, never
    // tells it to draw again, and the panel keeps its layout.
    let drawn = Memo::new(move |_| {
        #[cfg(test)]
        ran("drawn");
        labelled.with(|g| (g.nodes.clone(), g.edges.clone()))
    });

    GraphStages { labelled, drawn }
}

/// Legend for the promise graph
#[component]
fn PromiseGraphLegend() -> impl IntoView {
    view! {
        <div class="promise-network-legend">
            <div class="promise-network-legend-item">
                <span
                    class="promise-network-legend-color"
                    style="background-color: #1976D2;"
                ></span>
                <span>"Agent"</span>
            </div>
            <div class="promise-network-legend-item">
                <span
                    class="promise-network-legend-color"
                    style="background: transparent; border: 2px dashed #C62828;"
                ></span>
                <span>"Missing behavior"</span>
            </div>
            <div class="promise-network-legend-item">
                <span style="color: #2E7D32;">"━━▶"</span>
                <span>"Promise (satisfied)"</span>
            </div>
            <div class="promise-network-legend-item">
                <span style="color: #C62828;">"┅┅▶"</span>
                <span>"Promise (unsatisfied)"</span>
            </div>
            <div class="promise-network-legend-item">
                <span style="color: #2E7D32;">"━━◆"</span>
                <span>"Condition"</span>
            </div>
            <div class="promise-network-legend-item">
                <span style="font-weight: bold;">"\u{00d7}n"</span>
                <span>"Bundle (tap to expand)"</span>
            </div>
            <div class="promise-network-legend-item">
                <span
                    class="promise-network-legend-color"
                    style="background-color: #E3EAF2; border: 1px solid #78909C;"
                ></span>
                <span>"Collective"</span>
            </div>
        </div>
    }
}

/// PromiseGraphView component - displays an interactive edge-as-promise graph
/// with a status strip of unsatisfied wants.
#[component]
pub fn PromiseGraphView(
    #[prop(into)] tracker: Signal<Option<Tracker>>,
    /// Whether a card in error holds the trackers back, so that one missing
    /// or empty is not the last word
    #[prop(into)]
    blocked: Signal<bool>,
    sim_id: String,
    /// The display options shared by every view
    #[prop(into)]
    options: Signal<ViewOptions>,
    /// The reader's scratch groups, shared by every panel
    #[prop(into)]
    groups: Signal<Vec<GroupSpec>>,
    /// Replaces the scratch groups
    on_groups_change: Callback<Vec<GroupSpec>>,
    /// Which simulation this panel belongs to, for the export's header
    sim_label: String,
    /// Adds a SuperAgent card of the given members, active in the given
    /// simulation; an error says why it was not made
    on_superagent_from: Callback<(String, Vec<String>), Result<(), String>>,
    #[prop(optional)] on_edge_select: Option<Callback<(String, String)>>,
) -> impl IntoView {
    // Generate a unique container ID for this instance
    let container_id = format!("promise-graph-{}", sim_id);
    let container_id_for_view = container_id.clone();
    let container_id_for_effect = container_id.clone();
    let container_id_for_cleanup = container_id.clone();
    let container_id_for_strip = container_id.clone();
    let container_id_for_reset = container_id.clone();
    let container_id_for_export = container_id.clone();
    let container_id_for_refit = container_id.clone();
    let container_id_for_group = container_id.clone();
    let container_id_for_superagent = container_id.clone();

    // Make a group of whatever is selected on the canvas. The name comes
    // from a prompt: one question, no form to build for a scratch grouping.
    let make_group = Callback::new(move |_: ()| {
        let selected: Vec<String> = serde_wasm_bindgen::from_value(
            js_selected_promise_graph_nodes(&container_id_for_group),
        )
        .unwrap_or_default();
        let win = web_sys::window().expect("no global window exists");
        if selected.is_empty() {
            let _ = win.alert_with_message(
                "Click the nodes to group first. Each click adds one; click the background to clear.",
            );
            return;
        }
        let Ok(Some(name)) = win.prompt_with_message_and_default(
            "Name for the group",
            &format!("group {}", groups.get_untracked().len() + 1),
        ) else {
            return;
        };
        let name = name.trim().to_string();
        if name.is_empty() {
            return;
        }
        let mut next: Vec<GroupSpec> = groups
            .get_untracked()
            .into_iter()
            .filter(|g| g.name != name)
            .map(|g| GroupSpec {
                // A node is in one group at a time.
                members: g
                    .members
                    .into_iter()
                    .filter(|m| !selected.contains(m))
                    .collect(),
                ..g
            })
            .filter(|g| !g.members.is_empty())
            .collect();
        next.push(GroupSpec {
            name,
            members: selected,
            folded: false,
        });
        on_groups_change.run(next);
    });

    // Write the selection down as a contract: a new card listing the
    // selected nodes as a SuperAgent, active only in this panel's simulation
    // so the others are left as they were.
    let sim_for_superagent = sim_label.clone();
    let make_superagent = Callback::new(move |_: ()| {
        let selected: Vec<String> = serde_wasm_bindgen::from_value(
            js_selected_promise_graph_nodes(&container_id_for_superagent),
        )
        .unwrap_or_default();
        let win = web_sys::window().expect("no global window exists");
        if selected.is_empty() {
            let _ = win.alert_with_message(
                "Click the nodes for the SuperAgent first. Each click adds one; click the background to clear.",
            );
            return;
        }
        match on_superagent_from.run((sim_for_superagent.clone(), selected)) {
            Ok(()) => js_unselect_promise_graph_nodes(&container_id_for_superagent),
            Err(e) => {
                let _ = win.alert_with_message(&e);
            }
        }
    });

    let graph = graph_stages(tracker, options, groups);

    // The status strip's chips, in the export too.
    let unsatisfied_chips = move || graph.labelled.with(|g| g.unsatisfied.clone());

    // Determine the current state for conditional rendering
    let state = Memo::new(move |_| {
        let t = tracker.get();
        match t {
            None if blocked.get() => "blocked",
            Some(ref tracker) if tracker.is_empty() && blocked.get() => "blocked",
            None => "loading",
            Some(ref tracker) if tracker.is_empty() => "empty",
            Some(_) => {
                if graph.drawn.with(|(nodes, _)| nodes.is_empty()) {
                    "no_relationships"
                } else {
                    "ready"
                }
            }
        }
    });

    // Effect to render the graph when data changes AND state is ready
    Effect::new(move |_| {
        let current_state = state.get();
        let (nodes, edges) = graph.drawn.get();
        let id = container_id_for_effect.clone();

        // Only render if state is "ready" (container exists)
        if current_state == "ready" && !nodes.is_empty() {
            // Use double requestAnimationFrame to ensure DOM is fully rendered
            // First RAF waits for Leptos to update the DOM
            // Second RAF waits for the browser to complete the render
            let _ = request_animation_frame(move || {
                let _ = request_animation_frame(move || {
                    let nodes = serde_wasm_bindgen::to_value(&nodes).unwrap_or(JsValue::NULL);
                    let edges = serde_wasm_bindgen::to_value(&edges).unwrap_or(JsValue::NULL);
                    js_create_promise_graph(&id, nodes, edges);
                });
            });
        }
    });

    // Edge tap in the graph dispatches a CustomEvent from JS; forward it to
    // the callback so the parent can navigate to the Detailed view.
    if let Some(cb) = on_edge_select {
        let my_id = container_id.clone();
        let handle = window_event_listener(
            leptos::ev::Custom::<CustomEvent>::new("pt-edge-select"),
            move |ev: CustomEvent| {
                let detail = ev.detail();
                let get = |key: &str| {
                    js_sys::Reflect::get(&detail, &JsValue::from_str(key))
                        .ok()
                        .and_then(|v| v.as_string())
                };
                if get("containerId").as_deref() == Some(my_id.as_str()) {
                    if let (Some(component), Some(behavior)) = (get("component"), get("behavior")) {
                        cb.run((component, behavior));
                    }
                }
            },
        );
        on_cleanup(move || handle.remove());
    }

    // Cleanup on unmount
    on_cleanup(move || {
        js_destroy_promise_graph(&container_id_for_cleanup);
    });

    let sim_for_title = sim_label.clone();
    let sim_for_file = sim_label.clone();
    let frame_title = Signal::derive(move || format!("Overview - Simulation {}", sim_for_title));
    let frame_subtitle = Signal::derive(move || {
        let opts = options.get();
        let mut rules: Vec<&str> = vec![];
        if opts.collectives {
            rules.push("SuperAgents folded");
        }
        if opts.fold_self {
            rules.push("self promises inside");
        }
        if opts.bundle {
            rules.push("bundled");
        }
        // Said only when on, so an export without it reads as it always has.
        if opts.fold_alternatives {
            rules.push("unneeded alternatives folded");
        }
        let folded = if rules.is_empty() {
            "nothing folded".to_string()
        } else {
            rules.join(", ")
        };
        format!(
            "{}{} - generated {}",
            folded,
            if opts.mark_bound { ", bound values marked" } else { "" },
            generated_at()
        )
    });
    let frame_filename =
        Signal::derive(move || format!("promise-tracker-overview-{}", slugify(&sim_for_file)));

    // The page is assembled in the JS glue, where the graph runtime it has to
    // carry a copy of is in scope.
    let export = Callback::new(move |_: ()| {
        let meta = GraphExportMeta {
            title: frame_title.get_untracked(),
            subtitle: frame_subtitle.get_untracked(),
            unsatisfied: untrack(unsatisfied_chips),
        };
        let meta = serde_wasm_bindgen::to_value(&meta).ok()?;
        js_export_promise_graph(&container_id_for_export, meta)
            .as_string()
            .filter(|html| !html.is_empty())
    });

    // Cytoscape measures its container, so it has to be told once the frame has
    // resized it. The observer in the glue catches this too; going through both
    // keeps the graph from showing one unfitted frame on the way.
    let on_maximized = Callback::new(move |_: bool| {
        let id = container_id_for_refit.clone();
        let _ = request_animation_frame(move || {
            let _ = request_animation_frame(move || js_refit_promise_graph(&id));
        });
    });

    view! {
        <ViewFrame
            title=frame_title
            subtitle=frame_subtitle
            filename=frame_filename
            export=export
            on_maximized=on_maximized
            toolbar=move || {
                let id = container_id_for_reset.clone();
                view! {
                    <button
                        class="btn btn-sm btn-outline-primary"
                        style="flex-shrink: 0;"
                        title="Draw a scratch group around the selected nodes. Click nodes to select them."
                        on:click=move |_| make_group.run(())
                    >
                        "Group selected"
                    </button>
                    <button
                        class="btn btn-sm btn-outline-primary"
                        style="flex-shrink: 0;"
                        title="Add a contract card declaring the selected nodes as a new SuperAgent, active in this simulation only. Click nodes to select them."
                        on:click=move |_| make_superagent.run(())
                    >
                        "SuperAgent from selected"
                    </button>
                    <button
                        class="btn btn-sm btn-outline-secondary"
                        style="flex-shrink: 0;"
                        title="Re-run the layout and fit the graph to the panel"
                        on:click=move |_| js_reset_promise_graph(&id)
                    >
                        "Reset view"
                    </button>
                }
            }
        >
        <div class="promise-network-container card-body">
            <Show when=move || state.get() == "loading">
                <div style="padding: 2rem; text-align: center; color: #666;">"Loading..."</div>
            </Show>

            <Show when=move || state.get() == "blocked">
                <div style="padding: 2rem; text-align: center; color: #666;">
                    "Not drawn while a card is in error."
                </div>
            </Show>

            <Show when=move || state.get() == "empty">
                <div style="padding: 2rem; text-align: center; color: #666;">
                    "No contracts defined. Add contracts to see relationships."
                </div>
            </Show>

            <Show when=move || state.get() == "no_relationships">
                <div style="padding: 2rem; text-align: center; color: #666;">
                    "No relationships found."
                </div>
            </Show>

            <Show when=move || state.get() == "ready">
                <PromiseGraphLegend />
                <Show when=move || !groups.get().is_empty()>
                    <div class="scratch-groups">
                        <span class="scratch-groups-head">"Scratch groups"</span>
                        {move || {
                            groups
                                .get()
                                .into_iter()
                                .map(|g| {
                                    let name = g.name.clone();
                                    let count = g.members.len();
                                    let folded = g.folded;
                                    let name_for_fold = name.clone();
                                    let name_for_drop = name.clone();
                                    let title = g.members.join(", ");
                                    view! {
                                        <span class="scratch-group" title=title>
                                            <span class="scratch-group-name">{name}</span>
                                            <span class="scratch-group-count">{format!("{} nodes", count)}</span>
                                            <button
                                                type="button"
                                                class="btn btn-sm btn-link"
                                                on:click=move |_| {
                                                    let next = groups
                                                        .get_untracked()
                                                        .into_iter()
                                                        .map(|mut g| {
                                                            if g.name == name_for_fold {
                                                                g.folded = !g.folded;
                                                            }
                                                            g
                                                        })
                                                        .collect();
                                                    on_groups_change.run(next);
                                                }
                                            >
                                                {if folded { "Open" } else { "Fold" }}
                                            </button>
                                            <button
                                                type="button"
                                                class="btn btn-sm btn-link text-danger"
                                                on:click=move |_| {
                                                    let next = groups
                                                        .get_untracked()
                                                        .into_iter()
                                                        .filter(|g| g.name != name_for_drop)
                                                        .collect();
                                                    on_groups_change.run(next);
                                                }
                                            >
                                                "Ungroup"
                                            </button>
                                        </span>
                                    }
                                })
                                .collect::<Vec<_>>()
                        }}
                        <span class="scratch-groups-note">"Kept in this browser, not in the contract."</span>
                    </div>
                </Show>
                {
                    let strip_id = container_id_for_strip.clone();
                    move || {
                        let unsatisfied = unsatisfied_chips();
                        if unsatisfied.is_empty() {
                            view! {
                                <div style="margin-bottom: 0.5rem; color: #2E7D32; font-size: 0.85em;">
                                    "✓ All wants satisfied"
                                </div>
                            }
                            .into_any()
                        } else {
                            let strip_id = strip_id.clone();
                            view! {
                                <div style="display: flex; flex-wrap: wrap; gap: 0.25rem; margin-bottom: 0.5rem;">
                                    {unsatisfied
                                        .into_iter()
                                        .map(|u| {
                                            let id = strip_id.clone();
                                            let agent = u.agent.clone();
                                            let behavior = u.behavior.clone();
                                            let label = chip_text(&u);
                                            view! {
                                                <button
                                                    class="btn btn-sm btn-outline-danger"
                                                    on:click=move |_| {
                                                        js_focus_promise_graph(&id, &agent, &behavior)
                                                    }
                                                >
                                                    {label}
                                                </button>
                                            }
                                        })
                                        .collect::<Vec<_>>()}
                                </div>
                            }
                            .into_any()
                        }
                    }
                }
                <div id=container_id_for_view.clone() class="promise-graph-canvas"></div>
            </Show>
        </div>
        </ViewFrame>
    }
}

/// Helper function to schedule a callback using requestAnimationFrame
fn request_animation_frame<F>(f: F) -> Result<i32, JsValue>
where
    F: FnOnce() + 'static,
{
    let window = web_sys::window().expect("no global window exists");
    let closure = Closure::once_into_js(f);
    window.request_animation_frame(closure.as_ref().unchecked_ref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::display_options::shared_tests::{runs, tracker, ALL_ON, SWITCHES};
    use promise_tracker::components::{Agent, Behavior};
    use promise_tracker::fold::{fold, mark};
    use promise_tracker::marks::Marks;
    use promise_tracker::promise_graph::promise_graph_with;

    /// Everything up to the canvas.
    const FROM_FOLD: [&str; 4] = ["fold", "label", "drawn", "canvas"];

    /// One panel's stages, with a memo in the place of the effect that draws.
    struct Page {
        tracker: RwSignal<Option<Tracker>>,
        options: RwSignal<ViewOptions>,
        groups: RwSignal<Vec<GroupSpec>>,
        graph: GraphStages,
        canvas: Memo<()>,
        // The signals last as long as it does.
        _owner: Owner,
    }

    impl Page {
        fn new(tracker: Tracker, options: ViewOptions) -> Page {
            let owner = Owner::new();
            owner.set();
            let tracker = RwSignal::new(Some(tracker));
            let options = RwSignal::new(options);
            let groups = RwSignal::new(vec![]);
            let graph = graph_stages(tracker.into(), options.into(), groups.into());
            let canvas = Memo::new(move |_| {
                ran("canvas");
                graph.drawn.with(|_| ())
            });
            let page = Page {
                tracker,
                options,
                groups,
                graph,
                canvas,
                _owner: owner,
            };
            let first = page.after(|_| ());
            assert_eq!(first.len(), 6, "each runs once to begin with: {:?}", first);
            page
        }

        /// The memos that run for `change`, in the order they do. They are
        /// lazy, so the strip and the canvas are read, as the page does.
        fn after(&self, change: impl FnOnce(&Page)) -> Vec<&'static str> {
            runs();
            change(self);
            self.graph.labelled.with_untracked(|_| ());
            self.canvas.get_untracked();
            let ran = runs();
            self.shows_what_the_options_say();
            ran
        }

        fn after_flipping(&self, switch: &str) -> Vec<&'static str> {
            let (_, flip) = SWITCHES.into_iter().find(|(n, _)| *n == switch).unwrap();
            self.after(|page| page.options.update(flip))
        }

        fn shows_what_the_options_say(&self) {
            let (o, groups) = (self.options.get_untracked(), self.groups.get_untracked());
            let t = self.tracker.get_untracked().unwrap();
            let mut graph = fold(&promise_graph_with(&t, o), &t, o, &groups);
            if o.mark_bound {
                graph = mark(graph, &Marks::new(&t));
            }
            assert_eq!(self.graph.labelled.get_untracked(), graph);
            let drawn = (graph.nodes, graph.edges);
            assert_eq!(self.graph.drawn.get_untracked(), drawn);
        }
    }

    #[test]
    fn a_switch_runs_its_own_stage_and_the_ones_after_it() {
        for start in [ViewOptions::PLAIN, ALL_ON] {
            let page = Page::new(tracker(start), start);
            for (switch, runs) in [
                ("collectives", FROM_FOLD.to_vec()),
                ("bundle", FROM_FOLD.to_vec()),
                ("fold_self", FROM_FOLD.to_vec()),
                ("fold_alternatives", [&["walk"], &FROM_FOLD[..]].concat()),
                ("mark_bound", vec!["marks", "label", "drawn", "canvas"]),
            ] {
                // There and back, so each is tried off and on.
                for _ in 0..2 {
                    assert_eq!(page.after_flipping(switch), runs, "{}", switch);
                }
            }
        }
    }

    #[test]
    fn a_stage_that_comes_out_the_same_repeats_nothing_after_it() {
        // One line, so there is nothing to fold and nothing to mark.
        let mut t = Tracker::new();
        t.add_agent(Agent::build("a").with_wants(vec![Behavior::build("b1")]));
        t.add_agent(Agent::build("p").with_provides(vec![Behavior::build("b1")]));
        let page = Page::new(t, ViewOptions::PLAIN);
        for (switch, runs) in [
            ("collectives", vec!["fold"]),
            ("bundle", vec!["fold"]),
            ("fold_self", vec!["fold"]),
            ("fold_alternatives", vec!["walk"]),
            // Whether there are marks to look at has changed, and no label.
            ("mark_bound", vec!["marks", "label"]),
        ] {
            for _ in 0..2 {
                assert_eq!(page.after_flipping(switch), runs, "{}", switch);
            }
        }
    }

    #[test]
    fn a_label_only_the_strip_shows_does_not_reach_the_canvas() {
        // What `a` wants is its own promise, which it cannot keep.
        let mut t = Tracker::new();
        t.add_agent(
            Agent::build("a")
                .with_wants(vec![Behavior::build("{{!self}} is up")])
                .with_provides(vec![
                    Behavior::build("a is up").with_conditions(vec!["power".into()])
                ]),
        );
        let folded = ViewOptions {
            fold_self: true,
            ..ViewOptions::PLAIN
        };
        let page = Page::new(t, folded);
        let strip = || -> Vec<String> {
            let labelled = page.graph.labelled.get_untracked();
            labelled.unsatisfied.iter().map(chip_text).collect()
        };
        assert_eq!(strip(), ["a \u{2717} a is up"]);
        assert_eq!(
            page.after_flipping("mark_bound"),
            ["marks", "label", "drawn"]
        );
        assert_eq!(strip(), ["a \u{2717} <a> is up"]);
    }

    #[test]
    fn a_group_folds_again_and_walks_nothing() {
        let group = |member: &str, folded: bool| GroupSpec {
            name: "readers".to_string(),
            members: vec![member.to_string()],
            folded,
        };
        for start in [ViewOptions::PLAIN, ALL_ON] {
            let page = Page::new(tracker(start), start);
            for folded in [false, true] {
                let ran = page.after(|p| p.groups.set(vec![group("ann", folded)]));
                assert_eq!(ran, FROM_FOLD);
            }
            assert_eq!(page.after(|p| p.groups.set(vec![])), FROM_FOLD);
            // Nobody of that name is in this panel's simulation.
            let ran = page.after(|p| p.groups.set(vec![group("nobody", true)]));
            assert_eq!(ran, ["fold"]);
        }
    }

    #[test]
    fn a_new_tracker_is_read_once_by_each_stage() {
        for start in [ViewOptions::PLAIN, ALL_ON] {
            let page = Page::new(tracker(start), start);
            // Built again from the same contract.
            let mut ran = page.after(|p| p.tracker.set(Some(tracker(start))));
            ran.sort();
            assert_eq!(ran, ["fold", "marks", "walk"]);
            // As the SuperAgents switch has it built, a moment after the flip.
            let mut unfolded = start;
            unfolded.collectives = false;
            page.after_flipping("collectives");
            let mut ran = page.after(|p| p.tracker.set(Some(tracker(unfolded))));
            ran.sort();
            assert_eq!(ran, ["canvas", "drawn", "fold", "label", "marks", "walk"]);
        }
    }
}
