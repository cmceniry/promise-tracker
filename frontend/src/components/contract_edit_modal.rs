use gloo_timers::callback::Timeout;
use leptos::prelude::*;
use leptos::task::spawn_local;
use std::cell::RefCell;
use std::rc::Rc;
use wasm_bindgen::JsCast;
use web_sys::{
    Event, HtmlElement, HtmlInputElement, HtmlTextAreaElement, KeyboardEvent, MouseEvent,
};

use super::contract_card::DiffStatus;
use crate::contract_set::{Contract, ContractSet, Edit, PushFrom, Refused};
use crate::models::FollowState;
use crate::utils::{
    check_filename_diff, compare_contracts, compute_side_by_side_diff, contract_error_detail,
    fetch_server_contract, name_mode_hint, push_contract_to_server, validate_contract_content,
    DiffLineType, SideBySideDiff,
};

/// The first line of an error, cut to fit the collapsed error button: past
/// 60 characters, the first 57 and "...". Cut by characters, so a name with
/// accents or symbols in it is never split.
fn summary_line(error: &str) -> String {
    let first_line = error.lines().next().unwrap_or(error);
    if first_line.chars().count() > 60 {
        format!("{}...", first_line.chars().take(57).collect::<String>())
    } else {
        first_line.to_string()
    }
}

/// Modal for editing contracts with diff view and push capability.
///
/// `on_save` takes the edit and gives back the name the card was saved under,
/// which the set picks when none was typed, or why it was not saved. `on_push`
/// records a push that worked, from the card's id and the server path it went
/// to, and gives back why it could not. It is given no name or text: the card
/// may have been saved again while the push waited.
///
/// `set` is the loaded contracts, which the modal reads and does not write:
/// what a save would say of the name being typed, which names the server
/// takes, and where a push goes.
#[component]
pub fn ContractEditModal(
    show: ReadSignal<bool>,
    contract: ReadSignal<Option<Contract>>,
    set: ReadSignal<ContractSet>,
    #[prop(into)] on_hide: Callback<()>,
    #[prop(into)] on_save: Callback<Edit, Result<String, Refused>>,
    #[prop(into)] on_push: Callback<(String, String), Result<(), String>>,
    diff_status: DiffStatus,
) -> impl IntoView {
    let _ = diff_status; // Initial diff status passed from parent (we compute our own)

    // Local state for the edited contract
    let (edited_filename, set_edited_filename) = signal(String::new());
    let (edited_content, set_edited_content) = signal(String::new());
    let (contract_id, set_contract_id) = signal(String::new());

    // Ref for focusing the modal
    let modal_ref = NodeRef::<leptos::html::Div>::new();

    // Validation errors
    let (validation_error, set_validation_error) = signal::<Option<String>>(None);
    let (filename_error, set_filename_error) = signal::<Option<String>>(None);
    let (push_error, set_push_error) = signal::<Option<String>>(None);

    // Diff state
    let (local_diff_status, set_local_diff_status) = signal(DiffStatus::default());
    let (server_text, set_server_text) = signal::<Option<String>>(None);
    let (show_diff, set_show_diff) = signal(false);
    let (show_error, set_show_error) = signal(false);

    // Push state
    let (is_pushing, set_is_pushing) = signal(false);

    // Edited since this opening of the modal (sticky until it reopens), and
    // the warning shown when a click outside is refused for that reason.
    let (touched, set_touched) = signal(false);
    let (outside_warning, set_outside_warning) = signal(false);

    // Track the original server path for the contract
    let (original_server_path, set_original_server_path) = signal::<Option<String>>(None);

    // A followed card is the server's copy: shown read-only, never saved or
    // pushed from here.
    let read_only = Memo::new(move |_| {
        contract.with(|c| {
            c.as_ref()
                .map(|c| c.follow() != FollowState::Off)
                .unwrap_or(false)
        })
    });
    let pending = Memo::new(move |_| contract.with(|c| c.as_ref().and_then(|c| c.pending().cloned())));

    // What a save would say against the name typed, as the set says it: its
    // form, in the server's name mode, and whether another card has it. No
    // name is fine, since a save picks one, and so is the name the card has.
    let name_error = move |name: &str| -> Option<String> {
        set.with_untracked(|s| s.check_name(&contract_id.get_untracked(), name))
            .err()
            .filter(Refused::is_about_the_name)
            .map(|refused| refused.to_string())
    };

    // Debounce timeout reference
    let debounce_timeout: Rc<RefCell<Option<Timeout>>> = Rc::new(RefCell::new(None));

    // Initialize edited contract when modal opens or contract changes
    Effect::new({
        let debounce_timeout = debounce_timeout.clone();
        move |_| {
            if show.get() {
                if let Some(c) = contract.get() {
                    set_contract_id.set(c.id().to_string());
                    set_edited_filename.set(c.filename().to_string());
                    set_edited_content.set(c.content().to_string());
                    set_original_server_path.set(c.server_path().map(str::to_string));

                    // The error of the text shown, if it has one; none of the
                    // others yet
                    set_validation_error.set((!c.err().is_empty()).then(|| c.err().to_string()));
                    set_filename_error.set(None);
                    set_push_error.set(None);

                    // Reset diff state
                    set_local_diff_status.set(DiffStatus::default());
                    set_server_text.set(None);
                    set_show_diff.set(false);
                    set_show_error.set(false);
                    set_is_pushing.set(false);
                    set_touched.set(false);
                    set_outside_warning.set(false);

                    // Cancel any pending debounce
                    if let Some(timeout) = debounce_timeout.borrow_mut().take() {
                        drop(timeout);
                    }

                    // Focus the modal for keyboard events
                    if let Some(el) = modal_ref.get() {
                        let _ = el.unchecked_ref::<HtmlElement>().focus();
                    }

                    // Following: the content is the server copy (or its last
                    // good version), so there is no diff to fetch.
                    if c.follow() != FollowState::Off {
                        return;
                    }

                    // Fetch server version for diff
                    let server_path = c.server_path().map(str::to_string);
                    let filename = c.filename().to_string();
                    let content = c.content().to_string();

                    spawn_local(async move {
                        let path_to_check = server_path.as_deref().unwrap_or(&filename);
                        if path_to_check.trim().is_empty() {
                            return;
                        }

                        set_local_diff_status.set(DiffStatus {
                            is_different: false,
                            is_loading: true,
                            error: None,
                        });

                        match fetch_server_contract(path_to_check).await {
                            Ok(Some(fetched_text)) => {
                                set_server_text.set(Some(fetched_text.clone()));
                                let content_differs = compare_contracts(&content, &fetched_text);
                                let filename_differs =
                                    check_filename_diff(&filename, server_path.as_deref());
                                let is_different = content_differs || filename_differs;
                                set_local_diff_status.set(DiffStatus {
                                    is_different,
                                    is_loading: false,
                                    error: None,
                                });
                            }
                            Ok(None) => {
                                // Contract not found on server
                                set_server_text.set(None);
                                set_local_diff_status.set(DiffStatus {
                                    is_different: true, // Local exists but not on server
                                    is_loading: false,
                                    error: None,
                                });
                            }
                            Err(e) => {
                                set_local_diff_status.set(DiffStatus {
                                    is_different: false,
                                    is_loading: false,
                                    error: Some(e),
                                });
                            }
                        }
                    });
                }
            }
        }
    });

    // Debounced diff checking when content or filename changes
    let check_diff_debounced = {
        let debounce_timeout = debounce_timeout.clone();
        move || {
            // Cancel previous timeout
            if let Some(timeout) = debounce_timeout.borrow_mut().take() {
                drop(timeout);
            }

            let filename = edited_filename.get_untracked();
            let content = edited_content.get_untracked();
            let server_path = original_server_path.get_untracked();

            if filename.trim().is_empty() {
                return;
            }

            let timeout = Timeout::new(500, move || {
                spawn_local(async move {
                    let path_to_check = server_path.as_deref().unwrap_or(&filename);

                    match fetch_server_contract(path_to_check).await {
                        Ok(Some(fetched_text)) => {
                            set_server_text.set(Some(fetched_text.clone()));
                            let content_differs = compare_contracts(&content, &fetched_text);
                            let filename_differs =
                                check_filename_diff(&filename, server_path.as_deref());
                            let is_different = content_differs || filename_differs;
                            set_local_diff_status.update(|s| {
                                s.is_different = is_different;
                            });
                        }
                        Ok(None) => {
                            set_server_text.set(None);
                            set_local_diff_status.update(|s| {
                                s.is_different = true;
                            });
                        }
                        Err(e) => {
                            set_local_diff_status.update(|s| {
                                s.error = Some(e);
                            });
                        }
                    }
                });
            });

            *debounce_timeout.borrow_mut() = Some(timeout);
        }
    };

    // Handle filename change
    let handle_filename_change = {
        let check_diff = check_diff_debounced.clone();
        move |ev: Event| {
            let target = ev.target().unwrap();
            let input: HtmlInputElement = target.unchecked_into();
            let value = input.value();
            set_edited_filename.set(value.clone());
            set_touched.set(true);
            // What the last push said was said of what was typed then.
            set_push_error.set(None);

            // What a save would say of the name
            set_filename_error.set(name_error(&value));

            check_diff();
        }
    };

    // Handle content change
    let handle_content_change = {
        let check_diff = check_diff_debounced.clone();
        move |ev: Event| {
            let target = ev.target().unwrap();
            let textarea: HtmlTextAreaElement = target.unchecked_into();
            let value = textarea.value();
            set_edited_content.set(value.clone());
            set_touched.set(true);
            // What the last push said was said of what was typed then.
            set_push_error.set(None);

            // Validate content
            let err = validate_contract_content(&value);
            if err.is_empty() {
                set_validation_error.set(None);
            } else {
                set_validation_error.set(Some(err));
            }

            check_diff();
        }
    };

    // What is typed is checked here before it is saved: the name, as a save
    // would check it, and that the text reads. False, with the error shown,
    // when it is not to be saved.
    let typed_is_ready = move |filename: &str, content: &str| {
        if let Some(error) = name_error(filename) {
            set_filename_error.set(Some(error));
            return false;
        }
        let err = validate_contract_content(content);
        if !err.is_empty() {
            set_validation_error.set(Some(err));
            return false;
        }
        true
    };

    // Save what is typed to the card. Gives the name it was saved under,
    // shown in the field when it is not the one typed. A refused save is
    // shown, one about the name under the filename field and any other in
    // the modal's error line, and gives nothing.
    let save_typed = move |filename: String, content: String| -> Option<String> {
        let edit = Edit {
            id: contract_id.get_untracked(),
            name: filename.clone(),
            text: content,
        };
        match on_save.run(edit) {
            Ok(saved_as) => {
                if saved_as != filename {
                    set_edited_filename.set(saved_as.clone());
                }
                Some(saved_as)
            }
            Err(refused) => {
                if refused.is_about_the_name() {
                    set_filename_error.set(Some(refused.to_string()));
                } else {
                    set_push_error.set(Some(refused.to_string()));
                }
                None
            }
        }
    };

    // Handle save (local only)
    let handle_save = move |_| {
        let filename = edited_filename.get();
        let content = edited_content.get();
        if !typed_is_ready(&filename, &content) {
            return;
        }
        // The modal stays open on a save that was refused.
        if save_typed(filename, content).is_some() {
            on_hide.run(());
        }
    };

    // Handle push to server
    let handle_push = move |_| {
        let id = contract_id.get();
        let typed = edited_filename.get();
        let content = edited_content.get();
        if !typed_is_ready(&typed, &content) {
            return;
        }

        // Save locally first. Nothing is pushed for a save that was refused.
        if save_typed(typed, content.clone()).is_none() {
            return;
        }
        // The push goes to the name just saved, and the set says whether the
        // server takes it: a card may be saved under a name it is not pushed
        // to.
        let path = match set.with_untracked(|s| s.push_path(&id, PushFrom::Modal)) {
            Ok(path) => path,
            Err(refused) => {
                set_push_error.set(Some(refused.to_string()));
                return;
            }
        };

        set_is_pushing.set(true);
        set_push_error.set(None);

        spawn_local(async move {
            match push_contract_to_server(&path, &content).await {
                Ok(()) => {
                    // Call onPush callback with the card, and where to
                    match on_push.run((id, path)) {
                        Ok(()) => {
                            // Update local state to reflect sync
                            set_local_diff_status.set(DiffStatus {
                                is_different: false,
                                is_loading: false,
                                error: None,
                            });
                            set_push_error.set(None);
                        }
                        // Pushed, and the card could not be told so.
                        Err(refused) => set_push_error.set(Some(refused)),
                    }
                }
                Err(e) => {
                    set_push_error.set(Some(e));
                }
            }
            set_is_pushing.set(false);
        });
    };

    // Handle close/cancel
    let handle_close = move |_| {
        on_hide.run(());
    };

    // Close only when both press and release land on the backdrop itself, so
    // a text selection dragged out of the dialog doesn't close it.
    let backdrop_press = StoredValue::new(false);
    let on_backdrop_mousedown = move |ev: MouseEvent| {
        backdrop_press.set_value(ev.target() == ev.current_target());
    };
    let on_backdrop_click = move |ev: MouseEvent| {
        let pressed = backdrop_press.get_value();
        backdrop_press.set_value(false);
        if !(pressed && ev.target() == ev.current_target()) {
            return;
        }
        // Nothing edited since the modal opened: closing loses no work.
        // Otherwise it's unclear whether the click meant Cancel or Close, so
        // ask for one of those instead.
        if touched.get_untracked() {
            set_outside_warning.set(true);
        } else {
            on_hide.run(());
        }
    };

    // Keyboard shortcuts are handled via the modal's keydown event handler directly in the view

    // Collapse diff when there's no difference
    Effect::new(move |_| {
        if !local_diff_status.get().is_different {
            set_show_diff.set(false);
        }
    });

    // Compute diff for display
    let diff_result = move || -> Option<SideBySideDiff> {
        let status = local_diff_status.get();
        if !status.is_different || status.is_loading {
            return None;
        }
        let content = edited_content.get();
        let server = server_text.get();
        Some(compute_side_by_side_diff(&content, server.as_deref()))
    };

    // Determine if we're visible
    let is_visible = move || show.get();
    let current_diff_status = move || local_diff_status.get();

    // Handle keydown for keyboard shortcuts
    let handle_keydown = {
        let handle_save = handle_save.clone();
        let on_hide = on_hide.clone();
        move |ev: KeyboardEvent| {
            // Escape to close modal
            if ev.key() == "Escape" {
                ev.prevent_default();
                on_hide.run(());
            }
            // Shift+Enter to save from anywhere (just closes when read-only)
            if ev.key() == "Enter" && ev.shift_key() {
                ev.prevent_default();
                if read_only.get_untracked() {
                    on_hide.run(());
                } else {
                    handle_save(ev.unchecked_into::<MouseEvent>());
                }
            }
        }
    };

    view! {
        <div
            class="modal"
            class:show=is_visible
            style:display=move || if is_visible() { "block" } else { "none" }
            tabindex="-1"
            on:keydown=handle_keydown
            on:mousedown=on_backdrop_mousedown
            on:click=on_backdrop_click
            node_ref=modal_ref
        >
            <div class="modal-dialog modal-lg">
                <div class="modal-content">
                    // Modal header with diff indicator
                    <div
                        class="modal-header"
                        style=move || {
                            if validation_error.get().is_some() || filename_error.get().is_some() {
                                "border-top: 3px solid #dc3545; border-left: 3px solid #dc3545; border-right: 3px solid #dc3545; border-bottom: 2px solid #dc3545; background-color: rgba(220, 53, 69, 0.1);"
                            } else if current_diff_status().is_different {
                                "border-top: 3px solid #ffc107; border-left: 3px solid #ffc107; border-right: 3px solid #ffc107; border-bottom: 2px solid #ffc107; background-color: rgba(255, 193, 7, 0.1);"
                            } else {
                                ""
                            }
                        }
                    >
                        <h5 class="modal-title" style="display: flex; align-items: center; gap: 0.5rem;">
                            {move || if read_only.get() { "Following Server Contract" } else { "Edit Contract" }}
                            // Loading spinner or status badges
                            {move || {
                                if current_diff_status().is_loading {
                                    view! {
                                        <div class="spinner-border spinner-border-sm text-secondary" role="status">
                                            <span class="visually-hidden">"Loading..."</span>
                                        </div>
                                    }.into_any()
                                } else if validation_error.get().is_some() || filename_error.get().is_some() {
                                    view! {
                                        <span class="badge bg-danger d-flex align-items-center gap-1">
                                            <svg xmlns="http://www.w3.org/2000/svg" width="14" height="14" fill="currentColor" viewBox="0 0 16 16">
                                                <path d="M8.982 1.566a1.13 1.13 0 0 0-1.96 0L.165 13.233c-.457.778.091 1.767.98 1.767h13.713c.889 0 1.438-.99.98-1.767L8.982 1.566zM8 5c.535 0 .954.462.9.995l-.35 3.507a.552.552 0 0 1-1.1 0L7.1 5.995A.905.905 0 0 1 8 5zm.002 6a1 1 0 1 1 0 2 1 1 0 0 1 0-2z"/>
                                            </svg>
                                            "Invalid"
                                        </span>
                                    }.into_any()
                                } else if current_diff_status().is_different {
                                    view! {
                                        <span class="badge bg-warning d-flex align-items-center gap-1">
                                            <svg xmlns="http://www.w3.org/2000/svg" width="14" height="14" fill="currentColor" viewBox="0 0 16 16">
                                                <path d="M8.982 1.566a1.13 1.13 0 0 0-1.96 0L.165 13.233c-.457.778.091 1.767.98 1.767h13.713c.889 0 1.438-.99.98-1.767L8.982 1.566zM8 5c.535 0 .954.462.9.995l-.35 3.507a.552.552 0 0 1-1.1 0L7.1 5.995A.905.905 0 0 1 8 5zm.002 6a1 1 0 1 1 0 2 1 1 0 0 1 0-2z"/>
                                            </svg>
                                            "Diff"
                                        </span>
                                    }.into_any()
                                } else {
                                    view! { <span></span> }.into_any()
                                }
                            }}
                        </h5>
                        <button
                            type="button"
                            class="btn-close"
                            on:click=handle_close
                        ></button>
                    </div>

                    // Modal body
                    <div
                        class="modal-body"
                        style=move || {
                            let base = "max-height: 70vh; overflow-y: auto;";
                            if validation_error.get().is_some() || filename_error.get().is_some() {
                                format!("{} border-left: 3px solid #dc3545; border-right: 3px solid #dc3545; background-color: rgba(220, 53, 69, 0.05);", base)
                            } else if current_diff_status().is_different {
                                format!("{} border-left: 3px solid #ffc107; border-right: 3px solid #ffc107; background-color: rgba(255, 193, 7, 0.05);", base)
                            } else {
                                base.to_string()
                            }
                        }
                    >
                        // Editable filename as title
                        <div style="margin-bottom: 1rem;">
                            <input
                                type="text"
                                class=move || if filename_error.get().is_some() { "form-control is-invalid" } else { "form-control" }
                                style="font-size: 1.25rem; font-weight: 500; border: 1px solid transparent; padding: 0.25rem 0.5rem;"
                                placeholder="untitled-contract.yaml"
                                prop:value=move || edited_filename.get()
                                readonly=move || read_only.get()
                                on:input=handle_filename_change
                            />
                            {move || filename_error.get().map(|e| view! { <div class="invalid-feedback" style="display: block;">{e}</div> })}
                            // Which names the server takes, where one is typed
                            <Show when=move || !read_only.get()>
                                <div class="form-text name-mode-hint">
                                    {move || name_mode_hint(set.with(|s| s.name_mode()))}
                                </div>
                            </Show>
                        </div>

                        // Following status, in place of the diff
                        <Show when=move || read_only.get()>
                            <div class="alert alert-info py-2" style="margin-bottom: 1rem;">
                                {move || format!(
                                    "Following {} on the server. This copy is read-only; turn following off on the card to edit it.",
                                    original_server_path.get().unwrap_or_default()
                                )}
                            </div>
                            {move || pending.get().map(|p| view! {
                                <div class="alert alert-danger" style="margin-bottom: 1rem;">
                                    <div style="margin-bottom: 0.5rem;">
                                        <strong>"The server copy is invalid."</strong>
                                        " The card and the graph keep the last good version, shown below."
                                    </div>
                                    <div style="white-space: pre-wrap; font-family: monospace; font-size: 0.9em; margin-bottom: 0.5rem;">
                                        {contract_error_detail(&p.text)}
                                    </div>
                                    <label class="form-label">"Server copy (invalid)"</label>
                                    <textarea
                                        class="form-control"
                                        rows="8"
                                        style="font-family: monospace;"
                                        readonly
                                        prop:value=p.text
                                    ></textarea>
                                </div>
                            })}
                        </Show>

                        // Diff status - always visible, collapsible
                        <div style="margin-bottom: 1rem;" style:display=move || if read_only.get() { "none" } else { "block" }>
                            <button
                                type="button"
                                class=move || {
                                    if current_diff_status().is_loading {
                                        "btn btn-outline-secondary w-100"
                                    } else if current_diff_status().is_different {
                                        "btn btn-outline-warning w-100"
                                    } else {
                                        "btn btn-outline-success w-100"
                                    }
                                }
                                style="display: flex; align-items: center; justify-content: space-between; padding: 0.5rem 1rem;"
                                disabled=move || !current_diff_status().is_different
                                on:click=move |_| set_show_diff.update(|v| *v = !*v)
                            >
                                <span style="display: flex; align-items: center; gap: 0.5rem;">
                                    {move || if current_diff_status().is_different && show_diff.get() {
                                        view! {
                                            <svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" fill="currentColor" viewBox="0 0 16 16">
                                                <path fill-rule="evenodd" d="M1.646 4.646a.5.5 0 0 1 .708 0L8 10.293l5.646-5.647a.5.5 0 0 1 .708.708l-6 6a.5.5 0 0 1-.708 0l-6-6a.5.5 0 0 1 0-.708z"/>
                                            </svg>
                                        }.into_any()
                                    } else if current_diff_status().is_different {
                                        view! {
                                            <svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" fill="currentColor" viewBox="0 0 16 16">
                                                <path fill-rule="evenodd" d="M4.646 1.646a.5.5 0 0 1 .708 0l6 6a.5.5 0 0 1 0 .708l-6 6a.5.5 0 0 1-.708-.708L10.293 8 4.646 2.354a.5.5 0 0 1 0-.708z"/>
                                            </svg>
                                        }.into_any()
                                    } else {
                                        view! {
                                            <svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" fill="currentColor" viewBox="0 0 16 16">
                                                <path d="M12.736 3.97a.733.733 0 0 1 1.047 0c.286.289.29.756.01 1.05L7.88 12.01a.733.733 0 0 1-1.065.02L3.217 8.384a.757.757 0 0 1 0-1.06.733.733 0 0 1 1.047 0l3.052 3.093 5.4-6.425a.247.247 0 0 1 .02-.022Z"/>
                                            </svg>
                                        }.into_any()
                                    }}
                                    {move || {
                                        if current_diff_status().is_loading {
                                            "Checking server version..."
                                        } else if current_diff_status().is_different {
                                            "Differs from server version"
                                        } else {
                                            "In sync with server"
                                        }
                                    }}
                                </span>
                                {move || {
                                    if current_diff_status().is_loading {
                                        view! {
                                            <div class="spinner-border spinner-border-sm" role="status">
                                                <span class="visually-hidden">"Loading..."</span>
                                            </div>
                                        }.into_any()
                                    } else {
                                        view! { <span></span> }.into_any()
                                    }
                                }}
                            </button>

                            // Collapsible diff view
                            <Show when=move || show_diff.get() && current_diff_status().is_different>
                                <div style="margin-top: 1rem;">
                                    {move || {
                                        if let Some(diff) = diff_result() {
                                            view! {
                                                <DiffView diff=diff />
                                            }.into_any()
                                        } else {
                                            view! { <span></span> }.into_any()
                                        }
                                    }}
                                </div>
                            </Show>
                        </div>

                        // Push error alert
                        {move || {
                            if let Some(error) = push_error.get() {
                                view! {
                                    <div class="alert alert-danger" style="margin-bottom: 1rem; white-space: pre-wrap;">
                                        {error}
                                    </div>
                                }.into_any()
                            } else {
                                view! { <span></span> }.into_any()
                            }
                        }}

                        // Form fields
                        <div>
                            // Validation status - always visible, collapsible
                            <div style="margin-bottom: 1rem;">
                                <button
                                    type="button"
                                    class=move || {
                                        if validation_error.get().is_some() {
                                            "btn btn-outline-danger w-100"
                                        } else {
                                            "btn btn-outline-success w-100"
                                        }
                                    }
                                    style="display: flex; align-items: center; justify-content: space-between; padding: 0.5rem 1rem; text-align: left;"
                                    disabled=move || validation_error.get().is_none()
                                    on:click=move |_| set_show_error.update(|v| *v = !*v)
                                >
                                    <span style="display: flex; align-items: center; gap: 0.5rem; min-width: 0; flex: 1;">
                                        {move || if validation_error.get().is_some() && show_error.get() {
                                            view! {
                                                <svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" fill="currentColor" viewBox="0 0 16 16" style="flex-shrink: 0;">
                                                    <path fill-rule="evenodd" d="M1.646 4.646a.5.5 0 0 1 .708 0L8 10.293l5.646-5.647a.5.5 0 0 1 .708.708l-6 6a.5.5 0 0 1-.708 0l-6-6a.5.5 0 0 1 0-.708z"/>
                                                </svg>
                                            }.into_any()
                                        } else if validation_error.get().is_some() {
                                            view! {
                                                <svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" fill="currentColor" viewBox="0 0 16 16" style="flex-shrink: 0;">
                                                    <path fill-rule="evenodd" d="M4.646 1.646a.5.5 0 0 1 .708 0l6 6a.5.5 0 0 1 0 .708l-6 6a.5.5 0 0 1-.708-.708L10.293 8 4.646 2.354a.5.5 0 0 1 0-.708z"/>
                                                </svg>
                                            }.into_any()
                                        } else {
                                            view! {
                                                <svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" fill="currentColor" viewBox="0 0 16 16" style="flex-shrink: 0;">
                                                    <path d="M12.736 3.97a.733.733 0 0 1 1.047 0c.286.289.29.756.01 1.05L7.88 12.01a.733.733 0 0 1-1.065.02L3.217 8.384a.757.757 0 0 1 0-1.06.733.733 0 0 1 1.047 0l3.052 3.093 5.4-6.425a.247.247 0 0 1 .02-.022Z"/>
                                                </svg>
                                            }.into_any()
                                        }}
                                        <span style="overflow: hidden; text-overflow: ellipsis; white-space: nowrap;">
                                            {move || {
                                                if let Some(error) = validation_error.get() {
                                                    summary_line(&error)
                                                } else {
                                                    "Valid YAML".to_string()
                                                }
                                            }}
                                        </span>
                                    </span>
                                </button>

                                // Collapsible full error view
                                <Show when=move || show_error.get() && validation_error.get().is_some()>
                                    <div class="alert alert-danger" style="margin-top: 0.5rem; margin-bottom: 0; white-space: pre-wrap; font-family: monospace; font-size: 0.9em;">
                                        // The sentences again, with the pointer under a
                                        // located one. The error stands when the text
                                        // gives no detail of its own.
                                        {move || {
                                            let detail = contract_error_detail(&edited_content.get());
                                            if detail.is_empty() {
                                                validation_error.get().unwrap_or_default()
                                            } else {
                                                detail
                                            }
                                        }}
                                    </div>
                                </Show>
                            </div>

                            // Content textarea
                            <div class="mb-3">
                                <label class="form-label">
                                    {move || if pending.get().is_some() { "Contract YAML (last good)" } else { "Contract YAML" }}
                                </label>
                                <textarea
                                    class="form-control"
                                    rows="15"
                                    placeholder="Enter contract YAML"
                                    style="font-family: monospace;"
                                    readonly=move || read_only.get()
                                    prop:value=move || edited_content.get()
                                    on:input=handle_content_change
                                ></textarea>
                            </div>
                        </div>
                    </div>

                    <Show when=move || outside_warning.get()>
                        <div
                            class="alert alert-warning mb-0 rounded-0 py-2"
                            role="alert"
                            style="display: flex; justify-content: space-between; align-items: center;"
                        >
                            <span>"Contract changed: click Cancel to discard or Close to keep your edits."</span>
                            <button
                                type="button"
                                class="btn-close"
                                aria-label="Dismiss"
                                on:click=move |_| set_outside_warning.set(false)
                            ></button>
                        </div>
                    </Show>

                    // Modal footer
                    <div
                        class="modal-footer"
                        style=move || {
                            let base = "display: flex; justify-content: space-between; align-items: center;";
                            if validation_error.get().is_some() || filename_error.get().is_some() {
                                format!("{} border-bottom: 3px solid #dc3545; border-left: 3px solid #dc3545; border-right: 3px solid #dc3545; background-color: rgba(220, 53, 69, 0.05);", base)
                            } else if current_diff_status().is_different {
                                format!("{} border-bottom: 3px solid #ffc107; border-left: 3px solid #ffc107; border-right: 3px solid #ffc107; background-color: rgba(255, 193, 7, 0.05);", base)
                            } else {
                                base.to_string()
                            }
                        }
                    >
                        // Push button (left side; none while following)
                        <button
                            type="button"
                            class="btn btn-primary"
                            style:visibility=move || if read_only.get() { "hidden" } else { "visible" }
                            disabled=move || {
                                is_pushing.get()
                                    || validation_error.get().is_some()
                                    || filename_error.get().is_some()
                                    || !current_diff_status().is_different
                            }
                            on:click=handle_push
                        >
                            {move || {
                                if is_pushing.get() {
                                    view! {
                                        <span>
                                            <span class="spinner-border spinner-border-sm me-1" role="status"></span>
                                            "Pushing..."
                                        </span>
                                    }.into_any()
                                } else {
                                    view! { <span>"Push"</span> }.into_any()
                                }
                            }}
                        </button>

                        // Cancel and Close buttons (right side)
                        <div style="display: flex; gap: 0.5rem;">
                            <button
                                type="button"
                                class="btn btn-secondary"
                                on:click=handle_close.clone()
                            >
                                "Cancel"
                            </button>
                            <button
                                type="button"
                                class="btn btn-primary"
                                disabled=move || {
                                    !read_only.get()
                                        && (validation_error.get().is_some() || filename_error.get().is_some())
                                }
                                on:click=move |ev| {
                                    if read_only.get_untracked() {
                                        on_hide.run(());
                                    } else {
                                        handle_save(ev);
                                    }
                                }
                            >
                                "Close"
                            </button>
                        </div>
                    </div>
                </div>
            </div>
        </div>
        // Modal backdrop
        <Show when=is_visible>
            <div class="modal-backdrop fade show"></div>
        </Show>
    }
}

/// Component to render the side-by-side diff view
#[component]
fn DiffView(diff: SideBySideDiff) -> impl IntoView {
    view! {
        <div style="display: grid; grid-template-columns: 1fr 1fr; gap: 1px; border: 1px solid #dee2e6; border-radius: 4px; overflow: hidden; font-family: monospace; font-size: 0.9em; max-height: 400px; overflow-y: auto;">
            // Left column - New code (local)
            <div style="background-color: #fff;">
                <div style="padding: 0.5rem; background-color: #f6f8fa; border-bottom: 1px solid #dee2e6; font-weight: bold; font-size: 0.85em;">
                    "New (Local)"
                </div>
                {diff.left.iter().map(|line| {
                    let bg_color = match line.line_type {
                        DiffLineType::Added => "#d4edda",
                        DiffLineType::Unchanged => "#f6f8fa",
                        DiffLineType::Empty | DiffLineType::Removed => "#fff",
                    };
                    view! {
                        <div
                            style=format!("padding: 0.25rem 0.5rem; background-color: {}; white-space: pre-wrap; min-height: 1.5em;", bg_color)
                        >
                            {line.text.clone()}
                        </div>
                    }
                }).collect_view()}
            </div>

            // Right column - Old code (server)
            <div style="background-color: #fff;">
                <div style="padding: 0.5rem; background-color: #f6f8fa; border-bottom: 1px solid #dee2e6; font-weight: bold; font-size: 0.85em;">
                    "Old (Server)"
                </div>
                {diff.right.iter().map(|line| {
                    let bg_color = match line.line_type {
                        DiffLineType::Removed => "#f8d7da",
                        DiffLineType::Unchanged => "#f6f8fa",
                        DiffLineType::Empty | DiffLineType::Added => "#fff",
                    };
                    view! {
                        <div
                            style=format!("padding: 0.25rem 0.5rem; background-color: {}; white-space: pre-wrap; min-height: 1.5em;", bg_color)
                        >
                            {line.text.clone()}
                        </div>
                    }
                }).collect_view()}
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_line_cuts_a_long_first_line_without_splitting_a_character() {
        // 56 ASCII characters, then two-byte ones: byte 57 falls inside one.
        let line = format!("{}{}", "a".repeat(56), "\u{e9}".repeat(10));
        let error = format!("{}\nsecond line", line);
        assert_eq!(summary_line(&error), format!("{}\u{e9}...", "a".repeat(56)));
        assert_eq!(summary_line("short\nsecond"), "short");
        let sixty = "\u{e9}".repeat(60);
        assert_eq!(summary_line(&sixty), sixty);
    }
}
