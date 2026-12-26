# Follow server files

**Status**: Implemented, on `main` since 2026-11-17
**Date**: 2026-11-16

## Goal

Let a contract card (or a whole server directory) *follow* the contract
file(s) on the API server: the browser copy is held in sync with the file on
disk, cannot be edited locally, and updates live as the file is edited by
other tools (an editor, git checkout, etc.). Views and simulation
membership remain local, browser-side choices.

This is a base API server capability, not a server mode. There is no flag.

## Server

### `GET /events` (SSE)

- Query params name the follow set: `?file=<path>&file=<path>&dir=<path>`.
  Paths are relative to `--base-dir`. The query asks the store's one name
  rule (`contract-store.md`, "The name rule"), of a `file` as a contract
  path and of a `dir` as a directory path; `dir=` alone is the base
  directory. A path the rule refuses is `400`, with the rule's sentence as
  plain text. A trailing `/` is refused, so `dir=sub/` is no longer trimmed.
  The query is also refused when a link is at a path it names or on the way
  to one: `400`, with `'PATH' is a link` as plain text, and no watch is
  taken (`contract-store.md`, "Refusals"). So is a path that is on disk
  under another spelling, where the file system does not tell case apart:
  `400`, with `'SUB' is spelled 'sub' on disk`. If the disk fails at a path
  it names, the query is `500`, and no watch is taken; a directory on the
  way that cannot be listed is such a failure. A path with nothing there is
  taken, and not watched.
- The browser opens one shared stream and **reconnects whenever its follow
  set changes**. On every connect/reconnect the browser refetches everything
  it follows (via the existing `GET /contracts/*path`), so the stream never
  needs to replay history.
- Event payload (JSON, one SSE `data:` per debounced batch):
  `{"added": [...], "changed": [...], "removed": [...]}`.
  `added` only occurs for files under a followed directory.
- Served directly by the API (not via the dev proxy); keep-alive enabled.

### Watching

- Crates: `notify` 8 + `notify-debouncer-full`, native backend, ~200 ms
  debounce. (Cross-platform: inotify / FSEvents-kqueue / ReadDirectoryChangesW,
  poll fallback.) The debouncer stitches rename events so editors that save
  via temp-file + rename are handled.
- Only followed things are watched:
  - Followed **file** → watch its **parent directory non-recursively**, filter
    events to the followed files (a watch on the file itself is lost on
    atomic-rename saves).
  - Followed **directory** → recursive watch. What is a contract under it is
    what the store's walk finds (`contract-store.md`): `.yaml`/`.yml` files
    whose names the name rule accepts, with hidden entries and every link
    passed by.
  - A watch is taken on a real directory only, with no link on the way to
    it, reached under the spelling the disk has for it: the store says
    where it is (`directory_on_disk`).
  - A link is skipped. One that appears under a watched directory reports
    nothing, and the log says `Passing by 'PATH': it is a link`. A contract
    or a directory that a link takes the place of is reported as `removed`.
  - `notify` is configured not to follow links, so where it walks a
    recursive watch itself (inotify on Linux, kqueue) it goes into no linked
    directory. FSEvents on a Mac ignores the setting and reports by real
    path. Where the debouncer keeps a file-id cache to stitch renames (on a
    Mac and on Windows; on Linux it keeps none), the cache's own walk of a
    watched tree still follows links and stats what it finds. It reads no
    contract and takes no watch.
  - Where the file system does not tell case apart, a directory or a file
    followed under another spelling than the disk's (`dir=SUB`, with `sub`
    on disk) is refused when it is subscribed to (`contract-store.md`, "The
    guard"). So a watched directory has one name. What an event names is
    asked the same way, once for each batch: a contract is reported under
    the spelling its directory lists, and under no other.
  - A rename that changes only the case of a name, on such a file system:
    `mv ok.yaml OK.yaml` is `removed` for `ok.yaml`, to whoever follows the
    file or a directory above it, and `mv low Low` is `removed` for every
    contract known under `low/`. Whoever follows a directory above hears
    `added` for the new spelling when the disk names it in an event, as a
    Mac does, unless the server is in lowercase mode, where a name with a
    capital is passed by. Nothing is reported under the old spelling
    afterwards. As with any rename of a directory, it is heard only where
    a watch covers the directory renamed: a follower of something deeper
    alone (`dir=low/deep`) hears nothing of `mv low Low`, and a follower of
    `low` alone hears nothing of the rename back.
- Watches are **shared and reference-counted** across connected clients and
  dropped when the last subscriber disconnects.
- The store keeps no path map, and every read looks at the disk
  (`contract-store.md`, "Who remembers what was there"). So a file created
  while nothing watched it is served, with nothing adopted and nothing
  reconciled when a client subscribes. The watcher remembers the contract
  paths under each directory it watches, for as long as it watches.
  - Removing a watched directory itself (often a single event for the whole
    tree) reports `removed` for every contract the watcher remembers under
    it, so a followed directory or a followed file's parent going away is
    not silent.
  - A new file saved with `PUT` under a followed directory is `added`.
  - *Until #75 lands*, the server keeps a path map instead: it is updated
    for anything the watcher observes, `GET` puts in it a contract it
    serves, each new subscription reconciles its followed
    files and directories with the disk, a removed directory reports the
    contracts the map knew under it, and a file saved with `PUT` is
    `changed`.
- `PUT /contracts/*path`, `GET` and the follow query ask one name rule, and
  none goes over or through a link: the rule, the two name modes and what
  each refusal answers are in `contract-store.md`. All three ask the rule
  (#73): segments separated by `/`, each of `a-z`, `A-Z`, `0-9`, `-`, `_`
  and `.`, none empty or starting with `.`, and for a contract the last
  ending in `.yaml` or `.yml`. A name on disk is asked it too, so a file or
  directory it refuses, for a space say, is not listed, served or followed.
  `PUT` refuses to write over a link, or under a link or a file (#72).
  Nothing that reads the disk follows a link either (#74): a contract
  reached through one is not listed, served or followed. The server is in
  one of the two name modes from its start (#80): in lowercase mode the rule
  has no `A-Z`, and in both a path is reached only under the spelling its
  directory lists. `GET /store` says which mode it is.

## Frontend

### Contract record

`Contract` gains (all `#[serde(default)]`, so existing localStorage loads):

- `follow: FollowState` — `Off | Direct | ViaDir` (default `Off`).
- Pending-bad server state: the raw server text and its error, kept apart from
  `content` (see *Keep last good*).
- Runtime-only (not persisted) status for the card: live / stale / error /
  missing, last update time, flash trigger.

`Contract` now belongs to the set of loaded contracts, and its fields are
closed: following changes a card through the set (`contract-set.md`, "The
shape").

Who owns the cards and their names is decided in `contract-set.md` (#58): a
card answers to a server path by its filename as well as its `server_path`,
and at most one card answers to any path. Where following asks whether a
path has a card, to make one or to adopt one, that is the card it finds
(`ContractSet::answers_to`). Which card follows a path is still read from
its `server_path`.

New localStorage keys:

- `followed_dirs: Vec<String>`
- `follow_exclusions: Vec<String>` — global set of server paths excluded from
  *all* directory follows.

A stored list that does not read in full is *held*: the entries that read are
shown, and nothing is written over the stored text until the user says so.
Only a key with nothing stored starts from the list's default without being
held; text that is not a JSON list, or a list none of whose entries read,
starts from it too, but is held. While `followed_dirs` is held, no `ViaDir`
card is released for want of a directory: the one that covers it may not have
read. While any list is held, a strip at the top of the page says which lists
did not read. It offers the stored text as a download, and discarding what
could not be read, which releases the lists and saves what is on screen. The
rule is the same for every list the editor stores: these two, the cards, the
simulations and the scratch groups (`frontend/src/utils/stored.rs`).

### Following a single contract

- Only cards with a `server_path` (came from / pushed to the server) show the
  follow button.
- Button sits with push/download/delete; inline Bootstrap Icons SVG
  `bi-broadcast`, outline when off, filled/`btn-info` when on.
- Turning follow on: server copy wins. If the local copy differs from the
  server, confirm ("Discard local changes to `<path>` and follow the
  server?") with Cancel; silent if identical.
- A followed card is **not locally editable**:
  - Clicking the card opens the edit modal **read-only** (no Save/Push,
    filename locked, textarea read-only).
  - Push button hidden; the "differs" area instead indicates it is following.
  - Kept: sim toggles, drag reorder, Download, Delete (local only).
- Unfollow (toggle again): card keeps last-synced content and `server_path`,
  becomes editable, normal differs check returns.
- On page load, all followed cards refetch before the graph builds. The SSE
  connection opens lazily only while ≥1 card/dir is followed.

### Keep last good

- When a followed card receives invalid server text, `content` stays at the
  last good version (the graph keeps using it); the bad text and error go in
  the pending fields; the card shows an error badge; the read-only viewer
  shows the bad text + error.
- If the very first fetch is invalid (no good version), the card shows the
  error and is left out of the graph.
- A broken followed card **never blocks** the graph rebuild (today any
  non-empty `err` blocks it; that behavior is unchanged for unfollowed cards).
  While an unfollowed card in error does, a strip above the views names it.

### Card status

- **live**: following and SSE connected; tooltip "following `<path>` ·
  updated HH:MM:SS".
- **stale**: SSE disconnected/reconnecting (muted/warning).
- **error**: server copy invalid, showing last good.
- **missing**: file gone from server.
- Brief **flash** highlight when an update lands.

### Missing files

- A **directly** followed file that disappears: card keeps last content, stays
  followed, shows "missing"; recovers automatically if the path returns.
  Renames are not tracked (user unfollows or deletes).
- A file under a followed **directory** that disappears: its card is removed.

### Views

Open views (overview, detailed, trace, scratch groups) re-resolve in place:
node positions, selections, and folds preserved where nodes still exist; new
nodes placed incrementally; vanished nodes dropped.

## Directory following

- Server browser (`ContractBrowser`): directory rows get a **Follow** action
  alongside load. File rows also get **Follow**.
- Following a directory:
  - Creates a `ViaDir` card for every contract under it (recursive), enabled
    in all simulations, appended to the card list. What a new card joins is
    the set's rule (`contract-set.md`, "The other rules").
  - **Adopts** the existing card that answers to a file's path, by its
    filename or its `server_path` (flip to `ViaDir`; both become the path),
    using the differs confirm/cancel per card. A card that answers to two
    listed files follows its `server_path` (`contract-set.md`, "A name
    already taken").
  - Adds the dir to `followed_dirs`.
- Followed dirs render as chips above the cards: "📡 `sub/` · live" with the
  same live/stale status and an unfollow ✕. Chip shows "N excluded" when
  relevant.
- New files under a followed dir → new followed card appended, all sims, flash.
- Overlapping dirs (`a/` and `a/b/`) are allowed; no file gets two cards,
  since at most one card answers to a path (`contract-set.md`); a card is
  dir-controlled while any followed dir contains it.

### Exclusions

- On a `ViaDir` card the follow toggle stays clickable: confirm "Stop
  following `x.yaml` from `sub/` so you can edit it locally?" → path added to
  `follow_exclusions`, card becomes an editable local copy (still linked by
  `server_path`, normal differs/push).
- Deleting a `ViaDir` card also adds it to `follow_exclusions` (otherwise it
  would reappear on refetch).
- Re-include:
  - Not-deleted excluded card: click follow again (differs confirm/cancel).
  - Deleted card: the server browser shows excluded paths with an "excluded"
    marker; loading or following one there removes the exclusion and it
    comes back as `ViaDir`.
- Pushing an excluded card never re-follows it.
- Pruning: when a dir is unfollowed, drop exclusions no longer under any
  followed dir; drop exclusions whose path no longer exists on the server
  when that dir refetches.

### Unfollowing a directory

- Its `ViaDir` cards stay, become `Off` (editable local copies linked by
  `server_path`).
- Cards that were `Direct` before the dir was followed keep following
  (`Direct` is not downgraded by adopting; adoption only flips `Off` →
  `ViaDir`).

## Dev workflow

- `just run-dev` (API on :8080, proxying the UI to Trunk on :3000) is the
  supported entry point for following; the API serves `/events` itself.
- Best-effort Trunk `[[proxy]]` entry for `/events` so :3000 may also work.
- CLAUDE.md documents `/events` and the :8080 note.

## Testing

- **Server**: tempdir-based tests — create, edit, atomic rename-save, delete
  produce the right `added`/`changed`/`removed`; filtering to the follow set;
  refcounted watch teardown.
- **Frontend**: follow logic as pure functions with unit tests — follow-set
  computation, adopt/exclude, exclusion pruning, keep-last-good merge.
- Manual browser checks for card states.

## Delivery

Branch `follow-server-files`, commits:

0. This design doc.
1. Server: watcher, `/events` SSE, path-map maintenance.
2. Frontend: single-file follow (field, card states, read-only modal, differs
   confirm, keep-last-good, SSE client).
3. Directory follow + exclusions (`followed_dirs` chips, exclusions, browser
   Follow/restore).

Each commit builds and passes tests. No push; fast-forward main and push after
review.

## Out of scope

- Server-wide follow mode / flags.
- Tracking renames.

## Implementation notes

Choices made where the design was silent (commit 3):

- **Adopt Cancel excludes.** When following a directory, cancelling the
  discard confirm for a differing card leaves it as it is *and* adds it to
  `follow_exclusions`, so a later re-list never adopts it behind the user's
  back.
- **Exclusion rule, generalized.** Any card whose path a followed directory
  controls (contains, not excluded) is excluded when it stops following or is
  deleted — `ViaDir` (confirmed), and also a `Direct` card inside a followed
  directory (silently).
- **Following inside a followed directory is `ViaDir`.** Turning follow on
  from a card, a browser file row, or loading a path from the browser yields
  `ViaDir` when a followed directory contains it, `Direct` otherwise; any
  exclusion is lifted, once the card is in or follows (a load or a follow
  that the set refuses lifts none). Pre-existing `Direct` cards are never
  downgraded.
- **Removal is confirmed.** A `removed` event for a `ViaDir` card refetches
  it; the card is dropped only on a 404, so a remove racing a re-create never
  loses a live card. The same path drops cards whose files vanished while
  disconnected (every open refetches all followed cards).
- **Re-list on every open** walks each followed directory: creates cards for
  new unexcluded files that no card answers to, and prunes exclusions under
  it whose files are gone (only when the whole walk succeeded). It never
  adopts.
- An unfollowed card that answers to an unexcluded path inside a followed
  directory, by its `server_path` (e.g. pushed there) or by its filename (a
  local card of that name), is left alone by a re-list and by the stream's
  events: no second card is created for it (`contract-set.md`).
- The root is followable from a "/ (everything on the server)" row in the
  browser; its chip reads `/`. Overlapping directories name the innermost one
  in tooltips ("via `sub/inner/`").
