//! The list of loaded contracts (the cards): every write to it.
//!
//! Each function here is one write, over the plain list. The signal that holds
//! the list, storage, dialogs and fetches stay with the callers, and so do ids
//! and random names, which are passed in. Nothing here touches the browser, so
//! each is unit tested on the host with
//! `cargo test -p promise_tracker_frontend`.
//!
//! What following decides about a card is in [`crate::follow`], and is called
//! from here. The rules of the list are not in one place yet: each write
//! applies the ones it always has, and the tests below say which. See
//! `docs/design/contract-set.md`.

use crate::follow::{
    self, apply_server_text, begin_follow, end_follow, followed_card, Applied, ApplyMode,
};
use crate::models::{Contract, FollowState};
use crate::utils::validate_contract_content;

/// A card that came from nowhere and follows nothing, its error not read.
fn new_card(id: String, filename: String, content: String, sims: &[String]) -> Contract {
    Contract {
        id,
        filename,
        content,
        err: String::new(),
        sims: sims.iter().cloned().collect(),
        server_path: None,
        follow: FollowState::Off,
        pending: None,
    }
}

fn card_mut<'a>(list: &'a mut [Contract], id: &str) -> Option<&'a mut Contract> {
    list.iter_mut().find(|c| c.id == id)
}

// ---------------------------------------------------------------------------
// Asked by a user
// ---------------------------------------------------------------------------

/// Add a card with no text, in every simulation.
pub fn add_blank(list: &mut Vec<Contract>, id: String, name: String, sims: &[String]) {
    list.push(new_card(id, name, String::new(), sims));
}

/// Add an uploaded file, in every simulation. The caller checked the name.
pub fn add_upload(
    list: &mut Vec<Contract>,
    id: String,
    name: String,
    text: String,
    sims: &[String],
) {
    let mut card = new_card(id, name, text, sims);
    card.err = validate_contract_content(&card.content);
    list.push(card);
}

/// Add a card made from the graph, in the one simulation it was made in. Its
/// error is not read.
pub fn add_from_graph(
    list: &mut Vec<Contract>,
    id: String,
    name: String,
    text: String,
    sim: String,
) {
    list.push(new_card(id, name, text, &[sim]));
}

/// Add a card loaded from the server, in every simulation. `follow` is what
/// following says it comes in as.
pub fn add_from_server(
    list: &mut Vec<Contract>,
    id: String,
    path: String,
    text: String,
    sims: &[String],
    follow: FollowState,
) {
    let mut card = new_card(id, path.clone(), text, sims);
    card.err = validate_contract_content(&card.content);
    card.server_path = Some(path);
    card.follow = follow;
    list.push(card);
}

/// Save the modal's filename and text.
pub fn save_edit(list: &mut [Contract], id: &str, name: String, text: String) {
    if let Some(card) = card_mut(list, id) {
        card.filename = name;
        card.content = text;
        card.err = validate_contract_content(&card.content);
    }
}

/// After a push from the modal: what was pushed, and where to. The error is
/// not read again.
pub fn record_modal_push(
    list: &mut [Contract],
    id: &str,
    name: String,
    text: String,
    server_path: Option<String>,
) {
    if let Some(card) = card_mut(list, id) {
        card.filename = name;
        card.content = text;
        card.server_path = server_path;
    }
}

/// After a push from the card: where to.
pub fn record_push(list: &mut [Contract], id: &str, path: String) {
    if let Some(card) = card_mut(list, id) {
        card.server_path = Some(path);
    }
}

/// Remove a card.
pub fn delete(list: &mut Vec<Contract>, id: &str) {
    list.retain(|c| c.id != id);
}

/// The card joins or leaves one simulation.
pub fn toggle_simulation(list: &mut [Contract], id: &str, sim: &str) {
    if let Some(card) = card_mut(list, id) {
        card.toggle_sim(sim);
    }
}

/// Take a removed simulation out of every card.
pub fn drop_simulation(list: &mut [Contract], sim: &str) {
    for card in list.iter_mut() {
        card.sims.remove(sim);
    }
}

/// Put the cards in the order of `ids`. A card not named goes after those that
/// are, in the order it had.
pub fn reorder(list: &mut [Contract], ids: &[String]) {
    // Only reorder if the order actually changed
    if !list.iter().map(|c| &c.id).eq(ids.iter()) {
        list.sort_by_key(|c| ids.iter().position(|id| *id == c.id).unwrap_or(usize::MAX));
    }
}

// ---------------------------------------------------------------------------
// Called by following
// ---------------------------------------------------------------------------

/// Add a card following `path`, holding the server's text, in every
/// simulation, unless a card has that server path. True if it was added.
pub fn add_followed(
    list: &mut Vec<Contract>,
    id: String,
    path: &str,
    text: &str,
    sims: &[String],
    state: FollowState,
) -> bool {
    if list.iter().any(|c| c.server_path.as_deref() == Some(path)) {
        return false;
    }
    list.push(followed_card(id, path, text, sims, state));
    true
}

/// The card starts following, with the server's text in hand. Gives what
/// landing it did, or None if no card has the id.
pub fn start_following(
    list: &mut [Contract],
    id: &str,
    text: &str,
    state: FollowState,
) -> Option<Applied> {
    card_mut(list, id).map(|card| begin_follow(card, text, state))
}

/// The card is an ordinary card again.
pub fn stop_following(list: &mut [Contract], id: &str) {
    if let Some(card) = card_mut(list, id) {
        end_follow(card);
    }
}

/// Land a refetched text on every card following `path`. True if any visibly
/// changed.
pub fn land_server_text(list: &mut [Contract], path: &str, text: &str) -> bool {
    let mut landed = false;
    for card in list
        .iter_mut()
        .filter(|c| c.follow != FollowState::Off && c.server_path.as_deref() == Some(path))
    {
        landed |= apply_server_text(card, text, ApplyMode::Follow).landed();
    }
    landed
}

/// Drop the `ViaDir` cards of a path the server no longer has. True if any
/// went.
pub fn remove_vanished(list: &mut Vec<Contract>, path: &str) -> bool {
    follow::remove_vanished(list, path)
}

/// `ViaDir` cards no followed directory contains become ordinary cards.
/// Returns how many were released.
pub fn release_uncovered(list: &mut [Contract], followed_dirs: &[String]) -> usize {
    follow::release_uncovered(list, followed_dirs)
}

/// One test for each write, of what it does and what it leaves undone.
///
/// - **A card's error follows its text.** Read:
///   `an_upload_reads_its_error_and_does_not_check_its_name`,
///   `a_card_from_the_server_reads_its_error_and_does_not_check_its_path`,
///   `a_save_reads_the_error_and_does_not_check_the_name`. Not read:
///   `a_card_from_the_graph_joins_one_simulation_and_its_error_is_not_read`,
///   `a_push_from_the_modal_does_not_read_the_error_again`.
/// - **A filename is unique.** No write checks:
///   `an_upload_reads_its_error_and_does_not_check_its_name`,
///   `a_card_from_the_server_reads_its_error_and_does_not_check_its_path`,
///   `a_save_reads_the_error_and_does_not_check_the_name`,
///   `a_new_file_under_a_followed_directory_gets_a_card_unless_one_has_its_path`,
///   `following_a_file_with_no_card_adds_one_unless_one_has_its_path`,
///   `a_push_from_the_modal_does_not_read_the_error_again`,
///   `a_directory_adopts_a_card_under_the_servers_name_and_text`. A blank
///   card and one from the graph take the name they are given:
///   `a_blank_card_goes_last_in_every_simulation`,
///   `a_card_from_the_graph_joins_one_simulation_and_its_error_is_not_read`.
/// - **The filename has the editor's form.** No write asks; an upload and
///   the modal ask before they call:
///   `a_name_the_editor_would_refuse_is_taken_as_it_is`.
/// - **One card for each server path.** Checked, by server path only:
///   `a_new_file_under_a_followed_directory_gets_a_card_unless_one_has_its_path`,
///   `following_a_file_with_no_card_adds_one_unless_one_has_its_path`. Not
///   checked:
///   `a_card_from_the_server_reads_its_error_and_does_not_check_its_path`,
///   `a_push_from_the_card_sets_only_the_server_path_and_does_not_check_it`,
///   `a_push_from_the_modal_does_not_read_the_error_again`;
///   so a text lands on more than one card:
///   `a_refetched_text_lands_on_every_card_following_the_path`.
/// - **A followed card is not edited.** Neither write the modal calls checks:
///   `a_save_edits_a_followed_card_too`,
///   `a_push_from_the_modal_edits_a_followed_card_too`. Nor does a push from
///   the card, or following a card that follows already:
///   `a_push_from_the_card_moves_a_followed_card_to_another_file`,
///   `a_card_that_follows_already_is_started_again`.
/// - **A new card joins every simulation.**
///   `a_blank_card_goes_last_in_every_simulation`,
///   `an_upload_reads_its_error_and_does_not_check_its_name`,
///   `a_card_from_the_server_reads_its_error_and_does_not_check_its_path`,
///   `a_new_file_under_a_followed_directory_gets_a_card_unless_one_has_its_path`,
///   `following_a_file_with_no_card_adds_one_unless_one_has_its_path`. One
///   only: `a_card_from_the_graph_joins_one_simulation_and_its_error_is_not_read`.
///   Any name is taken:
///   `toggling_joins_or_leaves_a_simulation_even_one_there_is_not`.
/// - **A new card goes last**: each test of a write that adds one. The drag
///   order: `the_drag_order_puts_a_card_it_does_not_name_last`,
///   `an_order_the_cards_are_in_already_changes_nothing`.
#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "kind: Agent\nname: a\n";
    const GOOD2: &str = "kind: Agent\nname: b\n";
    const BAD: &str = "kind: Nonsense\nname: a\n";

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
        card(id, name, None, FollowState::Off)
    }

    fn ids(list: &[Contract]) -> Vec<&str> {
        list.iter().map(|c| c.id.as_str()).collect()
    }

    fn names(list: &[Contract]) -> Vec<&str> {
        list.iter().map(|c| c.filename.as_str()).collect()
    }

    // app.rs

    #[test]
    fn a_removed_simulation_leaves_every_card() {
        let mut both = local("1", "a.yaml");
        both.sims.insert("B".to_string());
        let mut only = local("2", "b.yaml");
        only.sims = ["B".to_string()].into();
        let mut list = vec![both, only, local("3", "c.yaml")];
        drop_simulation(&mut list, "B");
        assert_eq!(list[0].sims, ["A".to_string()].into());
        // A card may be left in none.
        assert!(list[1].sims.is_empty());
        assert_eq!(list[2], local("3", "c.yaml"));
    }

    #[test]
    fn a_card_from_the_graph_joins_one_simulation_and_its_error_is_not_read() {
        let mut list = vec![local("1", "a.yaml")];
        // The name is the caller's to pick: one that is taken is used.
        add_from_graph(&mut list, "2".into(), "a.yaml".into(), BAD.into(), "B".into());
        assert_eq!(list[0], local("1", "a.yaml"));
        assert_eq!(
            list[1..],
            [Contract {
                content: BAD.to_string(),
                // The text does not read, and nothing says so.
                err: String::new(),
                sims: ["B".to_string()].into(),
                ..local("2", "a.yaml")
            }]
        );
    }

    // contract_carder.rs

    #[test]
    fn the_drag_order_puts_a_card_it_does_not_name_last() {
        let mut list = vec![
            local("1", "a.yaml"),
            local("2", "b.yaml"),
            local("3", "c.yaml"),
            local("4", "d.yaml"),
        ];
        // An id no card has is passed by.
        reorder(&mut list, &strs(&["4", "gone", "2"]));
        // Those not named keep the order they had.
        assert_eq!(ids(&list), ["4", "2", "1", "3"]);
        assert_eq!(names(&list), ["d.yaml", "b.yaml", "a.yaml", "c.yaml"]);
    }

    #[test]
    fn an_order_the_cards_are_in_already_changes_nothing() {
        let mut list = vec![local("2", "b.yaml"), local("1", "a.yaml")];
        let before = list.clone();
        reorder(&mut list, &strs(&["2", "1"]));
        assert_eq!(list, before);
    }

    #[test]
    fn a_blank_card_goes_last_in_every_simulation() {
        let mut list = vec![local("1", "a.yaml")];
        // The name is the caller's to pick: one that is taken is used.
        add_blank(&mut list, "2".into(), "a.yaml".into(), &strs(&["A", "B"]));
        assert_eq!(list[0], local("1", "a.yaml"));
        assert_eq!(
            list[1..],
            [Contract {
                content: String::new(),
                sims: ["A".to_string(), "B".to_string()].into(),
                ..local("2", "a.yaml")
            }]
        );
    }

    #[test]
    fn an_upload_reads_its_error_and_does_not_check_its_name() {
        let sims = strs(&["A", "B"]);
        let mut list = vec![local("1", "a.yaml")];
        add_upload(&mut list, "2".into(), "a.yaml".into(), GOOD.into(), &sims);
        add_upload(&mut list, "3".into(), "b.yaml".into(), BAD.into(), &sims);
        // Two cards of one name.
        assert_eq!(names(&list), ["a.yaml", "a.yaml", "b.yaml"]);
        assert_eq!(ids(&list), ["1", "2", "3"]);
        assert_eq!(
            list[1],
            Contract {
                sims: sims.iter().cloned().collect(),
                ..local("2", "a.yaml")
            }
        );
        assert_eq!(list[2].content, BAD);
        assert!(!list[2].err.is_empty());
        assert_eq!(list[2].err, validate_contract_content(BAD));
    }

    #[test]
    fn a_card_from_the_server_reads_its_error_and_does_not_check_its_path() {
        let sims = strs(&["A", "B"]);
        let mut list = vec![card("1", "d/a.yaml", Some("d/a.yaml"), FollowState::Off)];
        let path = || "d/a.yaml".to_string();
        add_from_server(&mut list, "2".into(), path(), GOOD.into(), &sims, FollowState::Off);
        add_from_server(&mut list, "3".into(), path(), BAD.into(), &sims, FollowState::ViaDir);
        // Three cards of one name, from one server file.
        assert_eq!(ids(&list), ["1", "2", "3"]);
        assert_eq!(
            list[1],
            Contract {
                sims: sims.iter().cloned().collect(),
                ..card("2", "d/a.yaml", Some("d/a.yaml"), FollowState::Off)
            }
        );
        assert_eq!(
            list[2],
            Contract {
                content: BAD.to_string(),
                err: validate_contract_content(BAD),
                sims: sims.iter().cloned().collect(),
                ..card("3", "d/a.yaml", Some("d/a.yaml"), FollowState::ViaDir)
            }
        );
        assert!(!list[2].err.is_empty());
    }

    #[test]
    fn deleting_removes_only_that_card() {
        let mut list = vec![
            local("1", "a.yaml"),
            // Following does not keep a card.
            card("2", "b.yaml", Some("b.yaml"), FollowState::Direct),
            local("3", "a.yaml"),
        ];
        delete(&mut list, "2");
        assert_eq!(ids(&list), ["1", "3"]);
        delete(&mut list, "gone");
        assert_eq!(ids(&list), ["1", "3"]);
    }

    #[test]
    fn toggling_joins_or_leaves_a_simulation_even_one_there_is_not() {
        let mut list = vec![local("1", "a.yaml"), local("2", "b.yaml")];
        toggle_simulation(&mut list, "1", "A");
        assert!(list[0].sims.is_empty());
        // Nothing asks whether there is a simulation of that name.
        toggle_simulation(&mut list, "1", "no such simulation");
        assert_eq!(list[0].sims, ["no such simulation".to_string()].into());
        assert_eq!(list[1], local("2", "b.yaml"));
        // No card of that id: nothing happens.
        let before = list.clone();
        toggle_simulation(&mut list, "gone", "A");
        assert_eq!(list, before);
    }

    #[test]
    fn a_save_reads_the_error_and_does_not_check_the_name() {
        let mut list = vec![
            local("1", "a.yaml"),
            card("2", "b.yaml", Some("b.yaml"), FollowState::Off),
        ];
        save_edit(&mut list, "2", "a.yaml".into(), BAD.into());
        // Two cards of one name; where the card came from stays.
        assert_eq!(list[0], local("1", "a.yaml"));
        assert_eq!(
            list[1],
            Contract {
                content: BAD.to_string(),
                err: validate_contract_content(BAD),
                ..card("2", "a.yaml", Some("b.yaml"), FollowState::Off)
            }
        );
        assert!(!list[1].err.is_empty());

        save_edit(&mut list, "2", "a.yaml".into(), GOOD2.into());
        assert_eq!(list[1].content, GOOD2);
        assert_eq!(list[1].err, "");

        let before = list.clone();
        save_edit(&mut list, "gone", "c.yaml".into(), GOOD.into());
        assert_eq!(list, before);
    }

    #[test]
    fn a_save_edits_a_followed_card_too() {
        let mut list = vec![card("1", "a.yaml", Some("a.yaml"), FollowState::Direct)];
        save_edit(&mut list, "1", "b.yaml".into(), GOOD2.into());
        // Still following, under another name and with another text.
        assert_eq!(
            list,
            [Contract {
                content: GOOD2.to_string(),
                ..card("1", "b.yaml", Some("a.yaml"), FollowState::Direct)
            }]
        );
    }

    #[test]
    fn a_push_from_the_modal_does_not_read_the_error_again() {
        let mut list = vec![
            card("1", "a.yaml", Some("a.yaml"), FollowState::Off),
            local("2", "b.yaml"),
        ];
        let path = || Some("a.yaml".to_string());
        record_modal_push(&mut list, "2", "a.yaml".into(), BAD.into(), path());
        assert_eq!(list[0], card("1", "a.yaml", Some("a.yaml"), FollowState::Off));
        // The text does not read, and the card still says it does. Nor is the
        // name checked, or the server path: two cards of one of each.
        assert_eq!(
            list[1],
            Contract {
                content: BAD.to_string(),
                err: String::new(),
                ..card("2", "a.yaml", Some("a.yaml"), FollowState::Off)
            }
        );

        // And the other way about: an error outlives the text it was about.
        list[1].err = "an old error".to_string();
        record_modal_push(&mut list, "2", "a.yaml".into(), GOOD.into(), path());
        assert_eq!(list[1].content, GOOD);
        assert_eq!(list[1].err, "an old error");

        let before = list.clone();
        record_modal_push(&mut list, "gone", "c.yaml".into(), GOOD2.into(), None);
        assert_eq!(list, before);
    }

    #[test]
    fn a_push_from_the_modal_edits_a_followed_card_too() {
        let mut list = vec![card("1", "a.yaml", Some("a.yaml"), FollowState::Direct)];
        let path = Some("b.yaml".to_string());
        record_modal_push(&mut list, "1", "b.yaml".into(), GOOD2.into(), path);
        // It now follows another file.
        assert_eq!(
            list,
            [Contract {
                content: GOOD2.to_string(),
                ..card("1", "b.yaml", Some("b.yaml"), FollowState::Direct)
            }]
        );
    }

    #[test]
    fn a_push_from_the_card_sets_only_the_server_path_and_does_not_check_it() {
        let mut list = vec![
            card("1", "a.yaml", Some("a.yaml"), FollowState::Off),
            local("2", "b.yaml"),
        ];
        record_push(&mut list, "2", "a.yaml".into());
        // Two cards of one server path.
        assert_eq!(
            list,
            [
                card("1", "a.yaml", Some("a.yaml"), FollowState::Off),
                card("2", "b.yaml", Some("a.yaml"), FollowState::Off),
            ]
        );
        let before = list.clone();
        record_push(&mut list, "gone", "c.yaml".into());
        assert_eq!(list, before);
    }

    #[test]
    fn a_push_from_the_card_moves_a_followed_card_to_another_file() {
        let mut list = vec![card("1", "a.yaml", Some("a.yaml"), FollowState::Direct)];
        record_push(&mut list, "1", "b.yaml".into());
        // Still following, and still named for the file it followed.
        assert_eq!(list, [card("1", "a.yaml", Some("b.yaml"), FollowState::Direct)]);
    }

    #[test]
    fn a_name_the_editor_would_refuse_is_taken_as_it_is() {
        use crate::utils::validate_filename;
        let sims = strs(&["A"]);
        let name = "Controller-Manager.yml";
        assert!(validate_filename(name).is_some());

        let mut list = vec![local("1", "a.yaml")];
        add_upload(&mut list, "2".into(), name.into(), GOOD.into(), &sims);
        add_from_server(&mut list, "3".into(), name.into(), GOOD.into(), &sims, FollowState::Off);
        save_edit(&mut list, "1", " untrimmed name ".into(), GOOD.into());
        // As written, spaces and all.
        assert_eq!(names(&list), [" untrimmed name ", name, name]);
        assert_eq!(list[2].server_path.as_deref(), Some(name));
    }

    // follow_sync.rs

    #[test]
    fn at_start_a_card_no_followed_directory_covers_is_released() {
        let mut list = vec![
            card("1", "d/a.yaml", Some("d/a.yaml"), FollowState::ViaDir),
            card("2", "e/b.yaml", Some("e/b.yaml"), FollowState::ViaDir),
            card("3", "c.yaml", Some("c.yaml"), FollowState::Direct),
        ];
        // As stored: `d` is followed, `e` is not.
        assert_eq!(release_uncovered(&mut list, &strs(&["d"])), 1);
        assert_eq!(
            list,
            [
                card("1", "d/a.yaml", Some("d/a.yaml"), FollowState::ViaDir),
                card("2", "e/b.yaml", Some("e/b.yaml"), FollowState::Off),
                card("3", "c.yaml", Some("c.yaml"), FollowState::Direct),
            ]
        );
        assert_eq!(release_uncovered(&mut list, &strs(&["d"])), 0);
    }

    #[test]
    fn a_refetched_text_lands_on_every_card_following_the_path() {
        let mut list = vec![
            card("1", "a.yaml", Some("a.yaml"), FollowState::Direct),
            card("2", "a.yaml", Some("a.yaml"), FollowState::ViaDir),
            card("3", "a.yaml", Some("a.yaml"), FollowState::Off),
            card("4", "b.yaml", Some("b.yaml"), FollowState::Direct),
        ];
        assert!(land_server_text(&mut list, "a.yaml", GOOD2));
        let texts: Vec<&str> = list.iter().map(|c| c.content.as_str()).collect();
        assert_eq!(texts, [GOOD2, GOOD2, GOOD, GOOD]);
        // The same text again changes no card.
        assert!(!land_server_text(&mut list, "a.yaml", GOOD2));

        // One that does not read is kept beside the last good text.
        assert!(land_server_text(&mut list, "a.yaml", BAD));
        for c in &list[..2] {
            assert_eq!((c.content.as_str(), c.err.as_str()), (GOOD2, ""));
            assert_eq!(c.pending.as_ref().unwrap().text, BAD);
        }
        assert!(list[2].pending.is_none() && list[3].pending.is_none());
    }

    #[test]
    fn a_file_gone_from_the_server_takes_only_its_directorys_cards() {
        let mut list = vec![
            card("1", "d/a.yaml", Some("d/a.yaml"), FollowState::ViaDir),
            card("2", "d/a.yaml", Some("d/a.yaml"), FollowState::Direct),
            card("3", "d/a.yaml", Some("d/a.yaml"), FollowState::Off),
            card("4", "d/b.yaml", Some("d/b.yaml"), FollowState::ViaDir),
        ];
        assert!(remove_vanished(&mut list, "d/a.yaml"));
        assert_eq!(ids(&list), ["2", "3", "4"]);
        assert!(!remove_vanished(&mut list, "d/a.yaml"));
    }

    #[test]
    fn a_new_file_under_a_followed_directory_gets_a_card_unless_one_has_its_path() {
        let sims = strs(&["A", "B"]);
        // The first card has the name of a new file, and came from nowhere.
        let mut list = vec![
            local("1", "d/a.yaml"),
            card("2", "renamed.yaml", Some("d/b.yaml"), FollowState::Off),
        ];
        let mut add = |id: &str, path: &str, text: &str| {
            add_followed(&mut list, id.into(), path, text, &sims, FollowState::ViaDir)
        };
        assert!(add("3", "d/a.yaml", GOOD2));
        // A card that came from the path is left as it is, whatever its name.
        assert!(!add("4", "d/b.yaml", GOOD2));
        // The check is made at each write: the second of one path adds none.
        assert!(add("5", "d/c.yaml", BAD));
        assert!(!add("6", "d/c.yaml", GOOD));

        assert_eq!(ids(&list), ["1", "2", "3", "5"]);
        // Only the server path is asked: two cards of one name.
        assert_eq!(names(&list), ["d/a.yaml", "renamed.yaml", "d/a.yaml", "d/c.yaml"]);
        assert_eq!(list[1].content, GOOD);
        assert_eq!(
            list[2],
            Contract {
                content: GOOD2.to_string(),
                sims: sims.iter().cloned().collect(),
                ..card("3", "d/a.yaml", Some("d/a.yaml"), FollowState::ViaDir)
            }
        );
        assert_eq!(list[3].content, BAD);
        assert!(!list[3].err.is_empty());
    }

    #[test]
    fn stopping_keeps_the_text_and_the_server_path() {
        let mut list = vec![
            card("1", "a.yaml", Some("a.yaml"), FollowState::Direct),
            card("2", "b.yaml", Some("b.yaml"), FollowState::Direct),
        ];
        land_server_text(&mut list, "a.yaml", BAD);
        assert!(list[0].pending.is_some());
        stop_following(&mut list, "1");
        // The server copy that did not read goes.
        let stopped = [
            card("1", "a.yaml", Some("a.yaml"), FollowState::Off),
            card("2", "b.yaml", Some("b.yaml"), FollowState::Direct),
        ];
        assert_eq!(list, stopped);
        stop_following(&mut list, "gone");
        assert_eq!(list, stopped);
    }

    #[test]
    fn following_a_file_with_no_card_adds_one_unless_one_has_its_path() {
        let sims = strs(&["A", "B"]);
        let mut list = vec![local("1", "a.yaml")];
        let mut add = |id: &str, path: &str, state: FollowState| {
            add_followed(&mut list, id.into(), path, GOOD, &sims, state)
        };
        // Outside every followed directory, and inside one.
        assert!(add("2", "a.yaml", FollowState::Direct));
        assert!(add("3", "d/b.yaml", FollowState::ViaDir));
        // A card came while the text was fetched.
        assert!(!add("4", "a.yaml", FollowState::Direct));

        // Only the server path is asked: two cards of one name.
        assert_eq!(
            list,
            [
                local("1", "a.yaml"),
                Contract {
                    sims: sims.iter().cloned().collect(),
                    ..card("2", "a.yaml", Some("a.yaml"), FollowState::Direct)
                },
                Contract {
                    sims: sims.iter().cloned().collect(),
                    ..card("3", "d/b.yaml", Some("d/b.yaml"), FollowState::ViaDir)
                },
            ]
        );
    }

    #[test]
    fn a_directory_adopts_a_card_under_the_servers_name_and_text() {
        // The card was renamed, and another card has the server's name.
        let mut list = vec![
            card("1", "renamed.yaml", Some("d/a.yaml"), FollowState::Off),
            local("2", "d/a.yaml"),
        ];
        let applied = start_following(&mut list, "1", GOOD2, FollowState::ViaDir);
        assert_eq!(applied, Some(Applied::Updated));
        // Its simulations stay; two cards of one name.
        assert_eq!(
            list,
            [
                Contract {
                    content: GOOD2.to_string(),
                    ..card("1", "d/a.yaml", Some("d/a.yaml"), FollowState::ViaDir)
                },
                local("2", "d/a.yaml"),
            ]
        );
        // The card went while the text was fetched.
        assert_eq!(start_following(&mut list, "gone", GOOD, FollowState::ViaDir), None);
    }

    #[test]
    fn after_a_directory_is_unfollowed_its_cards_are_released() {
        let mut list = vec![
            card("1", "d/a.yaml", Some("d/a.yaml"), FollowState::ViaDir),
            card("2", "d/e/b.yaml", Some("d/e/b.yaml"), FollowState::ViaDir),
            card("3", "d/c.yaml", Some("d/c.yaml"), FollowState::Direct),
        ];
        // `d` goes; `d/e` is still followed, and covers its own.
        assert_eq!(release_uncovered(&mut list, &strs(&["d/e"])), 1);
        let follows: Vec<FollowState> = list.iter().map(|c| c.follow).collect();
        assert_eq!(follows, [FollowState::Off, FollowState::ViaDir, FollowState::Direct]);
        // The text and the server path stay, for editing.
        assert_eq!(list[0], card("1", "d/a.yaml", Some("d/a.yaml"), FollowState::Off));
    }

    #[test]
    fn a_card_starts_following_with_the_servers_text_even_one_that_does_not_read() {
        let mut list = vec![card("1", "a.yaml", Some("a.yaml"), FollowState::Off)];
        // The same text: nothing to show for it, and the card follows.
        let applied = start_following(&mut list, "1", GOOD, FollowState::Direct);
        assert_eq!(applied, Some(Applied::Unchanged));
        assert_eq!(list, [card("1", "a.yaml", Some("a.yaml"), FollowState::Direct)]);

        // A local text is no last good server copy, so it is not kept.
        stop_following(&mut list, "1");
        let applied = start_following(&mut list, "1", BAD, FollowState::Direct);
        assert_eq!(applied, Some(Applied::NoGoodVersion));
        assert_eq!(list[0].content, BAD);
        assert!(!list[0].err.is_empty() && list[0].pending.is_none());
        assert_eq!(list[0].follow, FollowState::Direct);
    }

    #[test]
    fn a_card_that_follows_already_is_started_again() {
        // The callers look first; the write does not.
        let mut list = vec![card("1", "a.yaml", Some("a.yaml"), FollowState::Direct)];
        let applied = start_following(&mut list, "1", GOOD2, FollowState::ViaDir);
        assert_eq!(applied, Some(Applied::Updated));
        assert_eq!(
            list,
            [Contract {
                content: GOOD2.to_string(),
                ..card("1", "a.yaml", Some("a.yaml"), FollowState::ViaDir)
            }]
        );
    }
}
