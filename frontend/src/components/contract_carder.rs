use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_drag_reorder::{provide_drag_reorder, use_drag_reorder, HoverPosition};
use oco_ref::Oco;
use std::collections::HashSet;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{Event, FileReader, HtmlElement, HtmlInputElement, KeyboardEvent};

use crate::cards_signal::ask;
use crate::components::{ContractBrowser, ContractCard, ContractEditModal, DiffStatus, FollowView};
use crate::contract_set::{Contract, ContractSet, Edit, PushFrom, Refused};
use crate::follow::{
    card_state, card_tooltip, controlling_dir, dir_label, dir_refusal, exclusions_under,
};
use crate::follow_sync::FollowSync;
use crate::models::{generate_id, FollowState};
use crate::utils::{
    check_filename_diff, compare_contracts, fetch_server_contract, name_mode_hint,
    push_contract_to_server,
};

/// What the upload dialog says of a refused file: the refusal's sentence, in
/// the words the dialog has always had round a name that is taken and round
/// one of the wrong form. The sentence for the form is the name rule's.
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
    contracts: ReadSignal<ContractSet>,
    set_contracts: WriteSignal<ContractSet>,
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
            .cards()
            .iter()
            .map(|c| Oco::from(c.id().to_string()))
            .collect::<Vec<_>>(),
    );

    // Sync panel_order when contracts change (e.g., add/delete)
    Effect::new(move |_| {
        let current = contracts.get();
        let current_contracts = current.cards();
        let current_order = panel_order.get();

        // Get IDs from contracts
        let contract_ids: HashSet<String> =
            current_contracts.iter().map(|c| c.id().to_string()).collect();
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
            for contract in current_contracts {
                if !new_order
                    .iter()
                    .any(|id| id.as_ref() as &str == contract.id())
                {
                    new_order.push(Oco::from(contract.id().to_string()));
                }
            }

            panel_order.set(new_order);
        }
    });

    // Sync contracts order when panel_order changes (from drag reorder)
    Effect::new(move |_| {
        let order: Vec<String> = panel_order.get().iter().map(|o| o.to_string()).collect();
        let _ = ask(set_contracts, |c| {
            c.reorder(&order);
            Ok(())
        });
    });

    // Provide drag reorder context (single column)
    let [column_ref]: [NodeRef<leptos::html::Div>; 1] = provide_drag_reorder([panel_order]);

    // Add a blank contract
    let add_blank_contract = move |_| {
        let sims = simulations.get_untracked();
        let added = ask(set_contracts, |c| {
            c.add_blank(generate_id(), &mut js_sys::Math::random, &sims)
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

                // The set says at the write whether the name can be had, and
                // the dialog stays open on a file that was not added. The
                // simulations are those there are at the write too.
                let onload = Closure::wrap(Box::new(move |_: Event| {
                    if let Ok(result) = reader_clone.result() {
                        if let Some(text) = result.as_string() {
                            let sims = simulations.get_untracked();
                            let added = ask(set_contracts, |c| {
                                c.add_upload(generate_id(), &filename, text, &sims)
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
            ask(set_contracts, |c| {
                c.add_from_server(generate_id(), &path, content, &sims, state)
            })
            .map_err(|refused| refused.to_string())?;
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
            .cards()
            .iter()
            .find(|c| c.id() == contract_id)
        {
            follow.release(card);
        }
        if let Err(refused) = ask(set_contracts, |c| c.delete(&contract_id)) {
            alert(&refused.to_string());
        }
    });

    // Toggle simulation for a contract
    let toggle_sim = Callback::new(move |(contract_id, sim): (String, String)| {
        let sims = simulations.get_untracked();
        let toggled = ask(set_contracts, |c| c.toggle_simulation(&contract_id, &sim, &sims));
        if let Err(refused) = toggled {
            alert(&refused.to_string());
        }
    });

    // Open edit modal for a contract
    let open_edit = Callback::new(move |contract_id: String| {
        let current = contracts.get_untracked();
        if let Some(contract) = current.cards().iter().find(|c| c.id() == contract_id) {
            set_editing_contract.set(Some(contract.clone()));
            set_show_edit_modal.set(true);
        }
    });

    // A followed card can change under an open (read-only) modal: keep the
    // modal showing the card's current server copy.
    Effect::new(move |_| {
        let current_contracts = contracts.get();
        if !show_edit_modal.get_untracked() {
            return;
        }
        let Some(current) = editing_contract.get_untracked() else {
            return;
        };
        if let Some(fresh) = current_contracts.cards().iter().find(|c| c.id() == current.id()) {
            let was_or_is_followed =
                current.follow() != FollowState::Off || fresh.follow() != FollowState::Off;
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
    let save_contract = Callback::new(move |edit: Edit| -> Result<String, Refused> {
        ask(set_contracts, |c| c.save_edit(edit, &mut js_sys::Math::random))
    });

    // Update server_path after a successful push, from the card or from the
    // edit modal
    let update_server_path = Callback::new(
        move |(contract_id, new_server_path): (String, String)| -> Result<(), String> {
            ask(set_contracts, |c| c.record_push(&contract_id, &new_server_path))
                .map_err(|refused| refused.to_string())
        },
    );

    // Where a push from a card goes, asked of the set before it is sent, or
    // why it is not sent
    let push_path = Callback::new(move |contract_id: String| -> Result<String, String> {
        contracts
            .with_untracked(|c| c.push_path(&contract_id, PushFrom::Card))
            .map_err(|refused| refused.to_string())
    });

    // Which names the server takes, said where a name is typed
    let name_mode = Memo::new(move |_| contracts.with(|c| c.name_mode()));

    // Every name a card answers to, for the browser to mark as loaded (as a
    // Memo for reactive tracking)
    let downloaded_paths = Memo::new(move |_| contracts.with(|c| c.names()));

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
                            // Why the directory is not followed, if the name
                            // rule refuses its path: it is not sent to the
                            // server, and the chip says so.
                            let dir_for_rule = dir.clone();
                            let refused = Memo::new(move |_| dir_refusal(&dir_for_rule, name_mode.get()));
                            let label_for_title = label.clone();
                            let label_for_close = label.clone();
                            let dir_for_close = dir.clone();
                            view! {
                                <span
                                    class=move || if live() && refused.get().is_none() {
                                        "badge bg-info text-dark d-inline-flex align-items-center gap-1 followed-dir"
                                    } else {
                                        "badge bg-secondary d-inline-flex align-items-center gap-1 followed-dir"
                                    }
                                    title=move || match refused.get() {
                                        Some(sentence) => sentence,
                                        None => format!(
                                            "Following every contract under {} on the server · {}",
                                            label_for_title,
                                            if live() { "live" } else { "stale: reconnecting to the server" }
                                        ),
                                    }
                                >
                                    "📡 " {label.clone()} " · " {move || if refused.get().is_some() {
                                        "not followed"
                                    } else if live() {
                                        "live"
                                    } else {
                                        "stale"
                                    }}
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
                                    .cards()
                                    .iter()
                                    .find(|c| id == c.id())
                                    .map(|c| (index, c.clone()))
                            })
                            .collect::<Vec<_>>()
                    }
                    key=|(_, c)| c.id().to_string()
                    children=move |(index, contract)| {
                        let card_class = if index % 2 == 0 {
                            "contract-card-even"
                        } else {
                            "contract-card-odd"
                        };

                        // Create reactive signals for this contract's properties
                        let contract_id_for_reactive = contract.id().to_string();
                        let contract_sims_signal = Memo::new(move |_| {
                            contracts
                                .get()
                                .cards()
                                .iter()
                                .find(|c| c.id() == contract_id_for_reactive)
                                .map(|c| c.sims().clone())
                                .unwrap_or_default()
                        });

                        let contract_id_for_filename = contract.id().to_string();
                        let contract_filename_signal = Memo::new(move |_| {
                            contracts
                                .get()
                                .cards()
                                .iter()
                                .find(|c| c.id() == contract_id_for_filename)
                                .map(|c| c.filename().to_string())
                                .unwrap_or_default()
                        });

                        let contract_id_for_content = contract.id().to_string();
                        let contract_content_signal = Memo::new(move |_| {
                            contracts
                                .get()
                                .cards()
                                .iter()
                                .find(|c| c.id() == contract_id_for_content)
                                .map(|c| c.content().to_string())
                                .unwrap_or_default()
                        });

                        let contract_id_for_error = contract.id().to_string();
                        let contract_error_signal = Memo::new(move |_| {
                            contracts
                                .get()
                                .cards()
                                .iter()
                                .find(|c| c.id() == contract_id_for_error)
                                .map(|c| c.err().to_string())
                                .unwrap_or_default()
                        });

                        let contract_id_for_server_path = contract.id().to_string();
                        let contract_server_path_signal = Memo::new(move |_| {
                            contracts
                                .get()
                                .cards()
                                .iter()
                                .find(|c| c.id() == contract_id_for_server_path)
                                .and_then(|c| c.server_path().map(str::to_string))
                        });

                        let contract_id_for_follow = contract.id().to_string();
                        let contract_follow_signal = Memo::new(move |_| {
                            contracts
                                .get()
                                .cards()
                                .iter()
                                .find(|c| c.id() == contract_id_for_follow)
                                .map(|c| c.follow())
                                .unwrap_or_default()
                        });

                        // Why the card has no server name, if the name rule
                        // refuses one of its names
                        let contract_id_for_refused = contract.id().to_string();
                        let contract_refused_name_signal = Memo::new(move |_| {
                            contracts.with(|set| {
                                set.cards()
                                    .iter()
                                    .find(|c| c.id() == contract_id_for_refused)
                                    .and_then(|c| set.refused_name(c))
                            })
                        });

                        // Whether a push from the card would be refused for
                        // where it goes: to where the card came from, else to
                        // its filename. The card is then not compared with
                        // the server either, so it has no push button.
                        let contract_id_for_push_refused = contract.id().to_string();
                        let push_refused_signal = Memo::new(move |_| {
                            contracts.with(|set| {
                                set.push_path(&contract_id_for_push_refused, PushFrom::Card)
                                    .is_err()
                            })
                        });

                        // Why the card cannot start following where it came
                        // from, if the name rule refuses that path
                        let contract_id_for_follow_refused = contract.id().to_string();
                        let follow_refused_signal = Memo::new(move |_| {
                            contracts.with(|set| {
                                set.cards()
                                    .iter()
                                    .find(|c| c.id() == contract_id_for_follow_refused)
                                    .and_then(|c| c.server_path())
                                    .and_then(|path| set.asks_rule(path).err())
                                    .map(|refused| refused.to_string())
                            })
                        });

                        let contract_id_for_follow_view = contract.id().to_string();
                        let follow_view_signal = Memo::new(move |_| {
                            let list = contracts.get();
                            let c = list.cards().iter().find(|c| c.id() == contract_id_for_follow_view)?;
                            if c.follow() == FollowState::Off {
                                return None;
                            }
                            let path = c.server_path()?.to_string();
                            let statuses = follow.statuses.get();
                            let status = statuses.get(&path);
                            let state = card_state(c, status, follow.connected.get());
                            let dirs = follow.followed_dirs.get();
                            let via = if c.follow() == FollowState::ViaDir {
                                controlling_dir(&path, &dirs)
                            } else {
                                None
                            };
                            Some(FollowView {
                                state,
                                tooltip: card_tooltip(&path, via, state, status),
                                flash: status.map(|s| s.flash).unwrap_or(0),
                                pending_err: c.pending().map(|p| p.err.clone()),
                            })
                        });

                        view! {
                            <DraggableContractCard
                                contract_id=contract.id().to_string()
                                card_class=card_class.to_string()
                                contract_filename=contract_filename_signal
                                contract_content=contract_content_signal
                                contract_error=contract_error_signal
                                contract_sims=contract_sims_signal
                                contract_server_path=contract_server_path_signal
                                contract_follow=contract_follow_signal
                                contract_refused_name=contract_refused_name_signal
                                push_refused=push_refused_signal
                                follow_refused=follow_refused_signal
                                follow_view=follow_view_signal
                                on_toggle_follow=toggle_follow
                                on_delete=delete_contract
                                on_toggle_sim=toggle_sim
                                on_edit=open_edit
                                push_path=push_path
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
                            // Which names the server takes, where one is given
                            <div class="form-text name-mode-hint">
                                {move || name_mode_hint(name_mode.get())}
                            </div>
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
                set=contracts
                on_hide=close_edit_modal
                on_save=save_contract
                on_push=update_server_path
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
    /// Why the card has no server name; none for a card that has one
    #[prop(into)]
    contract_refused_name: Signal<Option<String>>,
    /// The set would refuse a push from the card, for where it goes
    #[prop(into)]
    push_refused: Signal<bool>,
    /// Why the set would refuse a follow of where the card came from
    #[prop(into)]
    follow_refused: Signal<Option<String>>,
    #[prop(into)] follow_view: Signal<Option<FollowView>>,
    #[prop(into)] on_toggle_follow: Callback<String>,
    #[prop(into)] on_delete: Callback<String>,
    #[prop(into)] on_toggle_sim: Callback<(String, String)>,
    #[prop(into)] on_edit: Callback<String>,
    /// Where a push of the card goes, or why it is not sent
    #[prop(into)]
    push_path: Callback<String, Result<String, String>>,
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

    // Each run of the compare has a number, and only the newest writes its
    // answer: one still out when the card changed, began to follow or came to
    // go to a path the rule refuses says nothing of the card as it is now.
    let compare_run = StoredValue::new(0u64);

    Effect::new(move |_| {
        let server_path = contract_server_path.get();
        let filename = contract_filename.get();
        let content = contract_content.get();
        let run = compare_run.get_value() + 1;
        compare_run.set_value(run);

        // A followed card is the server copy; there is nothing to compare.
        // Unfollowing re-runs this and the normal differs check returns.
        if contract_follow.get() != FollowState::Off {
            set_diff_status.set(DiffStatus::default());
            return;
        }

        // A card whose push would go to a path the name rule refuses is not
        // compared with the server, which serves no such path: no "differs",
        // and so no push from the card. The set says where a push goes, and
        // whether the rule takes it.
        if push_refused.get() {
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
            let answer = fetch_server_contract(&path_owned).await;
            // A newer run has the say, and a card that is gone has none.
            if compare_run.try_get_value() != Some(run) {
                return;
            }
            match answer {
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
        let content = contract_content.get_untracked();
        let id = card_id_for_push.clone();

        // The set says where the push goes: to where the card came from, else
        // to its filename. A path the name rule refuses is not sent.
        let path = match push_path.run(id.clone()) {
            Ok(path) => path,
            Err(refused) => {
                alert(&format!("Push failed: {}", refused));
                return;
            }
        };

        set_diff_status.set(DiffStatus {
            is_different: false,
            is_loading: true,
            error: None,
        });

        spawn_local(async move {
            match push_contract_to_server(&path, &content).await {
                Ok(()) => match on_push_complete.run((id, path)) {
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
                },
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
                refused_name=contract_refused_name
                follow_refused=follow_refused
                follow_view=follow_view
                on_toggle_follow=on_toggle_follow
            />
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use promise_tracker::contract_path::NameMode;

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
        // The form's sentence is the name rule's, as the set gives it.
        let mut set = ContractSet::load(vec![], &mut || "id".to_string(), NameMode::Lowercase).0;
        let form = set
            .add_upload("1".to_string(), "b.txt", String::new(), &[])
            .unwrap_err();
        assert_eq!(
            upload_alert(&form, "b.txt"),
            "Invalid filename: 'b.txt' does not end in .yaml or .yml\n\nFile: b.txt"
        );
        let capital = set
            .add_upload("1".to_string(), "Sub/B.yaml", String::new(), &[])
            .unwrap_err();
        assert_eq!(
            upload_alert(&capital, "Sub/B.yaml"),
            "Invalid filename: 'Sub/B.yaml' has a capital letter, and this server takes lowercase names\n\nFile: Sub/B.yaml"
        );
        let id = Refused::IdTaken {
            id: "x".to_string(),
        };
        assert_eq!(upload_alert(&id, "b.yaml"), id.to_string());
    }
}
