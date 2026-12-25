# The loaded contract set

**Status**: Built, but for the name mode, which waits for #76. #58 decided
it; #59 and #61 to #64 built it
**Date**: 2026-12-25

## Goal

One module in the editor owns the list of loaded contracts (the cards) and
the rules of that list. Every writer calls a named operation, and none sets a
field of a card. An operation that will not do what it was asked says why,
and the view shows the sentence.

This records what issue #58 decided, so that the parts that follow do not
reopen it. Names of functions and their arguments may change; what an
operation does, what it refuses and what it says do not.

It is step 1 of #57. Step 2, the order of following's steps, is decided
apart (#65) and is built on these operations.

## Why

The cards were a bare signal holding a list. Twenty places wrote it, in
`app.rs`, `contract_carder.rs` and `follow_sync.rs`, and each applied the
rules it remembered: a card's error was read from its text in some writes
and left empty in others, a filename was set in nine places and checked in
three, and two cards for one server file could be made by a write that
landed after a wait. No rule had one place, and none had a test. #59 made
each write a named function with a test of what it did, and #61 put the
rules in those functions. Since #64 the signal holds the set, and the list
and a card's fields are private to it.

## The shape

- **A type that holds the list privately**: `ContractSet`, in
  `frontend/src/contract_set.rs`, beside `follow.rs`. It is plain data. It
  names nothing of Leptos, `js_sys` or `web_sys`, so every rule has a test
  that runs with `cargo test -p promise_tracker_frontend`. A card, `Contract`,
  is in a child of that module, `frontend/src/contract_set/card.rs`.
- **The app keeps it in one signal.** Views read the cards from it and call
  its operations, through the two functions of `frontend/src/cards_signal.rs`:
  `ask` for what a user asks, `land` for what following does. An operation
  that is refused changes nothing, and nobody is notified.
- **Storage stays at the edge.** `app.rs` loads the stored list through
  `utils/stored.rs` and saves the cards on every change, as now. What is
  stored does not change: a JSON list of cards under `contracts`. A new field
  of `Contract` is `#[serde(default)]`, so a list stored by an older build
  loads.
- **Ids and random names are passed in** to every operation that makes a
  card: an id as a `String`, a source of random numbers for a name, as
  `followed_card` and `superagent_from` already take theirs. The set picks
  the name, since only it knows which are free.
- **The simulations are passed in.** They are a list of their own, with
  their own storage key and their own limits (`app.rs`). The set reads them
  where a rule needs them and owns none of it.
- **Order is the set's.** A new card goes last. Putting the list in the drag
  order is an operation.
- **A card is read-only outside the set.** The set gives out `&Contract`
  only, so nothing else can change a card it holds. `Contract`'s fields are
  private to the set's module, and read through accessors. `err` has one
  writer, private to the set, which reads the text.
- **Seven functions of `follow.rs` change a card or the list** and stay
  there for step 1, called by the set: `apply_server_text`, `begin_follow`,
  `end_follow`, `followed_card`, `remove_vanished`, `release_uncovered` and
  `recheck_stored`. They write a card through methods visible to the crate
  and marked as theirs, which become private when they move in step 2.
  `followed_card` calls the set's constructor, so no `Contract {` literal is
  left outside the set's module and tests.

Dropped: *a handle made of signals*, as `FollowSync` is. Its rules could
only be tested in a browser. And *the set owning the simulations*: adding
and removing one would become its operations, with the A to E limits, which
is more than the list of cards and its rules.

## Names

A card has two names. Which one names it depends on where it is asked: the
views and the operations say its id, the user and the server its filename.
Both hold everywhere.

- **A card's id is unique.**
- **A card's full filename, path included, is unique.**
- **A name is taken if it is any card's filename or server path.** So at
  most one card answers to a server path, and no card can be named `b.yaml`
  while another card came from `b.yaml`. Following can then land a text on
  one card, and a card's comparison with the server (at its server path,
  else its filename) never looks at a file another card came from.
- **A card's own names are not taken against it.** A card that came from
  `a.yaml` and was renamed `b.yaml` can be renamed back.
- **Filename and server path stay two fields.** The diff needs where a card
  came from: a renamed card is compared with the server at its server path,
  and a name that differs from it is part of "differs"
  (`check_filename_diff`).
- **The trimmed name is the name.** It is what is compared and what is
  stored. (The modal checked the trimmed name and stored the untrimmed one.)
- **Names are compared as written.** Case is the name mode's business
  (below), not this rule's.
- **The form of a filename is the name rule's** (`contract-store.md`, done
  for the editor in #76). The set asks it and does not own it. Until #76 the
  rule is `validate_filename`.
- **An empty filename takes nothing and is never taken.** A save with an
  empty name gets a random one (`save_edit`), so a stored card that has none
  gets a name the next time it is saved.

One read answers "who has this name": `answers_to(name)`, the card whose
filename or server path it is. There is at most one. Following asks it, and
no longer compares `server_path` itself.

A random name is tried until one is free. If none is after the tries, the
set takes the first free of `name-2.yaml`, `name-3.yaml` and so on, as it
does at load (below). It asks no clock.

## A name already taken

A card is not made under, or renamed to, a name that is taken. The operation
is refused and the view says so. A server file whose path is a local card's
filename *is* that card: no second card is made, the card's diff against the
server shows how the two differ, and following adopts it.

| Write | A card already answers to the name |
|---|---|
| a rename in the modal | refused |
| an upload | refused, as before |
| a card loaded from the server browser | refused. The card that has the name already compares itself with the server at that path |
| following a file from the server browser | that card starts following, with the confirm following already uses when the text differs |
| following a directory | that card is adopted: confirm if the text differs, and Cancel excludes it (`follow-server-files.md`, Implementation notes) |
| a file that appears later under a followed directory, or in the listing made on reconnect | left alone, and no second card. A listing made on reconnect never adopts |

Following tolerated two cards of one server path: a refetch landed on every
card of a path, and tests in `follow.rs` built such lists. Those tests
changed with #61 (one that only names the stream's files still builds such
a list, and says so), and `follow-server-files.md` now says of every write
what it said of following's: no file gets two cards.

**A card that answers to two listed files follows its server path.** A card
that came from `a.yaml` and was renamed `b.yaml`, in a directory that holds
both, is adopted at `a.yaml`. Its name goes back to `a.yaml`; `b.yaml` then
has no card and gets one, as any file under a followed directory does:
whoever adopted the card asks for it at once, as for any name or server
path a card gives up when it starts to follow. (A name given up another
way, by a rename or a delete, is found by the next listing of the directory
or the file's next change.) A card is adopted by its filename only when the
listing does not have its server path. If it has it but the path is
excluded, the card is left alone, and no card is made for `b.yaml` while
the card keeps that name. Where a
card came from is what following has always matched on, and the rename is a
local edit that following discards like any other.

Dropped: *whichever path is listed first*, where the outcome would depend on
how two names sort; and *the filename*, which would move the card to another
server file and make a new card for the one it came from.

The server browser asks the same question to mark a row as loaded. That
check saves a fetch; nothing rests on it (#63).

## The name mode

Decided with the store (#71, `contract-store.md`), and built by #80 for the
server and #76 for the editor. Until they land the set has no mode.
Whichever of #61 and #76 lands second adds what follows.

- The server is in one of two name modes, lowercase or as written, and says
  which. The editor keeps the last mode it heard in the browser's storage,
  and is in lowercase mode until it has heard one. The set is told the mode;
  it does not ask for it.
- In lowercase mode a new name, or a rename, with a capital is refused, in
  the words the server uses (`contract-store.md`, "Which reason, and its
  sentence"). The mode is shown where a name is typed.
- A card that already has a capital in its filename or server path, with the
  mode lowercase, is kept and marked. It is never renamed for this, and
  never dropped.
  - Its text can be edited and saved under the name it has, and it counts in
    the graph.
  - A push, a follow, and a rename to another name with a capital are
    refused. The set is what refuses, so a push asks the set where it goes
    before it is sent.
  - If it was following, it stops following and keeps its last text. It is
    then no directory's card, so a `404` for its path does not remove it.

## The other rules

- **A card's error follows its text.** No operation takes an error, and
  none leaves one behind: a blank card, an upload, a card from the graph and
  a save all read the text. Nothing outside the set calls
  `validate_contract_content` to fill a card. (The modal still calls it on
  what is being typed, which is no card yet.) A followed card keeps its last
  good text as before: `err` is about `content`, and the server copy that
  does not read is parked with its own error.
- **A followed card is not edited**, and the set is what refuses. The modal
  is no longer the only guard. Its simulations, its place in the order and
  deleting it stay open, as before.
- **Simulations.** A new card joins every simulation there is when it is
  added. One made from the graph joins the one it was made in, because that
  simulation's agents are what its members were checked against. A new
  simulation is joined by no card. Toggling a simulation that does not exist
  is refused. This is one rule inside the set, and the graph's exception is
  its argument.

## The operations

What a user asks for returns `Result<_, Refused>`. What following calls
returns what it did: which card changed and how, or that none did. Finding
nothing to do is an ordinary answer there, not a refusal.

**Asked by a user**

| Operation | Does | Refuses |
|---|---|---|
| `add_blank(id, random, sims)` | a card with no text under a free random name, in every simulation | the id is taken |
| `add_upload(id, name, text, sims)` | a card of that name and text, in every simulation | the name's form; the name is taken; the id is taken |
| `add_from_graph(id, random, text, sim)` | a card under a free random name, in that one simulation | the id is taken |
| `add_from_server(id, path, text, sims, follow)` | a card named `path` that came from `path`, in every simulation. `follow` is what following says it comes in as: `ViaDir` when a followed directory contains the path, else `Off` | the name is taken; the id is taken |
| `save_edit(edit, random)` | `edit` is the id, the name and the text the modal returns. Sets the card's filename and text. An empty name becomes a free random one. Gives back the name saved under | the card is gone; it is followed; the name's form; the name is taken by another card |
| `record_push(id, path)` | the card's server path, and nothing else | the card is gone; it is followed and `path` is not what it follows; another card answers to `path` |
| `delete(id)` | removes the card | the card is gone |
| `toggle_simulation(id, sim, sims)` | the card joins or leaves `sim` | the card is gone; `sim` is not in `sims` |
| `drop_simulation(sim)` | takes a removed simulation out of every card | nothing |
| `reorder(ids)` | puts the cards in that order. A card not named keeps its place after those that are; an id that names no card is passed by | nothing |

The modal's own check that the text reads before Save stays the modal's.
The set takes any text and reads its error.

**Called by following**

| Operation | Does |
|---|---|
| `add_followed(id, path, text, sims, state)` | a card following `path` with the server's text, in every simulation. If a card answers to `path`, none is made |
| `start_following(id, path, text, state)` | the card follows `path`: filename and server path become `path`, and the server's text lands. Nothing if the card is already following, or does not answer to `path` |
| `stop_following(id)` | the card is an ordinary card again, with its text and server path |
| `land_server_text(path, text)` | lands a refetched text on the card following `path`, keeping the last good one if it does not read |
| `remove_vanished(path)` | drops the `ViaDir` card of a path the server no longer has |
| `release_uncovered(dirs)` | `ViaDir` cards no followed directory contains become ordinary cards |

`add_followed` refuses an id the set has, like every operation that adds a
card. Nobody asked, so following writes that refusal to the console.

**Loading and reading**

- `ContractSet::load(stored, new_id)` reads every stored card again
  (`recheck_stored`), puts right a list that breaks a rule, and gives back
  what it changed (below).
- `cards()` is the list in order, `answers_to(name)` the card of a name, and
  `names()` every name a card answers to.

**The twenty writes, and the operation each becomes**

| Write | Operation |
|---|---|
| `app.rs`: take a removed simulation out of every card | `drop_simulation` |
| `app.rs`: add a card made from the graph | `add_from_graph` |
| `contract_carder.rs`: put the list in the drag order | `reorder` |
| add a blank card | `add_blank` |
| add an uploaded file | `add_upload` |
| add a card loaded from the server | `add_from_server` |
| delete a card | `delete` |
| toggle one simulation on a card | `toggle_simulation` |
| save the modal's filename and text | `save_edit` |
| after a push from the modal: filename, text, server path (since #63 the server path only) | `record_push` |
| after a push from the card: server path | `record_push` |
| `follow_sync.rs`: at start, release cards no followed directory covers | `release_uncovered` |
| land a refetched text on the cards following the path | `land_server_text` |
| drop the directory's cards for a path the server no longer has | `remove_vanished` |
| add a card for each new file under a followed directory | `add_followed`, once for each file |
| stop following a card | `stop_following` |
| add a followed card for a file with no card | `add_followed` |
| a followed directory adopts a card | `start_following` |
| after a directory is unfollowed: release its cards | `release_uncovered` |
| start following a card | `start_following` |

Sixteen operations for twenty writes: where two writes do the same thing to
the list, they share one. Each write still has its own test (#59).

## Refusals

`Refused` is one type, and its `Display` is the sentence the view shows.

| Refusal | Sentence |
|---|---|
| the name is a card's filename | `A contract with filename "b.yaml" already exists.` |
| the name is another card's server path | `"b.yaml" is the server file the contract "a.yaml" came from.` |
| the card is followed | `"x.yaml" is following the server. Turn following off on the card to edit it.` |
| the name's form | the name rule's own sentence, unchanged |
| no such simulation | `There is no simulation "F".` |
| the id is in the set | `A contract with id "…" already exists.` |
| the card is gone | `That contract is no longer loaded.` |

A name that is both a card's filename and a server path gets the first
sentence.

Where each is shown: the upload dialog in its alert, which keeps the second
sentence it has ("Please rename the file or remove the existing contract.");
the modal under its filename field; the server browser on its error line; a
push where it reports a failed push. The rest are alerts.

## A stored list that already breaks a rule

A list stored by an older build may hold two cards of one name or one id.
Nobody is there to choose when it loads, and dropping a card loses work, so
it is put right:

- No card is dropped.
- Each stored name is trimmed. Trimming alone is not reported.
- The cards are taken in card order, which is the one order the user sees,
  so the earlier card keeps what both claim.
- The later card of a taken id gets a new id.
- When what is taken is the later card's server path, its server path is
  cleared, and it stops following.
- When what is taken is its filename, it is renamed to the first free name
  of `name-2.yaml`, `name-3.yaml` and so on, and stops following: a followed
  card's name is the server's, and this one's no longer is. The number goes
  before `.yaml` or `.yml` (`dir/b.yaml` becomes `dir/b-2.yaml`), or at the
  end of a name that has neither. Free means no card of the whole list
  answers to it.

**The user is told once**, in a strip at the top of the page, under the one
for held lists, with a Dismiss button. It does not block the first draw, as
an alert would. Its heading is `Stored contracts were changed so that each
name and id is used once.`, and it has one line for each change (a card
renamed from the very name its server path had has the rename's line only):

- `"b.yaml" is now "b-2.yaml": another contract has that name.`, followed by
  ` It no longer follows the server.` if it was following.
- `"c.yaml" is no longer linked to "b.yaml" on the server: another contract
  has that name.`
- `"x.yaml" was given a new id: another contract had the same one.`

Once, because the list as put right is what is saved from then on, and the
next load finds nothing to change. While the stored cards are held
(`utils/stored.rs`) nothing is saved, so the next load says it again.

Dropped: *an alert*.

**Known gap until #76.** `b-2.yaml` has a `-`, which `validate_filename`
refuses today. A card renamed at load cannot be saved from the modal until
it is renamed again, the same gap a card loaded from the server as
`controller-manager.yaml` has now. #76 closes both. #61 does not wait for
it.

## A write that lands after a wait

Four writes look at the list, wait, and then write: an upload, a card loaded
from the server, a push from the card and a push from the modal. Each
operation checks at the write what its caller checked before the wait, and
the caller does not repeat it (#63).

- A card whose name gained a card during the wait is not added. The card
  that is there stays.
- After a push only the server path is written. The filename and the text
  are whatever the card has then: the modal calls `save_edit`, pushes, then
  calls `record_push`, as a push from the card does.
- The simulations a new card joins are those there are at the write.

## The parts

| Part | Brings |
|---|---|
| #59 | the operations as functions over the list, under these names, each doing exactly what its write does today, with a test of that, including what it leaves undone. An argument only a rule needs (the path of `start_following`, the simulations of `toggle_simulation`, the random source of `save_edit`) comes with the rule. The name of a blank card and of a card from the graph is still picked by the caller and passed in: the random source comes with the rule in #61 |
| #61 | the rules: `Refused`, the taken name at every write, `answers_to` for following, the error read by the set, the repair at load and its strip |
| #62 | the modal returns an edit (the id, the name, the text, and after a push the path) and builds no `Contract`. `save_edit` picks the name for an empty one |
| #63 | the check at the write for the four writes above |
| #64 | the list and `Contract`'s fields close; `Contract::new` and `with_default_sims` go; `follow-server-files.md` and AGENTS.md describe the set |

**What #61 left.** Two things it was not the part for:

- *The name mode.* #76 and #80 were open when #61 landed, so the set has no
  mode: it refuses nothing for a capital, and marks no card. This still waits
  for #76, which adds it ("The name mode", above).
- *Nobody is notified of a refused operation.* This holds since #64: `ask`
  (`cards_signal.rs`) notifies only when the operation was not refused.
  `land` runs one of following's and notifies only when it says it changed
  something; stopping following says nothing, and always notifies.

## What stays as it is

- Views and simulation membership are local, browser-side choices.
- A followed card is not locally editable, and its filename is the server
  path. Unfollowing keeps the last text and the server path.
- A broken followed card never blocks the graph.
- An unfollowed card inside a followed directory is left alone, and no
  second card is made for it: now for a card that has the file's name as
  well as one that came from it.
- The editor has no reading rule of its own, and a stored card is read
  again on load (`contract-reading.md`).
- Following's own rules in `follow.rs` are called, not rewritten.
