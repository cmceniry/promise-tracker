//! HeldStrip component - says that a stored list did not read in full.
//!
//! Such a list is held (`utils/stored.rs`): its stored text stays as it was,
//! and changes to it are not saved. The strip is where the user saves the
//! text out, and where the list is released.

use leptos::prelude::*;

use crate::utils::download::download_file;
use crate::utils::stored::{
    discard_question, held_file, held_sentence, unread_sentence, HeldLists,
};

/// Strip at the top of the page while any stored list is held; nothing
/// otherwise.
#[component]
pub fn HeldStrip(held: HeldLists) -> impl IntoView {
    let on_download = move |_| {
        let file = held.with_untracked(|h| held_file(h));
        download_file("promise-tracker-stored.json", "application/json", &file);
    };
    let on_discard = move |_| {
        let sure = web_sys::window()
            .and_then(|w| {
                let question = held.with_untracked(|h| discard_question(h));
                w.confirm_with_message(&question).ok()
            })
            .unwrap_or(false);
        if sure {
            held.set(vec![]);
        }
    };

    view! {
        <Show when=move || held.with(|h| !h.is_empty())>
            <div class="alert alert-danger py-2 px-2 mb-2" role="alert" style="font-size: 0.85em;">
                <div style="font-weight: bold;">{move || held.with(|h| unread_sentence(h))}</div>
                <div style="margin-bottom: 0.25rem;">{move || held.with(|h| held_sentence(h))}</div>
                <button
                    type="button"
                    class="btn btn-sm btn-outline-secondary me-2"
                    on:click=on_download
                >
                    "Download the stored copy"
                </button>
                <button type="button" class="btn btn-sm btn-outline-danger" on:click=on_discard>
                    "Discard what could not be read"
                </button>
            </div>
        </Show>
    }
}
