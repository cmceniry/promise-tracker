//! The loaded contracts (the cards): the list, every write to it, and its
//! rules.
//!
//! [`ContractSet`] holds the list privately, and each write is one of its
//! operations. A card ([`Contract`]) is read through accessors, and its fields
//! are seen by this module alone. The signal that holds the set
//! (`cards_signal.rs` writes it), storage, dialogs and fetches stay with the
//! callers. Ids and a source of random numbers are passed in; the name of a
//! new card is picked here, since only the set knows which are free. Nothing
//! here touches the browser, so each rule is unit tested on the host with
//! `cargo test -p promise_tracker_frontend`.
//!
//! The rules (`docs/design/contract-set.md`):
//!
//! - an id is used once, and so is a name: a name is taken if it is any
//!   card's filename or server path ([`ContractSet::answers_to`]), and a card's
//!   own names are not taken against it;
//! - the form of a name is the name rule's, asked in the name mode the set
//!   was told ([`ContractSet::set_name_mode`]): a new name the rule refuses is
//!   refused, a card that has one keeps it, and nothing is pushed to or
//!   followed at a path the rule refuses;
//! - a card's error follows its text;
//! - a followed card is not edited;
//! - a new card joins every simulation, or the one the graph names.
//!
//! What a user asks for gives `Result<_, Refused>`, and a refused operation
//! changes nothing. What following calls says what it did. What following
//! decides about a card is in [`crate::follow`], and is called from here.

use std::collections::HashSet;
use std::fmt;

use promise_tracker::contract_path::NameMode;

use crate::follow::{
    self, apply_server_text, begin_follow, end_follow, followed_card, Applied, ApplyMode,
};
use crate::models::FollowState;
use crate::utils::superagent::random_name;
use crate::utils::validate_filename;

mod card;

#[cfg(test)]
pub(crate) use card::CardParts;
pub use card::Contract;
pub(crate) use card::ReadText;

/// How often a random name is tried before one is numbered.
const RANDOM_TRIES: usize = 100;

/// The heading over what [`ContractSet::load`] changed.
pub const REPAIRED_HEADING: &str =
    "Stored contracts were changed so that each name and id is used once.";

// ---------------------------------------------------------------------------
// Refusals
// ---------------------------------------------------------------------------

/// Why an operation was not done. Its `Display` is the sentence a view shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The name is a card's filename.
    FilenameTaken { name: String },
    /// The name is the server path of another card, whose filename is `card`.
    ServerPathTaken { name: String, card: String },
    /// The card, of this filename, is following the server.
    Followed { card: String },
    /// The name's form, or that of a path: the name rule's own sentence.
    NameForm(String),
    /// There is no simulation of this name.
    NoSuchSimulation { sim: String },
    /// A card has this id.
    IdTaken { id: String },
    /// No card has the id asked for.
    Gone,
}

impl Refused {
    /// Whether it is the name asked for that was refused: one that is taken,
    /// or its form.
    pub fn is_about_the_name(&self) -> bool {
        matches!(
            self,
            Refused::FilenameTaken { .. } | Refused::ServerPathTaken { .. } | Refused::NameForm(_)
        )
    }
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::FilenameTaken { name } => {
                write!(f, "A contract with filename \"{name}\" already exists.")
            }
            Refused::ServerPathTaken { name, card } => {
                write!(f, "\"{name}\" is the server file the contract \"{card}\" came from.")
            }
            Refused::Followed { card } => write!(
                f,
                "\"{card}\" is following the server. Turn following off on the card to edit it."
            ),
            Refused::NameForm(sentence) => f.write_str(sentence),
            Refused::NoSuchSimulation { sim } => write!(f, "There is no simulation \"{sim}\"."),
            Refused::IdTaken { id } => write!(f, "A contract with id \"{id}\" already exists."),
            Refused::Gone => f.write_str("That contract is no longer loaded."),
        }
    }
}

// ---------------------------------------------------------------------------
// Names
// ---------------------------------------------------------------------------

/// The card that answers to a name: the one whose filename or server path it
/// is. The name is trimmed and compared as written. An empty name is nobody's.
/// The rules leave at most one such card; in a list that breaks them, a card
/// of that filename comes before one of that server path. Following's planning
/// asks it of the list it is given; everything else asks
/// [`ContractSet::answers_to`].
pub(crate) fn answers_to<'a>(list: &'a [Contract], name: &str) -> Option<&'a Contract> {
    answers(list.iter(), name)
}

/// [`answers_to`], among these cards.
fn answers<'a>(
    cards: impl Iterator<Item = &'a Contract> + Clone,
    name: &str,
) -> Option<&'a Contract> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    cards
        .clone()
        .find(|c| c.filename == name)
        .or_else(|| cards.clone().find(|c| c.server_path.as_deref() == Some(name)))
}

/// Whether the name is one of the card's own.
fn is_named(card: &Contract, name: &str) -> bool {
    !name.is_empty() && (card.filename == name || card.server_path.as_deref() == Some(name))
}

/// Refuses a trimmed name another card answers to. `own` is the id of the card
/// the name is for, when the list has it: its own names are not taken against
/// it.
fn name_free(list: &[Contract], name: &str, own: Option<&str>) -> Result<(), Refused> {
    let others = list.iter().filter(|c| own != Some(c.id.as_str()));
    match answers(others, name) {
        None => Ok(()),
        Some(card) if card.filename == name => Err(Refused::FilenameTaken {
            name: name.to_string(),
        }),
        Some(card) => Err(Refused::ServerPathTaken {
            name: name.to_string(),
            card: card.filename.clone(),
        }),
    }
}

/// A random name nobody answers to. When none of the tries is free, the last
/// one tried is numbered.
fn free_random_name(list: &[Contract], random: &mut impl FnMut() -> f64) -> String {
    let mut name = String::new();
    for _ in 0..RANDOM_TRIES {
        name = format!("{}.yaml", random_name(random));
        if answers_to(list, &name).is_none() {
            return name;
        }
    }
    numbered(&name, |candidate| answers_to(list, candidate).is_none())
}

/// The first of `name-2.yaml`, `name-3.yaml` and so on that is free. The
/// number goes before `.yaml` or `.yml`, or at the end of a name with neither.
fn numbered(name: &str, is_free: impl Fn(&str) -> bool) -> String {
    let (stem, extension) = [".yaml", ".yml"]
        .iter()
        .find_map(|ext| name.strip_suffix(ext).map(|stem| (stem, *ext)))
        .unwrap_or((name, ""));
    let mut n = 2u32;
    loop {
        let candidate = format!("{stem}-{n}{extension}");
        if is_free(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// A server path as it is kept: trimmed, and none when nothing is left.
fn server_path_of(path: &str) -> Option<String> {
    let path = path.trim();
    (!path.is_empty()).then(|| path.to_string())
}

// ---------------------------------------------------------------------------
// Cards
// ---------------------------------------------------------------------------

/// The simulations a new card joins.
enum Joins<'a> {
    /// Every one there is.
    Every(&'a [String]),
    /// The one it was made in, from the graph: that simulation's agents are
    /// what its members were checked against.
    One(&'a str),
}

/// The one rule for the simulations of a new card.
fn joined(joins: Joins) -> HashSet<String> {
    match joins {
        Joins::Every(sims) => sims.iter().cloned().collect(),
        Joins::One(sim) => [sim.to_string()].into(),
    }
}

fn card_mut<'a>(list: &'a mut [Contract], id: &str) -> Option<&'a mut Contract> {
    list.iter_mut().find(|c| c.id == id)
}

/// Where the card of this id is, or that it is gone.
fn place_of(list: &[Contract], id: &str) -> Result<usize, Refused> {
    list.iter().position(|c| c.id == id).ok_or(Refused::Gone)
}

/// Refuses an id a card has.
fn id_free(list: &[Contract], id: &str) -> Result<(), Refused> {
    if list.iter().any(|c| c.id == id) {
        return Err(Refused::IdTaken { id: id.to_string() });
    }
    Ok(())
}

/// Refuses a card that is following.
fn not_followed(card: &Contract) -> Result<(), Refused> {
    if card.follow != FollowState::Off {
        return Err(Refused::Followed {
            card: card.filename.clone(),
        });
    }
    Ok(())
}

/// What the edit modal returns to be saved: the card, and the name and text
/// typed for it.
pub struct Edit {
    pub id: String,
    pub name: String,
    pub text: String,
}

/// Where a push is asked from, which says where it goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushFrom {
    /// The card's button: to where the card came from, else to its filename.
    Card,
    /// The edit modal, after its save: to the card's filename.
    Modal,
}

// ---------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------

/// One thing [`ContractSet::load`] changed in a stored list. Its `Display` is
/// the line the strip shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Repair {
    /// A card whose filename an earlier card answers to has another name. It
    /// stopped following if it was.
    Renamed {
        from: String,
        to: String,
        was_following: bool,
    },
    /// The card of this filename lost its server path, which an earlier card
    /// answers to.
    Unlinked { name: String, path: String },
    /// The card of this filename had the id of an earlier card.
    NewId { name: String },
}

impl fmt::Display for Repair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Repair::Renamed {
                from,
                to,
                was_following,
            } => {
                write!(f, "\"{from}\" is now \"{to}\": another contract has that name.")?;
                if *was_following {
                    f.write_str(" It no longer follows the server.")?;
                }
                Ok(())
            }
            Repair::Unlinked { name, path } => write!(
                f,
                "\"{name}\" is no longer linked to \"{path}\" on the server: another contract has that name."
            ),
            Repair::NewId { name } => write!(
                f,
                "\"{name}\" was given a new id: another contract had the same one."
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// The set
// ---------------------------------------------------------------------------

/// The loaded contracts, in card order, and the name mode they are held in.
/// The list is private: it is read through [`cards`](ContractSet::cards), and
/// changed by the operations below and nothing else.
///
/// The mode is the server's, as the set was last told it
/// ([`load`](ContractSet::load), [`set_name_mode`](ContractSet::set_name_mode));
/// the set never asks for it. A card that follows has a path the name rule
/// accepts in that mode, always.
#[derive(Clone, Debug, PartialEq)]
pub struct ContractSet {
    cards: Vec<Contract>,
    mode: NameMode,
}

impl ContractSet {
    // Loading

    /// The stored list as the editor keeps it, and what was changed to get
    /// there.
    ///
    /// Every card is read again (`recheck_stored`) and its names are trimmed,
    /// which is not reported. Then a list that breaks a rule is put right, in
    /// card order, so that the earlier card keeps what both claim, and no card
    /// is dropped:
    ///
    /// - a card whose filename an earlier card answers to is renamed to the
    ///   first of `name-2.yaml`, `name-3.yaml` … that no other card of the
    ///   whole list answers to, and stops following;
    /// - a server path an earlier card answers to is cleared, and the card
    ///   stops following. When that path is the name the card is renamed from,
    ///   the rename's line says it all; otherwise each change has its line;
    /// - the later card of one id gets a new one, from `new_id`.
    ///
    /// `mode` is the name mode the set starts in. A card with a name the rule
    /// refuses in it is kept as it is, under that name. One that was following
    /// a path the rule refuses stops following, and keeps its text and its
    /// server path; that is not reported here, the card says it
    /// ([`refused_name`](ContractSet::refused_name)).
    pub fn load(
        stored: Vec<Contract>,
        new_id: &mut impl FnMut() -> String,
        mode: NameMode,
    ) -> (ContractSet, Vec<Repair>) {
        let mut list = stored;
        follow::recheck_stored(&mut list);
        for card in &mut list {
            card.filename = card.filename.trim().to_string();
            card.server_path = card.server_path.as_deref().and_then(server_path_of);
        }

        let mut repairs = Vec::new();
        for at in 0..list.len() {
            let (earlier, card) = (&list[..at], &list[at]);
            let name_taken = answers(earlier.iter(), &card.filename).is_some();
            let path_taken = card
                .server_path
                .as_deref()
                .is_some_and(|path| answers(earlier.iter(), path).is_some());
            let was_following = card.follow != FollowState::Off;

            let new_name = name_taken.then(|| {
                let others = list
                    .iter()
                    .enumerate()
                    .filter(move |(i, _)| *i != at)
                    .map(|(_, c)| c);
                numbered(&card.filename, |name| answers(others.clone(), name).is_none())
            });
            let fresh_id = earlier.iter().any(|c| c.id == card.id).then(|| loop {
                let id = new_id();
                if !list.iter().any(|c| c.id == id) {
                    break id;
                }
            });

            let card = &mut list[at];
            let cleared = if path_taken {
                card.server_path.take()
            } else {
                None
            };
            let mut renamed_from = None;
            if let Some(to) = new_name {
                let from = std::mem::replace(&mut card.filename, to.clone());
                renamed_from = Some(from.clone());
                repairs.push(Repair::Renamed {
                    from,
                    to,
                    was_following,
                });
            }
            if let Some(path) = cleared.filter(|path| renamed_from.as_ref() != Some(path)) {
                repairs.push(Repair::Unlinked {
                    name: card.filename.clone(),
                    path,
                });
            }
            if was_following && (name_taken || path_taken) {
                end_follow(card);
            }
            if let Some(id) = fresh_id {
                card.id = id;
                repairs.push(Repair::NewId {
                    name: card.filename.clone(),
                });
            }
        }
        let mut set = ContractSet { cards: list, mode };
        set.stop_following_refused_paths();
        (set, repairs)
    }

    // The name mode

    /// The name mode the set was last told.
    pub fn name_mode(&self) -> NameMode {
        self.mode
    }

    /// Tell the set the server's name mode. A card following a path the rule
    /// refuses in it stops following, and keeps its text and its server path;
    /// no card is renamed or dropped. True if the mode is another than the set
    /// had: only then can a card have changed, or what the set says of a name.
    pub fn set_name_mode(&mut self, mode: NameMode) -> bool {
        if self.mode == mode {
            return false;
        }
        self.mode = mode;
        self.stop_following_refused_paths();
        true
    }

    /// Holds the rule that a following card's path is one the name rule
    /// accepts, after the cards or the mode came from outside.
    fn stop_following_refused_paths(&mut self) {
        let mode = self.mode;
        for card in &mut self.cards {
            let path = card.server_path.as_deref().unwrap_or("");
            if card.follow != FollowState::Off && validate_filename(path, mode).is_some() {
                end_follow(card);
            }
        }
    }

    /// Asks the name rule of a name or a path, in the set's mode: refused in
    /// the rule's own sentence, which is the one the server gives. Following
    /// asks this of a path before it fetches it.
    pub fn asks_rule(&self, path: &str) -> Result<(), Refused> {
        match validate_filename(path, self.mode) {
            Some(sentence) => Err(Refused::NameForm(sentence)),
            None => Ok(()),
        }
    }

    /// Why the card is marked as having no server name: the rule's sentence
    /// for its filename, else for where it came from. None for a card whose
    /// names the rule accepts, and no name is not asked. Such a card is kept,
    /// saved under the name it has and drawn; it is not pushed to that name or
    /// followed at it.
    pub fn refused_name(&self, card: &Contract) -> Option<String> {
        [Some(card.filename.as_str()), card.server_path.as_deref()]
            .into_iter()
            .flatten()
            .filter(|name| !name.is_empty())
            .find_map(|name| validate_filename(name, self.mode))
    }

    /// What a save would say of a name typed for the card: the one question
    /// behind [`save_edit`](ContractSet::save_edit), and what the modal asks as
    /// the name is typed. No name is fine: the set picks one. The filename the
    /// card has is fine, whatever the rule says of it. Any other is asked the
    /// rule, and then who answers to it.
    pub fn check_name(&self, id: &str, name: &str) -> Result<(), Refused> {
        let at = place_of(&self.cards, id)?;
        let name = name.trim();
        if name.is_empty() || name == self.cards[at].filename {
            return Ok(());
        }
        self.asks_rule(name)?;
        name_free(&self.cards, name, Some(id))
    }

    /// Where a push of the card goes, asked before it is sent: from the card,
    /// to where it came from, else to its filename; from the modal, to its
    /// filename, which the modal has just saved. Refused when the card is
    /// gone, or when the rule refuses that path, whatever the card's other
    /// name is. The same path is given to
    /// [`record_push`](ContractSet::record_push) when the push has landed.
    pub fn push_path(&self, id: &str, from: PushFrom) -> Result<String, Refused> {
        let card = &self.cards[place_of(&self.cards, id)?];
        let path = match (from, card.server_path.as_deref()) {
            (PushFrom::Card, Some(path)) => path,
            _ => card.filename.as_str(),
        };
        self.asks_rule(path)?;
        Ok(path.to_string())
    }

    // Reading

    /// The cards, in order.
    pub fn cards(&self) -> &[Contract] {
        &self.cards
    }

    /// The card that answers to a name: the one whose filename or server path
    /// it is. The name is trimmed and compared as written.
    pub fn answers_to(&self, name: &str) -> Option<&Contract> {
        answers_to(&self.cards, name)
    }

    /// Every name a card answers to: the filenames and the server paths.
    pub fn names(&self) -> HashSet<String> {
        self.cards
            .iter()
            .flat_map(|c| [Some(c.filename.as_str()), c.server_path.as_deref()])
            .flatten()
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .collect()
    }

    // Asked by a user

    /// Add a card with no text under a free random name, in every simulation.
    pub fn add_blank(
        &mut self,
        id: String,
        random: &mut impl FnMut() -> f64,
        sims: &[String],
    ) -> Result<(), Refused> {
        id_free(&self.cards, &id)?;
        let name = free_random_name(&self.cards, random);
        let sims = joined(Joins::Every(sims));
        self.cards.push(Contract::with_text(id, name, String::new(), sims));
        Ok(())
    }

    /// Add an uploaded file, in every simulation. The name is asked the rule,
    /// and who answers to it; the trimmed name is what is stored.
    pub fn add_upload(
        &mut self,
        id: String,
        name: &str,
        text: String,
        sims: &[String],
    ) -> Result<(), Refused> {
        let name = name.trim();
        self.asks_rule(name)?;
        name_free(&self.cards, name, None)?;
        id_free(&self.cards, &id)?;
        let sims = joined(Joins::Every(sims));
        self.cards.push(Contract::with_text(id, name.to_string(), text, sims));
        Ok(())
    }

    /// Add a card made from the graph under a free random name, in the one
    /// simulation it was made in.
    pub fn add_from_graph(
        &mut self,
        id: String,
        random: &mut impl FnMut() -> f64,
        text: String,
        sim: &str,
    ) -> Result<(), Refused> {
        id_free(&self.cards, &id)?;
        let name = free_random_name(&self.cards, random);
        let sims = joined(Joins::One(sim));
        self.cards.push(Contract::with_text(id, name, text, sims));
        Ok(())
    }

    /// Add a card loaded from the server, named for its path, in every
    /// simulation. `follow` is what following says it comes in as. The name is
    /// the server's, so a path the rule refuses is no refusal: the card comes
    /// in under it, and does not follow.
    pub fn add_from_server(
        &mut self,
        id: String,
        path: &str,
        text: String,
        sims: &[String],
        follow: FollowState,
    ) -> Result<(), Refused> {
        let path = path.trim();
        name_free(&self.cards, path, None)?;
        id_free(&self.cards, &id)?;
        let mut card = Contract::with_text(id, path.to_string(), text, joined(Joins::Every(sims)));
        card.server_path = server_path_of(path);
        card.follow = match self.asks_rule(path) {
            Ok(()) => follow,
            Err(_) => FollowState::Off,
        };
        self.cards.push(card);
        Ok(())
    }

    /// Save the modal's filename and text. An empty name becomes a free random
    /// one. Gives the name saved under. Of the name it asks
    /// [`check_name`](ContractSet::check_name) and nothing else, so a card
    /// whose name the rule refuses is saved under the name it has.
    pub fn save_edit(
        &mut self,
        edit: Edit,
        random: &mut impl FnMut() -> f64,
    ) -> Result<String, Refused> {
        let Edit { id, name, text } = edit;
        let at = place_of(&self.cards, &id)?;
        not_followed(&self.cards[at])?;
        self.check_name(&id, &name)?;
        let name = name.trim();
        let name = if name.is_empty() {
            free_random_name(&self.cards, random)
        } else {
            name.to_string()
        };
        let card = &mut self.cards[at];
        card.filename = name.clone();
        card.set_text(text);
        Ok(name)
    }

    /// After a push, from the card or from the modal: where to, and nothing
    /// else. The filename and the text are whatever the card has by then. The
    /// path is what [`push_path`](ContractSet::push_path) gave before the push
    /// was sent, and is asked the rule again: the mode may have been told
    /// while the push waited.
    pub fn record_push(&mut self, id: &str, path: &str) -> Result<(), Refused> {
        let at = place_of(&self.cards, id)?;
        let path = path.trim();
        // A followed card is where it follows, and nowhere else.
        if self.cards[at].server_path.as_deref() != Some(path) {
            not_followed(&self.cards[at])?;
        }
        self.asks_rule(path)?;
        name_free(&self.cards, path, Some(id))?;
        self.cards[at].server_path = Some(path.to_string());
        Ok(())
    }

    /// Remove a card.
    pub fn delete(&mut self, id: &str) -> Result<(), Refused> {
        let at = place_of(&self.cards, id)?;
        self.cards.remove(at);
        Ok(())
    }

    /// The card joins or leaves one of the simulations there are.
    pub fn toggle_simulation(
        &mut self,
        id: &str,
        sim: &str,
        sims: &[String],
    ) -> Result<(), Refused> {
        let at = place_of(&self.cards, id)?;
        if !sims.iter().any(|s| s == sim) {
            return Err(Refused::NoSuchSimulation {
                sim: sim.to_string(),
            });
        }
        self.cards[at].toggle_sim(sim);
        Ok(())
    }

    /// Take a removed simulation out of every card.
    pub fn drop_simulation(&mut self, sim: &str) {
        for card in self.cards.iter_mut() {
            card.sims.remove(sim);
        }
    }

    /// Put the cards in the order of `ids`. A card not named goes after those
    /// that are, in the order it had.
    pub fn reorder(&mut self, ids: &[String]) {
        // Only reorder if the order actually changed
        if !self.cards.iter().map(|c| &c.id).eq(ids.iter()) {
            self.cards.sort_by_key(|c| ids.iter().position(|id| *id == c.id).unwrap_or(usize::MAX));
        }
    }

    // Called by following

    /// Add a card following `path`, holding the server's text, in every
    /// simulation. If a card answers to `path` none is made, which is an
    /// ordinary answer: false. True if it was added. Refuses only an id the
    /// list has. At a path the rule refuses the card comes in with the text,
    /// and does not follow.
    pub fn add_followed(
        &mut self,
        id: String,
        path: &str,
        text: &str,
        sims: &[String],
        state: FollowState,
    ) -> Result<bool, Refused> {
        let path = path.trim();
        if answers_to(&self.cards, path).is_some() {
            return Ok(false);
        }
        id_free(&self.cards, &id)?;
        let mut card = followed_card(id, path, text, &[], state);
        card.sims = joined(Joins::Every(sims));
        if self.asks_rule(path).is_err() {
            end_follow(&mut card);
        }
        self.cards.push(card);
        Ok(true)
    }

    /// The card starts following `path`, with the server's text in hand: its
    /// filename and server path become `path`. Gives what landing the text did.
    /// None, and nothing done, if no card has the id, if the card follows
    /// already, if it does not answer to `path`, or if the rule refuses
    /// `path`.
    pub fn start_following(
        &mut self,
        id: &str,
        path: &str,
        text: &str,
        state: FollowState,
    ) -> Option<Applied> {
        self.asks_rule(path).ok()?;
        let card = card_mut(&mut self.cards, id)?;
        if card.follow != FollowState::Off || !is_named(card, path) {
            return None;
        }
        card.server_path = Some(path.to_string());
        Some(begin_follow(card, text, state))
    }

    /// The card is an ordinary card again.
    pub fn stop_following(&mut self, id: &str) {
        if let Some(card) = card_mut(&mut self.cards, id) {
            end_follow(card);
        }
    }

    /// Land a refetched text on the card following `path`. True if it visibly
    /// changed.
    pub fn land_server_text(&mut self, path: &str, text: &str) -> bool {
        self.cards
            .iter_mut()
            .find(|c| c.follow != FollowState::Off && c.server_path.as_deref() == Some(path))
            .is_some_and(|card| apply_server_text(card, text, ApplyMode::Follow).landed())
    }

    /// Drop the `ViaDir` card of a path the server no longer has. True if it
    /// went.
    pub fn remove_vanished(&mut self, path: &str) -> bool {
        follow::remove_vanished(&mut self.cards, path)
    }

    /// `ViaDir` cards no followed directory contains become ordinary cards.
    /// Returns how many were released.
    pub fn release_uncovered(&mut self, followed_dirs: &[String]) -> usize {
        follow::release_uncovered(&mut self.cards, followed_dirs)
    }
}

/// One test for each write, and for each rule where it is applied.
///
/// - **A card's id is used once.** Every add refuses one the list has:
///   `an_id_the_list_has_is_refused_by_every_add`. At load:
///   `the_later_card_of_one_id_gets_a_new_one`.
/// - **A name is used once**, as a filename or as a server path. Who has one:
///   `a_name_is_answered_by_the_card_whose_filename_or_server_path_it_is`,
///   `an_empty_name_takes_nothing_and_is_never_taken`. Every operation that
///   sets a filename asks, against a card of that filename and against a card
///   that came from it:
///   `every_operation_that_sets_a_filename_asks_who_answers_to_it`. Each write
///   apart: `an_upload_reads_its_error_and_a_taken_name_is_refused`,
///   `a_card_from_the_server_reads_its_error_and_a_taken_path_is_refused`,
///   `a_save_reads_the_error_and_a_name_another_card_answers_to_is_refused`,
///   `a_push_from_the_card_sets_only_the_server_path_and_a_taken_one_is_refused`,
///   `a_new_file_under_a_followed_directory_gets_a_card_unless_one_answers_to_its_path`,
///   `following_a_file_with_no_card_adds_one_unless_one_answers_to_its_path`,
///   `a_directory_adopts_a_card_under_the_servers_name_and_text`,
///   `a_card_that_follows_already_or_does_not_answer_to_the_path_is_left_alone`.
///   A blank card, one from the graph and a save with no name pick a free
///   name: `an_empty_name_is_saved_under_a_free_random_one`,
///   `a_blank_card_goes_last_in_every_simulation_under_a_free_name`,
///   `a_card_from_the_graph_joins_one_simulation_under_a_free_name_and_its_error_is_read`,
///   `when_no_random_name_is_free_the_last_one_tried_is_numbered`. A card's
///   own names: `a_cards_own_names_are_not_taken_against_it`. So a text lands
///   on one card: `a_refetched_text_lands_on_the_card_following_the_path`.
/// - **The trimmed name is the name**, and its form is the name rule's:
///   `the_trimmed_name_is_the_name`,
///   `the_form_of_a_name_is_asked_of_a_user_and_not_of_the_server`,
///   `an_empty_name_is_saved_under_a_free_random_one`. What a save asks of a
///   name is one question, which the modal asks as the name is typed:
///   `a_typed_name_is_checked_as_a_save_would_check_it`.
/// - **The name rule is the server's, asked in the name mode the set was
///   told.** A name the server would serve is taken, saved under and pushed
///   to: `a_name_the_server_would_serve_is_one_the_editor_takes`. A random
///   name the set makes is accepted, and a number it adds leaves an accepted
///   name accepted and a refused one refused:
///   `the_names_the_set_makes_are_ones_the_rule_accepts`. A new name the rule
///   refuses, for a capital in lowercase mode or for any other reason, is
///   refused for an upload and for a rename, in the server's words:
///   `a_new_name_the_rule_refuses_is_refused_in_the_servers_words`. A card
///   that has such a name is kept at load, marked, saved under its name and
///   drawn, and is refused a push, a follow and a rename to another such
///   name:
///   `a_card_whose_name_the_rule_refuses_is_kept_saved_and_drawn_and_not_pushed_or_followed`.
///   A push is refused by where it goes, from the card and from the modal,
///   and asks again when it lands; a card with a refused filename that came
///   from an accepted path is pushed to that path from the card, and can
///   follow it: `a_push_is_refused_by_where_it_goes`,
///   `a_push_that_lands_asks_the_rule_again`.
/// - **A following card's path is one the rule accepts.** At load, with its
///   text kept, and the `404` for its path leaves it:
///   `a_following_card_whose_path_the_rule_refuses_stops_following_and_keeps_its_text`.
///   No path is no path to follow:
///   `a_stored_card_that_follows_no_path_stops_following`.
///   When the mode is told later:
///   `a_card_following_a_capital_stops_when_the_server_is_heard_to_take_lowercase_names`.
///   Telling the mode changes nothing else, and a mode the set has changes
///   nothing at all:
///   `telling_the_mode_changes_no_card_but_one_that_follows_a_refused_path`.
///   Every way a card comes to follow:
///   `no_way_in_makes_a_following_card_of_a_path_the_rule_refuses`.
/// - **A card's error follows its text.** For every way a card is made:
///   `a_card_made_by_each_way_in_has_the_error_of_its_text`. A save and a push
///   that waited: their tests, above and below. Following's writes:
///   `a_refetched_text_lands_on_the_card_following_the_path`,
///   `a_card_starts_following_with_the_servers_text_even_one_that_does_not_read`.
/// - **A followed card is not edited.**
///   `a_save_of_a_followed_card_is_refused`,
///   `a_push_from_the_card_of_a_followed_card_is_refused_unless_it_is_to_the_file_it_follows`.
///   Deleting it stays open:
///   `deleting_removes_only_that_card_and_one_that_is_gone_is_refused`.
/// - **A new card joins every simulation**: each test of a write that adds
///   one. One only:
///   `a_card_from_the_graph_joins_one_simulation_under_a_free_name_and_its_error_is_read`.
///   One there is not:
///   `toggling_joins_or_leaves_a_simulation_and_one_there_is_not_is_refused`.
///   One that is removed: `a_removed_simulation_leaves_every_card`.
/// - **A refusal is a sentence, and changes nothing.**
///   `each_refusal_says_its_sentence`,
///   `a_name_that_is_a_filename_and_a_server_path_gets_the_filename_sentence`,
///   `every_operation_that_is_refused_leaves_the_set_as_it_was`.
/// - **A write that lands after a wait checks again.** The list changes between
///   what the caller saw and the write:
///   `an_upload_whose_name_gained_a_card_while_it_was_read_is_refused`,
///   `a_card_from_the_server_whose_path_gained_a_card_while_it_was_fetched_is_refused`,
///   `a_push_from_the_card_asks_again_what_the_card_is_when_it_lands`,
///   `a_push_from_the_modal_keeps_what_was_saved_while_it_waited`.
/// - **Following's own rules are called, as they were.**
///   `at_start_a_card_no_followed_directory_covers_is_released`,
///   `after_a_directory_is_unfollowed_its_cards_are_released`,
///   `a_file_gone_from_the_server_takes_only_its_directorys_card`,
///   `stopping_keeps_the_text_and_the_server_path`,
///   `a_card_starts_following_with_the_servers_text_even_one_that_does_not_read`.
/// - **A new card goes last**: each test of a write that adds one. The drag
///   order: `the_drag_order_puts_a_card_it_does_not_name_last`,
///   `an_order_the_cards_are_in_already_changes_nothing`.
/// - **A stored list that breaks a rule is put right.**
///   `a_list_that_breaks_no_rule_loads_as_it_is`,
///   `loading_reads_every_card_again`,
///   `stored_names_are_trimmed_and_that_is_not_reported`,
///   `the_later_card_of_one_name_is_renamed`,
///   `the_later_card_of_one_id_gets_a_new_one`,
///   `the_later_card_of_one_server_path_is_unlinked`,
///   `two_cards_loaded_from_one_server_file_have_one_line`,
///   `a_card_renamed_for_one_name_and_unlinked_for_another_has_two_lines`,
///   `a_following_card_whose_name_is_taken_is_renamed_and_stops_following`,
///   `a_number_another_card_answers_to_is_passed_by`,
///   `the_number_goes_before_the_extension_or_at_the_end`,
///   `a_card_renamed_and_given_a_new_id_has_both_lines`,
///   `each_repair_says_its_sentence`.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::follow::in_graph;
    use crate::models::PendingServerCopy;
    use crate::utils::validate_contract_content;

    /// The mode a browser is in until it has heard one, and the mode of every
    /// set here that does not say another.
    const LOWERCASE: NameMode = NameMode::Lowercase;
    const AS_WRITTEN: NameMode = NameMode::AsWritten;

    const GOOD: &str = "kind: Agent\nname: a\n";
    const GOOD2: &str = "kind: Agent\nname: b\n";
    const BAD: &str = "kind: Nonsense\nname: a\n";

    use FollowState::{Direct, Off, ViaDir};

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// A card in simulation A.
    fn card(id: &str, name: &str, path: Option<&str>, follow: FollowState) -> Contract {
        Contract {
            id: id.to_string(),
            filename: name.to_string(),
            content: GOOD.to_string(),
            err: String::new(),
            sims: ["A".to_string()].into(),
            server_path: path.map(str::to_string),
            follow,
            pending: None,
        }
    }

    fn local(id: &str, name: &str) -> Contract {
        card(id, name, None, Off)
    }

    /// A set of these cards as they are, broken rules and all.
    fn set(cards: Vec<Contract>) -> ContractSet {
        set_in(LOWERCASE, cards)
    }

    /// The same, in this name mode. No card is looked at: one may follow a
    /// path the rule refuses, as no operation leaves it.
    fn set_in(mode: NameMode, cards: Vec<Contract>) -> ContractSet {
        ContractSet { cards, mode }
    }

    /// The rule's sentence for a name it refuses in this mode: what the server
    /// says of it.
    fn rule_says(name: &str, mode: NameMode) -> String {
        validate_filename(name, mode).expect("the name rule refuses it")
    }

    fn form(name: &str, mode: NameMode) -> Refused {
        Refused::NameForm(rule_says(name, mode))
    }

    fn ids(list: &[Contract]) -> Vec<&str> {
        list.iter().map(|c| c.id.as_str()).collect()
    }

    fn filenames(list: &[Contract]) -> Vec<&str> {
        list.iter().map(|c| c.filename.as_str()).collect()
    }

    fn filename_taken(name: &str) -> Refused {
        Refused::FilenameTaken {
            name: name.to_string(),
        }
    }

    fn server_path_taken(name: &str, card: &str) -> Refused {
        Refused::ServerPathTaken {
            name: name.to_string(),
            card: card.to_string(),
        }
    }

    fn followed(card: &str) -> Refused {
        Refused::Followed {
            card: card.to_string(),
        }
    }

    /// A random source that spells these names, of eight letters each, and
    /// then the last of them for ever.
    fn spelling(names: &[&str]) -> impl FnMut() -> f64 {
        assert!(names.iter().all(|n| n.len() == 8));
        let letters: Vec<u8> = names.iter().flat_map(|n| n.bytes()).collect();
        let mut asked = 0;
        move || {
            let at = if asked < letters.len() {
                asked
            } else {
                letters.len() - 8 + asked % 8
            };
            asked += 1;
            (f64::from(letters[at] - b'a') + 0.5) / 26.0
        }
    }

    /// A random source for an operation that needs no random name.
    fn unasked() -> impl FnMut() -> f64 {
        || -> f64 { panic!("no random name is needed here") }
    }

    /// What the edit modal returns.
    fn edit(id: &str, name: &str, text: &str) -> Edit {
        Edit {
            id: id.to_string(),
            name: name.to_string(),
            text: text.to_string(),
        }
    }

    /// New ids: `n1`, `n2` and so on.
    fn counting() -> impl FnMut() -> String {
        let mut n = 0;
        move || {
            n += 1;
            format!("n{n}")
        }
    }

    /// No id twice, and no name twice: a card's filename and server path are
    /// no other card's.
    fn assert_each_name_once(list: &[Contract]) {
        for (at, a) in list.iter().enumerate() {
            for b in &list[at + 1..] {
                assert_ne!(a.id, b.id, "{list:#?}");
                for name in [Some(a.filename.as_str()), a.server_path.as_deref()]
                    .into_iter()
                    .flatten()
                {
                    assert!(!is_named(b, name), "{name:?} is used twice: {list:#?}");
                }
            }
        }
    }

    /// The rules over the whole list: each id and name once, and each card's
    /// error that of the text it shows.
    fn assert_the_rules_hold(list: &[Contract]) {
        assert_each_name_once(list);
        for c in list {
            assert_eq!(c.err, validate_contract_content(&c.content), "{c:#?}");
        }
    }

    // The names

    #[test]
    fn a_name_is_answered_by_the_card_whose_filename_or_server_path_it_is() {
        // The first came from `a.yaml` and was renamed.
        let list = set(vec![
            card("1", "b.yaml", Some("a.yaml"), Off),
            local("2", "c.yaml"),
        ]);
        let who = |name: &str| list.answers_to(name).map(|c| c.id.as_str());
        assert_eq!(who("b.yaml"), Some("1"));
        assert_eq!(who("a.yaml"), Some("1"));
        assert_eq!(who("c.yaml"), Some("2"));
        assert_eq!(who("d.yaml"), None);
        // As written.
        assert_eq!(who("C.yaml"), None);
        assert_eq!(who("c"), None);
        assert_eq!(
            list.names(),
            ["a.yaml", "b.yaml", "c.yaml"].map(String::from).into()
        );
    }

    #[test]
    fn an_empty_name_takes_nothing_and_is_never_taken() {
        let list = vec![local("1", ""), local("2", "")];
        let nameless = set(list.clone());
        assert!(nameless.answers_to("").is_none());
        assert!(nameless.answers_to("  ").is_none());
        assert!(nameless.names().is_empty());
        // Two cards with no name break no rule.
        let (loaded, repairs) = ContractSet::load(list.clone(), &mut counting(), LOWERCASE);
        assert_eq!(loaded.cards, list);
        assert_eq!(repairs, []);
    }

    #[test]
    fn the_trimmed_name_is_the_name() {
        let sims = strs(&["A"]);
        let mut list = set(vec![local("1", "a.yaml"), local("2", "b.yaml")]);
        // It is what is compared,
        assert_eq!(
            list.save_edit(edit("2", "  a.yaml ", GOOD), &mut unasked()),
            Err(filename_taken("a.yaml"))
        );
        assert_eq!(list.answers_to(" b.yaml\n").map(|c| c.id.as_str()), Some("2"));
        // and what is stored.
        assert_eq!(
            list.save_edit(edit("2", "  c.yaml ", GOOD), &mut unasked()),
            Ok("c.yaml".to_string())
        );
        assert_eq!(list.add_upload("3".into(), " d.yaml ", GOOD.into(), &sims), Ok(()));
        let from_server = list.add_from_server("4".into(), " e/f.yaml ", GOOD.into(), &sims, Off);
        assert_eq!(from_server, Ok(()));
        assert_eq!(list.record_push("3", " d.yaml "), Ok(()));
        // A file that following found is no other: a card answers to it under
        // its trimmed path, or it comes in under that.
        assert_eq!(list.add_followed("5".into(), " e/f.yaml ", GOOD, &sims, ViaDir), Ok(false));
        assert_eq!(list.add_followed("5".into(), " g/h.yaml\n", GOOD, &sims, ViaDir), Ok(true));
        assert_eq!(
            list.cards,
            [
                local("1", "a.yaml"),
                local("2", "c.yaml"),
                card("3", "d.yaml", Some("d.yaml"), Off),
                card("4", "e/f.yaml", Some("e/f.yaml"), Off),
                card("5", "g/h.yaml", Some("g/h.yaml"), ViaDir),
            ]
        );
    }

    #[test]
    fn the_form_of_a_name_is_asked_of_a_user_and_not_of_the_server() {
        let sims = strs(&["A"]);
        // A name the rule refuses in either mode.
        let name = "my notes.yml";
        for mode in [LOWERCASE, AS_WRITTEN] {
            let form = form(name, mode);

            let mut list = set_in(mode, vec![local("1", "a.yaml")]);
            let before = list.clone();
            assert_eq!(
                list.add_upload("2".into(), name, GOOD.into(), &sims),
                Err(form.clone())
            );
            assert_eq!(
                list.save_edit(edit("1", name, GOOD2), &mut unasked()),
                Err(form.clone())
            );
            assert_eq!(list, before);

            // A name from the server is the server's: the card comes in under
            // it, and is not refused for it.
            assert_eq!(list.add_from_server("3".into(), name, GOOD.into(), &sims, Off), Ok(()));
            assert_eq!(list.add_followed("4".into(), "d/other one.yml", GOOD, &sims, Direct), Ok(true));
            assert_eq!(filenames(&list.cards), ["a.yaml", name, "d/other one.yml"]);
            // Such a card is saved under the name it has. (Until #76 it was
            // not: the editor had a rule of its own.)
            assert_eq!(
                list.save_edit(edit("3", name, GOOD2), &mut unasked()),
                Ok(name.to_string())
            );
            assert_eq!(list.cards[1].content, GOOD2);
        }
    }

    #[test]
    fn a_name_the_server_would_serve_is_one_the_editor_takes() {
        let sims = strs(&["A"]);
        // What the editor's own rule refused: `-`, `_`, a `.` inside, `.yml`,
        // and a directory named as a card is. Which names the server serves
        // is the rule's to test (`contract_path.rs`).
        let names = ["sub/a-b_c.1.yml", "a.yaml/b.yml"];
        for mode in [LOWERCASE, AS_WRITTEN] {
            let mut list = set_in(mode, vec![local("1", "a.yaml")]);
            for (n, name) in names.into_iter().enumerate() {
                let id = format!("up{n}");
                assert_eq!(list.add_upload(id.clone(), name, GOOD.into(), &sims), Ok(()));
                // Loaded from the server it would be the same card: it is
                // saved under its name, renamed and renamed back,
                assert_eq!(
                    list.save_edit(edit(&id, name, GOOD2), &mut unasked()),
                    Ok(name.to_string())
                );
                assert_eq!(list.check_name("1", name), Err(filename_taken(name)));
                // and pushed to it.
                assert_eq!(list.push_path(&id, PushFrom::Card), Ok(name.to_string()));
                assert_eq!(list.record_push(&id, name), Ok(()));
                assert_eq!(list.refused_name(list.answers_to(name).unwrap()), None);
            }
        }
        // With a capital, in the mode that takes names as written.
        let mut list = set_in(AS_WRITTEN, vec![]);
        assert_eq!(list.add_upload("1".into(), "Sub/A.yaml", GOOD.into(), &sims), Ok(()));
        assert_eq!(list.push_path("1", PushFrom::Modal), Ok("Sub/A.yaml".to_string()));
    }

    #[test]
    fn the_names_the_set_makes_are_ones_the_rule_accepts() {
        let sims = strs(&["A"]);
        for mode in [LOWERCASE, AS_WRITTEN] {
            let rule = |name: &str| validate_filename(name, mode);
            let mut list = set_in(mode, vec![]);
            // A random one, whatever the source gives: its least, its most and
            // between.
            for (n, random) in [0.0, 0.5, 0.999_999].into_iter().enumerate() {
                assert_eq!(list.add_blank(format!("b{n}"), &mut || random, &sims), Ok(()));
                let name = list.cards.last().unwrap().filename.clone();
                assert_eq!(rule(&name), None, "{name:?}");
            }
            let mut random = spelling(&["qwertyui"]);
            assert_eq!(list.add_from_graph("g".into(), &mut random, GOOD.into(), "A"), Ok(()));
            assert_eq!(list.cards.last().unwrap().filename, "qwertyui.yaml");
            let saved = list.save_edit(edit("g", "", GOOD), &mut spelling(&["asdfghjk"]));
            assert_eq!(saved, Ok("asdfghjk.yaml".to_string()));
            assert_eq!(rule("asdfghjk.yaml"), None);

            // A numbered one: when no random name is free,
            assert_eq!(list.add_blank("n".into(), &mut || 0.0, &sims), Ok(()));
            let name = list.cards.last().unwrap().filename.clone();
            assert_eq!(name, "aaaaaaaa-2.yaml");
            assert_eq!(rule(&name), None);
            // and at load, for the later card of one name.
            let stored = vec![local("1", "sub/b.yml"), local("2", "sub/b.yml")];
            let (loaded, _) = ContractSet::load(stored, &mut counting(), mode);
            assert_eq!(loaded.cards[1].filename, "sub/b-2.yml");
            assert_eq!(rule("sub/b-2.yml"), None);
            // The number is put in a name the rule accepts, and leaves it so.
            for accepted in ["a.yaml", "a.yml", "sub/deep/a-b_c.1.yaml", "a.yaml/b.yaml"] {
                let numbered = numbered(accepted, |_| true);
                assert_eq!(rule(&numbered), None, "{numbered:?}");
            }
        }
        // A number does not mend a name the rule refuses: the later card of
        // one such name is renamed like any other, and is marked like the
        // first.
        let stored = vec![local("1", "Sub/A.yaml"), local("2", "Sub/A.yaml")];
        let (loaded, _) = ContractSet::load(stored, &mut counting(), LOWERCASE);
        assert_eq!(filenames(&loaded.cards), ["Sub/A.yaml", "Sub/A-2.yaml"]);
        for card in &loaded.cards {
            assert!(loaded.refused_name(card).is_some(), "{card:#?}");
        }
    }

    // The name mode

    /// A name the rule refuses, the mode it is refused in, and a name of the
    /// same kind that the mode accepts, to rename to.
    const REFUSED: [(&str, NameMode); 3] = [
        // A capital, where the server takes lowercase names.
        ("Sub/A.yaml", LOWERCASE),
        // Any other reason, in either mode: a space.
        ("sub/a b.yaml", LOWERCASE),
        ("Sub/a b.yaml", AS_WRITTEN),
    ];

    #[test]
    fn a_new_name_the_rule_refuses_is_refused_in_the_servers_words() {
        let sims = strs(&["A"]);
        let mut list = set(vec![local("1", "a.yaml")]);
        let before = list.clone();
        // An upload, and a rename.
        let capital = Refused::NameForm(
            "'Sub/A.yaml' has a capital letter, and this server takes lowercase names".to_string(),
        );
        assert_eq!(
            list.add_upload("2".into(), "Sub/A.yaml", GOOD.into(), &sims),
            Err(capital.clone())
        );
        assert_eq!(
            list.save_edit(edit("1", "Sub/A.yaml", GOOD2), &mut unasked()),
            Err(capital.clone())
        );
        assert_eq!(list.check_name("1", " Sub/A.yaml "), Err(capital));
        assert_eq!(list, before);
        // The same names where the server takes them as written.
        let mut list = set_in(AS_WRITTEN, vec![local("1", "a.yaml")]);
        assert_eq!(list.add_upload("2".into(), "Sub/A.yaml", GOOD.into(), &sims), Ok(()));
        assert_eq!(
            list.save_edit(edit("1", "Sub/B.yaml", GOOD2), &mut unasked()),
            Ok("Sub/B.yaml".to_string())
        );

        // Every reason the rule has is refused the same way, in its sentence.
        for (name, mode) in REFUSED {
            let mut list = set_in(mode, vec![local("1", "a.yaml")]);
            let before = list.clone();
            let refusal = form(name, mode);
            assert_eq!(refusal.to_string(), rule_says(name, mode));
            assert_eq!(
                list.add_upload("2".into(), name, GOOD.into(), &sims),
                Err(refusal.clone()),
                "{name:?}"
            );
            assert_eq!(
                list.save_edit(edit("1", name, GOOD2), &mut unasked()),
                Err(refusal),
                "{name:?}"
            );
            assert_eq!(list, before);
        }
    }

    #[test]
    fn a_card_whose_name_the_rule_refuses_is_kept_saved_and_drawn_and_not_pushed_or_followed() {
        for (name, mode) in REFUSED {
            let refusal = form(name, mode);
            // As stored: one named so that came from nowhere, one that came
            // from the server under such a name and was renamed since, and
            // one the rule has nothing against.
            let from = name.replace(".yaml", "-from.yaml");
            let came_from = form(&from, mode);
            let stored = vec![
                local("1", name),
                card("2", "x.yaml", Some(&from), Off),
                local("3", "z.yaml"),
            ];
            let (mut list, repairs) = ContractSet::load(stored.clone(), &mut counting(), mode);
            // Kept: not dropped, not renamed, and nothing to report.
            assert_eq!(list.cards, stored, "{name:?}");
            assert_eq!(repairs, []);
            // Marked, in the rule's sentence for the name it refuses; the
            // third is not.
            let marks: Vec<Option<String>> =
                list.cards.iter().map(|c| list.refused_name(c)).collect();
            assert_eq!(
                marks,
                [Some(rule_says(name, mode)), Some(rule_says(&from, mode)), None],
                "{name:?}"
            );

            // Its text is saved under the name it has,
            assert_eq!(list.check_name("1", name), Ok(()));
            assert_eq!(
                list.save_edit(edit("1", name, GOOD2), &mut unasked()),
                Ok(name.to_string()),
                "{name:?}"
            );
            assert_eq!(
                list.cards[0],
                Contract {
                    content: GOOD2.to_string(),
                    ..local("1", name)
                }
            );
            // and it counts in the graph.
            assert!(in_graph(&list.cards[0]) && in_graph(&list.cards[1]));

            let before = list.clone();
            // A rename to another name the rule refuses is refused, also to
            // the refused name the card came from.
            let other = name.replace(".yaml", "2.yaml");
            assert_eq!(
                list.save_edit(edit("1", &other, GOOD), &mut unasked()),
                Err(form(&other, mode)),
                "{other:?}"
            );
            assert_eq!(
                list.save_edit(edit("2", &from, GOOD), &mut unasked()),
                Err(came_from.clone())
            );
            // A push to the name is refused, before it is sent and when it
            // lands, from the card and from the modal.
            assert_eq!(list.push_path("1", PushFrom::Card), Err(refusal.clone()));
            assert_eq!(list.push_path("1", PushFrom::Modal), Err(refusal.clone()));
            assert_eq!(list.push_path("2", PushFrom::Card), Err(came_from.clone()));
            assert_eq!(list.record_push("1", name), Err(refusal.clone()));
            assert_eq!(list.record_push("2", &from), Err(came_from.clone()));
            // So is a follow: following asks, and the set does not start one.
            assert_eq!(list.asks_rule(name), Err(refusal));
            assert_eq!(list.asks_rule(&from), Err(came_from));
            assert_eq!(list.start_following("1", name, GOOD, Direct), None);
            assert_eq!(list.start_following("2", &from, GOOD, ViaDir), None);
            assert_eq!(list, before, "{name:?}");

            // A rename to a name the rule accepts is a way out.
            assert_eq!(
                list.save_edit(edit("1", "renamed.yaml", GOOD), &mut unasked()),
                Ok("renamed.yaml".to_string())
            );
            assert_eq!(list.refused_name(&list.cards[0]), None);
            assert_the_rules_hold(&list.cards);
        }

        // A card with no name is not marked for having none.
        let nameless = set(vec![local("1", "")]);
        assert_eq!(nameless.refused_name(&nameless.cards[0]), None);
    }

    /// A card following `path`, which holds a server copy that did not read
    /// beside its last good text; and the same card once it has stopped: it
    /// keeps its name, that text and where it came from.
    fn following_and_stopped(path: &str, follow: FollowState) -> (Contract, Contract) {
        let mut following = Contract {
            content: GOOD2.to_string(),
            ..card("1", path, Some(path), follow)
        };
        following.pending = Some(PendingServerCopy {
            text: BAD.to_string(),
            err: validate_contract_content(BAD),
        });
        let stopped = Contract {
            content: GOOD2.to_string(),
            ..card("1", path, Some(path), Off)
        };
        (following, stopped)
    }

    #[test]
    fn a_following_card_whose_path_the_rule_refuses_stops_following_and_keeps_its_text() {
        // At load, in the mode the browser last heard: a capital where names
        // are lowercase, or a name followed before the rule was asked of what
        // is followed (#73).
        for (path, mode) in REFUSED {
            for follow in [Direct, ViaDir] {
                let told = format!("{path:?} followed as {follow:?}");
                let (following, stopped) = following_and_stopped(path, follow);
                let other = card("2", "sub/ok.yaml", Some("sub/ok.yaml"), follow);
                let stored = vec![following, other.clone()];

                let (mut list, repairs) = ContractSet::load(stored, &mut counting(), mode);
                assert_eq!(list.cards, [stopped.clone(), other.clone()], "{told}");
                // No name or id was changed, so the strip has nothing: the
                // card's mark says it.
                assert_eq!(repairs, [], "{told}");
                assert_eq!(list.refused_name(&list.cards[0]), Some(rule_says(path, mode)));
                // The server answers 404 for its path, and the card stays: it
                // is no directory's card. A text for the path lands nowhere.
                assert!(!list.remove_vanished(path), "{told}");
                assert!(!list.land_server_text(path, GOOD), "{told}");
                assert_eq!(list.cards, [stopped, other], "{told}");
                assert_the_rules_hold(&list.cards);
            }
        }
    }

    #[test]
    fn a_stored_card_that_follows_no_path_stops_following() {
        // What only edited storage could hold: a card said to follow, with
        // nowhere it came from. No path is one the rule refuses, in any mode,
        // and nothing would ever be fetched for it.
        for mode in [LOWERCASE, AS_WRITTEN] {
            for follow in [Direct, ViaDir] {
                let nowhere = card("1", "a.yaml", None, follow);
                let blank = card("2", "b.yaml", Some("  "), follow);
                let other = card("3", "sub/ok.yaml", Some("sub/ok.yaml"), follow);
                let stored = vec![nowhere, blank, other.clone()];

                let (list, repairs) = ContractSet::load(stored, &mut counting(), mode);
                // Each is an ordinary card under its name, with its text.
                assert_eq!(
                    list.cards,
                    [local("1", "a.yaml"), local("2", "b.yaml"), other],
                    "{follow:?}"
                );
                assert_eq!(repairs, []);
                // Its name is one the rule accepts, so it has no mark.
                assert_eq!(list.refused_name(&list.cards[0]), None);
                assert_the_rules_hold(&list.cards);
            }
        }
    }

    #[test]
    fn a_card_following_a_capital_stops_when_the_server_is_heard_to_take_lowercase_names() {
        let path = "Sub/A.yaml";
        for follow in [Direct, ViaDir] {
            let (following, stopped) = following_and_stopped(path, follow);
            let other = card("2", "sub/ok.yaml", Some("sub/ok.yaml"), follow);
            let stored = vec![following.clone(), other.clone()];
            // Where names are taken as written it follows, as stored.
            let (mut list, _) = ContractSet::load(stored, &mut counting(), AS_WRITTEN);
            assert_eq!(list.cards, [following, other.clone()]);
            assert_eq!(list.refused_name(&list.cards[0]), None);

            // The mode is told later: the server came back in lowercase mode.
            assert!(list.set_name_mode(LOWERCASE));
            assert_eq!(list.cards, [stopped.clone(), other.clone()], "{follow:?}");
            assert!(list.refused_name(&list.cards[0]).is_some());
            // The 404 the server now gives for the path removes no card.
            assert!(!list.remove_vanished(path), "{follow:?}");
            assert_eq!(list.cards, [stopped, other], "{follow:?}");
            assert_the_rules_hold(&list.cards);
        }
    }

    #[test]
    fn telling_the_mode_changes_no_card_but_one_that_follows_a_refused_path() {
        let cards = vec![
            local("1", "Sub/A.yaml"),
            card("2", "b.yaml", Some("Sub/B.yaml"), Off),
            card("3", "sub/c.yaml", Some("sub/c.yaml"), ViaDir),
            card("4", "Sub/D.yaml", Some("Sub/D.yaml"), Direct),
        ];
        let mut list = set_in(AS_WRITTEN, cards.clone());
        assert_eq!(list.name_mode(), AS_WRITTEN);
        // The mode it has: nothing changes, and nobody need be told.
        assert!(!list.set_name_mode(AS_WRITTEN));
        assert_eq!(list, set_in(AS_WRITTEN, cards.clone()));

        assert!(list.set_name_mode(LOWERCASE));
        assert_eq!(list.name_mode(), LOWERCASE);
        // No card is renamed or dropped; the one that followed a capital
        // stops.
        assert_eq!(list.cards[..3], cards[..3]);
        assert_eq!(list.cards[3], card("4", "Sub/D.yaml", Some("Sub/D.yaml"), Off));
        // Heard again, it changes nothing: so hearing the mode before every
        // connect comes to rest.
        let settled = list.clone();
        assert!(!list.set_name_mode(LOWERCASE));
        assert_eq!(list, settled);

        // Back as written, the names are accepted again. The card does not
        // start following by itself.
        assert!(list.set_name_mode(AS_WRITTEN));
        assert_eq!(list.cards, settled.cards);
        assert!(list.cards.iter().all(|c| list.refused_name(c).is_none()));
        // With no card that follows, a new mode still says so: what the set
        // says of a name has changed.
        let mut local_only = set_in(AS_WRITTEN, vec![local("1", "Sub/A.yaml")]);
        assert_eq!(local_only.refused_name(&local_only.cards[0]), None);
        assert!(local_only.set_name_mode(LOWERCASE));
        assert!(local_only.refused_name(&local_only.cards[0]).is_some());
    }

    #[test]
    fn no_way_in_makes_a_following_card_of_a_path_the_rule_refuses() {
        let sims = strs(&["A"]);
        for (path, mode) in REFUSED {
            let mut list = set_in(mode, vec![local("1", path), local("2", "z.yaml")]);
            let before = list.clone();
            // A card that answers to the path does not start following it,
            for state in [Direct, ViaDir] {
                assert_eq!(list.start_following("1", path, GOOD2, state), None, "{path:?}");
            }
            assert_eq!(list, before);

            // a file that following found comes in with its text, and does
            // not follow,
            let found = path.replace(".yaml", "-found.yaml");
            assert_eq!(list.add_followed("3".into(), &found, GOOD2, &sims, ViaDir), Ok(true));
            assert_eq!(
                list.cards[2],
                Contract {
                    content: GOOD2.to_string(),
                    ..card("3", &found, Some(&found), Off)
                },
                "{found:?}"
            );
            // and neither does one loaded from the server browser under a
            // followed directory.
            let loaded = path.replace(".yaml", "-loaded.yaml");
            assert_eq!(
                list.add_from_server("4".into(), &loaded, GOOD.into(), &sims, ViaDir),
                Ok(())
            );
            assert_eq!(list.cards[3], card("4", &loaded, Some(&loaded), Off), "{loaded:?}");

            // So no card follows a path the rule refuses.
            for c in &list.cards {
                assert_eq!(c.follow, Off, "{c:#?}");
            }
            // A path the rule accepts is followed as ever.
            assert_eq!(list.add_followed("5".into(), "sub/ok.yaml", GOOD, &sims, ViaDir), Ok(true));
            assert_eq!(list.start_following("2", "z.yaml", GOOD, Direct), Some(Applied::Unchanged));
            assert_eq!((list.cards[4].follow, list.cards[1].follow), (ViaDir, Direct));
        }
    }

    #[test]
    fn a_push_is_refused_by_where_it_goes() {
        // The card came from `a.yaml`, and was renamed while names were taken
        // as written.
        let mut list = set(vec![card("1", "A.yaml", Some("a.yaml"), Off), local("2", "z.yaml")]);
        let refusal = form("A.yaml", LOWERCASE);
        // It is marked for its filename,
        assert_eq!(list.refused_name(&list.cards[0]), Some(rule_says("A.yaml", LOWERCASE)));
        // and where it came from is a path the rule accepts, so it can be
        // followed there: it takes the server's name, and has no mark left.
        assert_eq!(list.asks_rule("a.yaml"), Ok(()));
        let mut follower = list.clone();
        assert_eq!(
            follower.start_following("1", "a.yaml", GOOD, Direct),
            Some(Applied::Unchanged)
        );
        assert_eq!(follower.cards[0], card("1", "a.yaml", Some("a.yaml"), Direct));
        assert_eq!(follower.refused_name(&follower.cards[0]), None);

        // From the card it goes to where the card came from, which the rule
        // accepts.
        assert_eq!(list.push_path("1", PushFrom::Card), Ok("a.yaml".to_string()));
        assert_eq!(list.record_push("1", "a.yaml"), Ok(()));
        // From the modal it goes to the name just saved, which it refuses.
        assert_eq!(
            list.save_edit(edit("1", "A.yaml", GOOD2), &mut unasked()),
            Ok("A.yaml".to_string())
        );
        assert_eq!(list.push_path("1", PushFrom::Modal), Err(refusal));
        assert_eq!(list.cards[0].server_path.as_deref(), Some("a.yaml"));

        // Renamed in the modal to a name the rule accepts, it is pushed from
        // there,
        let saved = list.save_edit(edit("1", "b.yaml", GOOD2), &mut unasked()).unwrap();
        let path = list.push_path("1", PushFrom::Modal).unwrap();
        assert_eq!((saved.as_str(), path.as_str()), ("b.yaml", "b.yaml"));
        assert_eq!(list.record_push("1", &path), Ok(()));
        // and has no name left that the rule refuses.
        assert_eq!(
            list.cards[0],
            Contract {
                content: GOOD2.to_string(),
                ..card("1", "b.yaml", Some("b.yaml"), Off)
            }
        );
        assert_eq!(list.refused_name(&list.cards[0]), None);

        // The other way round: an accepted name, on a card that came from a
        // name the rule refuses. The card's button would push to that name.
        let mut list = set(vec![card("1", "b.yaml", Some("Sub/A.yaml"), Off)]);
        assert_eq!(
            list.push_path("1", PushFrom::Card),
            Err(form("Sub/A.yaml", LOWERCASE))
        );
        let path = list.push_path("1", PushFrom::Modal).unwrap();
        assert_eq!(list.record_push("1", &path), Ok(()));
        assert_eq!(list.cards, [card("1", "b.yaml", Some("b.yaml"), Off)]);
        assert_eq!(list.refused_name(&list.cards[0]), None);

        // A card that came from nowhere goes to its filename, from either.
        let list = set(vec![local("1", "c.yaml"), local("2", "")]);
        assert_eq!(list.push_path("1", PushFrom::Card), Ok("c.yaml".to_string()));
        assert_eq!(list.push_path("1", PushFrom::Modal), Ok("c.yaml".to_string()));
        // One with no name goes nowhere, and one that is gone is gone.
        assert_eq!(list.push_path("2", PushFrom::Card), Err(form("", LOWERCASE)));
        assert_eq!(list.push_path("gone", PushFrom::Card), Err(Refused::Gone));
    }

    #[test]
    fn a_push_that_lands_asks_the_rule_again() {
        let mut list = set_in(AS_WRITTEN, vec![local("1", "Sub/A.yaml"), local("2", "b.yaml")]);
        // Asked before the push is sent, the path is accepted.
        let path = list.push_path("1", PushFrom::Card).unwrap();
        assert_eq!(path, "Sub/A.yaml");
        // While it waits the server is heard to take lowercase names.
        assert!(list.set_name_mode(LOWERCASE));
        let before = list.clone();
        assert_eq!(list.record_push("1", &path), Err(form("Sub/A.yaml", LOWERCASE)));
        assert_eq!(list, before);
        // The other card's push lands as ever.
        assert_eq!(list.record_push("2", "b.yaml"), Ok(()));
        // A push to no path is refused: it is no path.
        assert_eq!(list.record_push("2", "  "), Err(form("", LOWERCASE)));
        assert_eq!(list.cards[1], card("2", "b.yaml", Some("b.yaml"), Off));
    }

    #[test]
    fn a_typed_name_is_checked_as_a_save_would_check_it() {
        // The first came from `sub/a.yaml`; the second has a name the rule
        // refuses.
        let list = set(vec![
            card("1", "b.yaml", Some("sub/a.yaml"), Off),
            local("2", "Old Name.yaml"),
            card("3", "f.yaml", Some("f.yaml"), Direct),
        ]);
        let taken = filename_taken("b.yaml");
        let came_from = server_path_taken("sub/a.yaml", "b.yaml");
        let rows: [(&str, &str, Result<(), Refused>); 12] = [
            // No name: the set picks one at the save.
            ("1", "", Ok(())),
            ("1", "   ", Ok(())),
            // The name the card has, whatever the rule says of it.
            ("1", "b.yaml", Ok(())),
            ("2", " Old Name.yaml ", Ok(())),
            // Where the card came from: its own name too.
            ("1", "sub/a.yaml", Ok(())),
            // Any other is asked the rule,
            ("1", "c-d_e.yml", Ok(())),
            ("1", "C.yaml", Err(form("C.yaml", LOWERCASE))),
            ("2", "Old Name2.yaml", Err(form("Old Name2.yaml", LOWERCASE))),
            ("1", "notes.txt", Err(form("notes.txt", LOWERCASE))),
            // and then who answers to it.
            ("2", "b.yaml", Err(taken)),
            ("2", " sub/a.yaml", Err(came_from)),
            ("gone", "c.yaml", Err(Refused::Gone)),
        ];
        for (id, name, said) in rows {
            assert_eq!(list.check_name(id, name), said, "{id}: {name:?}");
            // A save says the same of the name, where it gets that far.
            let mut saved = list.clone();
            let save = saved.save_edit(edit(id, name, GOOD), &mut spelling(&["cccccccc"]));
            assert_eq!(save.err(), said.err(), "{id}: {name:?}");
        }
        // A followed card is not edited, which is not about the name.
        assert_eq!(list.check_name("3", "g.yaml"), Ok(()));
    }

    #[test]
    fn a_cards_own_names_are_not_taken_against_it() {
        // It came from `a.yaml` and was renamed `b.yaml`.
        let mut list = set(vec![
            card("1", "b.yaml", Some("a.yaml"), Off),
            local("2", "c.yaml"),
        ]);
        // Saved under the name it has,
        assert_eq!(
            list.save_edit(edit("1", "b.yaml", GOOD2), &mut unasked()),
            Ok("b.yaml".to_string())
        );
        // and renamed back.
        assert_eq!(
            list.save_edit(edit("1", "a.yaml", GOOD2), &mut unasked()),
            Ok("a.yaml".to_string())
        );
        // A push to the path it has.
        assert_eq!(list.record_push("1", "a.yaml"), Ok(()));
        assert_eq!(
            list.cards[0],
            Contract {
                content: GOOD2.to_string(),
                ..card("1", "a.yaml", Some("a.yaml"), Off)
            }
        );
        // They are taken against any other card.
        assert_eq!(
            list.save_edit(edit("2", "a.yaml", GOOD), &mut unasked()),
            Err(filename_taken("a.yaml"))
        );
    }

    #[test]
    fn an_empty_name_is_saved_under_a_free_random_one() {
        // `bbbbbbbb.yaml` is where the third card came from.
        let mut list = set(vec![
            local("1", ""),
            local("2", "aaaaaaaa.yaml"),
            card("3", "x.yaml", Some("bbbbbbbb.yaml"), Off),
        ]);
        // The first two names the source gives are taken.
        let mut random = spelling(&["aaaaaaaa", "bbbbbbbb", "cccccccc"]);
        let saved = list.save_edit(edit("1", "   ", GOOD2), &mut random);
        assert_eq!(saved, Ok("cccccccc.yaml".to_string()));
        let saved = saved.unwrap();
        // No other card answers to it, and the card is now called it.
        assert!(answers_to(&list.cards[1..], &saved).is_none());
        assert_eq!(list.cards[0].filename, saved);
        assert_eq!(
            list.cards,
            [
                Contract {
                    content: GOOD2.to_string(),
                    ..local("1", "cccccccc.yaml")
                },
                local("2", "aaaaaaaa.yaml"),
                card("3", "x.yaml", Some("bbbbbbbb.yaml"), Off),
            ]
        );
    }

    #[test]
    fn when_no_random_name_is_free_the_last_one_tried_is_numbered() {
        let sims = strs(&["A"]);
        // `aaaaaaaa-2.yaml` is where the second card came from.
        let mut list = set(vec![
            local("1", "aaaaaaaa.yaml"),
            card("2", "x.yaml", Some("aaaaaaaa-2.yaml"), Off),
        ]);
        // A source that gives one name for ever.
        let mut asked = 0;
        let mut random = || {
            asked += 1;
            0.0
        };
        assert_eq!(list.add_blank("3".into(), &mut random, &sims), Ok(()));
        assert_eq!(asked, RANDOM_TRIES * 8);
        assert_eq!(list.add_from_graph("4".into(), &mut || 0.0, GOOD.into(), "A"), Ok(()));
        assert_eq!(
            filenames(&list.cards),
            ["aaaaaaaa.yaml", "x.yaml", "aaaaaaaa-3.yaml", "aaaaaaaa-4.yaml"]
        );
        assert_each_name_once(&list.cards);
    }

    // The table

    /// The name every row asks for.
    const NAME: &str = "bbbbbbbb.yaml";

    /// What an operation that sets a filename does when a card answers to the
    /// name it was asked for.
    #[derive(Debug)]
    enum Does {
        /// It is refused, in the sentence for how the name is taken, and the
        /// list is as it was.
        Refuses,
        /// The new card goes in under this other name.
        TakesAnotherName(&'static str),
        /// No card is made and none changes.
        Nothing,
        /// The card that answers to the name is the one that changes: it now
        /// follows the name.
        ThatCardFollows,
    }

    /// The list after an operation, and the refusal if there was one.
    type Row = fn(ContractSet) -> (ContractSet, Option<Refused>);

    #[test]
    fn every_operation_that_sets_a_filename_asks_who_answers_to_it() {
        fn sims() -> Vec<String> {
            vec!["A".to_string()]
        }
        /// A source whose first name is the one that is taken.
        fn random() -> impl FnMut() -> f64 {
            spelling(&["bbbbbbbb", "cccccccc"])
        }
        let rows: Vec<(&str, Row, Does)> = vec![
            (
                "add_blank",
                |mut list| {
                    let result = list.add_blank("3".into(), &mut random(), &sims());
                    (list, result.err())
                },
                Does::TakesAnotherName("cccccccc.yaml"),
            ),
            (
                "add_from_graph",
                |mut list| {
                    let result =
                        list.add_from_graph("3".into(), &mut random(), GOOD.into(), "A");
                    (list, result.err())
                },
                Does::TakesAnotherName("cccccccc.yaml"),
            ),
            (
                "add_upload",
                |mut list| {
                    let result = list.add_upload("3".into(), NAME, GOOD.into(), &sims());
                    (list, result.err())
                },
                Does::Refuses,
            ),
            (
                "add_from_server",
                |mut list| {
                    let result =
                        list.add_from_server("3".into(), NAME, GOOD.into(), &sims(), Off);
                    (list, result.err())
                },
                Does::Refuses,
            ),
            (
                "save_edit",
                |mut list| {
                    let result = list.save_edit(edit("2", NAME, GOOD2), &mut unasked());
                    (list, result.err())
                },
                Does::Refuses,
            ),
            (
                "add_followed",
                |mut list| {
                    let result = list.add_followed("3".into(), NAME, GOOD2, &sims(), ViaDir);
                    assert_ne!(result, Ok(true));
                    (list, result.err())
                },
                Does::Nothing,
            ),
            (
                "start_following, for the card that answers to the name",
                |mut list| {
                    let applied = list.start_following("1", NAME, GOOD, Direct);
                    assert_eq!(applied, Some(Applied::Unchanged));
                    (list, None)
                },
                Does::ThatCardFollows,
            ),
            (
                "start_following, for another card",
                |mut list| {
                    assert_eq!(list.start_following("2", NAME, GOOD2, Direct), None);
                    (list, None)
                },
                Does::Nothing,
            ),
            (
                "load",
                |mut list| {
                    // A third stored card, of the name.
                    list.cards.push(local("3", NAME));
                    let (list, repairs) = ContractSet::load(list.cards, &mut counting(), LOWERCASE);
                    assert_eq!(repairs.len(), 1, "{repairs:?}");
                    (list, None)
                },
                Does::TakesAnotherName("bbbbbbbb-2.yaml"),
            ),
        ];

        // A card has the filename; and a card, since renamed, came from it.
        let has_it = (local("1", NAME), filename_taken(NAME));
        let came_from_it = (
            card("1", "a.yaml", Some(NAME), Off),
            server_path_taken(NAME, "a.yaml"),
        );
        for (first, refusal) in [has_it, came_from_it] {
            let before = set(vec![first, local("2", "z.yaml")]);
            for (operation, row, does) in &rows {
                let told = format!("{operation}, where the first card is {:?}", before.cards[0]);
                let (after, refused) = row(before.clone());
                match does {
                    Does::Refuses => {
                        assert_eq!(refused.as_ref(), Some(&refusal), "{told}");
                        assert_eq!(after, before, "{told}");
                    }
                    Does::TakesAnotherName(name) => {
                        assert_eq!(refused, None, "{told}");
                        assert_eq!(after.cards[..2], before.cards[..], "{told}");
                        assert_eq!(filenames(&after.cards[2..]), [*name], "{told}");
                    }
                    Does::Nothing => {
                        assert_eq!(refused, None, "{told}");
                        assert_eq!(after, before, "{told}");
                    }
                    Does::ThatCardFollows => {
                        assert_eq!(refused, None, "{told}");
                        let follows = card("1", NAME, Some(NAME), Direct);
                        assert_eq!(after.cards, [follows, before.cards[1].clone()], "{told}");
                    }
                }
                assert_each_name_once(&after.cards);
            }
        }
    }

    // The error

    #[test]
    fn a_card_made_by_each_way_in_has_the_error_of_its_text() {
        let sims = strs(&["A"]);
        for text in [GOOD, BAD] {
            // Stored with an error that is not that of its text.
            let stored = CardParts {
                id: "1".to_string(),
                filename: "a.yaml".to_string(),
                content: text.to_string(),
                err: "an old error".to_string(),
                ..CardParts::default()
            };
            // Stored with none, whether or not it reads.
            let unread = CardParts {
                id: "2".to_string(),
                filename: "b.yaml".to_string(),
                content: text.to_string(),
                ..CardParts::default()
            };
            let (mut list, _) =
                ContractSet::load(vec![stored.card(), unread.card()], &mut counting(), LOWERCASE);

            let random = &mut spelling(&["aaaaaaaa", "bbbbbbbb"]);
            assert_eq!(list.add_blank("3".into(), random, &sims), Ok(()));
            assert_eq!(list.add_from_graph("4".into(), random, text.into(), "A"), Ok(()));
            assert_eq!(list.add_upload("5".into(), "c.yaml", text.into(), &sims), Ok(()));
            let from_server = list.add_from_server("6".into(), "d.yaml", text.into(), &sims, Off);
            assert_eq!(from_server, Ok(()));
            assert_eq!(list.add_followed("7".into(), "e.yaml", text, &sims, Direct), Ok(true));

            assert_eq!(ids(list.cards()), ["1", "2", "3", "4", "5", "6", "7"]);
            for c in list.cards() {
                // All but the blank card have the text.
                let shown = if c.id() == "3" { "" } else { text };
                assert_eq!(c.content(), shown);
                assert_eq!(c.err(), validate_contract_content(shown), "{c:#?}");
                assert_eq!(c.err().is_empty(), shown != BAD, "{c:#?}");
            }
        }
    }

    // Refusals

    #[test]
    fn each_refusal_says_its_sentence() {
        assert_eq!(
            filename_taken("b.yaml").to_string(),
            "A contract with filename \"b.yaml\" already exists."
        );
        assert_eq!(
            server_path_taken("b.yaml", "a.yaml").to_string(),
            "\"b.yaml\" is the server file the contract \"a.yaml\" came from."
        );
        assert_eq!(
            followed("x.yaml").to_string(),
            "\"x.yaml\" is following the server. Turn following off on the card to edit it."
        );
        // The name rule's own sentence, unchanged: the one the server gives.
        let sentence = rule_says("b c.yaml", AS_WRITTEN);
        assert_eq!(
            sentence,
            "' ' is not allowed in a contract path, only a-z, A-Z, 0-9, '-', '_' and '.'"
        );
        assert_eq!(Refused::NameForm(sentence.clone()).to_string(), sentence);
        let no_such = Refused::NoSuchSimulation {
            sim: "F".to_string(),
        };
        assert_eq!(no_such.to_string(), "There is no simulation \"F\".");
        let id_taken = Refused::IdTaken {
            id: "Xy12".to_string(),
        };
        assert_eq!(id_taken.to_string(), "A contract with id \"Xy12\" already exists.");
        assert_eq!(Refused::Gone.to_string(), "That contract is no longer loaded.");

        // Which are about the name asked for.
        assert!(filename_taken("b.yaml").is_about_the_name());
        assert!(server_path_taken("b.yaml", "a.yaml").is_about_the_name());
        assert!(Refused::NameForm(sentence).is_about_the_name());
        for other in [followed("x.yaml"), no_such, id_taken, Refused::Gone] {
            assert!(!other.is_about_the_name(), "{other}");
        }
    }

    #[test]
    fn a_name_that_is_a_filename_and_a_server_path_gets_the_filename_sentence() {
        let sims = strs(&["A"]);
        // One card's filename and server path.
        let mut list = set(vec![card("1", "b.yaml", Some("b.yaml"), Off)]);
        assert_eq!(
            list.add_upload("2".into(), "b.yaml", GOOD.into(), &sims),
            Err(filename_taken("b.yaml"))
        );
        // And in a list that breaks the rule: one card's server path, another's
        // filename.
        let mut list = set(vec![
            card("1", "a.yaml", Some("b.yaml"), Off),
            local("2", "b.yaml"),
        ]);
        assert_eq!(
            list.add_upload("3".into(), "b.yaml", GOOD.into(), &sims),
            Err(filename_taken("b.yaml"))
        );
    }

    #[test]
    fn every_operation_that_is_refused_leaves_the_set_as_it_was() {
        fn sims() -> Vec<String> {
            vec!["A".to_string()]
        }
        fn random() -> impl FnMut() -> f64 {
            spelling(&["cccccccc"])
        }
        /// What an operation was refused with, if it was.
        type Asked = fn(&mut ContractSet) -> Option<Refused>;
        let id_taken = Refused::IdTaken {
            id: "1".to_string(),
        };
        let form = form("b c.yaml", LOWERCASE);
        let no_such = Refused::NoSuchSimulation {
            sim: "F".to_string(),
        };
        let came_from = server_path_taken("d.yaml", "c.yaml");
        let rows: Vec<(&str, Asked, Refused)> = vec![
            (
                "add_blank, its id",
                |c| c.add_blank("1".into(), &mut random(), &sims()).err(),
                id_taken.clone(),
            ),
            (
                "add_upload, its id",
                |c| c.add_upload("1".into(), "e.yaml", GOOD2.into(), &sims()).err(),
                id_taken.clone(),
            ),
            (
                "add_upload, the name's form",
                |c| c.add_upload("9".into(), "b c.yaml", GOOD2.into(), &sims()).err(),
                form.clone(),
            ),
            (
                "add_upload, a filename",
                |c| c.add_upload("9".into(), "a.yaml", GOOD2.into(), &sims()).err(),
                filename_taken("a.yaml"),
            ),
            (
                "add_upload, a server path",
                |c| c.add_upload("9".into(), "d.yaml", GOOD2.into(), &sims()).err(),
                came_from.clone(),
            ),
            (
                "add_from_graph, its id",
                |c| c.add_from_graph("1".into(), &mut random(), GOOD2.into(), "A").err(),
                id_taken.clone(),
            ),
            (
                "add_from_server, its id",
                |c| c.add_from_server("1".into(), "e.yaml", GOOD2.into(), &sims(), Off).err(),
                id_taken.clone(),
            ),
            (
                "add_from_server, a filename",
                |c| c.add_from_server("9".into(), "a.yaml", GOOD2.into(), &sims(), Off).err(),
                filename_taken("a.yaml"),
            ),
            (
                "add_from_server, a server path",
                |c| c.add_from_server("9".into(), "d.yaml", GOOD2.into(), &sims(), Off).err(),
                came_from.clone(),
            ),
            (
                "save_edit, no such card",
                |c| c.save_edit(edit("9", "e.yaml", GOOD2), &mut unasked()).err(),
                Refused::Gone,
            ),
            (
                "save_edit, a followed card",
                |c| c.save_edit(edit("2", "e.yaml", GOOD2), &mut unasked()).err(),
                followed("b.yaml"),
            ),
            (
                "save_edit, the name's form",
                |c| c.save_edit(edit("1", "b c.yaml", GOOD2), &mut unasked()).err(),
                form.clone(),
            ),
            (
                "save_edit, a filename",
                |c| c.save_edit(edit("1", "b.yaml", GOOD2), &mut unasked()).err(),
                filename_taken("b.yaml"),
            ),
            (
                "save_edit, a server path",
                |c| c.save_edit(edit("1", "d.yaml", GOOD2), &mut unasked()).err(),
                came_from.clone(),
            ),
            (
                "record_push, no such card",
                |c| c.record_push("9", "e.yaml").err(),
                Refused::Gone,
            ),
            (
                "record_push, a followed card",
                |c| c.record_push("2", "e.yaml").err(),
                followed("b.yaml"),
            ),
            (
                "record_push, a filename",
                |c| c.record_push("1", "b.yaml").err(),
                filename_taken("b.yaml"),
            ),
            (
                "record_push, a server path",
                |c| c.record_push("1", "d.yaml").err(),
                came_from,
            ),
            (
                "record_push, the path's form",
                |c| c.record_push("1", "b c.yaml").err(),
                form.clone(),
            ),
            (
                "push_path, no such card",
                |c| c.push_path("9", PushFrom::Card).err(),
                Refused::Gone,
            ),
            (
                "check_name, the name's form",
                |c| c.check_name("1", "b c.yaml").err(),
                form.clone(),
            ),
            (
                "asks_rule, the path's form",
                |c| c.asks_rule("b c.yaml").err(),
                form,
            ),
            ("delete, no such card", |c| c.delete("9").err(), Refused::Gone),
            (
                "toggle_simulation, no such card",
                |c| c.toggle_simulation("9", "A", &sims()).err(),
                Refused::Gone,
            ),
            (
                "toggle_simulation, no such simulation",
                |c| c.toggle_simulation("1", "F", &sims()).err(),
                no_such,
            ),
            (
                "add_followed, its id",
                |c| c.add_followed("1".into(), "e.yaml", GOOD2, &sims(), Direct).err(),
                id_taken,
            ),
        ];

        let before = set(vec![
            local("1", "a.yaml"),
            card("2", "b.yaml", Some("b.yaml"), Direct),
            card("3", "c.yaml", Some("d.yaml"), Off),
        ]);
        for (told, asked, refusal) in rows {
            let mut after = before.clone();
            assert_eq!(asked(&mut after), Some(refusal), "{told}");
            assert_eq!(after, before, "{told}");
        }
    }

    #[test]
    fn an_id_the_list_has_is_refused_by_every_add() {
        let sims = strs(&["A"]);
        let mut list = set(vec![local("1", "a.yaml")]);
        let before = list.clone();
        let refused = Refused::IdTaken {
            id: "1".to_string(),
        };
        let id = || "1".to_string();
        assert_eq!(
            list.add_blank(id(), &mut spelling(&["cccccccc"]), &sims),
            Err(refused.clone())
        );
        assert_eq!(
            list.add_upload(id(), "b.yaml", GOOD.into(), &sims),
            Err(refused.clone())
        );
        assert_eq!(
            list.add_from_graph(id(), &mut spelling(&["cccccccc"]), GOOD.into(), "A"),
            Err(refused.clone())
        );
        assert_eq!(
            list.add_from_server(id(), "b.yaml", GOOD.into(), &sims, Off),
            Err(refused.clone())
        );
        assert_eq!(
            list.add_followed(id(), "b.yaml", GOOD, &sims, Direct),
            Err(refused)
        );
        assert_eq!(list, before);
    }

    // app.rs

    #[test]
    fn a_removed_simulation_leaves_every_card() {
        let mut both = local("1", "a.yaml");
        both.sims.insert("B".to_string());
        let mut only = local("2", "b.yaml");
        only.sims = ["B".to_string()].into();
        let mut list = set(vec![both, only, local("3", "c.yaml")]);
        list.drop_simulation("B");
        assert_eq!(list.cards[0].sims, ["A".to_string()].into());
        // A card may be left in none.
        assert!(list.cards[1].sims.is_empty());
        assert_eq!(list.cards[2], local("3", "c.yaml"));
    }

    #[test]
    fn a_card_from_the_graph_joins_one_simulation_under_a_free_name_and_its_error_is_read() {
        let mut list = set(vec![local("1", "aaaaaaaa.yaml")]);
        // The first name the source gives is taken.
        let mut random = spelling(&["aaaaaaaa", "cccccccc"]);
        assert_eq!(list.add_from_graph("2".into(), &mut random, BAD.into(), "B"), Ok(()));
        assert_eq!(list.cards[0], local("1", "aaaaaaaa.yaml"));
        assert_eq!(
            list.cards[1..],
            [Contract {
                content: BAD.to_string(),
                // The text does not read, and the card says so.
                err: validate_contract_content(BAD),
                sims: ["B".to_string()].into(),
                ..local("2", "cccccccc.yaml")
            }]
        );
        assert!(!list.cards[1].err.is_empty());
    }

    // contract_carder.rs

    #[test]
    fn the_drag_order_puts_a_card_it_does_not_name_last() {
        let mut list = set(vec![
            local("1", "a.yaml"),
            local("2", "b.yaml"),
            local("3", "c.yaml"),
            local("4", "d.yaml"),
        ]);
        // An id no card has is passed by.
        list.reorder(&strs(&["4", "gone", "2"]));
        // Those not named keep the order they had.
        assert_eq!(ids(&list.cards), ["4", "2", "1", "3"]);
        assert_eq!(filenames(&list.cards), ["d.yaml", "b.yaml", "a.yaml", "c.yaml"]);
    }

    #[test]
    fn an_order_the_cards_are_in_already_changes_nothing() {
        let mut list = set(vec![local("2", "b.yaml"), local("1", "a.yaml")]);
        let before = list.clone();
        list.reorder(&strs(&["2", "1"]));
        assert_eq!(list, before);
    }

    #[test]
    fn a_blank_card_goes_last_in_every_simulation_under_a_free_name() {
        let mut list = set(vec![local("1", "aaaaaaaa.yaml")]);
        // The first name the source gives is taken.
        let mut random = spelling(&["aaaaaaaa", "cccccccc"]);
        assert_eq!(list.add_blank("2".into(), &mut random, &strs(&["A", "B"])), Ok(()));
        assert_eq!(list.cards[0], local("1", "aaaaaaaa.yaml"));
        // No text is no error.
        assert_eq!(
            list.cards[1..],
            [Contract {
                content: String::new(),
                sims: ["A".to_string(), "B".to_string()].into(),
                ..local("2", "cccccccc.yaml")
            }]
        );
    }

    #[test]
    fn an_upload_reads_its_error_and_a_taken_name_is_refused() {
        let sims = strs(&["A", "B"]);
        let mut list = set(vec![
            local("1", "a.yaml"),
            card("2", "c.yaml", Some("d.yaml"), Off),
        ]);
        let before = list.clone();
        assert_eq!(
            list.add_upload("3".into(), "a.yaml", GOOD.into(), &sims),
            Err(filename_taken("a.yaml"))
        );
        assert_eq!(
            list.add_upload("3".into(), "d.yaml", GOOD.into(), &sims),
            Err(server_path_taken("d.yaml", "c.yaml"))
        );
        assert_eq!(list, before);

        assert_eq!(list.add_upload("3".into(), "b.yaml", BAD.into(), &sims), Ok(()));
        assert_eq!(list.add_upload("4".into(), "e.yaml", GOOD.into(), &sims), Ok(()));
        assert_eq!(list.cards[..2], before.cards[..]);
        assert_eq!(
            list.cards[2..],
            [
                Contract {
                    content: BAD.to_string(),
                    err: validate_contract_content(BAD),
                    sims: sims.iter().cloned().collect(),
                    ..local("3", "b.yaml")
                },
                Contract {
                    sims: sims.iter().cloned().collect(),
                    ..local("4", "e.yaml")
                },
            ]
        );
        assert!(!list.cards[2].err.is_empty());
    }

    #[test]
    fn a_card_from_the_server_reads_its_error_and_a_taken_path_is_refused() {
        let sims = strs(&["A", "B"]);
        let mut list = set(vec![
            card("1", "d/a.yaml", Some("d/a.yaml"), Off),
            local("2", "d/b.yaml"),
            card("3", "renamed.yaml", Some("d/c.yaml"), Off),
        ]);
        let before = list.clone();
        let mut add = |path: &str| list.add_from_server("4".into(), path, GOOD.into(), &sims, Off);
        // A second card of one server file,
        assert_eq!(add("d/a.yaml"), Err(filename_taken("d/a.yaml")));
        // the file a local card is named for,
        assert_eq!(add("d/b.yaml"), Err(filename_taken("d/b.yaml")));
        // and the one a renamed card came from.
        assert_eq!(add("d/c.yaml"), Err(server_path_taken("d/c.yaml", "renamed.yaml")));
        assert_eq!(list, before);

        assert_eq!(list.add_from_server("4".into(), "d/e.yaml", GOOD.into(), &sims, Off), Ok(()));
        assert_eq!(list.add_from_server("5".into(), "d/f.yaml", BAD.into(), &sims, ViaDir), Ok(()));
        assert_eq!(list.cards[..3], before.cards[..]);
        assert_eq!(
            list.cards[3..],
            [
                Contract {
                    sims: sims.iter().cloned().collect(),
                    ..card("4", "d/e.yaml", Some("d/e.yaml"), Off)
                },
                Contract {
                    content: BAD.to_string(),
                    err: validate_contract_content(BAD),
                    sims: sims.iter().cloned().collect(),
                    ..card("5", "d/f.yaml", Some("d/f.yaml"), ViaDir)
                },
            ]
        );
        assert!(!list.cards[4].err.is_empty());
    }

    #[test]
    fn deleting_removes_only_that_card_and_one_that_is_gone_is_refused() {
        let mut list = set(vec![
            local("1", "a.yaml"),
            // Following does not keep a card.
            card("2", "b.yaml", Some("b.yaml"), Direct),
            local("3", "c.yaml"),
        ]);
        assert_eq!(list.delete("2"), Ok(()));
        assert_eq!(ids(&list.cards), ["1", "3"]);
        assert_eq!(list.delete("2"), Err(Refused::Gone));
        assert_eq!(ids(&list.cards), ["1", "3"]);
    }

    #[test]
    fn toggling_joins_or_leaves_a_simulation_and_one_there_is_not_is_refused() {
        let sims = strs(&["A", "B"]);
        let mut list = set(vec![local("1", "a.yaml"), local("2", "b.yaml")]);
        assert_eq!(list.toggle_simulation("1", "A", &sims), Ok(()));
        assert!(list.cards[0].sims.is_empty());
        assert_eq!(list.toggle_simulation("1", "B", &sims), Ok(()));
        assert_eq!(list.cards[0].sims, ["B".to_string()].into());
        assert_eq!(list.cards[1], local("2", "b.yaml"));

        let before = list.clone();
        let no_such = Refused::NoSuchSimulation {
            sim: "F".to_string(),
        };
        assert_eq!(list.toggle_simulation("1", "F", &sims), Err(no_such));
        assert_eq!(list.toggle_simulation("gone", "A", &sims), Err(Refused::Gone));
        assert_eq!(list, before);
    }

    #[test]
    fn a_save_reads_the_error_and_a_name_another_card_answers_to_is_refused() {
        let mut list = set(vec![
            local("1", "a.yaml"),
            card("2", "b.yaml", Some("b.yaml"), Off),
            card("3", "c.yaml", Some("d.yaml"), Off),
        ]);
        let before = list.clone();
        let mut save = |id: &str, name: &str| list.save_edit(edit(id, name, BAD), &mut unasked());
        assert_eq!(save("2", "a.yaml"), Err(filename_taken("a.yaml")));
        assert_eq!(save("2", "d.yaml"), Err(server_path_taken("d.yaml", "c.yaml")));
        assert_eq!(save("gone", "e.yaml"), Err(Refused::Gone));
        assert_eq!(list, before);

        assert_eq!(
            list.save_edit(edit("2", "e.yaml", BAD), &mut unasked()),
            Ok("e.yaml".to_string())
        );
        // Where the card came from stays.
        assert_eq!(
            list.cards[1],
            Contract {
                content: BAD.to_string(),
                err: validate_contract_content(BAD),
                ..card("2", "e.yaml", Some("b.yaml"), Off)
            }
        );
        assert!(!list.cards[1].err.is_empty());

        assert_eq!(
            list.save_edit(edit("2", "e.yaml", GOOD2), &mut unasked()),
            Ok("e.yaml".to_string())
        );
        assert_eq!(list.cards[1].content, GOOD2);
        assert_eq!(list.cards[1].err, "");
        assert_eq!((&list.cards[0], &list.cards[2]), (&before.cards[0], &before.cards[2]));
    }

    #[test]
    fn a_save_of_a_followed_card_is_refused() {
        for follow in [Direct, ViaDir] {
            let mut list = set(vec![card("1", "a.yaml", Some("a.yaml"), follow)]);
            let before = list.clone();
            // Under another name, and under the name and with the text it has.
            assert_eq!(
                list.save_edit(edit("1", "b.yaml", GOOD2), &mut unasked()),
                Err(followed("a.yaml"))
            );
            assert_eq!(
                list.save_edit(edit("1", "a.yaml", GOOD), &mut unasked()),
                Err(followed("a.yaml"))
            );
            assert_eq!(list, before);
        }
    }

    #[test]
    fn a_push_from_the_card_sets_only_the_server_path_and_a_taken_one_is_refused() {
        let mut list = set(vec![
            card("1", "a.yaml", Some("a.yaml"), Off),
            local("2", "b.yaml"),
            card("3", "c.yaml", Some("d.yaml"), Off),
        ]);
        let before = list.clone();
        assert_eq!(list.record_push("2", "a.yaml"), Err(filename_taken("a.yaml")));
        assert_eq!(
            list.record_push("2", "d.yaml"),
            Err(server_path_taken("d.yaml", "c.yaml"))
        );
        assert_eq!(list.record_push("gone", "e.yaml"), Err(Refused::Gone));
        assert_eq!(list, before);

        // To its own name, as a card that came from nowhere is pushed.
        assert_eq!(list.record_push("2", "b.yaml"), Ok(()));
        // To where it came from, as a renamed card is.
        assert_eq!(list.record_push("3", "d.yaml"), Ok(()));
        assert_eq!(
            list.cards,
            [
                card("1", "a.yaml", Some("a.yaml"), Off),
                card("2", "b.yaml", Some("b.yaml"), Off),
                card("3", "c.yaml", Some("d.yaml"), Off),
            ]
        );
    }

    #[test]
    fn a_push_from_the_card_of_a_followed_card_is_refused_unless_it_is_to_the_file_it_follows() {
        let mut list = set(vec![card("1", "a.yaml", Some("a.yaml"), Direct)]);
        let before = list.clone();
        assert_eq!(list.record_push("1", "b.yaml"), Err(followed("a.yaml")));
        assert_eq!(list.record_push("1", "a.yaml"), Ok(()));
        assert_eq!(list, before);
    }

    // A write that lands after a wait

    #[test]
    fn an_upload_whose_name_gained_a_card_while_it_was_read_is_refused() {
        // When the file is picked no card has its name.
        let picked = set(vec![local("1", "a.yaml")]);
        assert!(picked.answers_to("b.yaml").is_none());

        // While it is read, following makes a card of that name,
        let mut made = picked.clone();
        let sims = strs(&["A"]);
        assert_eq!(made.add_followed("2".into(), "b.yaml", GOOD, &sims, ViaDir), Ok(true));
        // or a save gives a card that name.
        let mut renamed = picked;
        assert_eq!(
            renamed.save_edit(edit("1", "b.yaml", GOOD), &mut unasked()),
            Ok("b.yaml".to_string())
        );

        for mut list in [made, renamed] {
            let before = list.clone();
            // There is one more simulation by the time the file has been read.
            let sims = strs(&["A", "B"]);
            assert_eq!(
                list.add_upload("3".into(), "b.yaml", GOOD2.into(), &sims),
                Err(filename_taken("b.yaml"))
            );
            // The card that is there stays, and is the only one of the name.
            assert_eq!(list, before);
            assert_eq!(filenames(&list.cards).iter().filter(|name| **name == "b.yaml").count(), 1);

            // One whose name is still free joins the simulations of the write.
            assert_eq!(list.add_upload("3".into(), "c.yaml", GOOD2.into(), &sims), Ok(()));
            assert_eq!(list.cards.last().unwrap().sims, ["A".to_string(), "B".to_string()].into());
            assert_the_rules_hold(&list.cards);
        }
    }

    #[test]
    fn a_card_from_the_server_whose_path_gained_a_card_while_it_was_fetched_is_refused() {
        let sims = strs(&["A"]);
        // When the fetch starts no card answers to the path.
        let asked = set(vec![local("1", "a.yaml")]);
        assert!(!asked.names().contains("d/b.yaml"));

        // A followed directory makes the file's card first.
        let mut list = asked.clone();
        assert_eq!(list.add_followed("2".into(), "d/b.yaml", GOOD, &sims, ViaDir), Ok(true));
        assert_eq!(
            list.add_from_server("3".into(), "d/b.yaml", GOOD2.into(), &sims, ViaDir),
            Err(filename_taken("d/b.yaml"))
        );
        // There is one card of the file: the followed one, with its text.
        let followed_one = card("2", "d/b.yaml", Some("d/b.yaml"), ViaDir);
        assert_eq!(list.cards, [local("1", "a.yaml"), followed_one]);
        assert_the_rules_hold(&list.cards);

        // The load lands first, and following makes none.
        let mut list = asked;
        assert_eq!(
            list.add_from_server("3".into(), "d/b.yaml", GOOD.into(), &sims, ViaDir),
            Ok(())
        );
        assert_eq!(list.add_followed("2".into(), "d/b.yaml", GOOD2, &sims, ViaDir), Ok(false));
        let loaded_one = card("3", "d/b.yaml", Some("d/b.yaml"), ViaDir);
        assert_eq!(list.cards, [local("1", "a.yaml"), loaded_one]);
        assert_the_rules_hold(&list.cards);
    }

    #[test]
    fn a_push_from_the_card_asks_again_what_the_card_is_when_it_lands() {
        let sims = strs(&["A"]);

        // The card is deleted while the push waits.
        let mut list = set(vec![local("1", "b.yaml"), local("2", "z.yaml")]);
        assert_eq!(list.delete("1"), Ok(()));
        assert_eq!(list.record_push("1", "b.yaml"), Err(Refused::Gone));
        assert_eq!(list.cards, [local("2", "z.yaml")]);
        assert_the_rules_hold(&list.cards);

        // It is pushed to where it came from, and starts following the file it
        // is named for.
        let mut list = set(vec![card("1", "b.yaml", Some("a.yaml"), Off)]);
        assert!(list.start_following("1", "b.yaml", GOOD, Direct).is_some());
        assert_eq!(list.record_push("1", "a.yaml"), Err(followed("b.yaml")));
        assert_eq!(list.cards, [card("1", "b.yaml", Some("b.yaml"), Direct)]);
        assert_the_rules_hold(&list.cards);

        // It is renamed, and another card takes the name it was pushed under.
        let mut list = set(vec![local("1", "b.yaml")]);
        assert_eq!(
            list.save_edit(edit("1", "c.yaml", GOOD), &mut unasked()),
            Ok("c.yaml".to_string())
        );
        assert_eq!(list.add_upload("2".into(), "b.yaml", GOOD.into(), &sims), Ok(()));
        assert_eq!(list.record_push("1", "b.yaml"), Err(filename_taken("b.yaml")));
        assert_eq!(list.cards, [local("1", "c.yaml"), local("2", "b.yaml")]);
        assert_the_rules_hold(&list.cards);

        // A first push under a followed directory: the server's event for the
        // file makes no second card, before the push is written or after.
        for event_first in [true, false] {
            let mut list = set(vec![local("1", "d/a.yaml")]);
            let event = |list: &mut ContractSet| {
                list.add_followed("2".into(), "d/a.yaml", GOOD, &sims, ViaDir)
            };
            if event_first {
                assert_eq!(event(&mut list), Ok(false));
            }
            assert_eq!(list.record_push("1", "d/a.yaml"), Ok(()));
            if !event_first {
                assert_eq!(event(&mut list), Ok(false));
            }
            assert_eq!(list.cards, [card("1", "d/a.yaml", Some("d/a.yaml"), Off)]);
            assert_the_rules_hold(&list.cards);
        }
    }

    #[test]
    fn a_push_from_the_modal_keeps_what_was_saved_while_it_waited() {
        let mut list = set(vec![card("1", "a.yaml", Some("a.yaml"), Off), local("2", "z.yaml")]);
        // The modal saves, and pushes to the name the save gave back.
        let pushed_to = list.save_edit(edit("1", "b.yaml", GOOD2), &mut unasked()).unwrap();
        assert_eq!(pushed_to, "b.yaml");
        // While the push waits the card is saved again, under a newer name and
        // with a text that does not read.
        assert_eq!(
            list.save_edit(edit("1", "c.yaml", BAD), &mut unasked()),
            Ok("c.yaml".to_string())
        );
        assert_eq!(list.cards[0].server_path.as_deref(), Some("a.yaml"));

        assert_eq!(list.record_push("1", &pushed_to), Ok(()));
        // The server path is where the push went. The rest is the newer save's.
        assert_eq!(
            list.cards,
            [
                Contract {
                    content: BAD.to_string(),
                    err: validate_contract_content(BAD),
                    ..card("1", "c.yaml", Some("b.yaml"), Off)
                },
                local("2", "z.yaml"),
            ]
        );
        assert!(!list.cards[0].err.is_empty());
        assert_the_rules_hold(&list.cards);
    }

    // follow_sync.rs

    #[test]
    fn at_start_a_card_no_followed_directory_covers_is_released() {
        let mut list = set(vec![
            card("1", "d/a.yaml", Some("d/a.yaml"), ViaDir),
            card("2", "e/b.yaml", Some("e/b.yaml"), ViaDir),
            card("3", "c.yaml", Some("c.yaml"), Direct),
        ]);
        // As stored: `d` is followed, `e` is not.
        assert_eq!(list.release_uncovered(&strs(&["d"])), 1);
        assert_eq!(
            list.cards,
            [
                card("1", "d/a.yaml", Some("d/a.yaml"), ViaDir),
                card("2", "e/b.yaml", Some("e/b.yaml"), Off),
                card("3", "c.yaml", Some("c.yaml"), Direct),
            ]
        );
        assert_eq!(list.release_uncovered(&strs(&["d"])), 0);
    }

    #[test]
    fn a_refetched_text_lands_on_the_card_following_the_path() {
        let mut list = set(vec![
            card("1", "a.yaml", Some("a.yaml"), Direct),
            card("2", "d/b.yaml", Some("d/b.yaml"), ViaDir),
            card("3", "c.yaml", Some("c.yaml"), Off),
        ]);
        assert!(list.land_server_text("a.yaml", GOOD2));
        assert!(list.land_server_text("d/b.yaml", GOOD2));
        // A card that came from the path and does not follow it keeps its text.
        assert!(!list.land_server_text("c.yaml", GOOD2));
        let texts: Vec<&str> = list.cards.iter().map(|c| c.content.as_str()).collect();
        assert_eq!(texts, [GOOD2, GOOD2, GOOD]);
        // The same text again changes no card.
        assert!(!list.land_server_text("a.yaml", GOOD2));

        // One that does not read is kept beside the last good text.
        assert!(list.land_server_text("a.yaml", BAD));
        assert_eq!((list.cards[0].content.as_str(), list.cards[0].err.as_str()), (GOOD2, ""));
        assert_eq!(list.cards[0].pending.as_ref().unwrap().text, BAD);
        assert!(list.cards[1].pending.is_none() && list.cards[2].pending.is_none());
    }

    #[test]
    fn a_file_gone_from_the_server_takes_only_its_directorys_card() {
        let mut list = set(vec![
            card("1", "d/a.yaml", Some("d/a.yaml"), ViaDir),
            card("2", "d/b.yaml", Some("d/b.yaml"), Direct),
            card("3", "d/c.yaml", Some("d/c.yaml"), Off),
            card("4", "d/e.yaml", Some("d/e.yaml"), ViaDir),
        ]);
        assert!(list.remove_vanished("d/a.yaml"));
        // A card that follows the file itself, or does not follow, stays.
        assert!(!list.remove_vanished("d/b.yaml"));
        assert!(!list.remove_vanished("d/c.yaml"));
        assert_eq!(ids(&list.cards), ["2", "3", "4"]);
        assert!(!list.remove_vanished("d/a.yaml"));
    }

    #[test]
    fn a_new_file_under_a_followed_directory_gets_a_card_unless_one_answers_to_its_path() {
        let sims = strs(&["A", "B"]);
        // The first card has the name of a new file, and came from nowhere.
        let mut list = set(vec![
            local("1", "d/a.yaml"),
            card("2", "renamed.yaml", Some("d/b.yaml"), Off),
        ]);
        let before = list.clone();
        let mut add = |id: &str, path: &str, text: &str| {
            list.add_followed(id.into(), path, text, &sims, ViaDir)
        };
        // A card that has the file's name is the file's card,
        assert_eq!(add("3", "d/a.yaml", GOOD2), Ok(false));
        // and so is one that came from it, whatever its name.
        assert_eq!(add("4", "d/b.yaml", GOOD2), Ok(false));
        // The check is made at each write: the second of one path adds none.
        assert_eq!(add("5", "d/c.yaml", BAD), Ok(true));
        assert_eq!(add("6", "d/c.yaml", GOOD), Ok(false));

        assert_eq!(list.cards[..2], before.cards[..]);
        assert_eq!(
            list.cards[2..],
            [Contract {
                content: BAD.to_string(),
                err: validate_contract_content(BAD),
                sims: sims.iter().cloned().collect(),
                ..card("5", "d/c.yaml", Some("d/c.yaml"), ViaDir)
            }]
        );
        assert!(!list.cards[2].err.is_empty());
    }

    #[test]
    fn stopping_keeps_the_text_and_the_server_path() {
        let mut list = set(vec![
            card("1", "a.yaml", Some("a.yaml"), Direct),
            card("2", "b.yaml", Some("b.yaml"), Direct),
        ]);
        list.land_server_text("a.yaml", BAD);
        assert!(list.cards[0].pending.is_some());
        list.stop_following("1");
        // The server copy that did not read goes.
        let stopped = [
            card("1", "a.yaml", Some("a.yaml"), Off),
            card("2", "b.yaml", Some("b.yaml"), Direct),
        ];
        assert_eq!(list.cards, stopped);
        list.stop_following("gone");
        assert_eq!(list.cards, stopped);
    }

    #[test]
    fn following_a_file_with_no_card_adds_one_unless_one_answers_to_its_path() {
        let sims = strs(&["A", "B"]);
        let mut list = set(vec![local("1", "a.yaml")]);
        let mut add = |id: &str, path: &str, state: FollowState| {
            list.add_followed(id.into(), path, GOOD, &sims, state)
        };
        // Outside every followed directory, and inside one.
        assert_eq!(add("2", "b.yaml", Direct), Ok(true));
        assert_eq!(add("3", "d/c.yaml", ViaDir), Ok(true));
        // A card came while the text was fetched: from the file, or of its name.
        assert_eq!(add("4", "b.yaml", Direct), Ok(false));
        assert_eq!(add("5", "a.yaml", Direct), Ok(false));

        assert_eq!(
            list.cards,
            [
                local("1", "a.yaml"),
                Contract {
                    sims: sims.iter().cloned().collect(),
                    ..card("2", "b.yaml", Some("b.yaml"), Direct)
                },
                Contract {
                    sims: sims.iter().cloned().collect(),
                    ..card("3", "d/c.yaml", Some("d/c.yaml"), ViaDir)
                },
            ]
        );
    }

    #[test]
    fn a_directory_adopts_a_card_under_the_servers_name_and_text() {
        let mut list = set(vec![
            // It came from the file, and was renamed.
            card("1", "renamed.yaml", Some("d/a.yaml"), Off),
            // It has the file's name, and came from nowhere.
            local("2", "d/b.yaml"),
            // It has the file's name, and came from another file.
            card("3", "d/c.yaml", Some("other/c.yaml"), Off),
        ]);
        let mut adopt = |id: &str, path: &str, text: &str| {
            list.start_following(id, path, text, ViaDir)
        };
        assert_eq!(adopt("1", "d/a.yaml", GOOD2), Some(Applied::Updated));
        assert_eq!(adopt("2", "d/b.yaml", GOOD), Some(Applied::Unchanged));
        assert_eq!(adopt("3", "d/c.yaml", GOOD), Some(Applied::Unchanged));
        // The card went while the text was fetched.
        assert_eq!(adopt("gone", "d/a.yaml", GOOD), None);
        // Each has the server's name and came from it; its simulations stay.
        assert_eq!(
            list.cards,
            [
                Contract {
                    content: GOOD2.to_string(),
                    ..card("1", "d/a.yaml", Some("d/a.yaml"), ViaDir)
                },
                card("2", "d/b.yaml", Some("d/b.yaml"), ViaDir),
                card("3", "d/c.yaml", Some("d/c.yaml"), ViaDir),
            ]
        );
    }

    #[test]
    fn after_a_directory_is_unfollowed_its_cards_are_released() {
        let mut list = set(vec![
            card("1", "d/a.yaml", Some("d/a.yaml"), ViaDir),
            card("2", "d/e/b.yaml", Some("d/e/b.yaml"), ViaDir),
            card("3", "d/c.yaml", Some("d/c.yaml"), Direct),
        ]);
        // `d` goes; `d/e` is still followed, and covers its own.
        assert_eq!(list.release_uncovered(&strs(&["d/e"])), 1);
        let follows: Vec<FollowState> = list.cards.iter().map(|c| c.follow).collect();
        assert_eq!(follows, [Off, ViaDir, Direct]);
        // The text and the server path stay, for editing.
        assert_eq!(list.cards[0], card("1", "d/a.yaml", Some("d/a.yaml"), Off));
    }

    #[test]
    fn a_card_starts_following_with_the_servers_text_even_one_that_does_not_read() {
        let mut list = set(vec![card("1", "a.yaml", Some("a.yaml"), Off)]);
        // The same text: nothing to show for it, and the card follows.
        let applied = list.start_following("1", "a.yaml", GOOD, Direct);
        assert_eq!(applied, Some(Applied::Unchanged));
        assert_eq!(list.cards, [card("1", "a.yaml", Some("a.yaml"), Direct)]);

        // A local text is no last good server copy, so it is not kept.
        list.stop_following("1");
        let applied = list.start_following("1", "a.yaml", BAD, Direct);
        assert_eq!(applied, Some(Applied::NoGoodVersion));
        assert_eq!(list.cards[0].content, BAD);
        assert!(!list.cards[0].err.is_empty() && list.cards[0].pending.is_none());
        assert_eq!(list.cards[0].follow, Direct);
    }

    #[test]
    fn a_card_that_follows_already_or_does_not_answer_to_the_path_is_left_alone() {
        let mut list = set(vec![
            card("1", "a.yaml", Some("a.yaml"), Direct),
            local("2", "b.yaml"),
            local("3", ""),
        ]);
        let before = list.clone();
        // It follows already.
        assert_eq!(list.start_following("1", "a.yaml", GOOD2, ViaDir), None);
        // The path is another card's, or nobody's.
        assert_eq!(list.start_following("2", "a.yaml", GOOD2, Direct), None);
        assert_eq!(list.start_following("2", "c.yaml", GOOD2, Direct), None);
        // No name answers to no path.
        assert_eq!(list.start_following("3", "", GOOD2, Direct), None);
        assert_eq!(list, before);
    }

    // Loading

    #[test]
    fn a_list_that_breaks_no_rule_loads_as_it_is() {
        let list = vec![
            local("1", "a.yaml"),
            card("2", "b.yaml", Some("c.yaml"), Off),
            card("3", "d/e.yaml", Some("d/e.yaml"), ViaDir),
            card("4", "f.yaml", Some("f.yaml"), Direct),
        ];
        let (loaded, repairs) = ContractSet::load(list.clone(), &mut counting(), LOWERCASE);
        assert_eq!(loaded.cards, list);
        assert_eq!(repairs, []);
        let (loaded, repairs) = ContractSet::load(vec![], &mut counting(), LOWERCASE);
        assert!(loaded.cards.is_empty() && repairs.is_empty());
    }

    #[test]
    fn loading_reads_every_card_again() {
        // What an older build stored: an error for a text that reads, none for
        // one that does not, and a parked server copy that reads now.
        let mut stale = local("1", "a.yaml");
        stale.err = "an old error".to_string();
        let unread = Contract {
            content: BAD.to_string(),
            ..local("2", "b.yaml")
        };
        let mut parked = card("3", "c.yaml", Some("c.yaml"), Direct);
        parked.pending = Some(PendingServerCopy {
            text: GOOD2.to_string(),
            err: "an old error".to_string(),
        });
        let (loaded, repairs) = ContractSet::load(vec![stale, unread, parked], &mut counting(), LOWERCASE);
        assert_eq!(loaded.cards[0], local("1", "a.yaml"));
        assert_eq!(loaded.cards[1].err, validate_contract_content(BAD));
        assert!(!loaded.cards[1].err.is_empty());
        assert_eq!(
            loaded.cards[2],
            Contract {
                content: GOOD2.to_string(),
                ..card("3", "c.yaml", Some("c.yaml"), Direct)
            }
        );
        assert_eq!(repairs, []);
    }

    #[test]
    fn stored_names_are_trimmed_and_that_is_not_reported() {
        let list = vec![
            local("1", " a.yaml "),
            card("2", "b.yaml\n", Some("  b.yaml"), Direct),
            // A server path of spaces is none.
            card("3", "c.yaml", Some("   "), Off),
        ];
        let (loaded, repairs) = ContractSet::load(list, &mut counting(), LOWERCASE);
        assert_eq!(
            loaded.cards,
            [
                local("1", "a.yaml"),
                card("2", "b.yaml", Some("b.yaml"), Direct),
                local("3", "c.yaml"),
            ]
        );
        assert_eq!(repairs, []);

        // A name is compared once it is trimmed.
        let list = vec![local("1", "a.yaml"), local("2", " a.yaml")];
        let (loaded, repairs) = ContractSet::load(list, &mut counting(), LOWERCASE);
        assert_eq!(filenames(&loaded.cards), ["a.yaml", "a-2.yaml"]);
        assert_eq!(repairs.len(), 1);
    }

    #[test]
    fn the_later_card_of_one_name_is_renamed() {
        let list = vec![
            local("1", "b.yaml"),
            local("2", "c.yaml"),
            Contract {
                content: GOOD2.to_string(),
                ..local("3", "b.yaml")
            },
            // The name of the card after it is where this one came from.
            card("4", "d.yaml", Some("e.yaml"), Off),
            local("5", "e.yaml"),
        ];
        let (loaded, repairs) = ContractSet::load(list.clone(), &mut counting(), LOWERCASE);
        // No card is dropped, and the earlier card keeps what both claim.
        assert_eq!(
            loaded.cards,
            [
                list[0].clone(),
                list[1].clone(),
                Contract {
                    content: GOOD2.to_string(),
                    ..local("3", "b-2.yaml")
                },
                list[3].clone(),
                local("5", "e-2.yaml"),
            ]
        );
        let renamed = |from: &str, to: &str| Repair::Renamed {
            from: from.to_string(),
            to: to.to_string(),
            was_following: false,
        };
        assert_eq!(
            repairs,
            [renamed("b.yaml", "b-2.yaml"), renamed("e.yaml", "e-2.yaml")]
        );
        assert_each_name_once(&loaded.cards);

        // Once: the list as put right has nothing to change.
        let (again, repairs) = ContractSet::load(loaded.cards.clone(), &mut counting(), LOWERCASE);
        assert_eq!(again, loaded);
        assert_eq!(repairs, []);
    }

    #[test]
    fn the_later_card_of_one_id_gets_a_new_one() {
        let list = vec![
            local("x", "a.yaml"),
            local("x", "b.yaml"),
            local("n1", "c.yaml"),
            local("x", "d.yaml"),
        ];
        // The first id the source gives is a later card's, and is passed by.
        let (loaded, repairs) = ContractSet::load(list, &mut counting(), LOWERCASE);
        assert_eq!(ids(&loaded.cards), ["x", "n2", "n1", "n3"]);
        assert_eq!(filenames(&loaded.cards), ["a.yaml", "b.yaml", "c.yaml", "d.yaml"]);
        let new_id = |name: &str| Repair::NewId {
            name: name.to_string(),
        };
        assert_eq!(repairs, [new_id("b.yaml"), new_id("d.yaml")]);
        assert_each_name_once(&loaded.cards);
    }

    #[test]
    fn the_later_card_of_one_server_path_is_unlinked() {
        let list = vec![
            card("1", "b.yaml", Some("b.yaml"), Off),
            // It came from the same file, and was renamed.
            card("2", "c.yaml", Some("b.yaml"), Off),
            local("3", "d.yaml"),
            // It follows a file that an earlier card is named for.
            card("4", "e.yaml", Some("d.yaml"), Direct),
        ];
        let (loaded, repairs) = ContractSet::load(list, &mut counting(), LOWERCASE);
        // The name and the text stay; the card stops following.
        assert_eq!(
            loaded.cards,
            [
                card("1", "b.yaml", Some("b.yaml"), Off),
                local("2", "c.yaml"),
                local("3", "d.yaml"),
                local("4", "e.yaml"),
            ]
        );
        let unlinked = |name: &str, path: &str| Repair::Unlinked {
            name: name.to_string(),
            path: path.to_string(),
        };
        assert_eq!(
            repairs,
            [unlinked("c.yaml", "b.yaml"), unlinked("e.yaml", "d.yaml")]
        );
        assert_each_name_once(&loaded.cards);
    }

    #[test]
    fn two_cards_loaded_from_one_server_file_have_one_line() {
        // What loading a file twice from the server browser left.
        let list = vec![
            card("1", "d/b.yaml", Some("d/b.yaml"), Off),
            card("2", "d/b.yaml", Some("d/b.yaml"), Off),
        ];
        let (loaded, repairs) = ContractSet::load(list, &mut counting(), LOWERCASE);
        // Renamed, and no longer linked: the rename is what is said.
        assert_eq!(
            loaded.cards,
            [
                card("1", "d/b.yaml", Some("d/b.yaml"), Off),
                local("2", "d/b-2.yaml"),
            ]
        );
        assert_eq!(
            repairs,
            [Repair::Renamed {
                from: "d/b.yaml".to_string(),
                to: "d/b-2.yaml".to_string(),
                was_following: false,
            }]
        );
    }

    #[test]
    fn a_card_renamed_for_one_name_and_unlinked_for_another_has_two_lines() {
        let list = vec![
            local("1", "b.yaml"),
            card("2", "d.yaml", Some("c.yaml"), Off),
            // Its name is the first card's, and it came from where the second did.
            card("3", "b.yaml", Some("c.yaml"), Off),
        ];
        let (loaded, repairs) = ContractSet::load(list, &mut counting(), LOWERCASE);
        assert_eq!(
            loaded.cards,
            [
                local("1", "b.yaml"),
                card("2", "d.yaml", Some("c.yaml"), Off),
                local("3", "b-2.yaml"),
            ]
        );
        let lines: Vec<String> = repairs.iter().map(|r| r.to_string()).collect();
        assert_eq!(
            lines,
            [
                "\"b.yaml\" is now \"b-2.yaml\": another contract has that name.",
                "\"b-2.yaml\" is no longer linked to \"c.yaml\" on the server: another contract has that name.",
            ]
        );
    }

    #[test]
    fn a_following_card_whose_name_is_taken_is_renamed_and_stops_following() {
        let mut following = card("2", "b.yaml", Some("b.yaml"), Direct);
        following.pending = Some(PendingServerCopy {
            text: BAD.to_string(),
            err: validate_contract_content(BAD),
        });
        let (loaded, repairs) = ContractSet::load(vec![local("1", "b.yaml"), following], &mut counting(), LOWERCASE);
        // It keeps its last text; its name is no longer the server's, so its
        // server path and the server copy that did not read go.
        assert_eq!(loaded.cards, [local("1", "b.yaml"), local("2", "b-2.yaml")]);
        assert_eq!(
            repairs,
            [Repair::Renamed {
                from: "b.yaml".to_string(),
                to: "b-2.yaml".to_string(),
                was_following: true,
            }]
        );

        // One whose server path is free keeps it, and still stops following.
        let list = vec![
            local("1", "b.yaml"),
            card("2", "b.yaml", Some("c.yaml"), ViaDir),
        ];
        let (loaded, repairs) = ContractSet::load(list, &mut counting(), LOWERCASE);
        assert_eq!(loaded.cards[1], card("2", "b-2.yaml", Some("c.yaml"), Off));
        assert!(matches!(repairs[..], [Repair::Renamed { was_following: true, .. }]));
    }

    #[test]
    fn a_number_another_card_answers_to_is_passed_by() {
        // Three cards of one name.
        let three = vec![local("1", "b.yaml"), local("2", "b.yaml"), local("3", "b.yaml")];
        let (loaded, _) = ContractSet::load(three, &mut counting(), LOWERCASE);
        assert_eq!(filenames(&loaded.cards), ["b.yaml", "b-2.yaml", "b-3.yaml"]);

        // `b-2.yaml` is a later card's name, and `b-3.yaml` is where a later
        // card came from: free means no card of the whole list answers.
        let list = vec![
            local("1", "b.yaml"),
            local("2", "b.yaml"),
            local("3", "b-2.yaml"),
            card("4", "x.yaml", Some("b-3.yaml"), Off),
            local("5", "b.yaml"),
        ];
        let (loaded, repairs) = ContractSet::load(list, &mut counting(), LOWERCASE);
        assert_eq!(
            filenames(&loaded.cards),
            ["b.yaml", "b-4.yaml", "b-2.yaml", "x.yaml", "b-5.yaml"]
        );
        assert_eq!(loaded.cards[3].server_path.as_deref(), Some("b-3.yaml"));
        assert_eq!(repairs.len(), 2);
        assert_each_name_once(&loaded.cards);

        // The card's own server path is not taken against it.
        let list = vec![
            local("1", "b.yaml"),
            card("2", "b.yaml", Some("b-2.yaml"), Off),
        ];
        let (loaded, _) = ContractSet::load(list, &mut counting(), LOWERCASE);
        assert_eq!(loaded.cards[1], card("2", "b-2.yaml", Some("b-2.yaml"), Off));
    }

    #[test]
    fn the_number_goes_before_the_extension_or_at_the_end() {
        for (name, renamed) in [
            ("b.yaml", "b-2.yaml"),
            ("b.yml", "b-2.yml"),
            ("dir/b.yaml", "dir/b-2.yaml"),
            ("notes", "notes-2"),
            ("b.yaml.txt", "b.yaml.txt-2"),
        ] {
            let (loaded, repairs) = ContractSet::load(vec![local("1", name), local("2", name)], &mut counting(), LOWERCASE);
            assert_eq!(filenames(&loaded.cards), [name, renamed]);
            assert_eq!(
                repairs,
                [Repair::Renamed {
                    from: name.to_string(),
                    to: renamed.to_string(),
                    was_following: false,
                }]
            );
        }
    }

    #[test]
    fn a_card_renamed_and_given_a_new_id_has_both_lines() {
        // The same card stored twice.
        let list = vec![local("x", "b.yaml"), local("x", "b.yaml")];
        let (loaded, repairs) = ContractSet::load(list, &mut counting(), LOWERCASE);
        assert_eq!(loaded.cards, [local("x", "b.yaml"), local("n1", "b-2.yaml")]);
        // The second names the card as the page now shows it.
        assert_eq!(
            repairs,
            [
                Repair::Renamed {
                    from: "b.yaml".to_string(),
                    to: "b-2.yaml".to_string(),
                    was_following: false,
                },
                Repair::NewId {
                    name: "b-2.yaml".to_string(),
                },
            ]
        );
    }

    #[test]
    fn each_repair_says_its_sentence() {
        let renamed = |was_following: bool| Repair::Renamed {
            from: "b.yaml".to_string(),
            to: "b-2.yaml".to_string(),
            was_following,
        };
        assert_eq!(
            renamed(false).to_string(),
            "\"b.yaml\" is now \"b-2.yaml\": another contract has that name."
        );
        assert_eq!(
            renamed(true).to_string(),
            "\"b.yaml\" is now \"b-2.yaml\": another contract has that name. It no longer follows the server."
        );
        let unlinked = Repair::Unlinked {
            name: "c.yaml".to_string(),
            path: "b.yaml".to_string(),
        };
        assert_eq!(
            unlinked.to_string(),
            "\"c.yaml\" is no longer linked to \"b.yaml\" on the server: another contract has that name."
        );
        let new_id = Repair::NewId {
            name: "x.yaml".to_string(),
        };
        assert_eq!(
            new_id.to_string(),
            "\"x.yaml\" was given a new id: another contract had the same one."
        );
        assert_eq!(
            REPAIRED_HEADING,
            "Stored contracts were changed so that each name and id is used once."
        );
    }
}
