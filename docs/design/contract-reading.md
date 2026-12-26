# Reading a contract

**Status**: Decided (issue #15); implemented in #16 to #21
**Date**: 2026-11-29

## Goal

The core library owns reading a contract: text in, items and located
problems out, plus one list of the problems a set of contracts has together.
The CLI, the server and the editor format what it returns (issue #4).

Before this, the text was read six times in four crates, and the copies
disagreed. This document records the rule chosen for each disagreement.
`check_items` (`src/validate.rs`) stays the one per-document semantic pass,
and the checks that need every file stay on `Tracker`
(`parameterized-behaviors.md` §5.6).

## What the copies did

Issue #4's table was written from the code's comments. Probing the code at
56ca305 gave a different picture in three places:

- No reader accepted an empty file. serde_yaml yields one empty document for
  `""`, and `Item` rejects it: `cli validate` printed
  ``empty.yaml:1:1: missing field `kind` `` and exited 1, and the server
  answered 400. Only the editor accepted blank text, by a special case
  ahead of the loop.
- "Contract must contain at least one Agent, SuperAgent or Instance" could
  not be reached, in the server or the editor: the loop before it always
  failed first.
- The graph did not draw a half-typed contract. It reads only cards whose
  stored error is empty. Its lenient reading was reached from the card
  summary of a card in error and from the name check when a SuperAgent card
  is made from a selection.

A trailing `---`, and an empty document between two others, were errors in
the CLI, the server and the editor.

## Decisions

### 1. Empty documents and the empty contract

A document with nothing in it (empty, blank, comments only) is skipped. It
is not a problem and gives no item.

Text with no items is an empty contract. It is valid everywhere: `cli
validate` prints nothing for it and exits 0, the editor accepts it, and
`PUT /contracts/{path}` saves it. No reader has a rule of its own for it,
and the "at least one" sentence goes.

| Text | Before | After |
|---|---|---|
| empty or blank | CLI and server: ``missing field `kind` ``; editor: valid | valid, no items |
| comments only, or a bare `---` | ``missing field `kind` `` in all three | valid, no items |
| an item, then a trailing `---` | ``missing field `kind` `` in all three | valid, one item |
| an empty document between two items | ``missing field `kind` `` in all three | valid, two items |

A document that has content but is not an item (a string, a list, a mapping
with no `kind`) is still a problem.

### 2. One reading, read strictly or leniently

The reader is called one way and returns one result: the items of every
document that read, and the problems.

- A document that is not an item gives a problem, and reading goes on to the
  next document.
- A YAML syntax error gives a problem and ends the reading. After one,
  serde_yaml's document iterator yields the same error forever; the reader
  is the one place that knows this.
- `check_items` runs once, on the items that read. Its problems follow the
  reading problems.
- A problem carries the number of its document, counted from 1 over every
  document in the text (empty ones included), and its line and column where
  serde_yaml gives one.

The reader is `contract::read` (`src/contract.rs`, #16):

```rust
pub fn read(text: &str) -> Reading;

pub struct Reading {
    pub items: Vec<Item>,        // every document that read, in order
    pub problems: Vec<Problem>,  // reading problems in document order, then check_items problems
}
impl Reading {
    pub fn is_valid(&self) -> bool;          // no problems
    pub fn reported(&self) -> Vec<&Problem>; // the first reading problem alone, or, with none,
                                             // every Semantic problem
}

pub enum ProblemKind { Syntax, NotAnItem, Semantic }

pub struct Problem {
    pub kind: ProblemKind,
    pub document: usize,          // from 1, counting empty documents
    pub line: Option<usize>,      // where serde_yaml gives one; never for Semantic
    pub column: Option<usize>,
    pub message: String,          // serde_yaml's " at line N column M" removed
    pub detail: String,           // exactly as serde_yaml or check_items wrote it
    pub snippet: Option<String>,  // the three-line caret pointer
}
```

A document that is only `null` or `~` counts as empty, like a blank one.
Text that is all spaces, tabs and line ends is blank even where it holds a
tab, which libyaml alone would call a syntax error. Other white space (a
no-break space, a form feed) is content.

A strict reader asks whether there are problems. A lenient reader takes the
items and ignores the problems. The graph and the card summary are lenient
readers of the same result, not a second way of calling the reader.

**What each caller shows.** The result can hold a problem for every bad
document. The CLI, the server and the editor show what `reported()` gives:
the first reading problem only, as they did before, so no output changes on
this account; or, when there is no reading problem, every `check_items`
problem. Showing more is a later choice.

In the CLI a reading problem is the error that stops a command. A
`check_items` problem does not stop the reading, and is shown as follows:

| Command | On stderr, per problem | Then |
|---|---|---|
| `validate` | `FILE: DETAIL` | counts it, and exits 1 |
| `agents`, `behavior`, `check-unsatisfied`, `provides`, `providers`, `unused`, `simulate` | `warning: FILE: DETAIL` | loads the items and carries on |

The warnings come in the order the files are read, which is sorted by path.
They change neither stdout nor the exit code. `schema` reads no contract.

### 3. The problems a set of contracts has together

One list in the core holds eight kinds, in this order:

| Kind | Asked of | `cli validate` before |
|---|---|---|
| collectives that contain each other | `Tracker::membership_cycles` | reported |
| a collective's member that names no Agent and no SuperAgent | `Tracker::unknown_members` | not reported |
| an Instance base that names nothing | `Tracker::dangling_instance_bases` | reported |
| a want that names no one behavior | `Tracker::non_ground_wants` | reported |
| a `forSome` variable that can be anything | `Tracker::unnamable_variables` | reported |
| a circular dependency | `resolved().loops()` | not reported |
| a goal not resolved in full | `resolved().over_work_limit()` | reported |
| a goal kept, but not looked at in full | `resolved().kept_not_in_full()` | not reported |

The list is `Tracker::problems()`. It asks the eight checks in the order of
the table, and keeps each check's own order. Each entry is a `SetProblem`,
whose `Display` is the sentence and whose `heading(n)` is the heading for `n`
problems of its kind:

```rust
// src/contract.rs
pub enum SetProblem {
    MembershipCycle(Vec<String>),
    UnknownMember(UnknownMember),   // collective, member, is_instance
    DanglingBase { instance: String, base: String },
    NonGroundWant { agent: String, want: String },
    UnnamableVariable(UnnamableVariable),
    DependencyLoop(Vec<String>),
    OverWorkLimit(String),
    KeptNotInFull(String),
}

impl SetProblem {
    pub fn is_note(&self) -> bool;
    pub fn heading(&self, n: usize) -> String;
}

// src/tracker.rs
impl Tracker {
    pub fn problems(&self) -> Vec<SetProblem>;
}
```

Adding a check means a variant, its sentence, its heading and its line in
`problems()`. No caller has to be edited: the CLI prints the sentences, and
the strip (decision 4) shows a block for whatever kinds the list holds. Only
the two loop kinds are named by a caller, the strip, which writes their
explanations and chains.

Issue #4 lists four; the seventh was added by #23, the last by #32, the second
by #53 (`assembly.md`, A reference that names nothing), and the sixth is
decided here.

**The last kind is a note** (`is_note()`, true for it alone). The goal is kept
and the simulation's answer stands; only other ways it is kept, or loops, may
not be shown (`resolved-view.md`, The work limit). `cli validate` prints it on
stderr as `note: SENTENCE` and does not count it, so a contract with nothing
else passes.

**A dependency loop is a validation problem.** `cli validate` prints a line
for each loop and exits 1, where it used to pass. The editor already showed
a loop as an error; now the two agree. The line, for `b1` needing `b2` and
`b2` needing `b1`:

```
circular dependency: b1 -> b2 -> b1; these promises depend on themselves, so nothing can keep them
```

`loops()` gives every loop resolution met, including one on a behavior that
another promise keeps anyway. Such a contract fails `validate` too. That is
accepted.

Each entry of the list carries its kind, what it is about (the names in a
cycle, the instance and its base, and so on) and its sentence. The sentences
for the five kinds `cli validate` already printed are the ones it printed.
The checks themselves do not move.

### 4. Where the editor shows them

In the strip above the views that holds the two loop blocks today. Those two
blocks keep their headings and explanations. Each other kind in the list
gets a red block of the same weight: its heading, then the core's sentences,
five shown and "and N more" after that. The strip reads the core's list,
asks no check itself and names no kind but the two loops. A block of notes
(`is_note()`) is the exception to the red: it is drawn in a calmer colour,
since the simulation's answer can be trusted.

### 5. What the server does with them

Nothing. `PUT /contracts/{path}` judges one file, and a base may live in
another, so these checks cannot refuse a save. The server never builds a
tracker over its base directory; the clients do, and they report these
problems. There is no endpoint and no log line for them.

### 6. Kinds the card summary accepts

`Item` accepts `Agent`, `SuperAgent` and `Instance`. `Component`,
`Collective` and a missing `kind` are rejected, yet the card summary listed
names for all three.

The summary lists the names of the items the reader returned, the same items
the graph draws. A card holding only `kind: Component` lists no names and
shows its error. A card with one good document and one bad one lists the
good one.

### 7. The legacy wasm binding goes

Nothing in the repository uses `wpt`, and nothing outside it is known to.
#21 deleted the crate, its workspace entry, the `just build-wasm` recipe,
the Dockerfile line, the devcontainer's `wasm-pack` install and the mentions
in `AGENTS.md` and the design docs. The readers to keep in step are five.

### 8. What the server answers (#19)

`PUT /contracts/{path}` reads the text with `contract::read` and refuses it
when there is any problem. It reports what `reported()` gives. The answer
takes one of three forms, chosen by `Accept`:

- HTML when it names `text/html`. This is checked first, as before.
- JSON when it names `application/json`.
- Plain text otherwise.

The plain and HTML answers keep their form and their sentences. Only the
rule of decision 1 changes what is rejected. The sentence is
`Validation error: YAML parsing error: DETAIL` for a reading problem, where
`DETAIL` is serde_yaml's own text, with its `at line N column M` wherever
serde_yaml wrote one. For `check_items` problems it is
`Validation error: Invalid content: DETAIL`, one `DETAIL` per line, each as
`check_items` wrote it.

In JSON every error is an object whose `error` is the plain sentence. That
covers bad UTF-8 (400), text that is refused (400), a path that is refused
(400) and a disk failure (500). Refused text adds `problems`, in the order
of `reported()`; `line` and `column` are null where there is no place, and
`message` has the place removed:

```json
{"error": "Validation error: YAML parsing error: provides[0]: unknown field `bogus`, … at line 5 column 5",
 "problems": [{"kind": "not-an-item", "document": 1, "line": 5, "column": 5,
               "message": "provides[0]: unknown field `bogus`, …"}]}
```

`kind` is `syntax`, `not-an-item` or `semantic`. A save that works answers
plain text, even when JSON is asked for.

The path is looked at after the text (#72; the rule is in
`contract-store.md`). The sentence for a refused path is
`Cannot save contract: REASON`, and nothing is made or written. For a disk
failure it is `Failed to save contract: DETAIL`.

The editor asks for JSON when it pushes a contract. On a failure it shows
the server's `error`, else the body's text, else the status line.

At startup the server reads every contract and logs each invalid one as
`Contract ID is invalid: SENTENCE`, then
`Found N invalid contract(s); they are served as they are` when there are
any, and `Serving N contract(s), M valid`. The old log said invalid contracts
would not be served, but `GET` always served them. It still does: the editor
must fetch a broken file to show it and fix it. A file that cannot be read at
all is logged as `Failed to load contract ID: …` and is in neither count:
`GET` cannot serve it, and answers `500` (`contract-store.md`, "Refusals").

### 9. How the editor writes a problem (#20)

The editor writes what `reported()` gives, one problem per line, on the
card, in its badge's tooltip and in the edit modal. It has no rule of its
own: blank text, an empty document and the "at least one" sentence are all
left to the reader. A failed push shows the server's sentence (decision 8),
also one problem per line.

- A problem with a place is `Line N, column M: MESSAGE`, where `MESSAGE` has
  the place removed.
- A reading problem with no place is `Document N: DETAIL`. `Document N` is
  written only then.
- A `check_items` problem is written as `check_items` wrote it. It names its
  item itself.

The edit modal's expanded error and its "server copy is invalid" block put
the CLI's three-line pointer under a located problem:

```
Line 8, column 5: provides[0]: unknown field `bogus`, expected one of `name`, `comment`, `forSome`, `conditions`
  |
8 |     bogus: 1
  |     ^
```

The card, the tooltip and the modal's one-line summary show the sentence
without the pointer. The summary cuts a long first line by characters.

For a problem with a whole document, such as a missing `kind`, serde_yaml
gives the place the document's content starts: line 1, column 1 for text
that begins with it. The editor writes that place, as the CLI does. The
pointer is left out when the line is past the end of the text.

A card's error is stored with it in the browser. On load every stored card
is read again, so a card saved by an older build shows this build's verdict
in this build's words. A parked server copy is judged as following judges
it: one that now reads becomes the content, and so does a bad one when the
stored content no longer reads. A card that was valid only by the editor's
old blank rule (a no-break space alone) is now in error and, if it is not
followed, holds back the graph until it is fixed or deleted.

The graph and the card's names take the reader's items. Before, both read
each document as a YAML value first, so they dropped an item the editor
called valid when its name was not a string (`name: 5`, `name: null`), and
dropped every document after one with a duplicate key. An item with such a
name is now drawn and listed, under the name the reader gives it (`5`,
`null`). The documents after a duplicate key are listed, and drawn when the
card is valid.

The strip's other blocks (decision 4) have counted headings, as the loop
blocks do, in the order of `problems()`. The core gives every heading
(decision 3):

| Kind | One | More |
|---|---|---|
| `UnknownMember` | Member names no Agent or SuperAgent | N members name no Agent or SuperAgent |
| `DanglingBase` | Instance base not found | N Instance bases not found |
| `NonGroundWant` | Want names no one behavior | N wants name no one behavior |
| `UnnamableVariable` | Variable can be anything | N variables can be anything |
| `OverWorkLimit` | Behavior not resolved in full | N behaviors not resolved in full |
| `KeptNotInFull` | Behavior kept, but not looked at in full | N behaviors kept, but not looked at in full |

The two loop blocks keep their headings, explanations and chains, and the
"Mark: Bound values" option on the dependency chains.

## Where the rules are tested

In the core, at its interface (`src/contract.rs`): the table of contract
texts and the problems expected of each, the tests of `reported()`, and the
sentences and headings of the set problems.

A caller's tests do not assert these rules again. They hold one case for
each kind of problem the caller words differently, and assert only the
caller's own wording around what the reader returned: the CLI's
`FILE:LINE:COL` and `warning:` lines, the server's sentence and JSON fields,
the editor's `Line N, column M` and `Document N`. The words of a problem are
taken from `contract::read` or `SetProblem`, not spelled out, so a change to
a rule above is made and tested in the core. What is a caller's own, such as
where the CLI stops or which names a card lists, it still tests itself.

## The order of the parts

| Step | What |
|---|---|
| #15 | these decisions |
| (own commit) | the CLI test that read the untracked `samples/` carries its own contract |
| #16 | the reader: text in, items and located problems out |
| #21 | `wpt` removed |
| #17 | the list of set-level problems |
| (own commit) | `cli validate` reads its files in sorted order, so its output is the same every run |
| #18 | the CLI formats what the core returns |
| #19 | the server formats what the core returns |
| #20 | the editor, graph and card summary use the reader; the strip reads the list |

#21 moved up from last: with `wpt` gone, #17 to #20 have nothing of it to
keep building.
