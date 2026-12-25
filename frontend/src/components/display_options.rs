use leptos::prelude::*;
pub use promise_tracker::display::ViewOptions;
use promise_tracker::display::{walked_want, ChainView};
use promise_tracker::Tracker;

/// The options the page starts with.
pub const STARTING_OPTIONS: ViewOptions = ViewOptions {
    bundle: true,
    ..ViewOptions::PLAIN
};

/// The subtitle of a Detailed view's frame and export: whose want it shows,
/// how the view is folded, and when it was made. `behavior` is the want as
/// the heading should name it ([`ViewOptions::want_label`]).
pub fn focus_subtitle(component: &str, behavior: &str, folded: &str, generated: &str) -> String {
    format!(
        "{} -> {} - {} - generated {}",
        component, behavior, folded, generated
    )
}

/// The first stage of a Detailed view: what `component` wants, walked; or,
/// with nothing to walk, what the view says instead.
pub fn walked_focus<V: ChainView>(
    tracker: Option<&Tracker>,
    component: &str,
    behavior: &str,
    options: ViewOptions,
) -> Result<V, &'static str> {
    let Some(pt) = tracker else {
        return Err("No tracker available");
    };
    if pt.is_empty() {
        return Err("Add components to this simulation");
    }
    if component == "---" {
        return Err("Select a component");
    }
    if !pt.has_agent(component.to_string()) {
        return Err("Select a component in this simulation");
    }
    if pt.get_agent_wants(component.to_string()).is_empty() {
        return Err("Select a component with wants");
    }
    if behavior == "---" {
        return Err("Select a behavior");
    }
    if !pt.has_ground_behavior(behavior) {
        return Err("Select a valid behavior");
    }
    Ok(walked_want(pt, component, behavior, options))
}

/// One toggle: an icon and a short name, with its meaning and state in the
/// tooltip.
#[component]
fn OptionToggle(
    #[prop(into)] on: Signal<bool>,
    label: &'static str,
    /// What the option does, for the tooltip
    about: &'static str,
    on_click: Callback<()>,
    children: Children,
) -> impl IntoView {
    view! {
        <button
            type="button"
            class=move || {
                if on.get() {
                    "btn btn-sm btn-primary view-option"
                } else {
                    "btn btn-sm btn-outline-secondary view-option"
                }
            }
            aria-pressed=move || if on.get() { "true" } else { "false" }
            title=move || format!("{} ({}; click to turn {})", about,
                if on.get() { "on" } else { "off" },
                if on.get() { "off" } else { "on" })
            on:click=move |_| on_click.run(())
        >
            {children()}
            <span>{label}</span>
        </button>
    }
}

/// The display options, applying to every view below. Switches of equal
/// standing, on one line.
#[component]
pub fn DisplayOptions(
    options: ReadSignal<ViewOptions>,
    set_options: WriteSignal<ViewOptions>,
) -> impl IntoView {
    let collectives = Signal::derive(move || options.get().collectives);
    let bundle = Signal::derive(move || options.get().bundle);
    let fold_self = Signal::derive(move || options.get().fold_self);
    let fold_alternatives = Signal::derive(move || options.get().fold_alternatives);
    let mark_bound = Signal::derive(move || options.get().mark_bound);

    view! {
        <div class="view-options">
            <span style="font-weight: bold;">"Fold:"</span>
            <OptionToggle
                on=collectives
                label="SuperAgents"
                about="Fold agents into their SuperAgent; off, every member is an agent of its own"
                on_click=Callback::new(move |_| set_options.update(|o| o.collectives = !o.collectives))
            >
                // A box holding two: members inside their collective.
                <svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" fill="currentColor" viewBox="0 0 16 16">
                    <rect x="1" y="2" width="14" height="12" rx="2" fill="none" stroke="currentColor" stroke-width="1.5"></rect>
                    <rect x="4" y="5" width="3" height="6" rx="0.5"></rect>
                    <rect x="9" y="5" width="3" height="6" rx="0.5"></rect>
                </svg>
            </OptionToggle>
            <OptionToggle
                on=bundle
                label="Bundle"
                about="Show promises between the same two agents, in the same direction, as one"
                on_click=Callback::new(move |_| set_options.update(|o| o.bundle = !o.bundle))
            >
                // Three lines drawn together into one.
                <svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.5" viewBox="0 0 16 16">
                    <path d="M1 3 C5 3 6 8 9 8 M1 8 H9 M1 13 C5 13 6 8 9 8"></path>
                    <path d="M9 8 H15" stroke-width="3"></path>
                </svg>
            </OptionToggle>
            <OptionToggle
                on=fold_self
                label="Self promises"
                about="Fold away promises an agent makes to itself"
                on_click=Callback::new(move |_| set_options.update(|o| o.fold_self = !o.fold_self))
            >
                // A loop: the promise comes back to the agent that made it.
                <svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" fill="currentColor" viewBox="0 0 16 16">
                    <path d="M8 3a5 5 0 1 0 5 5" fill="none" stroke="currentColor" stroke-width="1.5"></path>
                    <path d="M8 0.5 5 3 8 5.5z"></path>
                </svg>
            </OptionToggle>
            <OptionToggle
                on=fold_alternatives
                label="Unneeded alternatives"
                about="Fold away offers that are not kept, and everything they rest on, where another offer already keeps the same behavior; a behavior nobody keeps still shows every offer"
                on_click=Callback::new(move |_| set_options.update(|o| o.fold_alternatives = !o.fold_alternatives))
            >
                // Two ways to the same point: one kept, one dashed and struck out.
                <svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.5" viewBox="0 0 16 16">
                    <path d="M1 8 C5 8 6 4 14 4"></path>
                    <path d="M1 8 C5 8 6 12 14 12" stroke-dasharray="2 1.5"></path>
                    <path d="M9 9.5 12 13.5 M12 9.5 9 13.5"></path>
                </svg>
            </OptionToggle>
            <span style="font-weight: bold;">"Mark:"</span>
            <OptionToggle
                on=mark_bound
                label="Bound values"
                about="Wrap values a variable was replaced with in <>, such as an agent's own name where it wrote {{!self}} or what a {{variable}} matched, wherever a behavior is named"
                on_click=Callback::new(move |_| set_options.update(|o| o.mark_bound = !o.mark_bound))
            >
                // Angle brackets around a value.
                <svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.5" viewBox="0 0 16 16">
                    <path d="M5 3 1 8 5 13 M11 3 15 8 11 13"></path>
                    <circle cx="8" cy="8" r="1.5" fill="currentColor" stroke="none"></circle>
                </svg>
            </OptionToggle>
        </div>
    }
}

/// What the tests of every view share: one contract, and the switches as each
/// of those tests sets them.
#[cfg(test)]
pub(super) mod shared_tests {
    use super::*;
    use promise_tracker::contract;
    use promise_tracker::Tracker;
    use std::cell::RefCell;

    thread_local! {
        static RAN: RefCell<Vec<&'static str>> = const { RefCell::new(vec![]) };
    }

    /// Note that a memo runs. Each memo a test counts says so as it starts.
    pub(crate) fn ran(memo: &'static str) {
        RAN.with_borrow_mut(|ran| ran.push(memo));
    }

    /// The memos that ran since this was last asked, in the order they did.
    pub(crate) fn runs() -> Vec<&'static str> {
        RAN.take()
    }

    /// A display option's field name, with a way to flip it.
    type Switch = (&'static str, fn(&mut ViewOptions));

    /// Each switch.
    pub(crate) const SWITCHES: [Switch; 5] = [
        ("collectives", |o| o.collectives ^= true),
        ("bundle", |o| o.bundle ^= true),
        ("fold_self", |o| o.fold_self ^= true),
        ("fold_alternatives", |o| o.fold_alternatives ^= true),
        ("mark_bound", |o| o.mark_bound ^= true),
    ];

    pub(crate) const ALL_ON: ViewOptions = ViewOptions {
        collectives: true,
        bundle: true,
        fold_self: true,
        fold_alternatives: true,
        mark_bound: true,
    };
    pub(crate) const SELF_AND_ALTERNATIVES: ViewOptions = ViewOptions {
        collectives: false,
        bundle: false,
        mark_bound: false,
        ..ALL_ON
    };
    pub(crate) const SELF_AND_BUNDLE: ViewOptions = ViewOptions {
        bundle: true,
        fold_alternatives: false,
        ..SELF_AND_ALTERNATIVES
    };

    /// The display options' contract, as the page builds it for `o`.
    pub(crate) fn tracker(o: ViewOptions) -> Tracker {
        let text = include_str!("../../../src/test_contracts/display_options.yaml");
        let reading = contract::read(text);
        assert!(reading.problems.is_empty(), "the test contract should read");
        let mut tracker = Tracker::new();
        tracker.set_fold_collectives(o.collectives);
        tracker.add_items(reading.items);
        tracker
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use promise_tracker::components::{Agent, Behavior};
    use promise_tracker::Tracker;

    fn tracker() -> Tracker {
        let mut t = Tracker::new();
        t.add_agent(
            Agent::build("a1")
                .with_wants(vec![
                    Behavior::build("{{!self}} reads r1"),
                    Behavior::build("a2 reads r1"),
                ])
                .with_provides(vec![Behavior::build("{{who}} reads r1")]),
        );
        t
    }

    #[test]
    fn the_subtitle_names_the_want_as_it_is_given() {
        let t = tracker();
        let off = STARTING_OPTIONS;
        let on = ViewOptions {
            mark_bound: true,
            ..off
        };
        let subtitle = |o: ViewOptions| {
            focus_subtitle(
                "a1",
                &o.want_label(Some(&t), "a1", "a1 reads r1"),
                &o.describe(),
                "now",
            )
        };
        // Off, the text it always was.
        assert_eq!(
            subtitle(off),
            format!("{} -> {} - {} - generated {}", "a1", "a1 reads r1", off.describe(), "now")
        );
        assert_eq!(
            subtitle(off),
            "a1 -> a1 reads r1 - SuperAgents folded, parallel promises bundled - generated now"
        );
        assert_eq!(
            subtitle(on),
            "a1 -> <a1> reads r1 - SuperAgents folded, parallel promises bundled, \
             bound values marked - generated now"
        );
    }

    #[test]
    fn a_detailed_view_says_what_is_missing_until_there_is_a_want_to_walk() {
        use promise_tracker::text::Tree;
        let plain = ViewOptions::PLAIN;
        let said = |t: Option<&Tracker>, component: &str, behavior: &str| {
            walked_focus::<Tree>(t, component, behavior, plain).err()
        };
        assert_eq!(said(None, "a1", "x"), Some("No tracker available"));
        assert_eq!(
            said(Some(&Tracker::new()), "a1", "x"),
            Some("Add components to this simulation")
        );
        let mut t = tracker();
        t.add_agent(Agent::build("idle").with_provides(vec![Behavior::build("x")]));
        let said = |component: &str, behavior: &str| said(Some(&t), component, behavior);
        assert_eq!(said("---", "---"), Some("Select a component"));
        assert_eq!(
            said("gone", "x"),
            Some("Select a component in this simulation")
        );
        assert_eq!(said("idle", "x"), Some("Select a component with wants"));
        assert_eq!(said("a1", "---"), Some("Select a behavior"));
        assert_eq!(said("a1", "gone"), Some("Select a valid behavior"));
        assert_eq!(said("a1", "a1 reads r1"), None);
    }
}
