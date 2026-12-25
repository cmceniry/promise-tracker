use leptos::prelude::*;
use promise_tracker::resolve::Resolution;
use promise_tracker::text::{bundle_rows, contract_rows_with, Row};
use promise_tracker::Tracker;

use super::display_options::{focus_subtitle, ViewOptions};
use super::view_frame::ViewFrame;
use crate::utils::{escape_html, generated_at, html_document, slugify};

/// The rows for the view: the resolution tree, with the view options applied.
///
/// Unneeded alternatives are folded first, on the tree, so the self and
/// bundle options see only what is left. The view and its export both come
/// through here.
fn view_rows(component: &str, resolution: &Resolution, options: ViewOptions) -> Vec<Row> {
    let folded;
    let resolution = if options.fold_alternatives {
        folded = resolution.clone().without_unneeded_alternatives();
        &folded
    } else {
        resolution
    };
    let rows = contract_rows_with(
        component,
        resolution,
        !options.fold_self,
        options.mark_bound,
    );
    if options.bundle {
        bundle_rows(rows)
    } else {
        rows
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
            out.push_str(row.class);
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
        class,
        label,
        children,
        ..
    } = row;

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

    // The rows the export needs are the rows the view is showing, so both go
    // through `view_rows` with the same arguments.
    let export_rows = move || -> Option<Vec<Row>> {
        let pt = tracker.get_untracked()?;
        let component = selected_component.get_untracked();
        let behavior = selected_behavior.get_untracked();
        if component == "---" || behavior == "---" || !pt.has_ground_behavior(&behavior) {
            return None;
        }
        let rows = view_rows(
            &component,
            &pt.resolved().want(&component, &behavior),
            options.get_untracked(),
        );
        if rows.is_empty() {
            None
        } else {
            Some(rows)
        }
    };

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
        export_rows().map(|rows| {
            text_export_html(
                &frame_title.get_untracked(),
                &frame_subtitle.get_untracked(),
                &rows,
            )
        })
    });
    let content = move || {
        let tracker_opt = tracker.get();
        let component = selected_component.get();
        let behavior = selected_behavior.get();

        // Handle edge cases with placeholder messages
        let Some(pt) = tracker_opt else {
            return view! {
                <div class="text-muted p-3">"No tracker available"</div>
            }
            .into_any();
        };

        if pt.is_empty() {
            return view! {
                <div class="text-muted p-3">"Add components to this simulation"</div>
            }
            .into_any();
        }

        if component == "---" {
            return view! {
                <div class="text-muted p-3">"Select a component"</div>
            }
            .into_any();
        }

        if !pt.has_agent(component.clone()) {
            return view! {
                <div class="text-muted p-3">"Select a component in this simulation"</div>
            }
            .into_any();
        }

        if pt.get_agent_wants(component.clone()).is_empty() {
            return view! {
                <div class="text-muted p-3">"Select a component with wants"</div>
            }
            .into_any();
        }

        if behavior == "---" {
            return view! {
                <div class="text-muted p-3">"Select a behavior"</div>
            }
            .into_any();
        }

        if !pt.has_ground_behavior(&behavior) {
            return view! {
                <div class="text-muted p-3">"Select a valid behavior"</div>
            }
            .into_any();
        }

        // Resolve the behavior and render the result
        // Resolved as the component wants it, so that marking can show
        // what its own declaration filled in.
        let resolution = pt.resolved().want(&component, &behavior);
        let rows = view_rows(&component, &resolution, options.get());

        if rows.is_empty() {
            return view! {
                <div class="text-muted p-3">
                    "Nothing to show: this behavior is self-provided, and self-fulfilling promises are hidden"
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
    use promise_tracker::resolve::Offer;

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

    /// The unmarked rows for `component`'s need of `resolution`.
    fn contract_rows(component: &str, resolution: &Resolution, show_self: bool) -> Vec<Row> {
        contract_rows_with(component, resolution, show_self, false)
    }

    #[test]
    fn export_markup_matches_the_row_tree() {
        let tracker = self_condition_tracker();
        let rows = contract_rows("b", &tracker.resolved().goal("pa"), false);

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

        let rows = contract_rows("b", &tracker.resolved().goal("pa"), true);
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
        let rows = contract_rows("b", &tracker.resolved().goal("pa"), true);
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

    fn bundled_options() -> ViewOptions {
        ViewOptions {
            bundle: true,
            fold_self: false,
            ..ViewOptions::default()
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
        assert_eq!(
            rows[0].children[0].children[0].class,
            "contract-text-possible"
        );
    }

    #[test]
    fn bundling_off_leaves_the_tree_alone() {
        let tracker = one_provider_tracker();
        let resolution = tracker.resolved().goal("pa");
        let plain = contract_rows("b", &resolution, true);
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
            contract_rows("b", &resolution, true)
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
        let off = ViewOptions {
            bundle: false,
            ..ViewOptions::default()
        };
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
            ..ViewOptions::default()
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
            fn none_kept(rows: &[Row]) -> bool {
                rows.iter()
                    .all(|r| r.kept.is_none() && !r.label.contains('\u{2192}') && none_kept(&r.children))
            }
            assert!(none_kept(&off));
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

    #[test]
    fn the_folds_together_and_every_switch_at_once() {
        use crate::components::display_options::shared_tests as shared;
        let shown = |o: ViewOptions| -> String {
            let page = shared::tracker(o).resolved().want("ann", "ann page");
            outline(&view_rows("ann", &page, o))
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
            \x20       OPTION: db \u{2014} ann table, web disk \u{d7}2\n\
            \x20       templates\n\
            \x20           file disk\n\
            \x20               OPTION: db\n\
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
}
