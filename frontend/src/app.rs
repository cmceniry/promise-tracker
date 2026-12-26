use leptos::prelude::*;

use crate::cards_signal::ask;
use crate::components::{ContractCarder, ContractGrapher, HeldStrip, RepairedStrip};
use crate::contract_set::{Contract, ContractSet, Repair};
use crate::follow_sync::FollowSync;
use crate::models::generate_id;
use crate::utils::stored::{load, load_name_mode, save, HeldLists, StoredList};

const CONTRACTS: StoredList = StoredList {
    key: "contracts",
    entries: "contracts",
};
const SIMULATIONS: StoredList = StoredList {
    key: "simulations",
    entries: "simulations",
};
const FOLLOWED_DIRS: StoredList = StoredList {
    key: "followed_dirs",
    entries: "followed directories",
};
const FOLLOW_EXCLUSIONS: StoredList = StoredList {
    key: "follow_exclusions",
    entries: "excluded files",
};

/// Load contracts from localStorage, through the set: each is read again
/// (its stored error is what the build that saved it said), and a list that
/// breaks a rule of the set is put right. Gives what was changed with it.
/// The set starts in the name mode the server last said, lowercase if it has
/// said none; following asks the server again (`follow_sync.rs`).
fn load_contracts(held: HeldLists) -> (ContractSet, Vec<Repair>) {
    let stored: Vec<Contract> = load(held, CONTRACTS, vec![]);
    ContractSet::load(stored, &mut generate_id, load_name_mode())
}

#[component]
pub fn App() -> impl IntoView {
    // Stored lists that did not read in full. Loading a list holds it before
    // the effect that saves it can run.
    let held: HeldLists = RwSignal::new(vec![]);
    provide_context(held);

    // Load initial simulations from localStorage, defaults to ["A", "B"]
    let initial_simulations = load(held, SIMULATIONS, vec!["A".to_string(), "B".to_string()]);

    // Create simulations state signal
    let (simulations, set_simulations) = signal(initial_simulations);

    // Load initial contracts from localStorage
    let (initial_contracts, repairs) = load_contracts(held);

    // Create contract state signals
    let (contracts, set_contracts) = signal(initial_contracts);

    // What loading changed in the stored cards, shown until it is dismissed.
    // Not stored: the list as put right is what is saved from here on.
    let repairs = RwSignal::new(repairs);

    // Following server files: asks the server its name mode, fetches followed
    // cards and keeps the event stream open while anything is followed. Cards
    // reach it through context.
    let followed_dirs = RwSignal::new(load(held, FOLLOWED_DIRS, vec![]));
    let follow_exclusions = RwSignal::new(load(held, FOLLOW_EXCLUSIONS, vec![]));
    let dirs_held = held.with_untracked(|h| h.iter().any(|h| h.list == FOLLOWED_DIRS));
    let follow = FollowSync::start(
        contracts,
        set_contracts,
        simulations,
        followed_dirs,
        follow_exclusions,
        dirs_held,
    );
    provide_context(follow);

    // Persist followed directories and exclusions whenever they change
    Effect::new(move |_| followed_dirs.with(|d| save(held, FOLLOWED_DIRS, d)));
    Effect::new(move |_| follow_exclusions.with(|e| save(held, FOLLOW_EXCLUSIONS, e)));

    // Persist simulations to localStorage whenever they change
    Effect::new(move |_| simulations.with(|s| save(held, SIMULATIONS, s)));

    // Persist contracts to localStorage whenever they change
    Effect::new(move |_| contracts.with(|c| save(held, CONTRACTS, c.cards())));

    // Add simulation callback
    let add_simulation = move |_| {
        let current_sims = simulations.get();

        // Check maximum constraint (5 simulations: A-E)
        if current_sims.len() >= 5 {
            web_sys::window()
                .unwrap()
                .alert_with_message("Maximum of 5 simulations reached (A-E)")
                .ok();
            return;
        }

        // Generate next letter by incrementing last char
        let next_letter = if current_sims.is_empty() {
            "A".to_string()
        } else {
            let last = current_sims.last().unwrap();
            let last_char = last.chars().next().unwrap();
            let next_char = ((last_char as u8) + 1) as char;
            next_char.to_string()
        };

        set_simulations.update(|sims| {
            sims.push(next_letter);
        });
    };

    // Remove simulation callback
    let remove_simulation = move |_| {
        let current_sims = simulations.get();

        // Check minimum constraint (must keep at least 1 simulation)
        if current_sims.len() <= 1 {
            web_sys::window()
                .unwrap()
                .alert_with_message("Must keep at least 1 simulation (A)")
                .ok();
            return;
        }

        // Get the simulation being removed
        let removed_sim = current_sims.last().unwrap().clone();

        // Remove last simulation from the list
        set_simulations.update(|sims| {
            sims.pop();
        });

        // Clean up all contracts: remove deleted simulation from their sims HashSet
        let _ = ask(set_contracts, |c| {
            c.drop_simulation(&removed_sim);
            Ok(())
        });
    };

    // New cards made from the graph side, e.g. a SuperAgent from a selection.
    // The set picks the name; a refusal goes back to the graph, which shows it.
    let add_contract =
        Callback::new(move |(sim, text): (String, String)| -> Result<(), String> {
            ask(set_contracts, |c| {
                c.add_from_graph(generate_id(), &mut js_sys::Math::random, text, &sim)
            })
            .map_err(|refused| refused.to_string())
        });

    view! {
        <div class="App">
            <div class="container-fluid">
                <HeldStrip held=held />
                <RepairedStrip repairs=repairs />
                <div class="row app-row">
                    <div class="col-md-3 app-column">
                        <ContractCarder
                            contracts=contracts
                            set_contracts=set_contracts
                            simulations=simulations
                        />
                    </div>
                    <div class="col-md-9 app-column">
                        <ContractGrapher
                            contracts=contracts
                            simulations=simulations
                            ready=follow.ready
                            on_add_simulation=Callback::new(add_simulation)
                            on_remove_simulation=Callback::new(remove_simulation)
                            on_add_contract=add_contract
                        />
                    </div>
                </div>
            </div>
        </div>
    }
}
