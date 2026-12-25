//! What the page draws, checked in a real browser: the built server serves
//! the page of the working tree, and headless Chrome opens it.
//!
//! The tests need an installed Chrome (`CHROME` can name one that is not
//! found) and the network, for the CDN the page loads Bootstrap and Cytoscape
//! from. A plain `cargo test` leaves them out; run them with `just test-page`.

use std::fs::{self, File};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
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
}

impl Server {
    fn start(dir: &Path) -> Self {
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
            .env("NO_COLOR", "1")
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let mut server = Server {
            process,
            url: format!("http://127.0.0.1:{port}"),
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
        // One Chrome at a time. A test that fails poisons the lock, which
        // says nothing about the next one.
        static TURN: Mutex<()> = Mutex::new(());
        let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);

        let dir = TempDir::new().unwrap();
        let server = Server::start(dir.path());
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
        // Stored from another address of the server: the page itself would
        // write its own cards over it.
        self.open("/contracts");
        self.eval(&format!(
            "localStorage.setItem('contracts', JSON.stringify({cards})) ?? null"
        ))
        .unwrap();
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
