//! Contracts that were slow to resolve, by shape, and a generator that looks
//! for more (#31). Test only. What each shape is and what bounds it is in
//! `docs/design/resolved-view.md`, "The slow shapes".
//!
//! The generator writes random small contracts of the kind #23 was found
//! with. It is ignored, since it takes about half a minute; run it with
//! `cargo test --release -p promise_tracker --lib slow_contracts -- --ignored --nocapture`.
//!
//! Each contract is resolved in a process of its own (this test binary,
//! started again), which is killed when it takes over [`LIMIT`]: a thread
//! could not be stopped, and what it builds would fill the machine's memory.
//!
//! It prints every contract that took over [`SLOW`], with how far it got and
//! when, and fails when one was killed. To look at one alone, save what was
//! printed and give it to the CLI.

use crate::components::{Agent, Behavior, Item, SuperAgent};
use crate::contract::{self, SetProblem};
use crate::display::{walked_want, ViewOptions};
use crate::promise_graph::promise_graph_with;
use crate::query;
use crate::trace::Trail;
use crate::Tracker;
use std::fmt::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const ALTERNATIVES: ViewOptions = ViewOptions {
    fold_alternatives: true,
    ..ViewOptions::PLAIN
};

const CONTRACTS: u64 = 1000;
const SLOW: Duration = Duration::from_millis(1000);
const LIMIT: Duration = Duration::from_secs(10);

/// Set to a contract's number for the process that resolves it.
const ONE: &str = "SLOW_CONTRACT";

/// A small xorshift generator, so a run is the same every time.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        (self.next() >> 8) % n
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.below(from.len() as u64) as usize]
    }
}

/// A behavior name: one of a few plain ones, or a few words around values
/// taken from `values`, which may be variables.
fn name(rng: &mut Rng, values: &[&str]) -> String {
    let shape = rng.below(16);
    let mut value = || rng.pick(values).to_string();
    match shape {
        0 | 1 => format!("{} on", value()),
        2..=4 => format!("{} up", value()),
        5..=7 => format!("{} ready", value()),
        8 => format!("{} on {}", value(), value()),
        9 | 10 => format!("{} up {}", value(), value()),
        11 => format!("{} ready {}", value(), value()),
        12 => value(),
        13 => format!("{}x", value()),
        _ => format!("b{}", 1 + rng.below(6)),
    }
}

/// The contract numbered `n`, as YAML: five agents, up to two SuperAgents,
/// and Instances of them.
fn contract(n: u64) -> String {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ (n + 1).wrapping_mul(0xff51_afd7_ed55_8ccd));
    for _ in 0..4 {
        rng.next();
    }
    const PLAIN: [&str; 5] = ["x", "a", "b", "c", "{{!self}}"];
    let mut out = String::new();
    for agent in 0..5 {
        writeln!(out, "---\nkind: Agent\nname: a{agent}").unwrap();
        let provides = rng.below(4);
        if provides > 0 {
            out.push_str("provides:\n");
        }
        for _ in 0..provides {
            let own: &[&str] = match rng.below(3) {
                0 => &PLAIN,
                1 => &["{{x}}"],
                _ => &["{{x}}", "{{y}}"],
            };
            let promise = name(&mut rng, own);
            writeln!(out, "  - name: \"{promise}\"").unwrap();
            let found: &[&str] = match rng.below(6) {
                0 | 1 => &["{{z}}"],
                2 => &["{{z}}", "{{w}}"],
                _ => &[],
            };
            // What a condition may be written with: the name's variables,
            // the declared ones, and now and then a plain value.
            let mut values: Vec<&str> = own
                .iter()
                .copied()
                .filter(|v| promise.contains(v))
                .chain(found.iter().copied())
                .collect();
            values.push(rng.pick(&PLAIN));
            let conditions: Vec<String> =
                (0..rng.below(4)).map(|_| name(&mut rng, &values)).collect();
            let used: Vec<&str> = found
                .iter()
                .filter(|v| conditions.iter().any(|c| c.contains(**v)))
                .map(|v| v.trim_matches(['{', '}']))
                .collect();
            if !used.is_empty() {
                writeln!(out, "    forSome: [{}]", used.join(", ")).unwrap();
            }
            if !conditions.is_empty() {
                out.push_str("    conditions:\n");
            }
            for condition in conditions {
                writeln!(out, "      - \"{condition}\"").unwrap();
            }
        }
        let wants = rng.below(3);
        if wants > 0 {
            out.push_str("wants:\n");
        }
        for _ in 0..wants {
            writeln!(out, "  - name: \"{}\"", name(&mut rng, &PLAIN)).unwrap();
        }
    }
    for sa in 0..rng.below(3) {
        let (one, two) = (rng.below(5), rng.below(5));
        writeln!(
            out,
            "---\nkind: SuperAgent\nname: sa{sa}\nagents:\n  - a{one}"
        )
        .unwrap();
        if two != one {
            writeln!(out, "  - a{two}").unwrap();
        }
        for i in 0..rng.below(3) {
            writeln!(
                out,
                "---\nkind: Instance\nname: i{sa}_{i}\nbase: SuperAgent/sa{sa}"
            )
            .unwrap();
        }
    }
    out
}

/// Everything resolution is asked of a whole contract, each part named on
/// stderr as it starts, with how long the ones before took.
fn resolve(items: Vec<Item>) {
    let start = Instant::now();
    let at = |part: &str| eprintln!("{:>6} ms  {part}", start.elapsed().as_millis());
    let mut t = Tracker::new();
    t.add_items(items);
    at("loops");
    let loops = t.resolved().loops().len();
    at("wants");
    let wants = t.resolved().wants().len();
    at("problems");
    let over = t.resolved().over_work_limit().len();
    let kept = t.resolved().kept_not_in_full().len();
    t.problems();
    at("unsatisfied");
    let unsatisfied = query::unsatisfied(&t, ViewOptions::PLAIN).len();
    at("graph");
    promise_graph_with(&t, ALTERNATIVES);
    at("done");
    eprintln!(
        "           {loops} loops, {wants} wants, {unsatisfied} unsatisfied, \
         {over} over the work limit, {kept} kept but not in full"
    );
}

/// `steps` goals, each needing the next by two ways that both need the one
/// after: no loop, nothing near a limit, and as a tree twice as large with
/// every step. `last` is what the last ones need.
fn ladder(steps: usize, last: &str) -> Tracker {
    let mut provides = vec![];
    for i in 0..steps {
        let next = if i + 1 < steps {
            vec![format!("a{}", i + 1), format!("b{}", i + 1)]
        } else {
            vec![last.to_string()]
        };
        for way in ["a", "b"] {
            provides.push(Behavior::build(&format!("{way}{i}")).with_conditions(next.clone()));
        }
    }
    let mut t = Tracker::new();
    t.add_agent(Agent::build("up").with_provides(provides));
    t.add_agent(Agent::build("end").with_provides(vec![Behavior::build("kept")]));
    t.add_agent(Agent::build("w").with_wants(vec![Behavior::build("a0")]));
    t
}

#[test]
fn an_answer_of_any_size_is_resolved_and_read_once_per_goal() {
    // As a tree, 2^60 goals. Anything that takes one path at a time does
    // not return.
    let t = ladder(60, "kept");
    assert!(t.resolved().goal("a0").is_satisfied());
    assert!(t.resolved().loops().is_empty());
    assert!(t.problems().is_empty());
    // The want, two goals for each step after the first, and the last.
    let promises = 1 + 2 * 59 + 1;
    for options in [ViewOptions::PLAIN, ALTERNATIVES] {
        let graph = promise_graph_with(&t, options);
        assert_eq!(graph.edges.len(), promises);
        let trail: Trail = walked_want(&t, "w", "a0", options);
        assert_eq!(trail.promise_count(), promises);
    }

    // Not kept: the one cause, by both ways into it.
    let t = ladder(60, "nobody");
    let rows = query::unsatisfied(&t, ViewOptions::PLAIN);
    assert_eq!(rows.len(), 1);
    let causes: Vec<&str> = rows[0].causes.iter().map(|c| c.behavior.as_str()).collect();
    assert_eq!(causes, ["nobody", "nobody"]);
}

#[test]
fn an_answer_written_out_doubles_with_every_step() {
    // The size left alone: a printed answer has a line for each path. See
    // "The slow shapes" for where that starts to hurt.
    let lines = |steps| {
        let r = ladder(steps, "kept").resolved().goal("a0");
        r.to_strings_compressed(false).len()
    };
    assert_eq!([4, 5, 6, 12].map(lines), [8, 16, 32, 2048]);
}

#[test]
fn a_collective_whose_promise_grows_without_end_is_folded_as_written() {
    // Folding `a` into `s` used to go through `up`'s conditions a thousand
    // times: for the first, a thousand conditions on `b`, each longer than
    // the last and each resolved; for the second, names no machine can hold.
    // Now resolution goes through them as it does unfolded: the first stops
    // at the depth cap, the second at a name too long to read.
    for (longer, over) in [
        ("{{x}}x up", &[][..]),
        ("{{x}}-{{x}} up", &["b", "x up"][..]),
    ] {
        let mut t = Tracker::new();
        t.add_agent(Agent::build("a").with_provides(vec![
            Behavior::build("b").with_conditions(vec!["x up".into()]),
            Behavior::build("{{x}} up").with_conditions(vec![longer.into()]),
        ]));
        t.add_agent(Agent::build("w").with_wants(vec![Behavior::build("b")]));
        t.add_superagent(SuperAgent::new("s".into()).with_agent("a"));
        assert!(t.folds_collectives());
        let mut behaviors: Vec<String> = t.get_working_behaviors().into_iter().collect();
        behaviors.sort();
        assert_eq!(behaviors, ["b", "x up"]);
        assert!(!t.resolved().goal("b").is_satisfied());
        let over: Vec<SetProblem> = (over.iter())
            .map(|b| SetProblem::OverWorkLimit(b.to_string()))
            .collect();
        assert_eq!(t.problems(), over);
    }
}

#[test]
#[ignore]
fn no_contract_is_slow() {
    if let Ok(n) = std::env::var(ONE) {
        let read = contract::read(&contract(n.parse().unwrap()));
        assert!(read.is_valid(), "{:?}", read.problems);
        resolve(read.items);
        return;
    }
    let (mut slow, mut killed) = (0, 0);
    for n in 0..CONTRACTS {
        let start = Instant::now();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "--nocapture"])
            .arg("resolve::slow_contracts::no_contract_is_slow")
            .env(ONE, n.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let ended = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break Some(status);
            }
            if start.elapsed() > LIMIT {
                child.kill().unwrap();
                break None;
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        let took = start.elapsed();
        let said = child.wait_with_output().unwrap().stderr;
        let said = String::from_utf8_lossy(&said);
        assert!(ended.is_none_or(|s| s.success()), "contract {n}:\n{said}");
        if took > SLOW {
            slow += 1;
            killed += usize::from(ended.is_none());
            let ms = took.as_millis();
            println!("contract {n}: {ms} ms\n{said}{}", contract(n));
        }
    }
    println!("{CONTRACTS} contracts, {slow} slow, {killed} of them stopped");
    assert_eq!(killed, 0);
}
