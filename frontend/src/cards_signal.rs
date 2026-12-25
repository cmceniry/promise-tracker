//! The signal that holds the loaded contracts, and how it is written.
//!
//! The set (`contract_set.rs`) names nothing of Leptos, so the notifying is
//! here: an operation that was refused notifies nobody, and neither does one
//! of following's that says it changed nothing. Every write to the signal goes
//! through one of these two.

use leptos::prelude::*;

use crate::contract_set::{ContractSet, Refused};

/// Run an operation a user asked for. Notifies unless it was refused.
pub fn ask<T>(
    set_contracts: WriteSignal<ContractSet>,
    operation: impl FnOnce(&mut ContractSet) -> Result<T, Refused>,
) -> Result<T, Refused> {
    set_contracts
        .try_maybe_update(|set| {
            let result = operation(set);
            (result.is_ok(), result)
        })
        // The signal lives as long as the app. Without it no card is loaded.
        .unwrap_or(Err(Refused::Gone))
}

/// Run an operation of following's, which says whether it changed a card or
/// the list. Notifies only if it did, and gives back what it said.
pub fn land(
    set_contracts: WriteSignal<ContractSet>,
    operation: impl FnOnce(&mut ContractSet) -> bool,
) -> bool {
    set_contracts
        .try_maybe_update(|set| {
            let changed = operation(set);
            (changed, changed)
        })
        .unwrap_or(false)
}
