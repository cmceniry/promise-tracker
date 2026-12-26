# Promise Tracker

A visualization tool for Promise Theory contracts, built entirely in Rust.

**Status**: Work in Progress
**Language**: Rust (100%)
**Architecture**: Cargo workspace monorepo

## Quick Start

Two-shell development workflow:
```bash
# Shell 1: API server (port 8080)
just run-dev

# Shell 2: Frontend dev server (port 3000)
just dev-leptos
```

## Project Structure

```
promise-tracker/
├── src/           # Core library - domain logic (Tracker, Agent, Behavior, Resolution)
├── api/           # REST API server (Axum + Tokio, port 8080)
├── cli/           # Command-line interface
├── store/         # Contract store: the files on disk, one walk, no link followed
├── frontend/      # Leptos web UI (WASM, compiles with Trunk)
├── samples/       # Sample contract YAML files (local only; not tracked in git)
├── examples/      # Larger example contracts (e.g. kubernetes/)
├── docs/design/   # Design docs: the decisions already made
├── .agents/       # Agent Skills (see Agent Instructions)
└── .justfile      # Build automation commands
```

## Build Commands

```bash
just build-backend    # Build API server (release)
just run-dev          # Run API in dev mode
just build-leptos     # Build frontend (release)
just dev-leptos       # Run frontend dev server
just test-page        # Test what the page draws, in headless Chrome
```

## Key Components

### Core Library (`src/`)
- `lib.rs` - Module declarations, the re-exports (`Tracker` among them) and
  the tests that go through `Tracker` (those that ask only about assembly are
  in `assembly.rs`)
- `assembly.rs` - Private: `assemble` makes the working agents from the
  declared items (`Declared`) and the fold choice, and with them the
  `Membership` graph, which the tracker keeps: built once from the items, it
  answers every question about who is in which collective, through one walk,
  and what a member or an instance's base names, through one lookup (`named`).
  `Written` holds every promise and want as declared, and which of them each
  working promise and want came from; `Tracker::promise_writers` and
  `non_ground_wants` read it (see `docs/design/assembly.md`)
- `tracker.rs` - The `Tracker` struct: loading contracts, calling `assemble`,
  the accessors over the working agents and the whole-contract validation
  checks; `problems()` is the one list of those checks (`SetProblem`s, in a
  fixed order). Its fields are private; the crate reads the working agents
  through `each_working_agent()` (in name order) and `working_agent(name)`
- `components/pattern.rs` - Parameterized names: `match_ground` (a pattern
  against a concrete name) and `unify` (two-sided, for declared variables,
  with the "wording must correspond" rule in one private type)
- `resolve/` - Resolution logic (who provides what). `mod.rs` holds the result
  types (`Resolution`, `Offer`) and the plain-text printer the tests compare
  with (`to_strings_compressed`), `descent.rs` the descent
  (`resolve_goal`, cycles), `readings.rs` a promise's conditions read as
  groups of readings, `search.rs` the candidate search. `tracker.resolved()`
  (`view.rs`) is the one way to ask: `goal(name)`, `want(agent, want)`,
  `wants()`, `loops()`, `over_work_limit()`, `kept_not_in_full()`, and for
  the crate only `goal_and_ran_out`, `conditions` and `unnamable`; `Tracker`
  has no resolving methods of its own.
  The memo (settled goals, search answers, loops) belongs to the tracker,
  is shared by clones and dropped by `rebuild`; each stored answer keeps its
  height so the depth cap gives the same answer whatever was asked first.
  `wants()` is the one way to read every want
  resolved: one entry per agent and want, by agent then want, built once and
  kept in the memo; readers iterate it rather than walk agents and `goal`.
  One question (a goal or want asked from an empty stack) runs until 256
  descents have finished unstored (`MAX_QUESTION_WORK`): a goal on a
  loop or over the depth cap is never stored, and is otherwise descended
  again on every path to it. Past that the question stops; a goal not kept
  by then is marked (`Resolution::is_over_work_limit`), a kept one never.
  The check comes before the memo lookup, so the answer is the same cold or
  warm. Each candidate search (empty stack) has its own allowance by the
  same rule; a goal not kept that relied on a search that ran out is marked
  too. Both walks refuse, first, a goal over 4096 bytes (`MAX_GOAL_LEN`,
  variables renamed): it is marked, not stored, counts as one of the 256,
  and its siblings are still resolved. `Condition::fill` (`condition.rs`) is
  the one step by which resolution puts values into a condition; one too
  long is never built, only a short name (`… (N bytes)`) that the answer
  shows and that names no behavior.
  The checks on the way into a goal, a gathered row or a search node (out of
  work, too long, loop, depth cap, memo) are in one function, `guard`
  (`descent.rs`); a new check goes there.
  `over_work_limit()` lists the marked behaviors and wants, and
  `kept_not_in_full()` the kept ones with something under them a limit
  stopped (an in-process flag on `Resolution`); `loops()` gives the loops met
  before the limit (see `docs/design/resolved-view.md`)
  `Resolution::without_unneeded_alternatives` is the one rule behind the
  "Fold: Unneeded alternatives" display option (`--fold-alternatives`): at
  every depth, a behavior that is kept loses its offers that are not kept,
  each with everything it rests on; a behavior nobody keeps keeps them all.
  Display only (see `docs/design/fold-alternatives.md`).
  A resolution reads as a tree, but copies of an answer share their offers
  (`Arc`), so it is held once per goal. A reader that gathers something walks
  each `Resolution::answer_id` once; only what writes the tree out walks every
  path. `slow_contracts.rs` (tests only) holds the slow shapes and an
  `#[ignore]` generator that looks for more (see `docs/design/resolved-view.md`,
  "The slow shapes")
  `Offer::promise()` is the declaration that made an offer, and
  `Resolution::gap()` why a goal has no offers (`Gap`: unpromised, loop,
  too deep, work limit, unfound, waiting), set where resolution decides it
  (in-process only; see `docs/design/self-explaining-resolution.md`)
- `query.rs` - Inventory queries as data: an agent's provides, a behavior's
  providers/consumers, unsatisfied wants with leaf causes (each read from
  the empty resolution's `gap()`, nothing worked out again: a condition
  still holding a variable is `CauseKind::Unfound`, naming the variable and
  any promise that only held for any value; a want that stopped at the
  work limit gets `CauseKind::WorkLimit` first, and a goal the limit stopped
  is not a cause), unused promises. A promise's conditions are judged by
  its own offers in the resolution of the behavior it keeps (resolved
  apart only when that question ran out of work and the promise has no offer,
  one resting on a condition so marked, or offers saying that readings of it
  were passed over, `Offer::has_readings_passed_over`).
  `ViewOptions::fold_alternatives` drops promises that are not held, for a
  behavior something else keeps, from a behavior's providers and an agent's
  provides; unsatisfied and unused ignore it
- `marks.rs` - Where substituted values sit in behavior names, for the "Mark:
  Bound values" display option (labels only, never identity): by agent and
  name for the Overview graph, and by want, by one promise and by one
  promise's condition for the Inventory and CLI rows, from the promises that
  made each goal's offers. A trace carries its own
  spans; the text and sequence views take them off the resolution
- `display.rs` - `ViewOptions`, and the one place that orders what the options
  do. The views of one resolution (`diagram.rs` `Sequence`, `text.rs` `Tree`,
  `trace.rs` `Trail`) are `ChainView`s, taken through `walked`, `folded` and
  `labelled` (`shown` in one call); a view memoizes each stage on `for_walk`,
  `for_fold` and `for_labels`. Names stay plain, with their spans beside them,
  until the labels are written. The Overview, which draws every want and the
  reader's groups, has the same stages as `graph_walked`, `graph_folded` and
  `graph_labelled`; `marks_for` gives the `Marks` it and the Inventory's rows
  are labelled from, None while marking is off. The Inventory's lists keep
  their own order, in `query.rs` (see `docs/design/display.md`)
- `promise_graph.rs` - The Overview's graph before any fold but the
  alternatives: every want of the tracker followed down, with a line for each
  promise from the agent that needs it to the one that makes it, a "missing"
  node for a behavior with no offers, and the unsatisfied wants
- `fold.rs` - What takes lines off that graph: the groups the reader drew
  (`GroupSpec`), self promises, then bundles, and how much it took
  (`FoldStats`). `mark` writes the marked labels
- `diagram.rs` - The Sequence view: a resolution as arrows in red and green
  boxes, written out as Mermaid
- `text.rs` - The Text view: a resolution as nested rows. `Tree::colorized`
  prints the same tree for the CLI's `check-unsatisfied`
- `trace.rs` - The Trace: a want's resolution with each promise placed once, as
  cards in columns by depth. `wants` is the list to pick from
- `contract.rs` - The one reader of contract text: `contract::read(text)`
  gives a `Reading` of the items that read and located `Problem`s (document,
  line, column, snippet; `Syntax`, `NotAnItem`, `Semantic`). Empty documents
  are skipped; a syntax error ends the reading; `check_items` runs once.
  `reported()` is what a caller shows. No filesystem access (see
  `docs/design/contract-reading.md`). `SetProblem` is a problem the loaded
  contracts have together, of eight kinds (membership cycle, unknown
  member, dangling base, non-ground want, unnamable variable, dependency loop,
  work limit, and a note, `is_note()`: kept but not looked at in full); its
  `Display` is the sentence and `heading(n)` its kind's heading
- `contract_path.rs` - The one rule for what a contract path is:
  `ContractPath::parse(text, mode)` and `DirPath::parse` give the path or a
  `NotAPath`, whose `Display` is the sentence shown. Its test is the one
  table of cases. No filesystem access (see
  `docs/design/contract-store.md`, "The name rule")
- `components/` - Domain models: `Agent`, `Behavior`, `SuperAgent`, `Item`

### API Server (`api/`)
- REST endpoints (served at the root, not under `/api`):
  - `GET /contracts` - list the base directory (JSON, or HTML for browsers)
  - `GET /contracts/{path}` - a contract's YAML, or a subdirectory listing.
    The path is asked the one name rule (`contract_path.rs`); one it
    refuses, or with a link at it or on the way, is 404, as if nothing
    were there. A capital in lowercase mode, or another spelling on disk,
    is 404 and says why
  - `PUT /contracts/{path}` - read (`contract::read`) and save a contract.
    The path is asked the same rule: `/`-separated segments of
    `a-z A-Z 0-9 - _ .`, none empty or starting with `.`, ending in `.yaml`
    or `.yml`. Any other path, one with a link at it, one under a link or
    a file, a capital in lowercase mode, or another spelling on disk is
    refused (400), nothing written.
    Answers HTML if `Accept` names `text/html`, else JSON if it names
    `application/json`, else plain text. A JSON error is
    `{"error": "<the plain sentence>"}`, plus `problems` (kind, document,
    line, column, message) for a refused contract
    (`docs/design/contract-reading.md` §8)
  - `GET /events?file=<path>&file=<path>&dir=<path>` - Server-Sent Events for
    followed contracts (`file`/`dir` repeatable; paths relative to
    `--base-dir` and asked the same rule, a `dir` as a directory path, so
    `dir=sub/` is refused, 400; `dir=` alone follows the whole base dir;
    a path with a link at it or on the way, or another spelling on disk, is
    refused, 400).
    One event per ~200 ms debounced batch, data:
    `{"added":[...],"changed":[...],"removed":[...]}` (sorted relative paths;
    `added` only for files under a followed `dir`). No history replay:
    clients refetch via `GET /contracts/{path}` on (re)connect. Implemented in
    `api/src/watch.rs` (notify + notify-debouncer-full; watches shared and
    refcounted across clients).
  - `GET /store` - the name mode, as JSON: `{"names":"lowercase"}` or
    `{"names":"as-written"}`
- The name mode (`NameMode`) is fixed and logged at start
  (`Contract names: …`). `--lowercase-names` gives lowercase anywhere: no
  `A-Z` in the rule, and a name on disk with a capital is passed by.
  Without it `find_name_mode` (`store/`) finds out in the base directory
  whether the file system tells case apart: as written if so, else
  lowercase. No switch the other way.
- Use following via http://localhost:8080 with `just run-dev`; the API serves
  `/events` itself (Trunk's :3000 proxy is best-effort).
- The contract store (#70, `docs/design/contract-store.md`): the crate
  `store/`, whose `Store` alone finds, reads and writes the server's
  contract files: `get`, `write`, `walk`, `reach`, and for the watcher
  `passed_by` and `directory_on_disk`.
  It follows no link, and asks the rule of every name on disk: a link or a
  refused name is not scanned, listed, served or followed, and the startup
  log and the watcher say `Passing by 'PATH': REASON`. The guard: a request
  or the watcher (`reach`, under `get` and `write`) reaches a path only as
  its directories list it, else `'a.yaml' is spelled 'A.yaml' on disk`. A
  run of questions shares its listings (`asking`), never past the run. No
  path map: the handlers ask the `Store`, and the server's one lock is for
  a contract's text. The watcher remembers each watch's contracts and
  compares the disk with them for each batch, and where events were lost.
  Left: #77. Read the doc before changing `store/` or `watch.rs`.
- Serves the frontend; dev mode proxies to Trunk (:3000)

### Frontend (`frontend/`)
- localStorage holds the cards. Every stored list goes through
  `utils/stored.rs`: one not read in full is held, not written over until
  the user discards what was not read (`held_strip.rs`)
- Key components: `contract_browser.rs`, `contract_edit_modal.rs`, `contract_grapher.rs`
- Reads contract text only through `contract::read`. `utils/validation.rs`
  writes what `reported()` gives, one problem per line:
  `validate_contract_content` (`Line N, column M: MESSAGE`, or `Document N:
  …` with no line; empty when valid) for the card and the modal, and
  `contract_error_detail` (the same, with the pointer) for the modal's
  expanded error. The graph and the card's names take the `items`. Stored
  cards are read again on load
- `contract_set.rs`: `ContractSet`, the loaded cards and the rules of the
  list, each with a host test: an id and a name (a filename or a server path,
  `answers_to`) are used once, a card's error follows its text, a followed
  card is not edited. The list and a `Contract`'s fields
  (`contract_set/card.rs`) are private to it. Views read `cards()` and call
  its operations, through `cards_signal.rs`; they write neither. What a user
  asks for gives `Result<_, Refused>`, a sentence the view shows. `load`
  puts right a stored list that breaks a rule, and `repaired_strip.rs` says
  once what it changed. A name is asked the core's rule in the server's
  mode, which `follow_sync.rs` hears from `GET /store` at load and before
  each connect. A card with a refused name is kept and marked; push and
  follow go by path (see `docs/design/contract-set.md`)
- `cycle_banner.rs`: the strip above each view reads `Tracker::problems()`:
  the two loop blocks, then a block for each other kind in the list, under
  the core's heading (a new kind needs no edit here); a note's block is in a
  calmer colour
- `blocked_strip.rs`: the strip under the tabs that names the cards holding
  back the graph (`follow::blocking_cards`: in error and not followed)

### CLI (`cli/`)
Commands: `agents`, `behavior`, `check-unsatisfied`, `provides` (alias
`who-provides`), `providers <behavior>`, `unused`, `simulate`, `validate`,
`schema`. The commands that show a simulation (`simulate`,
`check-unsatisfied`, `provides`, `providers`, `unused`) take one set of flags
matching the UI toggles (`DisplayFlags`): `--unfold` (SuperAgent members as
agents), `--fold-self`, `--bundle`, `--fold-alternatives`, `--mark-bound`. One
that changes nothing for a command is accepted, and its help says so.
`check-unsatisfied` prints a tree per distinct want, written from the Text
view's rows; `--summary`, which `--bundle` implies, lists unsatisfied wants
with leaf causes.
`validate` fails on a `check_items` problem; the other commands that read
contracts write `warning: FILE: DETAIL` on stderr and carry on.
`validate` also prints `Tracker::problems()`, the checks that need every
file: membership cycles, members that name no Agent or SuperAgent, dangling
instance bases, non-ground wants, declared variables that can be anything,
dependency loops, and goals not resolved in full. A goal kept but not looked
at in full is printed as `note: …` and does not fail the run. The CLI reads
files through `contract::read` and only formats what it returns.
A file or directory named with `-f` is taken as given, whatever it is called.
A directory is walked with the store's walk: inside it a dot-name, a link
and a name the rule refuses are passed by, with
`warning: PATH: passed by: REASON` on stderr for a link or a refused name.
`--mark-bound` wraps substituted values in `<>` (see
`docs/design/self-and-open-variables.md`). `--fold-alternatives` leaves out
offers that are not kept where another offer keeps the same behavior (see
`docs/design/fold-alternatives.md`).
`provides` / `providers` / `unused` / `check-unsatisfied --summary` are thin
printers over `src/query.rs`, which the UI's Inventory tab shares.

## Contract Format

YAML files with multi-document support:
```yaml
kind: SuperAgent
name: my-cluster
---
kind: Agent
name: web-server
provides:
  - name: http-service
wants:
  - name: database-connection
```

Key concepts:
- **Agent**: Entity that makes promises (provides) and has needs (wants)
- **SuperAgent**: Groups of agents with optional instances/tags
- **Behavior**: Named promises with optional conditions
- **`{{!self}}`** (or `{{!SELF}}`): in a behavior name, condition or want,
  replaced with the declaring agent's own name (the instance's name for an
  Instance, the member's for a SuperAgent member) before resolution
- **`forSome: [x]`**: on a promise (never a want), declares variables its
  conditions find values for, written plainly as `{{x}}`; a condition
  variable must be in the promise name or in `forSome`. Values are found by
  two-sided matching against promises outright or parameterized
  (`Pattern::unify`; with variables on both sides the wording must
  correspond; known limit: a segment of hand-written value and separators,
  like `{{app}}/east`, is wording, so the other side's variable cannot take
  `east` from it; write such a value through `{{!self}}` or an Instance
  binding). Conditions tied together by a shared variable form a group,
  read once per candidate value set; a promise's offers are one reading of
  each independent group, so with one group that is one offer per candidate,
  and with several the groups combine (at most 256 offers, chosen so every
  reading of every group appears, independent of condition order and
  variable names). A variable used by a single condition makes that
  condition one row gathering every match. Resolution stays concrete.
  Readings are capped at 256 per group (`MAX_CONDITION_READINGS`). The
  unsatisfied report says a goal was cut short, first
  (`CauseKind::CutShort`), when it is not kept, one of its groups was cut
  with nothing tried holding, and every group with nothing holding was cut
  or fails on a condition itself cut short. A declared variable only a holds-for-any
  promise answers is invalid (`validate`), unless its search ran out. The
  old `{{?x}}` is a validation error that spells out the rewrite. See
  `docs/design/self-and-open-variables.md` §3, §5

## Technology Stack

- **Backend**: Axum 0.7, Tokio, serde, serde_yaml
- **Frontend**: Leptos 0.7, wasm-bindgen, web-sys, gloo-net
- **CLI**: clap 4.0, colored

## Known Issues

- Little tests what the page draws: `just test-page` covers the Overview's
  messages, the edit modal's error and name field, the panel toolbar, the
  strip for repaired cards and a refused name's mark. The rest, and how the
  graph is drawn, is only checked by hand in a browser
- No CI: nothing runs the tests but whoever makes a change

## Testing

Run tests:
```bash
cargo test                    # All workspace tests
cargo test -p promise_tracker # Core library only
cargo test -p api             # API tests only
cargo test -p promise_tracker_store # The contract store only
just test-page                # The page, in headless Chrome
```

Tests are inline in source files using `#[cfg(test)]` modules, but for the page
tests in `api/tests/page.rs`: a Rust test starts the built server and drives
the whole page in headless Chrome (`headless_chrome`), so it sees layout too.
They need an installed Chrome and the network (the page's CDN), so `cargo test`
lists them as ignored. Run them when the frontend changes, or something in the
core that it shows, and add one for a fix that only shows in the page.

## Data Flow

```
YAML Contract → contract::read() → Tracker.add_items() → Agent/SuperAgent creation
             → tracker.resolved().goal() → Resolution (who provides what)
             → Diagrams/Queries
```

## Agent Instructions

This file is the one always-loaded instruction file for every coding agent.
Codex, Antigravity and GitHub Copilot read `AGENTS.md` directly; Claude Code
reads it through `CLAUDE.md`, which is the single line `@AGENTS.md`. Keep this
file under 24,000 bytes, the tightest limit among those agents.

Workflows are Agent Skills in `.agents/skills/<name>/SKILL.md`. Claude Code
reads project skills only from `.claude/skills/`, so `.claude/skills/<name>`
is a relative symlink to `../../.agents/skills/<name>`. Edit a skill under
`.agents/skills/`, and never replace a symlink with a copy: copies drift.
A skill that must only run when asked sets `disable-model-invocation: true`
and, for Codex, `allow_implicit_invocation: false` in `agents/openai.yaml`.

- `implement-issue`: plan, implement, verify and commit one GitHub issue
  (`/implement-issue 12`; `$implement-issue 12` in Codex)

### Git

- Commit straight to `main`. No side branches; the history is linear.
- Commit only when asked. Pushing is a separate step, done only when asked.
- A subject starts with `(feat)`, `(bug)` or `(chore)`, then lowercase text,
  usually naming the area first:
  `(bug) readings: tied groups ordered by what they came to`.
- When a change alters something this file or a doc under `docs/design/`
  describes, update it in the same commit.

### Rust

- Run the tests of every crate a change touches (see Testing).
- Building or testing `api` runs Trunk through `api/build.rs`, so it needs
  Trunk and the `wasm32-unknown-unknown` target installed.
- The tree is not rustfmt-clean: `cargo fmt --check` reports differences in
  files nobody is changing. Do not run `cargo fmt` over the workspace as part
  of a change; format only the code you touch.

### Issues and design decisions

- Work is tracked in GitHub issues (`cmceniry/promise-tracker`). A larger
  piece is a parent issue with sub-issues, and a sub-issue says which others
  it comes after.
- `docs/design/*.md` records decisions already made. Read the ones a change
  touches and do not re-litigate them. If a change has to contradict one, say
  so and amend the doc in the same commit.
