use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_drag_reorder::{provide_drag_reorder, use_drag_reorder, HoverPosition};
use oco_ref::Oco;
use std::collections::HashSet;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{Event, FileReader, HtmlElement, HtmlInputElement, KeyboardEvent};

use crate::components::{ContractBrowser, ContractCard, ContractEditModal, DiffStatus, FollowView};
use crate::contract_set::{self, Refused};
use crate::follow::{card_state, card_tooltip, controlling_dir, dir_label, exclusions_under};
use crate::follow_sync::FollowSync;
use crate::models::{generate_id, Contract, FollowState};
use crate::utils::{
    check_filename_diff, compare_contracts, fetch_server_contract, push_contract_to_server,
};

/// What the upload dialog says of a refused file: the refusal's sentence, in
/// the words the dialog has always had round a name that is taken and round
/// one of the wrong form.
fn upload_alert(refused: &Refused, file: &str) -> String {
    match refused {
        Refused::FilenameTaken { .. } | Refused::ServerPathTaken { .. } => format!(
            "{} Please rename the file or remove the existing contract.",
            refused
        ),
        Refused::NameForm(_) => format!("Invalid filename: {}\n\nFile: {}", refused, file),
        _ => refused.to_string(),
    }
}

/// Say something in an alert.
fn alert(message: &str) {
    web_sys::window()
        .unwrap()
        .alert_with_message(message)
        .ok();
}

/// Container managing multiple contract cards with drag-and-drop.
#[component]
pub fn ContractCarder(
    contracts: ReadSignal<Vec<Contract>>,
    set_contracts: WriteSignal<Vec<Contract>>,
    simulations: ReadSignal<Vec<String>>,
) -> impl IntoView {
    // Modal visibility signals
    let (show_upload_modal, set_show_upload_modal) = signal(false);
    let (show_browser_modal, set_show_browser_modal) = signal(false);
    let (show_edit_modal, set_show_edit_modal) = signal(false);
    let (editing_contract, set_editing_contract) = signal::<Option<Contract>>(None);

    let follow = expect_context::<FollowSync>();

    // Ref for focusing the upload modal
    let upload_modal_ref = NodeRef::<leptos::html::Div>::new();

    // Create panel order signal for drag reorder (single column)
    // Uses Oco<'static, str> as required by leptos_drag_reorder
    let panel_order: RwSignal<Vec<Oco<'static, str>>> = RwSignal::new(
        contracts
            .get_untracked()
            .iter()
            .map(|c| Oco::from(c.id.clone()))
            .collect::<Vec<_>>(),
    );

    // Sync panel_order when contracts change (e.g., add/delete)
    Effect::new(move |_| {
        let current_contracts = contracts.get();
        let current_order = panel_order.get();

        // Get IDs from contracts
        let contract_ids: HashSet<String> =
            current_contracts.iter().map(|c| c.id.clone()).collect();
        let order_ids: HashSet<String> = current_order.iter().map(|o| o.to_string()).collect();

        // Check if we need to update (new contracts added or contracts removed)
        if contract_ids != order_ids {
            // Keep existing order for contracts that still exist, append new ones
            let mut new_order: Vec<Oco<'static, str>> = current_order
                .into_iter()
                .filter(|id| {
                    let id_str: &str = id.as_ref();
                    contract_ids.contains(id_str)
                })
                .collect();

            // Add any new contracts at the end
            for contract in &current_contracts {
                if !new_order
                    .iter()
                    .any(|id| id.as_ref() as &str == contract.id.as_str())
                {
                    new_order.push(Oco::from(contract.id.clone()));
                }
            }

            panel_order.set(new_order);
        }
    });

    // Sync contracts order when panel_order changes (from drag reorder)
    Effect::new(move |_| {
        let order: Vec<String> = panel_order.get().iter().map(|o| o.to_string()).collect();
        set_contracts.update(|c| contract_set::reorder(c, &order));
    });

    // Provide drag reorder context (single column)
    let [column_ref]: [NodeRef<leptos::html::Div>; 1] = provide_drag_reorder([panel_order]);

    // Add a blank contract
    let add_blank_contract = move |_| {
        let sims = simulations.get_untracked();
        let mut added = Ok(());
        set_contracts.update(|c| {
            added = contract_set::add_blank(c, generate_id(), &mut js_sys::Math::random, &sims);
        });
        if let Err(refused) = added {
            alert(&refused.to_string());
        }
    };

    // Open upload modal
    let open_upload_modal = move |_| {
        set_show_upload_modal.set(true);
    };

    // Close upload modal
    let close_upload_modal = move |_| {
        set_show_upload_modal.set(false);
    };

    // Handle escape key for upload modal
    let handle_upload_keydown = move |ev: KeyboardEvent| {
        if ev.key() == "Escape" {
            ev.prevent_default();
            set_show_upload_modal.set(false);
        }
    };

    // Focus upload modal when it opens
    Effect::new(move |_| {
        if show_upload_modal.get() {
            if let Some(el) = upload_modal_ref.get() {
                let _ = el.unchecked_ref::<HtmlElement>().focus();
            }
        }
    });

    // Open browser modal
    let open_browser_modal = move |_| {
        set_show_browser_modal.set(true);
    };

    // Close browser modal
    let close_browser_modal = Callback::new(move |_: ()| {
        set_show_browser_modal.set(false);
    });

    // Handle file selection and upload
    let handle_file_change = move |ev: Event| {
        let target = ev.target().unwrap();
        let input: HtmlInputElement = target.unchecked_into();

        if let Some(files) = input.files() {
            if let Some(file) = files.get(0) {
                let filename = file.name();

                // Read file contents
                let reader = FileReader::new().unwrap();
                let reader_clone = reader.clone();
                let sims = simulations.get_untracked();

                // The set says at the write whether the name can be had, and
                // the dialog stays open on a file that was not added.
                let onload = Closure::wrap(Box::new(move |_: Event| {
                    if let Ok(result) = reader_clone.result() {
                        if let Some(text) = result.as_string() {
                            let mut added = Ok(());
                            set_contracts.update(|c| {
                                added =
                                    contract_set::add_upload(c, generate_id(), &filename, text, &sims);
                            });
                            match added {
                                Ok(()) => set_show_upload_modal.set(false),
                                Err(refused) => alert(&upload_alert(&refused, &filename)),
                            }
                        }
                    }
                }) as Box<dyn FnMut(_)>);

                reader.set_onload(Some(onload.as_ref().unchecked_ref()));
                reader.read_as_text(&file).ok();
                onload.forget(); // Prevent closure from being dropped
            }
        }

        // Reset the input so the same file can be selected again
        input.set_value("");
    };

    // Handle contract loaded from API browser, which gives the server path
    // both as the id and as the filename. A refusal goes back to the browser,
    // which shows it.
    let handle_api_load = Callback::new(
        move |(path, _, content): (String, String, String)| -> Result<(), String> {
            let sims = simulations.get_untracked();
            // Loading an excluded path brings it back under its directory.
            let state = follow.loading_comes_in_as(&path);
            let mut added = Ok(());
            set_contracts.update(|c| {
                added =
                    contract_set::add_from_server(c, generate_id(), &path, content, &sims, state);
            });
            added.map_err(|refused| refused.to_string())?;
            // Only now that the card is in is the exclusion lifted.
            follow.loaded_from_server(&path);
            // Modal will stay open - user can close it manually
            Ok(())
        },
    );

    // Delete a contract
    let delete_contract = Callback::new(move |contract_id: String| {
        // A card a followed directory controls is excluded on delete, or the
        // directory would bring it back on the next refetch.
        if let Some(card) = contracts
            .get_untracked()
            .iter()
            .find(|c| c.id == contract_id)
        {
            follow.release(card);
        }
        let mut deleted = Ok(());
        set_contracts.update(|c| deleted = contract_set::delete(c, &contract_id));
        if let Err(refused) = deleted {
            alert(&refused.to_string());
        }
    });

    // Toggle simulation for a contract
    let toggle_sim = Callback::new(move |(contract_id, sim): (String, String)| {
        let sims = simulations.get_untracked();
        let mut toggled = Ok(());
        set_contracts.update(|c| {
            toggled = contract_set::toggle_simulation(c, &contract_id, &sim, &sims);
        });
        if let Err(refused) = toggled {
            alert(&refused.to_string());
        }
    });

    // Open edit modal for a contract
    let open_edit = Callback::new(move |contract_id: String| {
        let current = contracts.get_untracked();
        if let Some(contract) = current.iter().find(|c| c.id == contract_id) {
            set_editing_contract.set(Some(contract.clone()));
            set_show_edit_modal.set(true);
        }
    });

    // A followed card can change under an open (read-only) modal: keep the
    // modal showing the card's current server copy.
    Effect::new(move |_| {
        let list = contracts.get();
        if !show_edit_modal.get_untracked() {
            return;
        }
        let Some(current) = editing_contract.get_untracked() else {
            return;
        };
        if let Some(fresh) = list.iter().find(|c| c.id == current.id) {
            let was_or_is_followed =
                current.follow != FollowState::Off || fresh.follow != FollowState::Off;
            if was_or_is_followed && *fresh != current {
                set_editing_contract.set(Some(fresh.clone()));
            }
        }
    });

    // Follow toggle on a card
    let toggle_follow = Callback::new(move |contract_id: String| follow.toggle(contract_id));

    // Close edit modal
    let close_edit_modal = Callback::new(move |_: ()| {
        set_show_edit_modal.set(false);
        set_editing_contract.set(None);
    });

    // Save edited contract: gives the modal the name it was saved under, or
    // why it was not saved
    let save_contract = Callback::new(move |edited: Contract| -> Result<String, Refused> {
        let mut saved = Err(Refused::Gone);
        set_contracts.update(|c| {
            saved = contract_set::save_edit(
                c,
                &edited.id,
                &edited.filename,
                edited.content,
                &mut js_sys::Math::random,
            );
        });
        saved
    });

    // Push contract to server (callback from edit modal)
    let push_contract = Callback::new(move |pushed: Contract| -> Result<(), String> {
        let mut recorded = Ok(());
        set_contracts.update(|c| {
            recorded = contract_set::record_modal_push(
                c,
                &pushed.id,
                &pushed.filename,
                pushed.content,
                pushed.server_path.as_deref(),
            );
        });
        recorded.map_err(|refused| refused.to_string())
    });

    // Update server_path after a successful push from the card
    let update_server_path = Callback::new(
        move |(contract_id, new_server_path): (String, String)| -> Result<(), String> {
            let mut recorded = Ok(());
            set_contracts.update(|c| {
                recorded = contract_set::record_push(c, &contract_id, &new_server_path);
            });
            recorded.map_err(|refused| refused.to_string())
        },
    );

    // Every name a card answers to, for the browser to mark as loaded (as a
    // Memo for reactive tracking)
    let downloaded_paths = Memo::new(move |_| contracts.with(|c| contract_set::names(c)));

    view! {
        <div style="height: 100vh; overflow-y: auto;">
            // Followed server directories
            <Show when=move || !follow.followed_dirs.get().is_empty()>
                <div class="d-flex flex-wrap gap-1 mb-2">
                    <For
                        each=move || follow.followed_dirs.get()
                        key=|dir| dir.clone()
                        children=move |dir| {
                            let label = dir_label(&dir);
                            let dir_for_count = dir.clone();
                            let excluded = Memo::new(move |_| {
                                exclusions_under(&follow.exclusions.get(), &dir_for_count)
                                    .into_iter()
                                    .map(str::to_string)
                                    .collect::<Vec<_>>()
                            });
                            let live = move || follow.connected.get();
                            let label_for_title = label.clone();
                            let label_for_close = label.clone();
                            let dir_for_close = dir.clone();
                            view! {
                                <span
                                    class=move || if live() {
                                        "badge bg-info text-dark d-inline-flex align-items-center gap-1"
                                    } else {
                                        "badge bg-secondary d-inline-flex align-items-center gap-1"
                                    }
                                    title=move || format!(
                                        "Following every contract under {} on the server · {}",
                                        label_for_title,
                                        if live() { "live" } else { "stale: reconnecting to the server" }
                                    )
                                >
                                    "📡 " {label.clone()} " · " {move || if live() { "live" } else { "stale" }}
                                    <Show when=move || !excluded.get().is_empty()>
                                        <span
                                            class="badge bg-light text-dark"
                                            title=move || format!(
                                                "Not followed (restore from Load from Server):\n{}",
                                                excluded.get().join("\n")
                                            )
                                        >
                                            {move || format!("{} excluded", excluded.get().len())}
                                        </span>
                                    </Show>
                                    <button
                                        type="button"
                                        class="btn-close"
                                        style="font-size: 0.55em;"
                                        aria-label=format!("Stop following {}", label_for_close)
                                        title=format!("Stop following {} (its cards stay, as local copies)", label_for_close)
                                        on:click=move |_| follow.unfollow_dir(dir_for_close.clone())
                                    ></button>
                                </span>
                            }
                        }
                    />
                </div>
            </Show>

            // Contract cards list - iterate in panel_order to maintain drag order
            // The column_ref must be attached to the container for drag reorder to work
            <div node_ref=column_ref>
                <For
                    each=move || {
                        let order = panel_order.get();
                        let all_contracts = contracts.get();
                        order
                            .into_iter()
                            .enumerate()
                            .filter_map(|(index, id)| {
                                all_contracts
                                    .iter()
                                    .find(|c| c.id == id)
                                    .map(|c| (index, c.clone()))
                            })
                            .collect::<Vec<_>>()
                    }
                    key=|(_, c)| c.id.clone()
                    children=move |(index, contract)| {
                        let card_class = if index % 2 == 0 {
                            "contract-card-even"
                        } else {
                            "contract-card-odd"
                        };

                        // Create reactive signals for this contract's properties
                        let contract_id_for_reactive = contract.id.clone();
                        let contract_sims_signal = Memo::new(move |_| {
                            contracts
                                .get()
                                .iter()
                                .find(|c| c.id == contract_id_for_reactive)
                                .map(|c| c.sims.clone())
                                .unwrap_or_default()
                        });

                        let contract_id_for_filename = contract.id.clone();
                        let contract_filename_signal = Memo::new(move |_| {
                            contracts
                                .get()
                                .iter()
                                .find(|c| c.id == contract_id_for_filename)
                                .map(|c| c.filename.clone())
                                .unwrap_or_default()
                        });

                        let contract_id_for_content = contract.id.clone();
                        let contract_content_signal = Memo::new(move |_| {
                            contracts
                                .get()
                                .iter()
                                .find(|c| c.id == contract_id_for_content)
                                .map(|c| c.content.clone())
                                .unwrap_or_default()
                        });

                        let contract_id_for_error = contract.id.clone();
                        let contract_error_signal = Memo::new(move |_| {
                            contracts
                                .get()
                                .iter()
                                .find(|c| c.id == contract_id_for_error)
                                .map(|c| c.err.clone())
                                .unwrap_or_default()
                        });

                        let contract_id_for_server_path = contract.id.clone();
                        let contract_server_path_signal = Memo::new(move |_| {
                            contracts
                                .get()
                                .iter()
                                .find(|c| c.id == contract_id_for_server_path)
                                .and_then(|c| c.server_path.clone())
                        });

                        let contract_id_for_follow = contract.id.clone();
                        let contract_follow_signal = Memo::new(move |_| {
                            contracts
                                .get()
                                .iter()
                                .find(|c| c.id == contract_id_for_follow)
                                .map(|c| c.follow)
                                .unwrap_or_default()
                        });

                        let contract_id_for_follow_view = contract.id.clone();
                        let follow_view_signal = Memo::new(move |_| {
                            let list = contracts.get();
                            let c = list.iter().find(|c| c.id == contract_id_for_follow_view)?;
                            if c.follow == FollowState::Off {
                                return None;
                            }
                            let path = c.server_path.clone()?;
                            let statuses = follow.statuses.get();
                            let status = statuses.get(&path);
                            let state = card_state(c, status, follow.connected.get());
                            let dirs = follow.followed_dirs.get();
                            let via = if c.follow == FollowState::ViaDir {
                                controlling_dir(&path, &dirs)
                            } else {
                                None
                            };
                            Some(FollowView {
                                state,
                                tooltip: card_tooltip(&path, via, state, status),
                                flash: status.map(|s| s.flash).unwrap_or(0),
                                pending_err: c.pending.as_ref().map(|p| p.err.clone()),
                            })
                        });

                        view! {
                            <DraggableContractCard
                                contract_id=contract.id.clone()
                                card_class=card_class.to_string()
                                contract_filename=contract_filename_signal
                                contract_content=contract_content_signal
                                contract_error=contract_error_signal
                                contract_sims=contract_sims_signal
                                contract_server_path=contract_server_path_signal
                                contract_follow=contract_follow_signal
                                follow_view=follow_view_signal
                                on_toggle_follow=toggle_follow
                                on_delete=delete_contract
                                on_toggle_sim=toggle_sim
                                on_edit=open_edit
                                on_push_complete=update_server_path
                                simulations=simulations
                            />
                        }
                    }
                />
            </div>

            // Add blank contract button
            <div class="card mb-2">
                <button
                    class="btn btn-outline-primary w-100"
                    on:click=add_blank_contract
                    aria-label="Add Another Contract"
                >
                    <span class="me-1">"+"</span>
                    "New Contract"
                </button>
            </div>

            // Upload contract button
            <div class="card mb-2">
                <button
                    class="btn btn-outline-secondary w-100"
                    on:click=open_upload_modal
                    aria-label="Upload Contract"
                >
                    <span class="me-1">"↑"</span>
                    "Upload Contract"
                </button>
            </div>

            // Load from server button
            <div class="card mb-2">
                <button
                    class="btn btn-outline-info w-100"
                    on:click=open_browser_modal
                    aria-label="Load Contract from API"
                >
                    <span class="me-1">"☁"</span>
                    "Load from Server"
                </button>
            </div>

            // Upload modal
            <div
                class="modal"
                class:show=move || show_upload_modal.get()
                style:display=move || if show_upload_modal.get() { "block" } else { "none" }
                tabindex="-1"
                on:keydown=handle_upload_keydown
                node_ref=upload_modal_ref
            >
                <div class="modal-dialog">
                    <div class="modal-content">
                        <div class="modal-header">
                            <h5 class="modal-title">"Upload Contract File"</h5>
                            <button
                                type="button"
                                class="btn-close"
                                on:click=close_upload_modal
                            ></button>
                        </div>
                        <div class="modal-body">
                            <input
                                type="file"
                                class="form-control"
                                accept=".yaml,.yml"
                                on:change=handle_file_change
                            />
                        </div>
                        <div class="modal-footer">
                            <button
                                type="button"
                                class="btn btn-secondary"
                                on:click=close_upload_modal
                            >
                                "Cancel"
                            </button>
                        </div>
                    </div>
                </div>
            </div>
            // Upload modal backdrop
            <Show when=move || show_upload_modal.get()>
                <div class="modal-backdrop fade show"></div>
            </Show>

            // Contract browser modal
            <ContractBrowser
                show=show_browser_modal
                on_hide=close_browser_modal
                on_select_contract=handle_api_load
                downloaded_contract_paths=downloaded_paths
            />

            // Contract edit modal
            <ContractEditModal
                show=show_edit_modal
                contract=editing_contract
                on_hide=close_edit_modal
                on_save=save_contract
                on_push=push_contract
                diff_status=DiffStatus::default()
            />
        </div>
    }
}

/// Wrapper component for a draggable contract card using leptos_drag_reorder
#[component]
fn DraggableContractCard(
    contract_id: String,
    card_class: String,
    #[prop(into)] contract_filename: Signal<String>,
    #[prop(into)] contract_content: Signal<String>,
    #[prop(into)] contract_error: Signal<String>,
    #[prop(into)] contract_sims: Signal<HashSet<String>>,
    #[prop(into)] contract_server_path: Signal<Option<String>>,
    #[prop(into)] contract_follow: Signal<FollowState>,
    #[prop(into)] follow_view: Signal<Option<FollowView>>,
    #[prop(into)] on_toggle_follow: Callback<String>,
    #[prop(into)] on_delete: Callback<String>,
    #[prop(into)] on_toggle_sim: Callback<(String, String)>,
    #[prop(into)] on_edit: Callback<String>,
    #[prop(into)] on_push_complete: Callback<(String, String), Result<(), String>>,
    #[prop(into)] simulations: Signal<Vec<String>>,
) -> impl IntoView {
    let drag = use_drag_reorder(contract_id.clone());

    // Compute border style based on hover position
    let border_style = move || match drag.hover_position.get() {
        Some(HoverPosition::Above) => "border-top: 3px solid #0d6efd; margin-top: -3px;",
        Some(HoverPosition::Below) => "border-bottom: 3px solid #0d6efd; margin-bottom: -3px;",
        None => "",
    };

    // Enable dragging by default
    Effect::new(move |_| {
        (drag.set_draggable)(true);
    });

    // Reactive diff status: fetch from server and compare
    let (diff_status, set_diff_status) = signal(DiffStatus::default());

    Effect::new(move |_| {
        let server_path = contract_server_path.get();
        let filename = contract_filename.get();
        let content = contract_content.get();

        // A followed card is the server copy; there is nothing to compare.
        // Unfollowing re-runs this and the normal differs check returns.
        if contract_follow.get() != FollowState::Off {
            set_diff_status.set(DiffStatus::default());
            return;
        }

        let path_to_check = server_path.as_deref().unwrap_or(&filename);
        if path_to_check.trim().is_empty() {
            return;
        }

        let path_owned = path_to_check.to_string();

        set_diff_status.set(DiffStatus {
            is_different: false,
            is_loading: true,
            error: None,
        });

        spawn_local(async move {
            match fetch_server_contract(&path_owned).await {
                Ok(Some(fetched_text)) => {
                    let content_differs = compare_contracts(&content, &fetched_text);
                    let filename_differs =
                        check_filename_diff(&filename, server_path.as_deref());
                    set_diff_status.set(DiffStatus {
                        is_different: content_differs || filename_differs,
                        is_loading: false,
                        error: None,
                    });
                }
                Ok(None) => {
                    // Contract not found on server
                    set_diff_status.set(DiffStatus {
                        is_different: true,
                        is_loading: false,
                        error: None,
                    });
                }
                Err(e) => {
                    set_diff_status.set(DiffStatus {
                        is_different: false,
                        is_loading: false,
                        error: Some(e),
                    });
                }
            }
        });
    });

    // Handle push: do the async push here so we can update diff_status directly
    let card_id_for_push = contract_id.clone();
    let handle_card_push = Callback::new(move |_contract_id: String| {
        let filename = contract_filename.get_untracked();
        let content = contract_content.get_untracked();
        let server_path = contract_server_path.get_untracked();
        let id = card_id_for_push.clone();

        let push_path = server_path
            .as_deref()
            .unwrap_or(&filename)
            .to_string();

        set_diff_status.set(DiffStatus {
            is_different: false,
            is_loading: true,
            error: None,
        });

        spawn_local(async move {
            match push_contract_to_server(&push_path, &content).await {
                Ok(()) => {
                    let new_server_path = server_path.unwrap_or_else(|| filename.clone());
                    match on_push_complete.run((id, new_server_path)) {
                        Ok(()) => set_diff_status.set(DiffStatus {
                            is_different: false,
                            is_loading: false,
                            error: None,
                        }),
                        // The push worked, and the card was not linked to it:
                        // said where a failed push is, in the set's sentence.
                        Err(refused) => {
                            set_diff_status.set(DiffStatus {
                                is_different: true,
                                is_loading: false,
                                error: Some(refused.clone()),
                            });
                            alert(&refused);
                        }
                    }
                }
                Err(e) => {
                    set_diff_status.set(DiffStatus {
                        is_different: true,
                        is_loading: false,
                        error: Some(e.clone()),
                    });
                    web_sys::window()
                        .unwrap()
                        .alert_with_message(&format!("Push failed: {}", e))
                        .ok();
                }
            }
        });
    });

    view! {
        <div
            node_ref=drag.node_ref
            draggable=move || if drag.draggable.get() { "true" } else { "false" }
            on:dragstart=drag.on_dragstart
            on:dragend=drag.on_dragend
            style=border_style
        >
            <ContractCard
                contract_id=contract_id
                contract_filename=contract_filename
                contract_content=contract_content
                contract_error=contract_error
                contract_sims=contract_sims
                on_delete=on_delete
                on_toggle_sim=on_toggle_sim
                on_edit=on_edit
                on_push=handle_card_push
                simulations=simulations
                card_class_name=card_class
                diff_status=diff_status
                contract_server_path=contract_server_path
                follow_view=follow_view
                on_toggle_follow=on_toggle_follow
            />
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_upload_dialog_keeps_its_words_round_the_sets_sentence() {
        let taken = Refused::FilenameTaken {
            name: "b.yaml".to_string(),
        };
        assert_eq!(
            upload_alert(&taken, "b.yaml"),
            "A contract with filename \"b.yaml\" already exists. Please rename the file or remove the existing contract."
        );
        let came_from = Refused::ServerPathTaken {
            name: "b.yaml".to_string(),
            card: "a.yaml".to_string(),
        };
        assert_eq!(
            upload_alert(&came_from, "b.yaml"),
            "\"b.yaml\" is the server file the contract \"a.yaml\" came from. Please rename the file or remove the existing contract."
        );
        let form = Refused::NameForm("Filename must end with \".yaml\"".to_string());
        assert_eq!(
            upload_alert(&form, "b.txt"),
            "Invalid filename: Filename must end with \".yaml\"\n\nFile: b.txt"
        );
        let id = Refused::IdTaken {
            id: "x".to_string(),
        };
        assert_eq!(upload_alert(&id, "b.yaml"), id.to_string());
    }
}
