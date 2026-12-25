//! RepairedStrip component - says what loading changed in the stored cards.
//!
//! A stored list that breaks a rule of the set (two cards of one name or one
//! id) is put right when it is loaded (`contract_set::load`), and the user is
//! told once, here, without holding back the first draw. The lines are not
//! stored: the list as put right is what is saved from then on.

use leptos::prelude::*;

use crate::contract_set::{Repair, REPAIRED_HEADING};

/// Strip at the top of the page, under the one for held lists, while there is
/// a change to tell; nothing otherwise, and nothing once it is dismissed.
#[component]
pub fn RepairedStrip(repairs: RwSignal<Vec<Repair>>) -> impl IntoView {
    view! {
        <Show when=move || repairs.with(|r| !r.is_empty())>
            <div
                class="alert alert-warning py-2 px-2 mb-2 repaired-strip"
                role="status"
                style="font-size: 0.85em;"
            >
                <div style="font-weight: bold;">{REPAIRED_HEADING}</div>
                <div style="margin-bottom: 0.25rem;">
                    {move || {
                        repairs
                            .get()
                            .iter()
                            .map(|repair| view! { <div>{repair.to_string()}</div> })
                            .collect_view()
                    }}
                </div>
                <button
                    type="button"
                    class="btn btn-sm btn-outline-secondary"
                    on:click=move |_| repairs.set(vec![])
                >
                    "Dismiss"
                </button>
            </div>
        </Show>
    }
}
