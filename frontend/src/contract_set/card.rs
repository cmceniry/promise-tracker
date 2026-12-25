//! A card: one loaded contract.
//!
//! Its fields are seen by the set's module alone, so nothing else can change
//! one or make one up. Everything else reads a card through its accessors.
//! The error is written in one place, `set_read`, from a text as it was read.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

use crate::models::{FollowState, PendingServerCopy};
use crate::utils::validate_contract_content;

/// A text and what reading it said. It is made only by reading the text, so
/// its error is the text's.
pub(crate) struct ReadText {
    text: String,
    err: String,
}

impl ReadText {
    pub(crate) fn of(text: String) -> Self {
        Self {
            err: validate_contract_content(&text),
            text,
        }
    }

    /// Whether the text reads.
    pub(crate) fn reads(&self) -> bool {
        self.err.is_empty()
    }
}

/// Represents a contract loaded in the frontend
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Contract {
    /// Unique identifier for this contract
    pub(super) id: String,
    /// The filename of the contract
    pub(super) filename: String,
    /// The YAML content of the contract
    pub(super) content: String,
    /// Validation error message (empty if valid)
    #[serde(default)]
    pub(super) err: String,
    /// Set of simulation names this contract is active in
    pub(super) sims: HashSet<String>,
    /// The original server path (for tracking renames/diffs)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) server_path: Option<String>,
    /// Whether this card follows the server copy (read-only while it does)
    #[serde(default)]
    pub(super) follow: FollowState,
    /// The latest server copy, when it is invalid and `content` holds the
    /// last good version instead
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) pending: Option<PendingServerCopy>,
}

/// What anyone may read.
impl Contract {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn filename(&self) -> &str {
        &self.filename
    }

    /// The text the card shows. On a followed card that is the last good
    /// server copy, if there was one.
    pub fn content(&self) -> &str {
        &self.content
    }

    /// Why the text does not read; empty if it does.
    pub fn err(&self) -> &str {
        &self.err
    }

    /// The simulations the card is in.
    pub fn sims(&self) -> &HashSet<String> {
        &self.sims
    }

    /// Where the card came from on the server.
    pub fn server_path(&self) -> Option<&str> {
        self.server_path.as_deref()
    }

    pub fn follow(&self) -> FollowState {
        self.follow
    }

    /// The server copy that does not read, kept beside the text.
    pub fn pending(&self) -> Option<&PendingServerCopy> {
        self.pending.as_ref()
    }

    /// Check if this contract is active in a given simulation
    pub fn is_active_in(&self, sim: &str) -> bool {
        self.sims.contains(sim)
    }
}

/// The set's own.
impl Contract {
    /// A card of this text that came from nowhere and follows nothing.
    pub(super) fn with_text(
        id: String,
        filename: String,
        text: String,
        sims: HashSet<String>,
    ) -> Self {
        // No text is no error, until the text is set.
        let mut card = Self {
            id,
            filename,
            content: String::new(),
            err: String::new(),
            sims,
            server_path: None,
            follow: FollowState::Off,
            pending: None,
        };
        card.set_text(text);
        card
    }

    /// Set the text the card shows, and its error with it.
    pub(super) fn set_text(&mut self, text: String) {
        self.set_read(ReadText::of(text));
    }

    /// Show a text that was read. The one writer of `err`.
    fn set_read(&mut self, read: ReadText) {
        self.err = read.err;
        self.content = read.text;
    }

    /// Toggle whether this contract is active in a simulation
    pub(super) fn toggle_sim(&mut self, sim: &str) {
        if self.sims.contains(sim) {
            self.sims.remove(sim);
        } else {
            self.sims.insert(sim.to_string());
        }
    }
}

/// Following's: what the functions of `follow.rs` that change a card write it
/// through. Nothing else calls these. They become private to the set's module
/// when those functions move into it (step 2 of #57). None takes an error:
/// one that is given a text takes it as it was read ([`ReadText`]).
impl Contract {
    /// A new card following `path`, under its name, showing the server's text.
    pub(crate) fn following(
        id: String,
        path: &str,
        server_text: &str,
        sims: HashSet<String>,
        state: FollowState,
    ) -> Self {
        let mut card = Self::with_text(id, path.to_string(), server_text.to_string(), sims);
        card.server_path = Some(path.to_string());
        card.follow = state;
        card
    }

    /// Show the server's text, whether it reads or not, and drop any copy
    /// kept beside the old one. True if that changed the card.
    pub(crate) fn show_server_text(&mut self, read: ReadText) -> bool {
        let same = self.content == read.text && self.err == read.err;
        let had_pending = self.pending.take().is_some();
        self.set_read(read);
        !same || had_pending
    }

    /// Keep the server's text beside the one shown, with its own error. True
    /// if it was not kept there already.
    pub(crate) fn keep_server_text_aside(&mut self, read: ReadText) -> bool {
        let pending = Some(PendingServerCopy {
            text: read.text,
            err: read.err,
        });
        let changed = self.pending != pending;
        self.pending = pending;
        changed
    }

    /// Follow the server path. The filename is locked while following: it is
    /// the server's.
    pub(crate) fn follow_server_path(&mut self, state: FollowState) {
        if let Some(path) = &self.server_path {
            self.filename = path.clone();
        }
        self.follow = state;
        self.pending = None;
    }

    /// Follow nothing. The text and the server path stay.
    pub(crate) fn follow_nothing(&mut self) {
        self.follow = FollowState::Off;
        self.pending = None;
    }

    /// Read the text again, and take off the server copy kept beside it, for
    /// following to land again.
    pub(crate) fn read_again(&mut self) -> Option<PendingServerCopy> {
        let text = std::mem::take(&mut self.content);
        self.set_text(text);
        self.pending.take()
    }
}

/// A card in any state, for the tests outside the set's module: also one no
/// operation makes, such as a stored card whose error is not that of its text.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct CardParts {
    pub id: String,
    pub filename: String,
    pub content: String,
    pub err: String,
    pub sims: HashSet<String>,
    pub server_path: Option<String>,
    pub follow: FollowState,
    pub pending: Option<PendingServerCopy>,
}

#[cfg(test)]
impl CardParts {
    pub(crate) fn card(self) -> Contract {
        Contract {
            id: self.id,
            filename: self.filename,
            content: self.content,
            err: self.err,
            sims: self.sims,
            server_path: self.server_path,
            follow: self.follow,
            pending: self.pending,
        }
    }
}
