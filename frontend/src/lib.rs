mod app;
mod cards_signal;
mod components;
mod contract_set;
mod follow;
mod follow_sync;
mod models;
mod utils;

pub use contract_set::Contract;

use wasm_bindgen::prelude::*;

#[wasm_bindgen(start)]
pub fn main() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(app::App);
}
