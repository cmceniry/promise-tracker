use leptos::prelude::*;
use promise_tracker::diagram::{diagram_with, DiagramOptions};
use promise_tracker::Tracker;
use wasm_bindgen::prelude::*;

use super::display_options::{focus_subtitle, ViewOptions};
use super::view_frame::ViewFrame;
use crate::utils::{generated_at, html_document, slugify};

// JS interop for Mermaid rendering
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_name = render_mermaid, catch)]
    async fn js_render_mermaid(source: &str) -> Result<JsValue, JsValue>;
}

/// Mermaid rendering state
#[derive(Clone, PartialEq)]
enum MermaidState {
    Loading,
    Success(String),
    Error(String),
    Empty,
}

/// Component for rendering Mermaid diagrams.
///
/// Renders Mermaid DSL source to SVG using the Mermaid.js library.
#[component]
fn Mermaid(
    #[prop(into)] source: Signal<String>,
    /// Hands the rendered SVG to the parent, or None while there is not one
    #[prop(optional)]
    on_svg: Option<Callback<Option<String>>>,
) -> impl IntoView {
    let report = move |svg: Option<String>| {
        if let Some(cb) = on_svg {
            cb.run(svg);
        }
    };
    // Track the rendering state
    let (state, set_state) = signal(MermaidState::Loading);

    // Store the last source to show in error details
    let (last_source, set_last_source) = signal(String::new());

    // Effect to render when source changes
    Effect::new(move |_| {
        let src = source.get();
        set_last_source.set(src.clone());

        if src.is_empty() {
            set_state.set(MermaidState::Empty);
            report(None);
            return;
        }

        set_state.set(MermaidState::Loading);
        report(None);

        // Spawn async task to render the diagram
        leptos::task::spawn_local(async move {
            match js_render_mermaid(&src).await {
                Ok(result) => {
                    let svg = result.as_string().unwrap_or_default();
                    if svg.is_empty() {
                        set_state.set(MermaidState::Empty);
                        report(None);
                    } else {
                        report(Some(svg.clone()));
                        set_state.set(MermaidState::Success(svg));
                    }
                }
                Err(err) => {
                    let error_msg = err
                        .as_string()
                        .or_else(|| {
                            js_sys::Reflect::get(&err, &JsValue::from_str("message"))
                                .ok()
                                .and_then(|v| v.as_string())
                        })
                        .unwrap_or_else(|| "Unknown error".to_string());
                    set_state.set(MermaidState::Error(error_msg));
                    report(None);
                }
            }
        });
    });

    view! {
        <div class="mermaid-container">
            {move || match state.get() {
                MermaidState::Loading => {
                    view! {
                        <div
                            style="overflow: auto; padding: 1rem; text-align: center;"
                            class="text-muted"
                        >
                            <div class="spinner-border spinner-border-sm me-2" role="status">
                                <span class="visually-hidden">"Loading..."</span>
                            </div>
                            "Rendering diagram..."
                        </div>
                    }
                        .into_any()
                }
                MermaidState::Empty => {
                    view! {
                        <div
                            style="overflow: auto; padding: 1rem; text-align: center;"
                            class="text-muted"
                        >
                            "No diagram to display"
                        </div>
                    }
                        .into_any()
                }
                MermaidState::Error(ref error) => {
                    let error_msg = error.clone();
                    let source_for_details = last_source.get();
                    view! {
                        <div style="overflow: auto; padding: 1rem;">
                            <div style="color: #dc3545; margin-bottom: 0.5rem;">
                                "Error rendering diagram:"
                            </div>
                            <div style="font-size: 0.9em; color: #666;">{error_msg}</div>
                            <details style="margin-top: 1rem;">
                                <summary style="cursor: pointer;">"Show chart source"</summary>
                                <pre style="background: #f5f5f5; padding: 0.5rem; margin-top: 0.5rem; overflow: auto; font-size: 0.8em;">
                                    {source_for_details}
                                </pre>
                            </details>
                        </div>
                    }
                        .into_any()
                }
                MermaidState::Success(ref svg) => {
                    let svg_html = svg.clone();
                    view! {
                        <div
                            style="overflow: auto; width: 100%; min-height: 200px;"
                            inner_html=svg_html
                        ></div>
                    }
                        .into_any()
                }
            }}
        </div>
    }
}

/// A standalone page holding the rendered diagram.
///
/// The SVG goes in as-is rather than escaped: it is markup, and mermaid v10
/// carries its own styles inside it. The live view is `inner_html` on a div
/// with no interactivity of its own, so an inlined SVG is the same thing that
/// was on screen, and it needs no network.
fn sequence_export_html(title: &str, subtitle: &str, svg: &str) -> String {
    html_document(title, subtitle, "", svg)
}

/// The Mermaid source for one want, with the view options applied.
fn want_diagram(pt: &Tracker, component: &str, behavior: &str, o: ViewOptions) -> String {
    // Resolved as the component wants it, so that marking can show what
    // its own declaration filled in.
    let mut resolution = pt.resolved().want(component, behavior);
    // Unneeded alternatives go first, on the tree; the diagram's own
    // options apply to what is left.
    if o.fold_alternatives {
        resolution = resolution.without_unneeded_alternatives();
    }
    diagram_with(
        component,
        behavior,
        &resolution,
        DiagramOptions {
            show_self_promises: !o.fold_self,
            bundle: o.bundle,
            mark_bound: o.mark_bound,
        },
    )
}

/// Sequence diagram component showing promise resolution flow.
///
/// Generates a Mermaid sequence diagram DSL from the tracker's resolution data
/// and displays it using the Mermaid component.
#[component]
pub fn ContractGraph(
    #[prop(into)] tracker: Signal<Option<Tracker>>,
    selected_component: ReadSignal<String>,
    selected_behavior: ReadSignal<String>,
    /// The display options shared by every view
    #[prop(into)]
    options: Signal<ViewOptions>,
    /// Which simulation this panel belongs to, for the export's header
    sim_label: String,
) -> impl IntoView {
    let sim_for_title = sim_label.clone();
    let sim_for_file = sim_label.clone();

    // Whatever mermaid last rendered, which is what an export should contain
    let (rendered_svg, set_rendered_svg) = signal::<Option<String>>(None);
    // Generate the diagram DSL reactively
    let diagram_source = Memo::new(move |_| {
        let tracker_opt = tracker.get();
        let component = selected_component.get();
        let behavior = selected_behavior.get();

        // Handle edge cases - return placeholder diagrams
        let Some(pt) = tracker_opt else {
            return placeholder_diagram("No tracker available");
        };

        if pt.is_empty() {
            return placeholder_diagram("Add components to this simulation");
        }

        if component == "---" {
            return placeholder_diagram("Select a component");
        }

        if !pt.has_agent(component.clone()) {
            return placeholder_diagram("Select a component in this simulation");
        }

        if pt.get_agent_wants(component.clone()).is_empty() {
            return placeholder_diagram("Select a component with wants");
        }

        if behavior == "---" {
            return placeholder_diagram("Select a behavior");
        }

        if !pt.has_ground_behavior(&behavior) {
            return placeholder_diagram("Select a valid behavior");
        }

        // Generate the actual diagram
        want_diagram(&pt, &component, &behavior, options.get())
    });

    let source_signal = Signal::derive(move || diagram_source.get());

    let frame_title =
        Signal::derive(move || format!("Sequence Diagram - Simulation {}", sim_for_title));
    // The want is named as its component wrote it while marking is on; the
    // file name below keeps the plain want.
    let frame_subtitle = Signal::derive(move || {
        let component = selected_component.get();
        let o = options.get();
        let behavior =
            tracker.with(|t| o.want_label(t.as_ref(), &component, &selected_behavior.get()));
        focus_subtitle(&component, &behavior, &o.describe(), &generated_at())
    });
    let frame_filename = Signal::derive(move || {
        format!(
            "promise-tracker-sequence-{}-{}-{}",
            slugify(&sim_for_file),
            slugify(&selected_component.get()),
            slugify(&selected_behavior.get())
        )
    });
    // Nothing to hand over until mermaid has produced a diagram
    let export = Callback::new(move |_: ()| {
        rendered_svg.get_untracked().map(|svg| {
            sequence_export_html(
                &frame_title.get_untracked(),
                &frame_subtitle.get_untracked(),
                &svg,
            )
        })
    });

    view! {
        <ViewFrame
            title=frame_title
            subtitle=frame_subtitle
            filename=frame_filename
            export=export
        >
            <div class="contract-graph">
                <Mermaid
                    source=source_signal
                    on_svg=Callback::new(move |svg| set_rendered_svg.set(svg))
                />
            </div>
        </ViewFrame>
    }
}

/// Generate a placeholder sequence diagram with a message.
fn placeholder_diagram(message: &str) -> String {
    format!("sequenceDiagram\n    Note over System: {}", message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::display_options::shared_tests::{
        tracker, ALL_ON, SELF_AND_ALTERNATIVES, SELF_AND_BUNDLE,
    };

    #[test]
    fn the_folds_together_and_every_switch_at_once() {
        let shown = |o: ViewOptions| want_diagram(&tracker(o), "ann", "ann page", o);
        assert_eq!(
            shown(SELF_AND_ALTERNATIVES),
            "\
            sequenceDiagram\n\
            \x20   rect rgb(0,255,0)\n\
            \x20       ann ->> web: ann page\n\
            \x20       rect rgb(0,255,0)\n\
            \x20           web ->> db: ann table\n\
            \x20       end\n\
            \x20           rect rgb(0,255,0)\n\
            \x20               web ->> db: file disk\n\
            \x20           end\n\
            \x20       rect rgb(0,255,0)\n\
            \x20           web ->> db: web disk\n\
            \x20       end\n\
            \x20   end"
        );
        assert_eq!(
            shown(SELF_AND_BUNDLE),
            "\
            sequenceDiagram\n\
            \x20   rect rgb(0,255,0)\n\
            \x20       ann ->> web: ann page\n\
            \x20       rect rgb(0,255,0)\n\
            \x20           web ->> db: ann table, file disk, web disk \u{d7}3\n\
            \x20       end\n\
            \x20       rect rgb(255,0,0)\n\
            \x20           web ->> mirror: templates\n\
            \x20           rect rgb(255,0,0)\n\
            \x20               mirror -X mirror: tape\n\
            \x20           end\n\
            \x20       end\n\
            \x20   end"
        );
        assert_eq!(
            shown(ALL_ON),
            "\
            sequenceDiagram\n\
            \x20   rect rgb(0,255,0)\n\
            \x20       ann ->> web: #lt;ann#gt; page\n\
            \x20       rect rgb(0,255,0)\n\
            \x20           web ->> data: #lt;ann#gt; table, file disk, #lt;web#gt; disk \u{d7}3\n\
            \x20       end\n\
            \x20   end"
        );
    }
}
