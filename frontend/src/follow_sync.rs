//! Following server contract files: the browser half.
//!
//! One app-wide [`FollowSync`] owns the shared `/events` stream and every
//! fetch of a followed contract. It is provided as Leptos context by `App`.
//! The decisions themselves (follow set, event planning, keep-last-good) are
//! the pure functions in [`crate::follow`].
//!
//! - The stream is open only while the follow set is non-empty, and is
//!   reopened whenever the set changes (a `Memo`, so unrelated card edits do
//!   not reconnect it).
//! - Every open, first or reconnect, refetches every followed contract: the
//!   stream does not replay what happened while it was down.
//! - On an error the stream is closed and reopened by us with backoff
//!   (1 s doubling to 30 s), rather than left to the browser's own retry,
//!   which gives up for good on a non-200 answer.
//! - On page load every followed card is fetched once the server has said
//!   its name mode, without waiting for the stream, and `ready` turns true
//!   once each has answered (or after a short timeout). The graph does not
//!   build until then, so it never draws the persisted copies only to redraw
//!   them a moment later.
//! - The server is asked its name mode (`GET /store`) at load and before
//!   every open of the stream, first or retry. The mode heard is kept in the
//!   browser's storage and told to the set, and only then is anything
//!   followed fetched: a card following a path the server no longer takes has
//!   stopped following by then, so the `404` for its path does not remove
//!   it.
//! - Nothing followed is fetched, and no stream is opened, unless `/store`
//!   answered just before. An answer that fails or names no mode leaves the
//!   mode as it was, and is a connect that failed: it is tried again with the
//!   stream's backoff, and the open that follows an answer fetches everything.
//!   At load there is then no first fetch, and the graph draws the stored
//!   copies when the timeout is up.
//!
//! - Followed directories (`followed_dirs`) and the global exclusion list
//!   (`exclusions`) live here too, persisted by `App`. Every open also
//!   re-lists each followed directory, to pick up files added while the
//!   stream was down and to prune exclusions whose files are gone; `ViaDir`
//!   cards whose files vanished drop out through the refetch (a 404 removes
//!   them).

use gloo_timers::callback::Timeout;
use leptos::prelude::*;
use leptos::task::spawn_local;
use promise_tracker::contract_path::NameMode;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{EventSource, MessageEvent};

use crate::cards_signal::land;
use crate::components::collect_contracts_under;
use crate::contract_set::{Contract, ContractSet, Refused};
use crate::follow::{
    add_exclusion, controlling_dir, dir_controls, dir_label, excluded_without_card,
    dir_refusal, exclusion_on_release, follow_mode_for, follow_set, followed_paths,
    is_under_dir, needs_discard_confirm, normalize_dir, plan_dir_listing, plan_event,
    prune_exclusions_listed, prune_exclusions_to_dirs, remove_exclusion, ChangeEvent,
    FetchStatus,
};
use crate::models::{generate_id, FollowState};
use crate::utils::stored::save_name_mode;
use crate::utils::{fetch_name_mode, fetch_server_contract};

/// How long the first graph build waits on followed cards at most.
const READY_TIMEOUT_MS: u32 = 4_000;
const BACKOFF_START_MS: u32 = 1_000;
const BACKOFF_MAX_MS: u32 = 30_000;

/// App-wide follow state and actions. All fields are signals, so it is `Copy`.
#[derive(Clone, Copy)]
pub struct FollowSync {
    contracts: ReadSignal<ContractSet>,
    set_contracts: WriteSignal<ContractSet>,
    /// New cards from a followed directory join every simulation.
    simulations: ReadSignal<Vec<String>>,
    /// Followed server directories (normalized; "" is the root).
    pub followed_dirs: RwSignal<Vec<String>>,
    /// Server paths excluded from every directory follow (sorted).
    pub exclusions: RwSignal<Vec<String>>,
    /// Directories being listed and loaded by a Follow click right now.
    pub busy_dirs: RwSignal<HashSet<String>>,
    /// Per server path, what this session knows about the server copy.
    pub statuses: RwSignal<HashMap<String, FetchStatus>>,
    /// The event stream is open.
    pub connected: RwSignal<bool>,
    /// Followed cards have had their first fetch (or it timed out).
    pub ready: RwSignal<bool>,
    /// The newest fetch issued per path; older answers are dropped.
    issued: StoredValue<HashMap<String, u64>>,
}

impl FollowSync {
    /// Set up following for these cards: initial fetches and the stream.
    /// `dirs_held` when the stored directories did not read in full.
    pub fn start(
        contracts: ReadSignal<ContractSet>,
        set_contracts: WriteSignal<ContractSet>,
        simulations: ReadSignal<Vec<String>>,
        followed_dirs: RwSignal<Vec<String>>,
        exclusions: RwSignal<Vec<String>>,
        dirs_held: bool,
    ) -> Self {
        let sync = FollowSync {
            contracts,
            set_contracts,
            simulations,
            followed_dirs,
            exclusions,
            busy_dirs: RwSignal::new(HashSet::new()),
            statuses: RwSignal::new(HashMap::new()),
            connected: RwSignal::new(false),
            ready: RwSignal::new(false),
            issued: StoredValue::new(HashMap::new()),
        };

        // A `ViaDir` card no followed directory covers (storage edited, or
        // saved mid-unfollow) is an ordinary card. Not while the stored
        // directories are held: the one that covers it may not have read.
        let dirs = followed_dirs.get_untracked();
        if !dirs_held {
            land(set_contracts, |c| c.release_uncovered(&dirs) > 0);
        }

        // Initial fetch of everything followed, before the graph builds. It
        // waits for the server's name mode: a card that stops following for
        // the mode is not fetched. The paths fetched are here once the mode
        // is heard. If it is not, nothing is fetched here: the mode stored
        // may not be the server's, and a `404` for a path the server does not
        // take would remove a card. The stream asks again, and its open
        // fetches everything.
        let startup: RwSignal<Option<Vec<String>>> = RwSignal::new(None);
        if followed_paths(contracts.get_untracked().cards()).is_empty() {
            sync.ready.set(true);
        } else {
            Effect::new(move |_| {
                if sync.ready.get_untracked() {
                    return;
                }
                let Some(startup) = startup.get() else {
                    return;
                };
                let statuses = sync.statuses.get();
                let answered = startup.iter().all(|p| {
                    statuses
                        .get(p)
                        .map(|s| s.fetched || s.fetch_error.is_some())
                        .unwrap_or(false)
                });
                if answered {
                    sync.ready.set(true);
                }
            });
            // From the start, so that a slow answer about the mode, or none,
            // holds the graph back no longer than a slow fetch does.
            Timeout::new(READY_TIMEOUT_MS, move || sync.ready.set(true)).forget();
        }
        spawn_local(async move {
            if !sync.hear_name_mode().await {
                return;
            }
            let paths = followed_paths(contracts.get_untracked().cards());
            for path in &paths {
                sync.refetch(path.clone());
            }
            startup.set(Some(paths));
        });

        // The stream follows the follow set.
        let set = Memo::new(move |_| {
            contracts.with(|c| follow_set(c.cards(), &followed_dirs.get(), c.name_mode()))
        });
        let conn: Rc<RefCell<Conn>> = Rc::new(RefCell::new(Conn::default()));
        Effect::new(move |_| {
            let url = set.get().events_url();
            let mut c = conn.borrow_mut();
            c.generation += 1;
            c.retry = None;
            c.stream = None;
            c.backoff_ms = BACKOFF_START_MS;
            c.url = url.clone();
            sync.connected.set(false);
            drop(c);
            if url.is_some() {
                open_stream(conn.clone(), sync);
            }
        });

        sync
    }

    /// Ask the server its name mode. One that is heard is kept in the
    /// browser's storage and told to the set, where a card following a path
    /// the mode refuses stops following: true. An answer that fails, or names
    /// no mode, leaves the mode as it is: false, and the console has why.
    /// Nothing followed is fetched for landing on that.
    async fn hear_name_mode(self) -> bool {
        match fetch_name_mode().await {
            Ok(mode) => {
                save_name_mode(mode);
                land(self.set_contracts, |c| c.set_name_mode(mode));
                true
            }
            Err(e) => {
                web_sys::console::warn_1(
                    &format!("The server's name mode was not heard: {}", e).into(),
                );
                false
            }
        }
    }

    /// The address of the stream for what is followed now, if anything is.
    fn events_url(self) -> Option<String> {
        let dirs = self.followed_dirs.get_untracked();
        self.contracts
            .with_untracked(|c| follow_set(c.cards(), &dirs, c.name_mode()))
            .events_url()
    }

    /// The set's name mode.
    fn name_mode(self) -> NameMode {
        self.contracts.with_untracked(|c| c.name_mode())
    }

    /// Why the name rule refuses to follow this path, in the set's name mode.
    fn refuses_to_follow(self, path: &str) -> Option<Refused> {
        self.contracts
            .with_untracked(|c| c.asks_rule(path))
            .err()
    }

    /// Number a new fetch of `path`; only the newest number may land.
    fn issue(self, path: &str) -> u64 {
        let seq = self
            .issued
            .with_value(|m| m.get(path).copied().unwrap_or(0))
            + 1;
        self.issued.update_value(|m| {
            m.insert(path.to_string(), seq);
        });
        seq
    }

    /// No fetch of `path` was issued after `seq`.
    fn is_latest(self, path: &str, seq: u64) -> bool {
        self.issued.with_value(|m| m.get(path).copied()) == Some(seq)
    }

    /// Fetch `path` for a one-off action (following, a new card), through
    /// the same sequence as `refetch`. An answer overtaken by a newer fetch
    /// of the path is not used; the fetch is issued again (which in turn
    /// stands the other one down), so the action lands the newest text. A
    /// path that keeps changing gets the last answer after a few tries.
    async fn fetch_latest(self, path: &str) -> Result<Option<String>, String> {
        const TRIES: usize = 4;
        let mut tries = 0;
        loop {
            tries += 1;
            let seq = self.issue(path);
            let result = fetch_server_contract(path).await;
            if self.is_latest(path, seq) || tries == TRIES {
                return result;
            }
        }
    }

    /// Fetch one server path again and land it on the card following it.
    pub fn refetch(self, path: String) {
        let seq = self.issue(&path);

        spawn_local(async move {
            let result = fetch_server_contract(&path).await;
            // A newer fetch of the same path is in flight; let it land instead.
            if !self.is_latest(&path, seq) {
                return;
            }
            match result {
                Ok(Some(text)) => {
                    let landed = land(self.set_contracts, |c| c.land_server_text(&path, &text));
                    self.set_status(&path, |s| {
                        s.fetched = true;
                        s.missing = false;
                        s.fetch_error = None;
                        s.updated_at = Some(now_hms());
                        if landed {
                            s.flash += 1;
                        }
                    });
                }
                Ok(None) => {
                    // A file under a followed directory that is gone takes its
                    // card with it; a directly followed one shows "missing".
                    land(self.set_contracts, |c| c.remove_vanished(&path));
                    self.set_status(&path, |s| {
                        s.fetched = true;
                        s.missing = true;
                        s.fetch_error = None;
                    });
                }
                Err(e) => self.set_status(&path, |s| s.fetch_error = Some(e)),
            }
        });
    }

    /// Refetch everything followed (on every stream open).
    fn refetch_all(self) {
        for path in followed_paths(self.contracts.get_untracked().cards()) {
            self.refetch(path);
        }
    }

    /// Re-list every followed directory (on every stream open): add cards for
    /// files that appeared while the stream was down, and prune exclusions
    /// whose files are gone. Cards are not adopted here; that only happens
    /// when the user follows a directory. A directory the name rule refuses is
    /// not listed: the server does not serve it, and its chip says why.
    fn relist_dirs(self) {
        let mode = self.name_mode();
        for dir in self.followed_dirs.get_untracked() {
            if dir_refusal(&dir, mode).is_some() {
                continue;
            }
            spawn_local(async move {
                let (listing, errors) = collect_contracts_under(&dir).await;
                if !errors.is_empty() {
                    web_sys::console::warn_1(
                        &format!("Could not list followed {}: {}", dir_label(&dir), errors.join("; "))
                            .into(),
                    );
                    return;
                }
                if !self.followed_dirs.get_untracked().contains(&dir) {
                    return;
                }
                self.exclusions
                    .update(|e| prune_exclusions_listed(e, &dir, &listing));
                let plan = plan_dir_listing(
                    self.contracts.get_untracked().cards(),
                    &listing,
                    &self.exclusions.get_untracked(),
                );
                self.create_cards(plan.create).await;
            });
        }
    }

    /// Fetch each path and append a `ViaDir` card for it, in order, if it is
    /// still dir-controlled and no card answers to it once its text is in
    /// hand (so overlapping directories and racing events never duplicate).
    ///
    /// A path the name rule refuses is not fetched, and gets no card.
    async fn create_cards(self, paths: Vec<String>) {
        let mut fetched = Vec::new();
        for path in paths {
            if let Some(refused) = self.refuses_to_follow(&path) {
                report_refused(&path, &refused);
                continue;
            }
            match self.fetch_latest(&path).await {
                Ok(Some(text)) => fetched.push((path, text)),
                Ok(None) => {}
                Err(e) => web_sys::console::error_1(&format!("{}: {}", path, e).into()),
            }
        }
        if fetched.is_empty() {
            return;
        }

        let dirs = self.followed_dirs.get_untracked();
        let exclusions = self.exclusions.get_untracked();
        let sims = self.simulations.get_untracked();
        let mut added = Vec::new();
        land(self.set_contracts, |c| {
            for (path, text) in &fetched {
                if !dir_controls(path, &dirs, &exclusions) {
                    continue;
                }
                let id = generate_id();
                let state = FollowState::ViaDir;
                match c.add_followed(id, path, text, &sims, state) {
                    Ok(true) => added.push(path.clone()),
                    Ok(false) => {}
                    Err(refused) => report_refused(path, &refused),
                }
            }
            !added.is_empty()
        });
        for path in added {
            self.mark_fetched(&path, true);
        }
    }

    /// A fetch reached the server and landed; `flash` if the card changed.
    fn mark_fetched(self, path: &str, flash: bool) {
        self.set_status(path, |s| {
            s.fetched = true;
            s.missing = false;
            s.fetch_error = None;
            s.updated_at = Some(now_hms());
            if flash {
                s.flash += 1;
            }
        });
    }

    /// Act on one event from the stream.
    fn handle_event(self, event: &ChangeEvent) {
        let plan = plan_event(
            self.contracts.get_untracked().cards(),
            event,
            &self.followed_dirs.get_untracked(),
            &self.exclusions.get_untracked(),
        );
        // Gone `ViaDir` files are refetched; the 404 removes the cards.
        for path in plan.refetch.into_iter().chain(plan.vanished) {
            self.refetch(path);
        }
        if !plan.create.is_empty() {
            spawn_local(async move { self.create_cards(plan.create).await });
        }
        for path in plan.missing {
            self.set_status(&path, |s| {
                s.missing = true;
                s.updated_at = Some(now_hms());
            });
        }
    }

    fn set_status(self, path: &str, f: impl FnOnce(&mut FetchStatus)) {
        self.statuses
            .update(|m| f(m.entry(path.to_string()).or_default()));
    }

    /// The follow button on a card: start or stop following its server path.
    ///
    /// Stopping a card a followed directory controls also excludes its path,
    /// so the directory does not bring it straight back; for a `ViaDir` card
    /// that is confirmed first.
    pub fn toggle(self, contract_id: String) {
        let Some(card) = self
            .contracts
            .get_untracked()
            .cards()
            .iter()
            .find(|c| c.id() == contract_id)
            .cloned()
        else {
            return;
        };

        match card.follow() {
            FollowState::Off => {
                let Some(path) = card.server_path().map(str::to_string) else {
                    return;
                };
                spawn_local(async move { self.begin(contract_id, path).await });
            }
            FollowState::Direct | FollowState::ViaDir => {
                let dirs = self.followed_dirs.get_untracked();
                if card.follow() == FollowState::ViaDir {
                    let path = card.server_path().unwrap_or_default().to_string();
                    let file = path.rsplit('/').next().unwrap_or(&path).to_string();
                    let dir = controlling_dir(&path, &dirs).unwrap_or("");
                    let ok = web_sys::window()
                        .expect("no global window exists")
                        .confirm_with_message(&format!(
                            "Stop following {} from {} so you can edit it locally?",
                            file,
                            dir_label(dir)
                        ))
                        .unwrap_or(false);
                    if !ok {
                        return;
                    }
                }
                self.release(&card);
                land(self.set_contracts, |c| {
                    c.stop_following(&contract_id);
                    true
                });
            }
        }
    }

    /// A card is about to stop following or be deleted: exclude its path if a
    /// followed directory would otherwise bring it back.
    pub fn release(self, card: &Contract) {
        let dirs = self.followed_dirs.get_untracked();
        if let Some(path) = exclusion_on_release(card, &dirs, &self.exclusions.get_untracked()) {
            self.exclusions.update(|e| add_exclusion(e, &path));
        }
    }

    /// What the card of a file loaded from the server browser comes in as:
    /// following its directory when a followed one contains the path, since
    /// loading lifts any exclusion, and an ordinary card otherwise. It changes
    /// nothing; `loaded_from_server` does, once the card is in.
    pub fn loading_comes_in_as(self, path: &str) -> FollowState {
        if self.in_followed_dir(path) {
            FollowState::ViaDir
        } else {
            FollowState::Off
        }
    }

    /// The card of a file loaded from the server browser was added: lift the
    /// exclusion of its path, and note the fetch if the card follows.
    pub fn loaded_from_server(self, path: &str) {
        self.exclusions.update(|e| {
            remove_exclusion(e, path);
        });
        if self.in_followed_dir(path) {
            self.mark_fetched(path, false);
        }
    }

    /// Whether a followed directory contains the path, excluded or not.
    fn in_followed_dir(self, path: &str) -> bool {
        controlling_dir(path, &self.followed_dirs.get_untracked()).is_some()
    }

    /// Follow from a server browser file row: follow the card that answers to
    /// the path if there is one, else load it as a new followed card.
    pub fn follow_file(self, path: String) {
        if let Some(refused) = self.refuses_to_follow(&path) {
            alert(&format!("Could not follow {}: {}", path, refused));
            return;
        }
        let existing = self
            .contracts
            .with_untracked(|c| c.answers_to(&path).cloned());
        if let Some(card) = existing {
            if card.follow() == FollowState::Off {
                spawn_local(async move { self.begin(card.id().to_string(), path).await });
            }
            return;
        }

        spawn_local(async move {
            let window = web_sys::window().expect("no global window exists");
            let text = match self.fetch_latest(&path).await {
                Ok(Some(text)) => text,
                Ok(None) => {
                    let _ = window.alert_with_message(&format!("{} is not on the server.", path));
                    return;
                }
                Err(e) => {
                    let _ = window.alert_with_message(&format!("Could not follow {}: {}", path, e));
                    return;
                }
            };
            let mode = follow_mode_for(&path, &self.followed_dirs.get_untracked());
            let sims = self.simulations.get_untracked();
            let mut added = Ok(false);
            land(self.set_contracts, |c| {
                added = c.add_followed(generate_id(), &path, &text, &sims, mode);
                added == Ok(true)
            });
            match added {
                // Following lifts any exclusion, once the card is in.
                Ok(true) => {
                    self.exclusions.update(|e| {
                        remove_exclusion(e, &path);
                    });
                    self.mark_fetched(&path, true);
                }
                // A card that answers to the path came while the text was out.
                Ok(false) => {}
                Err(refused) => report_refused(&path, &refused),
            }
        });
    }

    /// Follow a server directory: a `ViaDir` card for every contract under it,
    /// adopting the unfollowed card that answers to a path (with the discard
    /// confirm; Cancel leaves the card as it is and excludes it, so it is not
    /// adopted behind the user's back later). A directory whose path the name
    /// rule refuses is not followed, and the alert says the rule's sentence.
    pub fn follow_dir(self, dir: String) {
        let dir = normalize_dir(&dir);
        if self.followed_dirs.get_untracked().contains(&dir)
            || self.busy_dirs.get_untracked().contains(&dir)
        {
            return;
        }
        if let Some(sentence) = dir_refusal(&dir, self.name_mode()) {
            alert(&format!("Could not follow {}: {}", dir_label(&dir), sentence));
            return;
        }
        self.busy_dirs.update(|b| {
            b.insert(dir.clone());
        });

        spawn_local(async move {
            let window = web_sys::window().expect("no global window exists");
            let (listing, errors) = collect_contracts_under(&dir).await;
            if !errors.is_empty() {
                let _ = window.alert_with_message(&format!(
                    "Some of {} could not be listed; following the rest.\n\n{}",
                    dir_label(&dir),
                    errors.join("\n")
                ));
            }

            let plan = plan_dir_listing(
                self.contracts.get_untracked().cards(),
                &listing,
                &self.exclusions.get_untracked(),
            );

            // Files whose name an adopted card gave up: each has no card now.
            let mut freed = Vec::new();
            for (id, path) in plan.adopt {
                let text = match self.fetch_latest(&path).await {
                    Ok(Some(text)) => text,
                    _ => continue,
                };
                let Some(card) = self
                    .contracts
                    .get_untracked()
                    .cards()
                    .iter()
                    .find(|c| c.id() == id)
                    .cloned()
                else {
                    continue;
                };
                if card.follow() != FollowState::Off {
                    continue;
                }
                if needs_discard_confirm(&card, &text) {
                    let ok = window
                        .confirm_with_message(&format!(
                            "Discard local changes to {} and follow the server?\n\nCancel keeps your copy and leaves it out of {}.",
                            path,
                            dir_label(&dir)
                        ))
                        .unwrap_or(false);
                    if !ok {
                        self.exclusions.update(|e| add_exclusion(e, &path));
                        continue;
                    }
                }
                let mut started = None;
                land(self.set_contracts, |c| {
                    started = c.start_following(&id, &path, &text, FollowState::ViaDir);
                    started.is_some()
                });
                // Nothing, if the card no longer answers to the path.
                if let Some(applied) = started {
                    self.mark_fetched(&path, applied.landed());
                    let dirs = self.followed_dirs.get_untracked();
                    let exclusions = self.exclusions.get_untracked();
                    freed.extend(given_up(&card, &path).into_iter().filter(|name| {
                        is_under_dir(name, &dir) || dir_controls(name, &dirs, &exclusions)
                    }));
                }
            }

            // Followed from here on, so the new cards are dir-controlled.
            self.followed_dirs.update(|d| {
                if !d.contains(&dir) {
                    d.push(dir.clone());
                    d.sort();
                }
            });
            if errors.is_empty() {
                self.exclusions
                    .update(|e| prune_exclusions_listed(e, &dir, &listing));
            }
            let mut create = plan.create;
            create.extend(freed);
            self.create_cards(create).await;
            self.busy_dirs.update(|b| {
                b.remove(&dir);
            });
        });
    }

    /// Stop following a directory: its `ViaDir` cards stay as editable local
    /// copies (unless another followed directory still covers them), `Direct`
    /// cards keep following, and exclusions outside every remaining followed
    /// directory are dropped.
    pub fn unfollow_dir(self, dir: String) {
        self.followed_dirs.update(|d| d.retain(|x| *x != dir));
        let remaining = self.followed_dirs.get_untracked();
        land(self.set_contracts, |c| c.release_uncovered(&remaining) > 0);
        self.exclusions
            .update(|e| prune_exclusions_to_dirs(e, &remaining));
    }

    /// Whether a card for this server path is following (tracked).
    pub fn path_following(self, path: &str) -> bool {
        self.contracts.with(|c| {
            c.cards()
                .iter()
                .any(|c| c.follow() != FollowState::Off && c.server_path() == Some(path))
        })
    }

    /// Excluded paths with no card, for the server browser (tracked).
    pub fn excluded_without_card(self) -> HashSet<String> {
        let exclusions = self.exclusions.get();
        self.contracts
            .with(|c| excluded_without_card(c.cards(), &exclusions))
            .into_iter()
            .collect()
    }

    /// The card starts following `path`, which it answers to: the text is
    /// fetched, the user is asked if it differs, and the set does the rest.
    /// A path the name rule refuses is not fetched: the alert says the rule's
    /// sentence.
    async fn begin(self, contract_id: String, path: String) {
        let window = web_sys::window().expect("no global window exists");
        if let Some(refused) = self.refuses_to_follow(&path) {
            let _ = window.alert_with_message(&format!("Could not follow {}: {}", path, refused));
            return;
        }
        let text = match self.fetch_latest(&path).await {
            Ok(Some(text)) => text,
            Ok(None) => {
                let _ = window.alert_with_message(&format!(
                    "{} is not on the server, so there is nothing to follow.",
                    path
                ));
                return;
            }
            Err(e) => {
                let _ = window.alert_with_message(&format!("Could not follow {}: {}", path, e));
                return;
            }
        };

        // The card may have changed (or gone) while the fetch was out.
        let Some(card) = self
            .contracts
            .get_untracked()
            .cards()
            .iter()
            .find(|c| c.id() == contract_id)
            .cloned()
        else {
            return;
        };
        if card.follow() != FollowState::Off {
            return;
        }
        if needs_discard_confirm(&card, &text) {
            let ok = window
                .confirm_with_message(&format!(
                    "Discard local changes to {} and follow the server?",
                    path
                ))
                .unwrap_or(false);
            if !ok {
                return;
            }
        }

        // Inside a followed directory the card follows through it, elsewhere
        // directly.
        let mode = follow_mode_for(&path, &self.followed_dirs.get_untracked());
        let mut started = None;
        land(self.set_contracts, |c| {
            started = c.start_following(&contract_id, &path, &text, mode);
            started.is_some()
        });
        // Nothing, if the card no longer answers to the path.
        let Some(applied) = started else {
            return;
        };
        // Following again lifts any exclusion.
        self.exclusions.update(|e| {
            remove_exclusion(e, &path);
        });
        self.mark_fetched(&path, applied.landed());

        // A file under a followed directory whose name the card gave up has
        // no card now.
        let dirs = self.followed_dirs.get_untracked();
        let exclusions = self.exclusions.get_untracked();
        let freed: Vec<String> = given_up(&card, &path)
            .into_iter()
            .filter(|name| dir_controls(name, &dirs, &exclusions))
            .collect();
        if !freed.is_empty() {
            self.create_cards(freed).await;
        }
    }
}

/// The names `card` answered to before it began to follow `path`, and gives
/// up for it: its filename, and where it came from. One with an empty segment
/// is left out, since a fetch of it would reach another file's path.
fn given_up(card: &Contract, path: &str) -> Vec<String> {
    let mut names: Vec<String> = [Some(card.filename()), card.server_path()]
        .into_iter()
        .flatten()
        .filter(|name| *name != path && !name.split('/').any(str::is_empty))
        .map(str::to_string)
        .collect();
    names.dedup();
    names
}

/// Following was refused a card nobody asked for, so there is no view to say
/// it in: the console has it.
fn report_refused(path: &str, refused: &Refused) {
    web_sys::console::error_1(&format!("No card was made for {}: {}", path, refused).into());
}

/// Say something in an alert.
fn alert(message: &str) {
    let window = web_sys::window().expect("no global window exists");
    let _ = window.alert_with_message(message);
}

/// The live stream and its handlers; dropping it closes the stream.
struct Stream {
    source: EventSource,
    _on_open: Closure<dyn FnMut(web_sys::Event)>,
    _on_message: Closure<dyn FnMut(MessageEvent)>,
    _on_error: Closure<dyn FnMut(web_sys::Event)>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.source.close();
    }
}

#[derive(Default)]
struct Conn {
    /// Bumped on every follow-set change; handlers of an older one stand down.
    generation: u64,
    url: Option<String>,
    stream: Option<Stream>,
    retry: Option<Timeout>,
    backoff_ms: u32,
}

/// Open the stream of the follow set `conn` has, first or again: the server
/// is asked its name mode, and then the stream is opened. With no answer
/// about the mode no stream is opened: that is a connect that failed, and is
/// tried again like one.
fn open_stream(conn: Rc<RefCell<Conn>>, sync: FollowSync) {
    let generation = {
        let c = conn.borrow();
        if c.url.is_none() {
            return;
        }
        c.generation
    };
    spawn_local(async move {
        // The server may have come back in another name mode. Heard here, a
        // card following a path it no longer takes stops before the fetches
        // of this open could remove it. Not heard, the mode the set has may
        // not be the server's, so nothing is opened or fetched.
        if !sync.hear_name_mode().await {
            schedule_retry(conn, sync, generation);
            return;
        }
        connect(conn, sync, generation);
    });
}

/// Open the stream, unless the follow set moved on while the mode was asked.
fn connect(conn: Rc<RefCell<Conn>>, sync: FollowSync, generation: u64) {
    let url = {
        let c = conn.borrow();
        match c.url.clone() {
            Some(url) if c.generation == generation => url,
            _ => return,
        }
    };
    // The mode just heard may have changed what is followed. The stream of
    // the new follow set is the effect's to open: it runs for the change.
    if sync.events_url().as_ref() != Some(&url) {
        return;
    }

    let source = match EventSource::new(&url) {
        Ok(source) => source,
        Err(e) => {
            web_sys::console::error_1(&e);
            schedule_retry(conn, sync, generation);
            return;
        }
    };

    let on_open = {
        let conn = conn.clone();
        Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            let mut c = conn.borrow_mut();
            if c.generation != generation {
                return;
            }
            c.backoff_ms = BACKOFF_START_MS;
            drop(c);
            sync.connected.set(true);
            sync.refetch_all();
            sync.relist_dirs();
        })
    };

    let on_message = {
        let conn = conn.clone();
        Closure::<dyn FnMut(MessageEvent)>::new(move |ev: MessageEvent| {
            if conn.borrow().generation != generation {
                return;
            }
            let Some(data) = ev.data().as_string() else {
                return;
            };
            match ChangeEvent::parse(&data) {
                Ok(event) => sync.handle_event(&event),
                Err(e) => {
                    web_sys::console::error_1(&format!("Bad follow event {:?}: {}", data, e).into())
                }
            }
        })
    };

    let on_error = {
        let conn = conn.clone();
        Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            {
                let c = conn.borrow();
                if c.generation != generation {
                    return;
                }
                // Close now, but leave the Stream (and this closure) in place
                // until the retry replaces it: it must not drop itself.
                if let Some(stream) = &c.stream {
                    stream.source.close();
                }
            }
            sync.connected.set(false);
            schedule_retry(conn.clone(), sync, generation);
        })
    };

    source.set_onopen(Some(on_open.as_ref().unchecked_ref()));
    source.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    source.set_onerror(Some(on_error.as_ref().unchecked_ref()));

    conn.borrow_mut().stream = Some(Stream {
        source,
        _on_open: on_open,
        _on_message: on_message,
        _on_error: on_error,
    });
}

fn schedule_retry(conn: Rc<RefCell<Conn>>, sync: FollowSync, generation: u64) {
    let mut c = conn.borrow_mut();
    if c.generation != generation || c.retry.is_some() {
        return;
    }
    let delay = c.backoff_ms.max(BACKOFF_START_MS);
    c.backoff_ms = (delay * 2).min(BACKOFF_MAX_MS);
    let conn_for_retry = conn.clone();
    c.retry = Some(Timeout::new(delay, move || {
        {
            let mut c = conn_for_retry.borrow_mut();
            if c.generation != generation {
                return;
            }
            // This callback belongs to that Timeout: let it go without
            // dropping it from inside its own call.
            if let Some(timeout) = c.retry.take() {
                timeout.forget();
            }
            c.stream = None;
        }
        open_stream(conn_for_retry, sync);
    }));
}

/// The local time now, as "HH:MM:SS".
fn now_hms() -> String {
    let d = js_sys::Date::new_0();
    format!(
        "{:02}:{:02}:{:02}",
        d.get_hours(),
        d.get_minutes(),
        d.get_seconds()
    )
}
