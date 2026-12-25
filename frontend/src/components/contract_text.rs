use leptos::prelude::*;
use promise_tracker::display::{folded, labelled};
use promise_tracker::text::{Row, RowKind, Tree};
use promise_tracker::Tracker;

use super::display_options::{focus_subtitle, walked_focus, ViewOptions};
use super::view_frame::ViewFrame;
use crate::utils::{escape_html, generated_at, html_document, slugify};

/// The CSS class a row is shown under.
fn row_class(kind: RowKind) -> &'static str {
    match kind {
        RowKind::Held => "contract-text-option",
        RowKind::NotHeld => "contract-text-possible",
        RowKind::Error => "contract-text-error",
    }
}

/// The same tree `render_row` builds, as standalone markup.
///
/// Kept beside `render_row`: a case added to one belongs in the other. Labels
/// are escaped here because nothing else will - the live view gets that from
/// Leptos, a string built by hand does not.
fn rows_to_html(rows: &[Row]) -> String {
    fn walk(rows: &[Row], out: &mut String) {
        out.push_str("<ul class=\"contract-text-list\">");
        for row in rows {
            out.push_str("<li class=\"");
            out.push_str(row_class(row.kind));
            out.push_str("\">");
            out.push_str(&escape_html(&row.label));
            if !row.children.is_empty() {
                walk(&row.children, out);
            }
            out.push_str("</li>");
        }
        out.push_str("</ul>");
    }

    let mut out = String::new();
    walk(rows, &mut out);
    out
}

/// A standalone page for one resolution tree. No scripts, no network.
fn text_export_html(title: &str, subtitle: &str, rows: &[Row]) -> String {
    let body = format!(
        "<div class=\"card\"><div class=\"card-body contract-text-card\">{}</div></div>",
        rows_to_html(rows)
    );
    html_document(title, subtitle, "", &body)
}

/// Renders one row and its children as nested list items.
fn render_row(row: Row) -> AnyView {
    let Row {
        kind,
        label,
        children,
    } = row;
    let class = row_class(kind);

    if children.is_empty() {
        return view! {
            <li class=class>{label}</li>
        }
        .into_any();
    }

    let children: Vec<AnyView> = children.into_iter().map(render_row).collect();

    view! {
        <li class=class>
            {label}
            <ul class="contract-text-list">{children}</ul>
        </li>
    }
    .into_any()
}

/// Displays promise resolution as hierarchical text/list view.
#[component]
pub fn ContractText(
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

    // The three stages, each on the switches it reads and no other, so that
    // one that is flipped repeats nothing before it. An Err is the message
    // that stands in for the rows.
    let walk_options = Memo::new(move |_| options.get().for_walk());
    let fold_options = Memo::new(move |_| options.get().for_fold());
    let label_options = Memo::new(move |_| options.get().for_labels());
    let walked = Memo::new(move |_| {
        let (component, behavior) = (selected_component.get(), selected_behavior.get());
        let options = walk_options.get();
        tracker.with(|t| walked_focus::<Tree>(t.as_ref(), &component, &behavior, options))
    });
    let tree = Memo::new(move |_| walked.get().map(|t| folded(t, fold_options.get())));
    // What the view draws, and what an export holds.
    let rows: Memo<Result<Vec<Row>, &'static str>> = Memo::new(move |_| {
        tree.with(|t| match t {
            Ok(tree) => Ok(labelled(tree, label_options.get())),
            Err(message) => Err(*message),
        })
    });

    let frame_title = Signal::derive(move || format!("Text View - Simulation {}", sim_for_title));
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
            "promise-tracker-text-{}-{}-{}",
            slugify(&sim_for_file),
            slugify(&selected_component.get()),
            slugify(&selected_behavior.get())
        )
    });
    let export = Callback::new(move |_: ()| {
        // Nothing to hand over while a message stands in for the rows
        let rows = rows.get_untracked().ok().filter(|rows| !rows.is_empty())?;
        Some(text_export_html(
            &frame_title.get_untracked(),
            &frame_subtitle.get_untracked(),
            &rows,
        ))
    });
    let content = move || {
        let rows = match rows.get() {
            Ok(rows) => rows,
            Err(message) => {
                return view! {
                    <div class="text-muted p-3">{message}</div>
                }
                .into_any();
            }
        };

        if rows.is_empty() {
            return view! {
                <div class="text-muted p-3">
                    "Nothing to show: this behavior is self-provided, and self promises are folded"
                </div>
            }
            .into_any();
        }

        let contract_text: Vec<AnyView> = rows.into_iter().map(render_row).collect();

        view! {
            <div class="card">
                <div class="card-body contract-text-card">
                    <ul class="contract-text-list">{contract_text}</ul>
                </div>
            </div>
        }
        .into_any()
    };

    view! {
        <ViewFrame
            title=frame_title
            subtitle=frame_subtitle
            filename=frame_filename
            export=export
        >
            <div class="contract-text">{content}</div>
        </ViewFrame>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use promise_tracker::components::{Agent, Behavior};
    use promise_tracker::display::{shown, shown_want};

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
    fn export_markup_matches_the_row_tree() {
        let tracker = self_condition_tracker();
        let fold_self = ViewOptions {
            fold_self: true,
            ..ViewOptions::PLAIN
        };
        let rows = shown::<Tree>(Some("b"), &tracker.resolved().goal("pa"), fold_self);

        assert_eq!(
            rows_to_html(&rows),
            concat!(
                "<ul class=\"contract-text-list\">",
                "<li class=\"contract-text-option\">b --&gt; pa",
                "<ul class=\"contract-text-list\">",
                "<li class=\"contract-text-option\">OPTION: a",
                "<ul class=\"contract-text-list\">",
                "<li class=\"contract-text-option\">pc",
                "<ul class=\"contract-text-list\">",
                "<li class=\"contract-text-option\">OPTION: c</li>",
                "</ul></li></ul></li></ul></li></ul>",
            )
        );
    }

    #[test]
    fn export_escapes_names_from_the_contract() {
        let mut tracker = Tracker::new();
        tracker.add_agent(Agent::build("b").with_wants(vec![Behavior::build("pa")]));
        tracker.add_agent(Agent::build("a<b> & \"c\"").with_provides(vec![Behavior::build("pa")]));

        let pa = tracker.resolved().goal("pa");
        let rows = shown::<Tree>(Some("b"), &pa, ViewOptions::PLAIN);
        let html = rows_to_html(&rows);

        assert!(
            html.contains("OPTION: a&lt;b&gt; &amp; &quot;c&quot;"),
            "{}",
            html
        );
        assert!(!html.contains("<b>"), "{}", html);
    }

    #[test]
    fn export_page_is_offline_and_points_nowhere() {
        let tracker = self_condition_tracker();
        let pa = tracker.resolved().goal("pa");
        let rows = shown::<Tree>(Some("b"), &pa, ViewOptions::PLAIN);
        let page = text_export_html("Text View - Simulation A", "b -> pa", &rows);

        assert!(page.starts_with("<!DOCTYPE html>"));
        assert!(page.contains("OPTION: a"));
        // Nothing that needs the network, and no route back to the app
        for probe in [
            "<script",
            "<link",
            "localStorage",
            "fetch(",
            "/api/",
            "/contracts/",
            ".wasm",
            "localhost",
            "127.0.0.1",
            "pt-edge-select",
        ] {
            assert!(!page.contains(probe), "export contains {}", probe);
        }
    }

    #[test]
    fn the_folds_together_and_every_switch_at_once() {
        use crate::components::display_options::shared_tests as shared;
        let shown = |o: ViewOptions| -> String {
            let tracker = shared::tracker(o);
            outline(&shown_want::<Tree>(&tracker, "ann", "ann page", o))
        };
        assert_eq!(
            shown(shared::SELF_AND_ALTERNATIVES),
            "\
            ann --> ann page\n\
            \x20   OPTION: web\n\
            \x20       ann table\n\
            \x20           OPTION: db\n\
            \x20       file disk\n\
            \x20           OPTION: db\n\
            \x20       web disk\n\
            \x20           OPTION: db\n\
            "
        );
        assert_eq!(
            shown(shared::SELF_AND_BUNDLE),
            "\
            ann --> ann page\n\
            \x20   OPTION: web\n\
            \x20       OPTION: db \u{2014} ann table, file disk, web disk \u{d7}3\n\
            \x20       templates\n\
            \x20           POSSIBLE: mirror\n\
            \x20               tape UNSATISFIED\n\
            "
        );
        assert_eq!(
            shown(shared::ALL_ON),
            "\
            ann --> <ann> page\n\
            \x20   OPTION: web\n\
            \x20       OPTION: data \u{2014} <ann> table, file disk, <web> disk \u{d7}3\n\
            "
        );
    }

    #[test]
    fn a_row_is_colored_by_how_it_stands() {
        let row = |kind| Row {
            kind,
            label: String::from("x"),
            children: vec![],
        };
        for (kind, class) in [
            (RowKind::Held, "contract-text-option"),
            (RowKind::NotHeld, "contract-text-possible"),
            (RowKind::Error, "contract-text-error"),
        ] {
            let html = rows_to_html(&[row(kind)]);
            assert!(html.contains(&format!("<li class=\"{}\">x</li>", class)));
        }
    }
}
