//! What the page draws, checked in a real browser: the built server serves
//! the page of the working tree, and headless Chrome opens it.
//!
//! The tests need an installed Chrome (`CHROME` can name one that is not
//! found) and the network, for the CDN the page loads Bootstrap and Cytoscape
//! from. A plain `cargo test` leaves them out; run them with `just test-page`.

use std::fs::{self, File};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::sleep;
use std::time::{Duration, Instant};

use headless_chrome::{Browser, LaunchOptions, Tab};
use serde_json::{json, Value};
use tempfile::TempDir;

/// How long anything that is waited for may take.
const LIMIT: Duration = Duration::from_secs(20);

/// How long an address may take to load. The page is close to 100 MB when it
/// is not a release build, which on a busy machine takes most of a minute.
const LOAD_LIMIT: Duration = Duration::from_secs(120);

const NO_CONTRACTS: &str = "No contracts defined.";
const HELD_BACK: &str = "Not drawn while a card is in error.";

const BROKEN: &str = "\
kind: Agent
name: web
---
kind: Nonsense
name: db
";

const TWO_AGENTS: &str = "\
kind: Agent
name: web
wants:
  - name: storage
---
kind: Agent
name: db
provides:
  - name: storage
";

#[test]
#[ignore = "needs Chrome and the network: just test-page"]
fn a_first_visit_says_there_are_no_contracts() {
    let page = Page::start();
    page.open("/");
    page.wait_for_panels(NO_CONTRACTS);
}

#[test]
#[ignore = "needs Chrome and the network: just test-page"]
fn a_first_card_in_error_holds_the_overview_back() {
    let page = Page::start();
    page.open("/");
    // From here on the panels have a tracker, an empty one.
    page.wait_for_panels(NO_CONTRACTS);

    page.upload("broken.yaml", BROKEN);
    page.wait_for_panels(HELD_BACK);

    // Loaded with the card already there, they have none at all.
    page.open("/");
    page.wait_for_panels(HELD_BACK);
}

#[test]
#[ignore = "needs Chrome and the network: just test-page"]
fn a_card_in_error_opens_with_its_error() {
    let page = Page::start();
    page.open_with_card("broken.yaml", BROKEN);
    page.click("[class*=contract-card] strong");
    page.wait_for(
        "the edit modal to show the card's error, not \"Valid YAML\"",
        "(() => {
            const text = document.querySelector('.modal.show')?.innerText ?? '';
            return text.includes('Nonsense') && !text.includes('Valid YAML');
        })()",
    );
}

#[test]
#[ignore = "needs Chrome and the network: just test-page"]
fn the_buttons_of_a_narrow_panel_keep_clear_of_its_title() {
    let page = Page::start();
    page.open_with_card("two.yaml", TWO_AGENTS);
    assert!(
        page.is_true("getComputedStyle(document.body).getPropertyValue('--bs-blue') !== ''"),
        "Bootstrap did not load, so the page is not laid out as it really is: \
         could cdn.jsdelivr.net not be reached?"
    );
    assert_eq!(page.eval("innerWidth"), Ok(json!(1280)));
    page.wait_for(
        "a graph in both panels of the Overview",
        "[...document.querySelectorAll('.promise-network-container')]
            .filter(panel => panel.querySelector('canvas')).length === 2",
    );

    // The title is measured by its lines of text: they can be wider than the
    // element they are in.
    let panels = page
        .eval(
            "[...document.querySelectorAll('.view-frame')].map(panel => {
                const box = r => [r.left, r.top, r.right, r.bottom];
                const title = document.createRange();
                title.selectNodeContents(panel.querySelector('.view-frame-title'));
                return {
                    edges: box(panel.getBoundingClientRect()),
                    title: [...title.getClientRects()].map(box),
                    buttons: [...panel.querySelectorAll('.view-frame-actions button')].map(b => ({
                        name: b.innerText.trim() || b.title,
                        edges: box(b.getBoundingClientRect()),
                    })),
                };
            })",
        )
        .unwrap();
    let panels = panels.as_array().unwrap();
    assert_eq!(panels.len(), 2);

    let mut faults = Vec::new();
    for (n, panel) in panels.iter().enumerate() {
        let panel_right = edges(&panel["edges"])[2];
        let title = panel["title"].as_array().unwrap();
        let buttons = panel["buttons"].as_array().unwrap();
        assert!(!title.is_empty() && !buttons.is_empty(), "{panel}");
        for button in buttons {
            let name = format!("panel {}: the button {}", n + 1, button["name"]);
            if title.iter().any(|line| overlap(line, &button["edges"])) {
                faults.push(format!("{name} lies over the title"));
            }
            let past = edges(&button["edges"])[2] - panel_right;
            if past > ROUNDING {
                faults.push(format!("{name} runs {past:.0} px past the panel's edge"));
            }
        }
    }
    assert!(faults.is_empty(), "{}", faults.join("\n"));
}

#[test]
#[ignore = "needs Chrome and the network: just test-page"]
fn two_stored_cards_of_one_name_are_told_apart_and_the_strip_says_so() {
    let page = Page::start();
    // What an older build could leave: one filename twice.
    page.open_with_cards(json!([
        {
            "id": "first",
            "filename": "x.yaml",
            "content": "kind: Agent\nname: one\n",
            "sims": ["A", "B"],
        },
        {
            "id": "second",
            "filename": "x.yaml",
            "content": "kind: Agent\nname: two\n",
            "sims": ["A", "B"],
        },
    ]));

    let strip = "document.querySelector('.repaired-strip')?.innerText ?? ''";
    page.wait_for("the strip that says what was changed", &format!("{strip} !== ''"));
    let said = page.eval(strip).unwrap();
    let said = said.as_str().unwrap();
    for sentence in [
        "Stored contracts were changed so that each name and id is used once.",
        "\"x.yaml\" is now \"x-2.yaml\": another contract has that name.",
    ] {
        assert!(said.contains(sentence), "the strip said:\n{said}");
    }
    assert!(!said.contains("It no longer follows"), "the strip said:\n{said}");

    // No card is dropped: both are on the page, the later one renamed.
    let names = "[...document.querySelectorAll('[class*=contract-card] strong')]
        .map(name => name.innerText.trim())
        .filter(name => name.endsWith('.yaml'))";
    page.wait_for(
        "both cards, the second renamed",
        &format!("JSON.stringify({names}) === JSON.stringify(['x.yaml', 'x-2.yaml'])"),
    );
    // The list as put right is what is stored from here on.
    page.wait_for(
        "the stored cards to be the ones shown",
        "JSON.stringify(JSON.parse(localStorage.getItem('contracts')).map(card => card.filename))
            === JSON.stringify(['x.yaml', 'x-2.yaml'])",
    );

    page.click(".repaired-strip button");
    page.wait_for(
        "the strip to go once it is dismissed",
        "document.querySelector('.repaired-strip') === null",
    );
    assert_eq!(page.eval(&format!("{names}.length")), Ok(json!(2)));
}

#[test]
#[ignore = "needs Chrome and the network: just test-page"]
fn a_card_loaded_from_the_server_under_a_name_with_a_dash_is_edited_and_saved() {
    let page = Page::start();
    let name = "controller-manager.yaml";
    fs::write(page.base().join(name), TWO_AGENTS).unwrap();
    page.open("/");

    // Loaded from the server browser, under the name the server has for it.
    page.click("button[aria-label='Load Contract from API']");
    let row = format!(
        "[...document.querySelectorAll('.modal.show li.list-group-item')]
            .find(row => row.innerText.includes({}))",
        json!(name)
    );
    page.wait_for("the file's row in the server browser", &row);
    page.eval(&format!("{row}.querySelector('input[type=checkbox]').click() ?? null"))
        .unwrap();
    let add = ".modal.show .modal-footer .btn-primary";
    page.wait_for(
        "the file to be selected",
        &format!("document.querySelector({})?.disabled === false", json!(add)),
    );
    page.click(add);
    page.wait_for(
        "the card of the file",
        &format!("JSON.stringify({CARD_NAMES}) === JSON.stringify([{}])", json!(name)),
    );
    page.click(".modal.show .modal-footer .btn-secondary");
    page.wait_for("the server browser to close", "!document.querySelector('.modal.show')");

    // Opened, the name it has is no error, and the text can be saved.
    page.click("[class*=contract-card] strong");
    page.wait_for(
        "the edit modal, with the card's name",
        &format!(
            "document.querySelector('.modal.show input[type=text]')?.value === {}",
            json!(name)
        ),
    );
    let edited = "kind: Agent\nname: edited\n";
    page.eval(&format!(
        "(() => {{
            const text = document.querySelector('.modal.show textarea');
            text.value = {};
            text.dispatchEvent(new Event('input', {{ bubbles: true }}));
            return true;
        }})()",
        json!(edited)
    ))
    .unwrap();
    let save = ".modal.show .modal-footer div .btn-primary";
    page.wait_for(
        "the modal to find the text valid, with nothing said against the name",
        &format!(
            "document.querySelector('.modal.show').innerText.includes('Valid YAML')
                && !document.querySelector('.modal.show .invalid-feedback')
                && document.querySelector({}).disabled === false",
            json!(save)
        ),
    );
    // Close saves.
    page.click(save);
    page.wait_for("the edit modal to close", "!document.querySelector('.modal.show')");
    page.wait_for(
        "the card to be stored under its name with the new text",
        &format!(
            "(() => {{
                const cards = JSON.parse(localStorage.getItem('contracts'));
                return cards.length === 1 && cards[0].filename === {}
                    && cards[0].server_path === {} && cards[0].content === {};
            }})()",
            json!(name),
            json!(name),
            json!(edited)
        ),
    );
    page.wait_for(
        "the card to name the agent of the new text",
        "[...document.querySelectorAll('[class*=contract-card] .contract-name')]
            .some(agent => agent.innerText.trim() === 'edited')",
    );
}

#[test]
#[ignore = "needs Chrome and the network: just test-page"]
fn where_the_server_takes_lowercase_names_the_page_says_so_and_marks_a_card_with_a_capital() {
    // The flag, whatever the file system of the machine would have given.
    let page = Page::start_with(&["--lowercase-names"]);
    // The file is on disk, and this server passes it by for its capitals.
    fs::create_dir(page.base().join("Sub")).unwrap();
    fs::write(page.base().join("Sub/A.yaml"), TWO_AGENTS).unwrap();
    // What a browser holds that last heard a server taking names as written:
    // a card following the file through its directory.
    let cards = json!([{
        "id": "card",
        "filename": "Sub/A.yaml",
        "content": TWO_AGENTS,
        "sims": ["A", "B"],
        "server_path": "Sub/A.yaml",
        "follow": "ViaDir",
    }]);
    page.open_with_stored(&[
        ("contracts", cards.to_string()),
        ("followed_dirs", json!(["Sub"]).to_string()),
        ("name_mode", "as-written".to_string()),
    ]);

    // The mode is heard, and kept.
    page.wait_for(
        "the mode the server said to be stored",
        "localStorage.getItem('name_mode') === 'lowercase'",
    );
    // The card is marked, in the server's words.
    let capital = |path: &str| {
        format!("'{path}' has a capital letter, and this server takes lowercase names")
    };
    let mark = "document.querySelector('[class*=contract-card] .not-a-server-name')";
    page.wait_for("the card's mark", mark);
    assert_eq!(
        page.eval(&format!("[{mark}.innerText.trim(), {mark}.title]")),
        Ok(json!(["not a server name", capital("Sub/A.yaml")]))
    );
    // It stopped following and was not fetched, so the server's 404 for its
    // path did not remove it: it is there under its name, with its text.
    page.wait_for(
        "the stored card to have stopped following, with its text",
        &format!(
            "(() => {{
                const cards = JSON.parse(localStorage.getItem('contracts'));
                return cards.length === 1 && cards[0].filename === 'Sub/A.yaml'
                    && cards[0].server_path === 'Sub/A.yaml'
                    && cards[0].follow === 'Off' && cards[0].content === {};
            }})()",
            json!(TWO_AGENTS)
        ),
    );
    assert_eq!(page.eval(CARD_NAMES), Ok(json!(["Sub/A.yaml"])));
    let card = "document.querySelector('[class*=contract-card]')";
    assert_eq!(
        page.eval(&format!(
            "[...{card}.querySelectorAll('.contract-name')].map(agent => agent.innerText.trim())"
        )),
        Ok(json!(["web", "db"]))
    );
    page.wait_for(
        "the card to show that it follows nothing",
        &format!("!{card}.innerText.includes('following')"),
    );
    // It is not followed again from the card: the button says why.
    let follow = format!("{card}.querySelector('button[aria-label=\"Follow server file\"]')");
    assert_eq!(
        page.eval(&format!("[{follow}.disabled, {follow}.title]")),
        Ok(json!([true, capital("Sub/A.yaml")]))
    );
    // It counts in the graph.
    page.wait_for(
        "a graph in both panels of the Overview",
        "[...document.querySelectorAll('.promise-network-container')]
            .filter(panel => panel.querySelector('canvas')).length === 2",
    );

    // The directory is still listed, not followed, and its chip says why.
    let chip = "document.querySelector('.followed-dir')";
    let said = page.eval(&format!("{chip}.innerText")).unwrap();
    let said = said.as_str().unwrap();
    assert!(said.contains("Sub/") && said.contains("not followed"), "the chip said: {said}");
    assert_eq!(page.eval(&format!("{chip}.title")), Ok(json!(capital("Sub"))));
    assert_eq!(
        page.eval("localStorage.getItem('followed_dirs')"),
        Ok(json!(json!(["Sub"]).to_string()))
    );

    // Where a name is typed, the page says which names the server takes.
    let hint = "document.querySelector('.modal.show .name-mode-hint')?.innerText.trim()";
    let lowercase = "This server takes lowercase names.";
    page.click("[class*=contract-card] strong");
    page.wait_for(
        "the edit modal to say names are lowercase",
        &format!("{hint} === {}", json!(lowercase)),
    );
    page.click(".modal.show .modal-footer .btn-secondary");
    page.wait_for("the edit modal to close", "!document.querySelector('.modal.show')");
    page.click("button[aria-label='Upload Contract']");
    page.wait_for(
        "the upload dialog to say names are lowercase",
        &format!("{hint} === {}", json!(lowercase)),
    );
}

#[test]
#[ignore = "needs Chrome and the network: just test-page"]
fn a_name_is_checked_as_it_is_typed_and_an_emptied_one_is_saved_under_a_new_name() {
    // The flag, so that the rule's sentence is the same on every machine.
    let page = Page::start_with(&["--lowercase-names"]);
    let card = |id: &str, name: &str| {
        json!({
            "id": id,
            "filename": name,
            "content": "kind: Agent\nname: one\n",
            "sims": ["A", "B"],
        })
    };
    page.open_with_cards(json!([card("first", "a.yaml"), card("second", "b.yaml")]));
    page.wait_for(
        "the mode the server said to be stored",
        "localStorage.getItem('name_mode') === 'lowercase'",
    );
    page.click("[class*=contract-card] strong");
    page.wait_for(
        "the edit modal, with the first card's name",
        "document.querySelector('.modal.show input[type=text]')?.value === 'a.yaml'",
    );

    let said = "(document.querySelector('.modal.show .invalid-feedback')?.innerText.trim() ?? '')";
    let save = "document.querySelector('.modal.show .modal-footer div .btn-primary')";
    // What a save would say of each name, under the field as it is typed.
    for (name, sentence) in [
        ("b.yaml", "A contract with filename \"b.yaml\" already exists."),
        (
            "my notes.yaml",
            "' ' is not allowed in a contract path, only a-z, 0-9, '-', '_' and '.'",
        ),
        (
            "Notes.yaml",
            "'Notes.yaml' has a capital letter, and this server takes lowercase names",
        ),
        ("notes-1_a.yml", ""),
        // No name is no error: a save gives the card one.
        ("", ""),
    ] {
        page.type_name(name);
        page.wait_for(
            &format!("the modal to say {sentence:?} of the name {name:?}"),
            &format!(
                "{said} === {} && {save}.disabled === {}",
                json!(sentence),
                json!(!sentence.is_empty())
            ),
        );
    }

    // Saved with no name, the card has a new one, and the other is as it was.
    page.click(".modal.show .modal-footer div .btn-primary");
    page.wait_for("the edit modal to close", "!document.querySelector('.modal.show')");
    page.wait_for(
        "the first card to be stored under a name the editor gave it",
        "(() => {
            const names = JSON.parse(localStorage.getItem('contracts')).map(card => card.filename);
            return names.length === 2 && /^[a-z]{8}\\.yaml$/.test(names[0]) && names[1] === 'b.yaml';
        })()",
    );
}

#[test]
#[ignore = "needs Chrome and the network: just test-page"]
fn a_card_is_compared_and_pushed_by_where_its_push_goes_and_a_late_answer_says_nothing() {
    let page = Page::start_with(&["--lowercase-names"]);
    fs::create_dir(page.base().join("Sub")).unwrap();
    fs::write(page.base().join("Sub/A.yaml"), TWO_AGENTS).unwrap();
    fs::write(page.base().join("a.yaml"), TWO_AGENTS).unwrap();
    let card = |id: &str, name: &str, from: Option<&str>| {
        json!({
            "id": id,
            "filename": name,
            "content": TWO_AGENTS,
            "sims": ["A", "B"],
            "server_path": from,
        })
    };
    // The browser last heard a server taking names as written, so each card
    // is compared with the server before this one says otherwise; and the
    // answers are slow, so they come when the mode has long been heard.
    page.stand_between();
    page.open_with_stored(&[
        (
            "contracts",
            json!([
                // Nowhere to go but a name the server does not take.
                card("capital", "Sub/A.yaml", None),
                // Renamed while names were as written: it came from `a.yaml`.
                card("mixed", "A.yaml", Some("a.yaml")),
                // An ordinary card, which the server does not have.
                card("plain", "other.yaml", None),
            ])
            .to_string(),
        ),
        ("name_mode", "as-written".to_string()),
        (CONTRACTS_WAIT, "800".to_string()),
    ]);
    page.wait_for(
        "the mode the server said to be stored",
        "localStorage.getItem('name_mode') === 'lowercase'",
    );

    let diff = |name: &str| {
        format!(
            "[...{}.querySelectorAll('.badge')].some(badge => badge.innerText.trim() === 'Diff')",
            card_named(name)
        )
    };
    let push = |name: &str| {
        format!("{}.querySelector('button[aria-label=\"Push to server\"]') !== null", card_named(name))
    };
    let mark = |name: &str| {
        format!("{}.querySelector('.not-a-server-name')?.title ?? null", card_named(name))
    };
    let follow = |name: &str| {
        format!("{}.querySelector('button[aria-label=\"Follow server file\"]')", card_named(name))
    };
    let capital = |path: &str| {
        format!("'{path}' has a capital letter, and this server takes lowercase names")
    };

    // The other cards have their answers, slow as they were,
    for name in ["A.yaml", "other.yaml"] {
        page.wait_for(
            &format!("{name} to be found to differ from the server, with a push button"),
            &format!("{} && {}", diff(name), push(name)),
        );
    }
    // and so has the first compare of the card that goes nowhere, which was
    // asked for when the page opened and never again.
    sleep(Duration::from_millis(1500));
    assert_eq!(
        page.eval(&format!("{ASKED}.filter(what => what.includes('/contracts/Sub'))")),
        Ok(json!(["/contracts/Sub/A.yaml"]))
    );

    // Marked, and neither compared nor pushed: there is nowhere it could go.
    assert_eq!(page.eval(&mark("Sub/A.yaml")), Ok(json!(capital("Sub/A.yaml"))));
    assert_eq!(
        page.eval(&format!("[{}, {}]", diff("Sub/A.yaml"), push("Sub/A.yaml"))),
        Ok(json!([false, false])),
        "the card that goes to a name the server does not take shows Diff, or a push button"
    );
    assert_eq!(page.eval(&follow("Sub/A.yaml")), Ok(Value::Null));

    // Marked for its filename, and its buttons go to where it came from:
    // compared, pushed and followed there.
    assert_eq!(page.eval(&mark("A.yaml")), Ok(json!(capital("A.yaml"))));
    assert_eq!(
        page.eval(&format!("[{0}.disabled, {0}.title]", follow("A.yaml"))),
        Ok(json!([false, "Follow a.yaml on the server"]))
    );
    assert_eq!(page.eval(&mark("other.yaml")), Ok(Value::Null));

    // The card's push goes to `a.yaml`, and the card is as the server has it.
    page.eval(&format!("localStorage.removeItem({}) ?? null", json!(CONTRACTS_WAIT)))
        .unwrap();
    page.eval(&format!(
        "{}.querySelector('button[aria-label=\"Push to server\"]').click() ?? null",
        card_named("A.yaml")
    ))
    .unwrap();
    page.wait_for(
        "the push to have gone to where the card came from",
        &format!("{ASKED}.includes('PUT /contracts/a.yaml')"),
    );
    assert_eq!(
        page.eval(&format!("{ASKED}.filter(what => what.startsWith('PUT '))")),
        Ok(json!(["PUT /contracts/a.yaml"]))
    );
    assert_eq!(
        fs::read_to_string(page.base().join("a.yaml")).unwrap().trim(),
        TWO_AGENTS.trim()
    );
}

/// A card that follows a server file, as a browser stores it.
fn follower(id: &str, path: &str, content: &str, follow: &str) -> Value {
    json!({
        "id": id,
        "filename": path,
        "content": content,
        "sims": ["A", "B"],
        "server_path": path,
        "follow": follow,
    })
}

const STORED_TEXT: &str = "kind: Agent\nname: stored\n";
const SERVED_TEXT: &str = "kind: Agent\nname: served\n";

/// The stored card `at` this place, once it stopped following `Sub/A.yaml`
/// and kept its text and where it came from.
fn stopped_and_kept(at: usize) -> String {
    format!(
        "(() => {{
            const card = JSON.parse(localStorage.getItem('contracts'))[{at}];
            return card.filename === 'Sub/A.yaml' && card.server_path === 'Sub/A.yaml'
                && card.follow === 'Off' && card.content === {};
        }})()",
        json!(TWO_AGENTS)
    )
}

/// The card of `ok.yaml` follows, has the server's text and says it is live.
fn ok_is_live() -> String {
    format!(
        "(() => {{
            const card = JSON.parse(localStorage.getItem('contracts'))[1];
            return card.follow === 'Direct' && card.content === {}
                && {}.innerText.includes('following · live');
        }})()",
        json!(SERVED_TEXT),
        card_named("ok.yaml")
    )
}

#[test]
#[ignore = "needs Chrome and the network: just test-page"]
fn while_the_server_does_not_say_its_name_mode_nothing_followed_is_fetched_and_no_card_is_lost() {
    let page = Page::start_with(&["--lowercase-names"]);
    // On disk, and passed by for its capitals: the server answers 404 for it.
    fs::create_dir(page.base().join("Sub")).unwrap();
    fs::write(page.base().join("Sub/A.yaml"), TWO_AGENTS).unwrap();
    fs::write(page.base().join("ok.yaml"), SERVED_TEXT).unwrap();
    // The browser last heard a server taking names as written, and this time
    // hears nothing: every `/store` fails.
    page.stand_between();
    let cards = json!([
        follower("capital", "Sub/A.yaml", TWO_AGENTS, "ViaDir"),
        follower("ok", "ok.yaml", STORED_TEXT, "Direct"),
    ]);
    page.open_with_stored(&[
        ("contracts", cards.to_string()),
        ("followed_dirs", json!(["Sub"]).to_string()),
        ("name_mode", "as-written".to_string()),
        (STORE_SAYS, "fail".to_string()),
    ]);

    // The graph draws the stored copies when the wait for the first fetch is
    // up, and by then the server was asked at load, for the stream, and for a
    // retry of it.
    page.wait_for(
        "a graph in both panels of the Overview",
        "[...document.querySelectorAll('.promise-network-container')]
            .filter(panel => panel.querySelector('canvas')).length === 2",
    );
    page.wait_for(
        "the mode to be asked for again",
        &format!("{ASKED}.filter(what => what === '/store').length >= 3"),
    );
    // Nothing followed was fetched and no stream was opened, so no 404 took
    // the card: both are there as stored, following.
    assert_eq!(
        page.eval(&format!(
            "{ASKED}.filter(what => what.startsWith('/contracts') || what.startsWith('/events'))"
        )),
        Ok(json!([]))
    );
    assert_eq!(page.eval(CARD_NAMES), Ok(json!(["Sub/A.yaml", "ok.yaml"])));
    assert_eq!(
        page.eval(
            "JSON.parse(localStorage.getItem('contracts'))
                .map(card => [card.filename, card.follow, card.content])"
        ),
        Ok(json!([
            ["Sub/A.yaml", "ViaDir", TWO_AGENTS],
            ["ok.yaml", "Direct", STORED_TEXT]
        ]))
    );
    assert_eq!(page.eval("localStorage.getItem('name_mode')"), Ok(json!("as-written")));

    // The server answers again. The next retry hears that it takes lowercase
    // names: the card stops following and is kept, marked,
    page.eval(&format!("localStorage.removeItem({}) ?? null", json!(STORE_SAYS)))
        .unwrap();
    page.wait_for(
        "the card of the capital to have stopped following, with its text",
        &stopped_and_kept(0),
    );
    page.wait_for(
        "the card's mark",
        &format!("{}.querySelector('.not-a-server-name')", card_named("Sub/A.yaml")),
    );
    assert_eq!(page.eval("localStorage.getItem('name_mode')"), Ok(json!("lowercase")));
    // and the stream opens for what is still followed, whose text is fetched.
    page.wait_for("ok.yaml to be live, with the server's text", &ok_is_live());
    assert_eq!(
        page.eval(&format!("{ASKED}.filter(what => what.startsWith('/events'))")),
        Ok(json!(["/events?file=ok.yaml"]))
    );
    // The path the server does not take was never asked for.
    assert_eq!(
        page.eval(&format!("{ASKED}.filter(what => what.includes('Sub'))")),
        Ok(json!([]))
    );
    assert_eq!(page.eval(CARD_NAMES), Ok(json!(["Sub/A.yaml", "ok.yaml"])));
}

#[test]
#[ignore = "needs Chrome and the network: just test-page"]
fn a_stream_the_server_refuses_is_tried_again_in_the_mode_the_server_then_says() {
    let page = Page::start_with(&["--lowercase-names"]);
    fs::create_dir(page.base().join("Sub")).unwrap();
    fs::write(page.base().join("Sub/A.yaml"), TWO_AGENTS).unwrap();
    fs::write(page.base().join("ok.yaml"), SERVED_TEXT).unwrap();
    // The page is told names are as written, as by the server that was there
    // before this one: the card goes on following its capital, and this
    // server refuses the stream that names it.
    page.stand_between();
    let cards = json!([
        follower("capital", "Sub/A.yaml", TWO_AGENTS, "Direct"),
        follower("ok", "ok.yaml", STORED_TEXT, "Direct"),
    ]);
    page.open_with_stored(&[
        ("contracts", cards.to_string()),
        ("name_mode", "as-written".to_string()),
        (STORE_SAYS, json!({"names": "as-written"}).to_string()),
    ]);
    let refused = "/events?file=Sub%2FA.yaml&file=ok.yaml";
    page.wait_for(
        "the refused stream to be tried a second time",
        &format!("{ASKED}.filter(what => what === {}).length >= 2", json!(refused)),
    );
    assert_eq!(
        page.eval("JSON.parse(localStorage.getItem('contracts')).map(card => card.follow)"),
        Ok(json!(["Direct", "Direct"]))
    );
    assert_eq!(
        page.eval(&format!(
            "{ASKED}.filter(what => what.startsWith('/events') && what !== {})",
            json!(refused)
        )),
        Ok(json!([]))
    );

    // The server is heard as it is. No reload: the next retry asks the mode
    // first, the card stops following and is kept,
    page.eval(&format!("localStorage.removeItem({}) ?? null", json!(STORE_SAYS)))
        .unwrap();
    page.wait_for(
        "the card of the capital to have stopped following, with its text",
        &stopped_and_kept(0),
    );
    page.wait_for(
        "the card's mark",
        &format!("{}.querySelector('.not-a-server-name')", card_named("Sub/A.yaml")),
    );
    // and the stream of the other followed file opens.
    page.wait_for("ok.yaml to be live, with the server's text", &ok_is_live());
    assert_eq!(
        page.eval(&format!("{ASKED}.filter(what => what.startsWith('/events')).at(-1)")),
        Ok(json!("/events?file=ok.yaml"))
    );
    assert_eq!(page.eval(CARD_NAMES), Ok(json!(["Sub/A.yaml", "ok.yaml"])));
}

/// The names on the cards, in card order.
const CARD_NAMES: &str = "[...document.querySelectorAll('[class*=contract-card] strong')]
    .map(name => name.innerText.trim())
    .filter(name => name.endsWith('.yaml'))";

/// The card with this name on it.
fn card_named(name: &str) -> String {
    format!(
        "[...document.querySelectorAll('[class*=contract-card]')]
            .find(card => card.querySelector('strong')?.innerText.trim() === {})",
        json!(name)
    )
}

/// What `stand_between` does with the page's `/store` requests, as a key of
/// localStorage: `fail` fails each, any other text is the answer given in the
/// server's place, and with none the server answers.
const STORE_SAYS: &str = "test:store";

/// How many milliseconds `stand_between` holds back each fetch of a
/// contract, as a key of localStorage.
const CONTRACTS_WAIT: &str = "test:contracts-wait";

/// What the page has asked of the server since it loaded, once
/// `stand_between` is there: the path and query of each fetch, with its
/// method before it unless that is GET, and the address of each stream opened.
const ASKED: &str = "(window.asked ?? [])";

/// Put before the page's own scripts by `stand_between`.
const BETWEEN: &str = "(() => {
    window.asked = [];
    const fetched = window.fetch;
    window.fetch = function (input, init) {
        // Read, not copied: a copy would take the body of what is sent.
        const asks = input instanceof Request;
        const url = new URL(asks ? input.url : String(input), location.href);
        const method = (init?.method ?? (asks ? input.method : 'GET')).toUpperCase();
        const what = url.pathname + url.search;
        window.asked.push(method === 'GET' ? what : method + ' ' + what);
        if (url.pathname === '/store') {
            const says = localStorage.getItem('test:store');
            if (says === 'fail') {
                return Promise.reject(new TypeError('Failed to fetch'));
            }
            if (says !== null) {
                return Promise.resolve(new Response(says, {
                    status: 200,
                    headers: { 'Content-Type': 'application/json' },
                }));
            }
        }
        const wait = Number(localStorage.getItem('test:contracts-wait') ?? 0);
        if (wait > 0 && method === 'GET' && url.pathname.startsWith('/contracts/')) {
            return new Promise(resolve => setTimeout(resolve, wait))
                .then(() => fetched.call(window, input, init));
        }
        return fetched.call(window, input, init);
    };
    const Source = window.EventSource;
    window.EventSource = function (url, init) {
        window.asked.push(String(url));
        return new Source(url, init);
    };
    window.EventSource.prototype = Source.prototype;
})()";

/// Pixels that count as none.
const ROUNDING: f64 = 0.5;

/// A box as the page gives it: left, top, right, bottom.
fn edges(value: &Value) -> [f64; 4] {
    serde_json::from_value(value.clone()).unwrap()
}

fn overlap(a: &Value, b: &Value) -> bool {
    let (a, b) = (edges(a), edges(b));
    let shared = |low: usize, high: usize| a[high].min(b[high]) - a[low].max(b[low]);
    shared(0, 2) > ROUNDING && shared(1, 3) > ROUNDING
}

/// Ask again until it is so. False when the time is up.
fn wait(limit: Duration, mut is_so: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while !is_so() {
        if start.elapsed() > limit {
            return false;
        }
        sleep(Duration::from_millis(50));
    }
    true
}

/// The built server, with a port and an empty base directory of its own.
struct Server {
    process: Child,
    url: String,
    /// The base directory: what is put here is what the server has.
    base: PathBuf,
}

impl Server {
    /// Start the server in `dir`, with these flags after its own.
    fn start(dir: &Path, flags: &[&str]) -> Self {
        let base = dir.join("contracts");
        fs::create_dir(&base).unwrap();
        let log = dir.join("server.log");
        let out = File::create(&log).unwrap();
        // The server does not say which port it took, so it is given a free one.
        let port = TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .unwrap()
            .port();

        let process = Command::new(env!("CARGO_BIN_EXE_api"))
            .arg("--base-dir")
            .arg(&base)
            .args(["--host", "127.0.0.1", "--port", &port.to_string()])
            .args(flags)
            .env("NO_COLOR", "1")
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let mut server = Server {
            process,
            url: format!("http://127.0.0.1:{port}"),
            base,
        };

        let mut ended = None;
        let settled = wait(LIMIT, || {
            ended = server.process.try_wait().unwrap();
            ended.is_some() || TcpStream::connect(("127.0.0.1", port)).is_ok()
        });
        if !settled || ended.is_some() {
            let how = ended.map_or(format!("no answer in {LIMIT:?}"), |s| s.to_string());
            let wrote = fs::read_to_string(&log).unwrap_or_default();
            panic!("the server did not start ({how}); it wrote:\n{wrote}");
        }
        server
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

/// The page, in a Chrome of its own with an empty profile. The fields are
/// dropped in this order when the test ends, passed or not: the browser and
/// the server stop before the next test has its turn.
struct Page {
    tab: Arc<Tab>,
    _browser: Browser,
    server: Server,
    dir: TempDir,
    _turn: MutexGuard<'static, ()>,
}

/// `track_caller`: a failure names the line of the test, not of the helper.
impl Page {
    fn start() -> Self {
        Page::start_with(&[])
    }

    /// The page of a server started with these flags.
    fn start_with(flags: &[&str]) -> Self {
        // One Chrome at a time. A test that fails poisons the lock, which
        // says nothing about the next one.
        static TURN: Mutex<()> = Mutex::new(());
        let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);

        let dir = TempDir::new().unwrap();
        let server = Server::start(dir.path(), flags);
        // Chrome leaves folders of its own in the temporary directory, which
        // on macOS it takes from the second of these.
        let temporary = dir.path().to_str().unwrap();
        let envs =
            ["TMPDIR", "MAC_CHROMIUM_TMPDIR"].map(|n| (n.to_string(), temporary.to_string()));
        let options = LaunchOptions::default_builder()
            .process_envs(Some(envs.into()))
            .window_size(Some((1280, 900)))
            // Its own limit, 30 s, would end a slow load early.
            .idle_browser_timeout(LOAD_LIMIT)
            .ignore_certificate_errors(false)
            .build()
            .unwrap();
        let browser = Browser::new(options)
            .unwrap_or_else(|e| panic!("Chrome did not start (is it installed?): {e:#}"));
        let tab = browser.new_tab().unwrap();
        Page {
            tab,
            _browser: browser,
            server,
            dir,
            _turn: turn,
        }
    }

    /// The server's base directory.
    fn base(&self) -> &Path {
        &self.server.base
    }

    /// From here on, every document this tab opens has a script between the
    /// page and the server, there before the page's own: it notes what the
    /// page asks (`ASKED`), and answers as the keys `STORE_SAYS` and
    /// `CONTRACTS_WAIT` of localStorage say, read at each request.
    fn stand_between(&self) {
        self.tab
            .call_method(
                headless_chrome::protocol::cdp::Page::AddScriptToEvaluateOnNewDocument {
                    source: BETWEEN.to_string(),
                    world_name: None,
                    include_command_line_api: None,
                    run_immediately: None,
                },
            )
            .unwrap();
    }

    /// Load an address of the server, also when it is the one already open.
    #[track_caller]
    fn open(&self, path: &str) {
        // The mark goes with the old document, so what is read after this is
        // read from the new one.
        self.eval("window.left = true").unwrap();
        self.tab
            .navigate_to(&format!("{}{path}", self.server.url))
            .unwrap();
        // Only the page has #app, and it is there when its program has drawn
        // the first thing.
        self.wait_up_to(
            LOAD_LIMIT,
            &format!("{path} to load"),
            "!window.left && document.readyState === 'complete'
                && (!document.querySelector('#app') || document.querySelector('.contract-grapher'))",
        );
    }

    /// Open the page as someone does who left it with this one card.
    #[track_caller]
    fn open_with_card(&self, filename: &str, content: &str) {
        self.open_with_cards(json!([{
            "id": "card",
            "filename": filename,
            "content": content,
            "sims": ["A", "B"],
        }]));
    }

    /// Open the page as someone does who left it with these cards stored.
    #[track_caller]
    fn open_with_cards(&self, cards: Value) {
        self.open_with_stored(&[("contracts", cards.to_string())]);
    }

    /// Open the page as someone does whose browser has this stored: each key
    /// of localStorage with its text.
    #[track_caller]
    fn open_with_stored(&self, stored: &[(&str, String)]) {
        // Stored from another address of the server: the page itself would
        // write its own cards over it.
        self.open("/contracts");
        for (key, text) in stored {
            self.eval(&format!(
                "localStorage.setItem({}, {}) ?? null",
                json!(key),
                json!(text)
            ))
            .unwrap();
        }
        self.open("/");
    }

    /// Add a file with the page's upload button.
    #[track_caller]
    fn upload(&self, filename: &str, content: &str) {
        let path = self.dir.path().join(filename);
        fs::write(&path, content).unwrap();
        self.click("button[aria-label='Upload Contract']");
        let input = ".modal.show input[type=file]";
        self.wait_for_element(input);
        self.tab
            .find_element(input)
            .unwrap()
            .set_input_files(&[path.to_str().unwrap()])
            .unwrap();
    }

    /// Type a name into the edit modal's filename field, in place of the one
    /// it has.
    #[track_caller]
    fn type_name(&self, name: &str) {
        self.eval(&format!(
            "(() => {{
                const field = document.querySelector('.modal.show input[type=text]');
                field.value = {};
                field.dispatchEvent(new Event('input', {{ bubbles: true }}));
                return true;
            }})()",
            json!(name)
        ))
        .unwrap();
    }

    #[track_caller]
    fn click(&self, selector: &str) {
        self.wait_for_element(selector);
        self.tab.find_element(selector).unwrap().click().unwrap();
    }

    #[track_caller]
    fn wait_for_element(&self, selector: &str) {
        self.wait_for(
            selector,
            &format!("document.querySelector({}) !== null", json!(selector)),
        );
    }

    /// Wait until both panels of the Overview say this. There is one for each
    /// simulation, and two simulations to begin with.
    #[track_caller]
    fn wait_for_panels(&self, message: &str) {
        self.wait_for(
            &format!("both panels of the Overview to say {message:?}"),
            &format!(
                "[...document.querySelectorAll('.promise-network-container')]
                    .filter(panel => panel.innerText.includes({})).length === 2",
                json!(message)
            ),
        );
    }

    /// Wait until a JavaScript condition holds.
    #[track_caller]
    fn wait_for(&self, what: &str, condition: &str) {
        self.wait_up_to(LIMIT, what, condition);
    }

    #[track_caller]
    fn wait_up_to(&self, limit: Duration, what: &str, condition: &str) {
        if !wait(limit, || self.is_true(condition)) {
            let shown = match self.eval("document.body.innerText") {
                Ok(text) => text.as_str().unwrap_or_default().to_string(),
                Err(e) => e,
            };
            panic!("waited {limit:?} for {what}; the page showed instead:\n{shown}");
        }
    }

    /// Whether a JavaScript condition holds. Between two documents, when
    /// there is no page to ask, none does.
    fn is_true(&self, condition: &str) -> bool {
        self.eval(&format!("Boolean({condition})")) == Ok(json!(true))
    }

    /// The value of a JavaScript expression, or what it threw.
    fn eval(&self, expression: &str) -> Result<Value, String> {
        let result = self
            .tab
            .evaluate(&format!("JSON.stringify({expression})"), false)
            .map_err(|e| format!("{e:#}"))?;
        match result.value {
            Some(Value::String(text)) => serde_json::from_str(&text).map_err(|e| e.to_string()),
            _ => Err(result.description.unwrap_or("no value".to_string())),
        }
    }
}
