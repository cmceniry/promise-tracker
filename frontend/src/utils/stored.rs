//! The lists the editor keeps in the browser's localStorage, each a JSON list
//! under a key of its own.
//!
//! A stored list that does not read in full is *held*: what was read is
//! shown, and nothing is written over the stored text until the user says so
//! (the strip, `components/held_strip.rs`).
//!
//! The last name mode the server said is kept here too, under a key of its
//! own, as the mode's name. It is no list and is never held: a text that
//! names no mode is as good as none.
//!
//! Only `load`, `save`, `load_name_mode` and `save_name_mode` touch the
//! browser.

use gloo_storage::{LocalStorage, Storage};
use leptos::prelude::*;
use promise_tracker::contract_path::NameMode;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

/// One of the stored lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoredList {
    pub key: &'static str,
    /// What the strip calls its entries, in the plural.
    pub entries: &'static str,
}

/// A stored list that did not read in full.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub list: StoredList,
    /// How many entries did not read, of how many; none when the text is not
    /// a JSON list at all.
    pub unread: Option<(usize, usize)>,
    /// The stored text, as it was found.
    pub text: String,
}

/// The held lists. `App` provides it as context; emptying it releases them,
/// and the effects that save the lists then run again.
pub type HeldLists = RwSignal<Vec<Held>>;

/// Reads the text stored for a list. Nothing stored gives `default`, and is
/// the only case that does so without holding the list. A JSON list gives
/// every entry that reads, and is held if one does not. One none of whose
/// entries read, or any other text, gives `default`, held.
fn read<T: DeserializeOwned>(
    list: StoredList,
    stored: Option<String>,
    default: Vec<T>,
) -> (Vec<T>, Option<Held>) {
    let Some(text) = stored else {
        return (default, None);
    };
    let Ok(entries) = serde_json::from_str::<Vec<Value>>(&text) else {
        let unread = None;
        return (default, Some(Held { list, unread, text }));
    };
    let of = entries.len();
    let good: Vec<T> = entries
        .into_iter()
        .filter_map(|entry| serde_json::from_value(entry).ok())
        .collect();
    let bad = of - good.len();
    let held = (bad > 0).then(|| Held {
        list,
        unread: Some((bad, of)),
        text,
    });
    let entries = if good.is_empty() && bad > 0 {
        default
    } else {
        good
    };
    (entries, held)
}

/// The text to store for a list, or nothing while the list is held.
fn to_write<T: Serialize>(
    held: &[Held],
    list: StoredList,
    entries: &[T],
) -> Option<serde_json::Result<String>> {
    if held.iter().any(|h| h.list == list) {
        return None;
    }
    Some(serde_json::to_string(entries))
}

/// What the user is asked before the held lists are discarded.
pub fn discard_question(held: &[Held]) -> String {
    format!(
        "{} Discard the stored copy? It is replaced for good by what did read \
         and what has been changed since. Download it first to keep it.",
        unread_sentence(held)
    )
}

/// Loads a list from localStorage, and holds it if it does not read in full.
pub fn load<T: DeserializeOwned>(held: HeldLists, list: StoredList, default: Vec<T>) -> Vec<T> {
    let stored = LocalStorage::raw()
        .get_item(list.key)
        .expect("get_item does not throw");
    let (entries, unread) = read(list, stored, default);
    if let Some(unread) = unread {
        held.update(|h| h.push(unread));
    }
    entries
}

/// Saves a list to localStorage unless it is held. Called in an effect, it
/// makes the effect run again when the list is released.
pub fn save<T: Serialize>(held: HeldLists, list: StoredList, entries: &[T]) {
    let failed = match held.with(|h| to_write(h, list, entries)) {
        None => return,
        Some(Err(e)) => e.to_string(),
        Some(Ok(text)) => match LocalStorage::raw().set_item(list.key, &text) {
            Ok(()) => return,
            Err(e) => format!("{:?}", e),
        },
    };
    web_sys::console::error_1(&format!("Failed to save {}: {}", list.key, failed).into());
}

/// The key the last name mode heard is kept under.
const NAME_MODE_KEY: &str = "name_mode";

/// The name mode the editor is in from what is stored: the last one the
/// server said, kept as the mode's name. With nothing stored, or anything
/// that names no mode, none was heard, and the editor is in lowercase mode
/// until one is (`docs/design/contract-set.md`, "The name mode").
fn name_mode_from(stored: Option<&str>) -> NameMode {
    stored
        .and_then(NameMode::parse)
        .unwrap_or(NameMode::Lowercase)
}

/// The last name mode the server said, or lowercase if none was heard.
pub fn load_name_mode() -> NameMode {
    let stored = LocalStorage::raw()
        .get_item(NAME_MODE_KEY)
        .expect("get_item does not throw");
    name_mode_from(stored.as_deref())
}

/// Keeps the name mode the server just said.
pub fn save_name_mode(mode: NameMode) {
    if let Err(e) = LocalStorage::raw().set_item(NAME_MODE_KEY, mode.as_str()) {
        web_sys::console::error_1(&format!("Failed to save {}: {:?}", NAME_MODE_KEY, e).into());
    }
}

/// Which lists did not read: `2 of 5 contracts could not be read.`
pub fn unread_sentence(held: &[Held]) -> String {
    let parts: Vec<String> = held
        .iter()
        .map(|h| match h.unread {
            Some((bad, of)) => format!("{} of {} {}", bad, of, h.list.entries),
            None => format!("the list of {}", h.list.entries),
        })
        .collect();
    let joined = match parts.split_last() {
        None => return String::new(),
        Some((only, [])) => only.clone(),
        Some((last, rest)) => format!("{} and {}", rest.join(", "), last),
    };
    // Only "the" can come first in lower case.
    let joined = match joined.strip_prefix("the ") {
        Some(rest) => format!("The {}", rest),
        None => joined,
    };
    format!("{} could not be read.", joined)
}

/// What being held means for the lists.
pub fn held_sentence(held: &[Held]) -> &'static str {
    if held.len() == 1 {
        "The stored copy is kept as it was. Changes to this list are not saved \
         until you discard what could not be read."
    } else {
        "The stored copies are kept as they were. Changes to these lists are not \
         saved until you discard what could not be read."
    }
}

/// The downloaded file: a JSON object of each held key and its stored text.
/// The text is a JSON string, since it need not be JSON itself.
pub fn held_file(held: &[Held]) -> String {
    let by_key: serde_json::Map<String, Value> = held
        .iter()
        .map(|h| (h.list.key.to_string(), Value::from(h.text.as_str())))
        .collect();
    format!("{:#}\n", Value::Object(by_key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract_set::Contract;

    const CARDS: StoredList = StoredList {
        key: "contracts",
        entries: "contracts",
    };
    const SIMS: StoredList = StoredList {
        key: "simulations",
        entries: "simulations",
    };

    fn sims(stored: Option<&str>) -> (Vec<String>, Option<Held>) {
        let default = vec!["A".to_string(), "B".to_string()];
        read(SIMS, stored.map(str::to_string), default)
    }

    fn held(list: StoredList, unread: Option<(usize, usize)>, text: &str) -> Held {
        Held {
            list,
            unread,
            text: text.to_string(),
        }
    }

    #[test]
    fn a_card_missing_a_field_does_not_lose_the_others() {
        // The second has no `sims`.
        let text = r#"[{"id":"1","filename":"a.yaml","content":"a","sims":["A"]},
            {"id":"2","filename":"b.yaml","content":"b"},
            {"id":"3","filename":"c.yaml","content":"c","sims":[]}]"#;
        let (cards, unread) = read::<Contract>(CARDS, Some(text.to_string()), vec![]);
        let ids: Vec<&str> = cards.iter().map(|c| c.id()).collect();
        assert_eq!(ids, ["1", "3"]);
        let unread = unread.expect("the list is held");
        assert_eq!(unread, held(CARDS, Some((1, 3)), text));

        // Nothing is written while it is held; other lists are.
        let lists = [unread];
        assert!(to_write(&lists, CARDS, &cards).is_none());
        assert!(to_write(&lists, SIMS, &["A"]).is_some());
        // Released, it is the list on screen.
        let written = to_write(&[], CARDS, &cards).unwrap().unwrap();
        assert_eq!(
            read::<Contract>(CARDS, Some(written), vec![]),
            (cards, None)
        );
    }

    #[test]
    fn only_nothing_stored_gives_the_default_unheld() {
        let default = vec!["A".to_string(), "B".to_string()];
        assert_eq!(sims(None), (default.clone(), None));
        assert_eq!(sims(Some("[]")), (vec![], None));
        for text in ["", "[\"A\"", "null", "{\"A\":1}", "\"A\""] {
            assert_eq!(
                sims(Some(text)),
                (default.clone(), Some(held(SIMS, None, text))),
                "{}",
                text
            );
            assert_eq!(
                read::<Contract>(CARDS, Some(text.to_string()), vec![]),
                (vec![], Some(held(CARDS, None, text))),
                "{}",
                text
            );
        }
        assert_eq!(read::<Contract>(CARDS, None, vec![]), (vec![], None));
        assert_eq!(
            read::<Contract>(CARDS, Some("[]".to_string()), vec![]),
            (vec![], None)
        );
    }

    #[test]
    fn a_list_with_no_entry_that_reads_gives_the_default_held() {
        let default = vec!["A".to_string(), "B".to_string()];
        assert_eq!(
            sims(Some("[1,2]")),
            (default, Some(held(SIMS, Some((2, 2)), "[1,2]")))
        );
    }

    #[test]
    fn a_list_that_reads_in_full_is_written_as_it_was() {
        let text = r#"["A","B","é \"q\""]"#;
        let (list, unread) = sims(Some(text));
        assert_eq!(unread, None);
        assert_eq!(to_write(&[], SIMS, &list).unwrap().unwrap(), text);

        let text = r#"[{"id":"1","filename":"a.yaml","content":"kind: Agent\nname: a\n","err":"","sims":["A"],"follow":"Off"}]"#;
        let (cards, unread) = read::<Contract>(CARDS, Some(text.to_string()), vec![]);
        assert_eq!(unread, None);
        assert_eq!(to_write(&[], CARDS, &cards).unwrap().unwrap(), text);
    }

    #[test]
    fn the_strip_says_which_lists_did_not_read() {
        let cards = held(CARDS, Some((2, 5)), "");
        let sims = held(SIMS, None, "");
        let dirs = StoredList {
            key: "followed_dirs",
            entries: "followed directories",
        };
        let dirs = held(dirs, Some((1, 2)), "");
        for (lists, sentence) in [
            (vec![], ""),
            (vec![cards.clone()], "2 of 5 contracts could not be read."),
            (
                vec![sims.clone()],
                "The list of simulations could not be read.",
            ),
            (
                vec![sims.clone(), cards.clone()],
                "The list of simulations and 2 of 5 contracts could not be read.",
            ),
            (
                vec![cards.clone(), sims.clone(), dirs],
                "2 of 5 contracts, the list of simulations and 1 of 2 followed \
                 directories could not be read.",
            ),
        ] {
            assert_eq!(unread_sentence(&lists), sentence);
        }
        assert!(discard_question(&[cards.clone()]).starts_with("2 of 5 contracts could not"));
        assert!(held_sentence(&[cards.clone()]).contains("this list are not saved"));
        assert!(held_sentence(&[cards, sims]).contains("these lists are not saved"));
    }

    #[test]
    fn the_stored_mode_is_read_back_and_anything_else_is_none_heard() {
        // What `save_name_mode` writes is the mode's name.
        for mode in [NameMode::Lowercase, NameMode::AsWritten] {
            assert_eq!(name_mode_from(Some(mode.as_str())), mode);
        }
        assert_eq!(name_mode_from(Some("as-written")), NameMode::AsWritten);
        // None heard is lowercase.
        assert_eq!(name_mode_from(None), NameMode::Lowercase);
        for text in ["", "as written", "AS-WRITTEN", "\"as-written\"", "[]", "null"] {
            assert_eq!(name_mode_from(Some(text)), NameMode::Lowercase, "{text:?}");
        }
    }

    #[test]
    fn the_file_has_each_held_text_as_it_was() {
        let cards = "[{\"id\": \"1\"},\n 2]";
        let file = held_file(&[
            held(CARDS, Some((2, 2)), cards),
            held(SIMS, None, "not \"JSON\""),
        ]);
        let read: Value = serde_json::from_str(&file).unwrap();
        assert_eq!(
            read,
            serde_json::json!({"contracts": cards, "simulations": "not \"JSON\""})
        );
    }
}
