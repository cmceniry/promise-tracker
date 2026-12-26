# The contract store

**Status**: Decided (issue #71). #72, #73, #74 and #80 are built; #75 to #77
build the rest
**Date**: 2026-12-25 (the owner's decisions are of 2026-12-05)

## Goal

One module answers three questions about contracts on disk and nothing else:
what does this path hold, save this text here, and what contracts are under
this directory. What counts as a contract path is one rule, the directory
walk is one walk, and the module reads the disk each time it is asked. The
handlers, the watcher and the CLI ask; none of them holds a rule.

This records what issue #71 decided, so that the parts that follow (#73 to
#77, #80) do not reopen it. Names of types and functions may change in the
building. What a call does, what it refuses and what it says do not.

The whole change is done, callers included. The point is one owner and a
small interface, not only the fixes.

## Why

This is the code as it stood when the decisions were made (5713ba8). Each
part below changes its share of it; #72, #73, #74 and #80 have landed.

What counted as a contract path, and how a directory was walked, was decided
where each caller stood. Nine ways in (the startup scan, the listing's
entries, the directory a listing was asked for, `GET` of a file, `PUT`, the
follow query, the watcher, the CLI's walk, the editor's filename) each put
the same small checks together, and not the same way. The table is in #70.
What followed from it:

- `PUT` saved under any name that was not hidden, and wrote through whatever
  was already at the path (#72, since fixed).
- `GET` of a hidden directory listed it (#73, since fixed).
- The CLI read contracts out of dot-directories the server would never
  serve, and walked a link that loops until the operating system refused.
- The editor would not save `controller-manager.yaml` under its own name,
  and offered `.yml` only to refuse it.
- One file answered to every spelling of its name where the file system does
  not tell case apart, so the editor could hold two cards for it.

`Storage` also kept a map of every contract path it knew, and nine of its
sixteen public methods existed so that other modules could keep that map in
step with the disk. Three callers did it three ways. And most of the walk's
code was there to follow a link safely.

## Where it lives

- **The name rule is in the core**, in `src/contract_path.rs`, beside
  `contract.rs`. It has no disk access, so the browser build shares it: the
  editor and the server ask the same function.
- **The walk and the file access are in a new crate of the workspace**,
  `promise_tracker_store`, in `store/`. `api` and `cli` use it. The browser
  build does not, which keeps the core free of the file system
  (`contract.rs`: "No filesystem access").

## The name rule

A contract path:

- is segments separated by `/`;
- each segment is made of `a-z`, `A-Z`, `0-9`, `-`, `_` and `.`;
- no segment is empty, so there is no leading `/`, no trailing `/` and no
  `//`;
- no segment starts with `.`. That refuses a hidden name, as before, and with
  it the segments `.` and `..`. A `.` inside a segment or at its end is
  allowed;
- the last segment ends in `.yaml` or `.yml`, in lowercase.

A directory path is the same rule without the last line. The base directory
is the empty path. A directory may be named `a.yaml`, so every contract path
is also a directory path, and the name alone cannot say which a path is.

In lowercase mode (below) the rule has no `A-Z`, anywhere in a path,
directories included.

The rule is kept small on purpose: one rule the editor and the server share,
with nothing in it that needs escaping in a URL or a query, or that one file
system takes and another does not.

**It is asked of what is on disk too.** A file or directory whose name the
rule refuses is not scanned, listed, served or followed. Before this the
server served a `.yaml` file with a space in its name; that stops. So what a
listing shows can be fetched, saved and followed under the same name, and
there is one answer to "is this a contract path".

**It arrives decoded once.** A handler decodes the URL and hands the string
to the rule. #73 took out the listing's second decoding, and the handlers'
own as well: axum's `Path` had decoded the string before they did.

### In code

- `NameMode { Lowercase, AsWritten }`. `as_str()` is the name a client is
  told: `lowercase` or `as-written`.
- `ContractPath::parse(text, mode)` and `DirPath::parse(text, mode)` give the
  path or the reason it is not one. Both are pure.
- A value of one of those types is the only thing the store's calls accept,
  so a caller cannot pass a string that was not checked.
- The reason is a type, `NotAPath`, with a case for each of: an empty
  segment, a hidden segment, a character outside the rule, the extension, a
  capital in lowercase mode.
- A capital letter is its own case, `Capital`, and never a character outside
  the rule. The character's case holds the mode it was asked in, for the
  letters its sentence lists.
- A walk builds its paths a name at a time (`DirPath::child`). A capital in
  the name is refused with the directory and the name, so the sentence names
  the path from the base directory, as it does for a path a client sends.

### Which reason, and its sentence

A name may have several faults. The reason given is the first kind in this
order, over the whole path, and within a kind the first segment that has it:

| Order | Kind | Sentence |
|---|---|---|
| 1 | an empty segment | `'a//b.yaml' has an empty path segment` |
| 2 | a hidden segment (`.`, `..` and dot-names) | `'.git' starts with '.'` |
| 3 | a character outside the rule | `' ' is not allowed in a contract path, only a-z, A-Z, 0-9, '-', '_' and '.'` |
| 4 | the extension (contract paths only) | `'notes.txt' does not end in .yaml or .yml` |
| 5 | a capital, in lowercase mode | `'Sub/A.yaml' has a capital letter, and this server takes lowercase names` |

The first four are the sentences `PUT` has given since #72. In lowercase mode
the third lists `a-z, 0-9, '-', '_' and '.'`. The sentence names the whole
path, except for the hidden segment and the character, which name
themselves. The sentences are the reason's `Display`, in the core. The follow
query gives the same ones; its own wordings (`Empty path segment in …`,
`Hidden paths not allowed: …`, `Not a contract file (.yaml/.yml): …`) go
with its own check (#73).

The capital comes last so that a name with another fault is refused for
that, in either mode.

### The table of paths

This table is one test, of the rule, and the only place the cases are
spelled out (#73). The callers' tests keep one case each, to show the caller
asks.

As contract paths:

| Path | As written | Lowercase |
|---|---|---|
| `a.yaml`, `a.yml` | accepted | accepted |
| `sub/deep/a-b_c.1.yaml` | accepted | accepted |
| `a.b/c.yaml`, `a./b.yaml` (a `.` inside a segment, and at its end) | accepted | accepted |
| `a.yaml/b.yaml` (a directory named `a.yaml`) | accepted | accepted |
| `0.yaml`, `-.yaml`, `_/_.yml` | accepted | accepted |
| `Sub/a.yaml`, `sub/A.yaml`, `A.yml` | accepted | refused: capital |
| the empty string | refused: empty segment | the same |
| `/a.yaml`, `a//b.yaml`, `sub/`, `a.yaml/` | refused: empty segment | the same |
| `.a.yaml`, `sub/.a.yaml`, `.git/a.yaml`, `.yaml` | refused: hidden | the same |
| `./a.yaml`, `../a.yaml`, `sub/../a.yaml` | refused: hidden | the same |
| `a b.yaml`, `a%20b.yaml`, `a+b.yaml`, `a:b.yaml`, `a\b.yaml`, `é.yaml` | refused: character | the same |
| `a`, `notes.txt`, `a.yaml.txt`, `a.yamlx`, `ayaml` | refused: extension | the same |
| `a.YAML`, `a.Yml` | refused: extension | refused: extension |
| `Sub/.a.yaml`, `A b.yaml`, `Sub/notes.txt` | refused: hidden, character, extension | the same, not capital |
| `/Sub/.a b.txt` | refused: empty segment | the same |

As directory paths, where they differ:

| Path | As written | Lowercase |
|---|---|---|
| the empty string (the base directory) | accepted | accepted |
| `sub`, `sub/deep`, `a.yaml`, `notes.txt` | accepted | accepted |
| `Sub`, `sub/Deep` | accepted | refused: capital |
| `sub/`, `/sub`, `a//b` | refused: empty segment | the same |
| `.git`, `sub/.cache`, `.`, `..`, `sub/..` | refused: hidden | the same |
| `my docs` | refused: character | the same |
| `Sub/`, `Sub/.cache`, `My docs` | refused: empty segment, hidden, character | the same, not capital |

## Links

**The store never follows a link.** A link is skipped when reading, and a
write over or through one is an error. Support may come back much later
(#78).

- A link to a file, a link to a directory inside the base directory, a link
  out of it, a link that loops and a broken link all get the same answer
  from the scan, a listing, `GET` and the CLI's walk: it is not there.
- A path that passes through a linked directory is refused by `GET`, `PUT`
  and the follow query, not only left out of listings.
- The base directory may itself be a link. It is resolved once at start, as
  before.
- A write looks at each directory on the way without following it, makes
  only real directories, and opens the file so that the last step does not
  follow a link (`O_NOFOLLOW` on Unix). No more than that: the store does
  not defend against a directory being swapped for a link between the look
  and the write. #72 built this.
- A read is the same. Each segment on the way is looked at without
  following, and a contract is opened so that the last step does not follow
  a link. The store does not defend against a directory swapped for a link
  between the look and the read either.
- The watcher takes a watch on a real directory only. `notify` is configured
  not to follow links (`follow_symlinks` off), so where it walks a recursive
  watch itself (inotify on Linux, kqueue) it goes into no linked directory.
  FSEvents on a Mac ignores the setting and reports by real path, so the
  setting is not under test on a Mac.
- One thing still goes through a link. Where the debouncer keeps a file-id
  cache to stitch renames (on a Mac and on Windows; on Linux it keeps
  none), the cache's own walk of a watched tree follows links and stats
  what it finds. It reads no contract and takes no watch.

Why: the server will be reached from beyond localhost, and a write through a
link goes wherever the link points. Following a link safely when reading was
most of the walk's code (`resolve_within`, `canonical_chain`, the `visiting`
set, a second loop check in the listing), written once for the server and
not at all for the CLI. Not following removes that code instead of adding
another copy.

## The name mode

Where the file system does not tell `A.yaml` from `a.yaml` (the default on a
Mac, and a Mac's directory mounted into a Linux container), one file answers
to every spelling. The server served it under two names and the editor held
two cards for it. So no two spellings of a name may reach one file.

- The server runs in one of two modes, fixed at start: **lowercase**, or
  **as written**. It logs which and why.
- In lowercase mode the rule has no `A-Z`. A file or directory on disk with a
  capital in its name is passed by, with a warning that names it. It is not
  served under a lowercase spelling.
- `--lowercase-names` puts the server in lowercase mode on any file system.
  There is no switch the other way: as written, on a file system that does
  not tell case apart, is the fault this removes.
- The CLI has no mode (below).

### Finding the mode

The mode is found out inside the base directory, never from the base
directory's own name in its parent. A Docker bind mount from a Mac does not
tell case apart inside a container whose own file system does, so the parent
is the wrong side of the mount.

1. Take the first entry of the base directory, in name order, whose name has
   an ASCII letter. Hidden names and links count, but for another server's
   probe file (a name starting `.promise-tracker-probe-`, below), and
   nothing is followed. Change the case of its name (to capitals if it has a
   lowercase letter, else to lowercase) and ask for that spelling, with the
   entry asked for under its own name before and after.
   - The entry itself does not answer, before or after: it went after it was
     listed, and what its other spelling did says nothing. List the
     directory and choose again, at most 8 times. A directory that never
     holds still is step 3.
   - Nothing answers, and the three lookups say the same a second time: the
     file system tells case apart. **As written.** (Said once and not
     twice, the directory is listed again, as above.)
   - Something answers, and the listing holds that spelling as well: two
     entries, so it tells case apart. **As written.**
   - Something answers, and the listing does not hold that spelling: one
     entry answered to both. **Lowercase.** It is believed when the three
     lookups say the same a second time and a listing taken after them
     still holds the entry and not that spelling. Otherwise the other
     spelling may be a second entry made since the first listing, and the
     directory is listed again, as above. A second entry made and removed
     faster than these lookups can still be read as one; that errs to
     lowercase, and the next start finds out again.
2. If no entry has a letter (an empty directory among them), write a hidden
   probe file, `.promise-tracker-probe-<pid>`, ask for its name in capitals,
   and remove it. It answers: **lowercase**. It does not: **as written**.
3. If neither can be done (the directory cannot be listed, or the probe
   cannot be written, or it kept changing), the mode is **lowercase**.

An entry that is listed and then gone must not be read as "nothing answers":
on a file system that does not tell case apart, that would give as written,
the fault the mode is there to remove. It happened as #80 was first built:
two servers started at once on an empty directory each saw the other's probe
file, and 3 starts in 184 found the wrong mode. So a probe file is never the
entry chosen, and an entry is believed only while it is there. Asking for the
entry once, after its other spelling, was not enough: with a file made and
removed in a loop, 2 starts in 300 still caught it gone for the one lookup
and back for the next. So it is asked before and after, and "nothing
answers" is believed only when it is said twice; with that, none in 600.

This needs no file identity (no inode), only a listing and a lookup, so it
is the same on every platform. The probe is hidden so that a walk and the
watcher pass it by without a word.

In code this is the store's `find_name_mode(base_dir)`, which gives the mode
and why (#80). Which entry is asked about, and under which spelling, is a
function of the listing alone (`spelling_to_ask_for`), and what the three
lookups come to is a function of what they said (`what_the_lookups_say`),
each with its own test. The loop over them takes the disk as three questions
(`settle_name_mode`), so its test has a disk whose entries go. A name that
is not text is not asked about. The probe is made only if nothing is at its
name, so it is written over nothing and through nothing.

The server asks it once, at start, unless `--lowercase-names` is given, and
logs the mode with why:

- `Contract names: lowercase (--lowercase-names)`
- `Contract names: lowercase ('Cargo.toml' also answers to 'CARGO.TOML' in the base directory)`
- `Contract names: as written ('cargo.toml' does not answer to 'CARGO.TOML' in the base directory)`
- `Contract names: as written ('A.YAML' and 'a.yaml' are both in the base directory)`
- `Contract names: lowercase (a probe file in the base directory answers to its name in capitals)`,
  or `as written (… does not answer …)`
- `Contract names: lowercase (could not find out: REASON)`, where the reason
  for a directory that never held still is
  `the base directory kept changing while it was looked at`

`Storage::new` is given the mode and does not find it, so a test says which
mode it runs in and does not depend on the machine's file system.

### The guard

Finding the mode looks at the base directory only. A directory below it may
be on a file system of the other kind, and in lowercase mode the disk still
answers `a.yaml` with a file listed as `A.yaml`. So in both modes:

**A request reaches a file or directory only when its parent's listing holds
that exact spelling.** This is asked of every segment of the path that is
there, directories on the way included. It costs one directory listing for
each segment that is there, read once for each request ("What it costs",
below). A segment that is not there under any spelling is simply not there,
and a write may make it.

When the disk finds a segment under a spelling its directory does not list,
the request is refused, and the answer names the spelling on disk:
`'sub/a.yaml' is spelled 'Sub/a.yaml' on disk`. The second name is the path
asked for, with each segment that is there written as its directory lists
it. Where no single entry differs from the segment only in case, the
sentence is `'sub/a.yaml' is not spelled that way on disk`.

A walk and a listing need no guard: they give the spellings the directory
lists.

**Where it runs (#80).** On every request, and on everything the watcher is
told:

- `Store::reach` is a look at each segment and the guard. `get`, `list` and
  `directory_on_disk` are built on it, and `write` asks the same of every
  segment of the way that is there, the file included, before it makes
  anything. So `GET`, `PUT` and the follow query, when it subscribes, are
  guarded.
- The watcher asks `reach` too: of every path an event names, and of a
  watched directory an event names. The disk does not always name a path as
  it lists it. After a rename that changes only the case of a name
  (`mv ok.yaml OK.yaml`, where the file system does not tell case apart) an
  event names the old spelling, and the old spelling still answers. As #80
  was first built the watcher only looked, for the cost of a listing an
  event; a follower then heard `changed` for `ok.yaml`, and its `GET` was
  refused. So the watcher asks as a request does, and the cost is met
  another way (below).
- `passed_by` is not guarded and reads no listing. It says what a walk would
  say of a name the disk gave.
- `walk` is not guarded where it starts. Its callers give it a directory
  they have just reached.

**What it costs.** A listing for each segment that is there. A caller with
many paths to ask about at once does not pay that for each: `Store::asking()`
gives an `Asking`, one run of questions, which holds the listing of each
directory it has had to read, as a set of names, for as long as it lives.
There is one for each request (`reach`, `get`, `list` and
`directory_on_disk` on the `Store` are each a run of one question), one for
a subscription's whole follow set and one more to bring the path map in line
once its watches are taken, one for each batch of events, and one for
reading every contract at start. So a directory's listing is read once per
request, per batch and at start, and twice per subscribe, however many names
in it are asked about.

An `Asking` is never kept across requests, subscriptions or batches. A
listing it holds may be stale for the length of one run and no longer.
Within a run, a name the disk finds that a held listing does not have (as
asked, or in one other spelling) has that listing read once more before
anything is said of it.

Measured on a Mac, in a release build, with 3000 contracts in one directory:
the server starts in 0.2 s, subscribing to all 3000 as `file=` takes 0.07 s,
a burst that rewrites all 3000 is reported in 0.6 s, and one `GET` takes
3.8 ms, of which the listing of 3000 names is 2.4 ms. Before there was a
guard a `GET` took 0.25 ms; that is its price. As #80 was first built, with
a listing read for every question, the start took 8 s and the subscribe 9 s.

**What a follower hears of a rename in case alone**, where the file system
does not tell case apart:

- `mv ok.yaml OK.yaml`: `removed: ["ok.yaml"]`, for whoever follows the file
  or a directory above it. It is never `changed`. As written, whoever
  follows a directory above hears `added: ["OK.yaml"]` when the disk names
  the new spelling in an event, which a Mac does; nothing is put in a name's
  place when it does not. In lowercase mode `OK.yaml` is passed by, with the
  warning.
- `mv low Low`: `removed` for every contract known under `low/`, to whoever
  follows the base directory, `low` or a file in it. A file made in `Low/`
  afterwards is never reported under `low/`.

So the path map holds no spelling the watcher has been told the disk no
longer has. It is told of a rename only where a watch covers the directory
renamed, and that was so before the guard for any rename (`mv low tmp`):

- Whoever follows only something deeper (`dir=low/deep`, or a file there)
  hears nothing of `mv low Low`. A `GET` then answers with the guard's
  sentence, and the map keeps the old spelling until a subscribe or an
  event covers it.
- Whoever follows only `low`, or a file in it, hears nothing of the rename
  back (`mv Low low`): the contracts stay removed for that follower until
  each is touched, or it subscribes again.

**A path that is not a contract path reaches no file, and nothing is said
of one there.** The store passes by a file that is not at a contract path
without a word (`notes.txt`), so the guard says nothing of how one is
spelled: with `Notes.txt` on disk,
`GET /contracts/notes.txt` is the plain not-found, as it is for `Notes.txt`,
and a follow of `dir=notes.txt` is taken and watches nothing, as for any
path with no directory at it. Such a file on the way to a path
(`notes.txt/x.yaml`) is the same. The directories on the way are still
asked about, and so is a file at a contract path. This goes by the path
asked, not by the name on disk: `up.yaml` is a contract path, so with
`UP.YAML` on disk it is answered with the spelling, though a walk passes
`UP.YAML` by without a word. `PUT` needs that refusal.

**The comparison** is one function of a spelling and a listing
(`Listing::spelling_of`), which says one of three things: the listing holds
the name as asked, it holds one other name that differs only in the case of
ASCII letters, or it holds no one such name (none, or several). The name as
asked is looked up in a set; the other spellings are looked for only when
that misses. The last of the three is the `not spelled that way` sentence.
It arises where the file system folds more than ASCII: a file named with the
Kelvin sign answers to `k.yaml` on a Mac, and to `K.yaml` on a Mac volume
that does tell case apart. There the guard refuses a name that was served
before it: the one case, with the directory that cannot be listed, where a
file system that tells case apart serves less than it did.

**A link is said before a spelling.** `reach` looks at each segment first,
and that refuses a link at the path or on the way, so a path through a link
says only that it is a link. `write` says a link, and a file in the way, before a
spelling.

**A directory that cannot be listed.** One that may be gone into and not
listed gives the guard nothing to compare a spelling with. A request for
something that is there in it is refused as a failure of the disk:
`Failed to list 'xo': Permission denied (os error 13)`. A look still sees
through it, and a path in it with nothing there is still simply not there.
The owner decided this on 2026-12-25; it undoes the last fix of #74, by
which a follow below such a directory was taken.

#71 put this as "in as-written mode one guard remains". It has to run in
lowercase mode as well, or a file with a capital would be served under its
lowercase spelling on a Mac; the owner confirmed that on 2026-12-25.

### `GET /store`

Says which mode the server is in, as JSON:

```json
{"names": "lowercase"}
```

or `{"names": "as-written"}`. The object leaves room for more about the
store. The editor reads it when it loads, keeps the last mode it heard in the
browser's storage, and is in lowercase mode until it has heard one (#76;
`contract-set.md`, "The name mode").

## The interface

`Store` is opened on a base directory with a name mode, and answers three
calls. It keeps no path map and reads the disk each time. Opening it is the
one place a link is resolved: the base directory's own.

- **`get(&DirPath)`** reaches a path once (below) and gives one of three
  things:
  `Found::Contract(text)`, `Found::Directory(entries)` or `Found::Nothing`.
  It takes the wider of the two path types because the name cannot say which
  it will find. A file is given only when the path is a contract path too:
  `notes.txt` on disk is `Nothing`. A directory's entries are the
  directories and contracts directly in it that the rule accepts, hidden
  names and links left out, sorted by name. The shape of an entry (`name`,
  `type`) does not change, and an empty directory is still listed.
- **`write(&ContractPath, text)`** saves text at a contract path, making real
  directories as needed. A refusal leaves nothing behind: all of the way
  that is there is looked at before the first directory is made (#72).
- **`walk(&DirPath)`** gives the contract paths under a directory, sorted,
  and beside them what it passed by and why (below). The startup scan, the
  watcher and the CLI call it; a listing is the same code, one level deep.

Until #75 there is a fourth, `list(&DirPath)`: the directory half of `get`
alone. It gives the entries when a directory is there, and reads no file
when one is not. `api`'s `Storage` lists with it, so that a contract asked
for as a directory is not read only to be dropped.

Under those is **`reach(&DirPath)`** (#80): a look at each segment on the
way that does not follow, and the guard. It says what is at a path:
`There::Nothing`, `There::File` (a file at a contract path, whether or not
it reads) or `There::Directory`. It refuses a link, and it refuses the path
when a segment of it that is there is not in the listing of the directory
above it under the spelling asked (`Refused::Spelling`). It reads no file,
and one listing for each segment that is there. `get` reaches its path
once, and `GET` asks `get` once: the contract it is given goes into the path
map from that one answer, so no other spelling of a name enters the map.

**`asking()`** gives an `Asking`, a run of questions that shares its
listings ("What it costs", above), with `reach`, `get` and
`directory_on_disk` as the `Store` has them. The watcher asks one for each
batch and each subscription, and the start asks one for every contract it
reads. `listings_read()` counts, for a test.

`look` is private to the store (#80): what is at a path by a look at each
segment, with no listing read and so no guard. A walk starts with it, of a
directory its caller has reached, and it is what `reach` says of the base
directory. The store's test `a_look_reads_no_listing` pins that it reads
none. Until the watcher asked the guard it was the third of the watcher's
calls; nothing outside the store asks it now.

Two smaller calls are for the watcher, which hears of paths from the
operating system and not from a walk (#74):

- **`directory_on_disk(&DirPath)`** says where a directory is, or that none
  is there. It is the one call that hands out a path below the base
  directory, and it is asked only when a watch is taken. It reaches the
  directory as a request does, so a link is refused, and so is a spelling
  the disk does not have: where the file system does not tell case apart,
  `sub` is given its path and `SUB` is refused. It puts nothing in a name's
  place: the path given is the one asked for, which is the disk's. So a
  watched directory has one name. It resolves nothing: there is no
  `canonicalize` in it.
- **`passed_by(&str)`** says what a walk would say of one path as the disk
  spells it: the first thing on the way to it, or at it, that is a link or
  has a name the rule refuses, if a walk says so (below). An event may name
  a path the rule refuses, which no other call takes. So what the watcher
  says is decided where the walk decides it.

`get` adopts nothing. A file made while nothing watched it is served because
every read looks at the disk.

Whether `Store` needs a lock at all is #75's to settle; by reading, it does
not.

## Who remembers what was there

**The watcher.** The one thing the map knew that the disk does not is which
contracts were under a directory that has just gone, and that is only ever
asked about a directory something is watching. The map was right only there
anyway; elsewhere it was what the startup scan saw.

- The watcher keeps, for each directory it watches, the contract paths last
  seen there, for as long as it watches. It takes them with the store's walk
  when the watch is first taken, after the watch is registered, so that
  nothing falls between the two. It brings them up to date with each batch
  and drops them when the last subscriber lets the watch go.
- A removed directory reports `removed` for every contract the watcher
  remembers under it.
- A new subscription reconciles nothing in the store: a watch that exists is
  already up to date, and a new one starts from the disk.
- A new file saved with `PUT` under a followed directory is reported as
  `added`. Before, it was in the map before the watcher saw it, and so was
  `changed`. The editor treats the two alike (`frontend/src/follow.rs`,
  `plan_event`). A directly followed file that comes back is still
  `changed`.
- The methods that keep the map (`knows_contract`, `register_contract`,
  `forget_contract`, `forget_contracts_under`, `forget_missing_under`,
  `scan_new_under`) and `list_contracts` go (#75). Three more went with #80,
  when `GET` and the watcher came to ask the store what is at a path:
  `contract_exists`, `is_scannable_contract` and `adopt_contract`.

## Refusals

A refusal is one type, `Refused`, with a case for each row, and the handlers
turn it into a status in one place (#77).

| Reason | `PUT` and the follow query | `GET` |
|---|---|---|
| not a contract name: a character outside the rule, the extension, an empty segment, `..` | `400` | `404` |
| a hidden name | `400` | `404` |
| a capital, in lowercase mode | `400`, saying this server takes lowercase names | `404`, saying the same |
| another spelling of the name is on disk (the guard) | `400`, naming the spelling | `404`, naming the spelling |
| a link is in the way | `400` | `404` |
| a file is in the way (`a.yaml/b.yaml`, with `a.yaml` a file) | `400` for `PUT`, as #72 built it; the follow query takes it and watches nothing | `404` |
| nothing there | n/a | `404` |
| the disk failed | `500` | `500` |

- When the disk fails, the sentence says what was being done, to which
  path from the base directory, and what the disk said:
  `Failed to look at 'sub/closed': Permission denied (os error 13)`. It
  never says where the base directory is. `PUT` puts
  `Failed to save contract: ` before it.
- For `PUT` the sentence is `Cannot save contract: REASON`, in the three
  forms `PUT` answers in (`contract-reading.md` §8). The follow query answers
  the reason alone, as plain text.
- For `GET`, only the two reasons about case say why:
  `Contract not found: REASON`. Every other `404` is the plain
  `Contract not found: PATH`, so the server does not describe what it passes
  by. (Before, the plain one read
  `Contract not found: Contract not found: PATH`.) #80 built the two that
  say why. Until #77 `GET` answers the plain `404` where the table has
  `500` too: a contract that cannot be read, and a path below a directory
  that cannot be listed.
- `GET` of a directory is refused by the same table: a hidden directory
  answers as one that is not there.
- `PUT` refuses what is not a contract name as well as text that is not a
  contract. The text is looked at first (`contract-reading.md` §8).
- The follow query asks the rule of each `file` (a contract path) and each
  `dir` (a directory path; `dir=` alone is the base directory). A trailing
  `/` is refused, so `dir=sub/` is no longer trimmed; the editor never sends
  one. When it subscribes, each path is reached on disk (`Store::reach`): a
  link in the way or another spelling is `400`, a failure of the disk is
  `500`, and no watch is taken for any of the set. A path that is not there
  is accepted, as before, and so is a followed file whose directory is
  missing; it is not watched. A link that appears later under a watch is
  passed by.

## Saying what is passed by

A walk passes by, and does not go into:

| On disk | Said |
|---|---|
| a hidden name | nothing |
| a file that does not end in `.yaml` or `.yml` | nothing: it is not a contract, as before |
| a link, to anything | a warning |
| a `.yaml` or `.yml` file, or a directory, whose name the rule refuses: a character, or a capital in lowercase mode | a warning that names it |
| a directory nested deeper than 64 | a warning, as before |

Each name is asked in that order. So a hidden link is passed by without a
word, and a link whose name the rule refuses is said as a link. A directory
is nested deeper than 64 when its path has more than 64 segments.

The walk does not log. It gives back what it passed by, each with its
reason, beside the contract paths, and the caller says it:

- **The server, at start**: the startup log prints each once, as a warning:
  `Passing by 'PATH': REASON`.
- **The server's watcher**: when an event arrives for something that is
  there and is a link or a refused name, under a watched directory, in the
  same sentence. A file saved often under a refused name is logged on each
  save. What the watcher's own walks pass by is not said again.
- **The CLI**: stderr, once per run: `warning: PATH: passed by: REASON`,
  where `PATH` starts with the directory as it was named.
- A listing says nothing, or every `GET` of a directory would repeat it.

`REASON` is the rule's sentence for a refused name (above), `it is a link`
for a link, and `it is nested deeper than 64 directories`.

## The CLI

- What is named on the command line is taken as given: a file whatever it is
  called, and a directory even if it is a dot-directory or a link.
- Inside a directory it walks, a link, a dot-name and a name the rule
  refuses are passed by. It uses the store's walk, on the directory named:
  the directory is opened as a store of its own, so its own name, and the
  way to it, are not asked anything.
- The walk always asks the rule as written. The CLI has no name mode and
  needs no guard: it reads each file under the spelling its directory lists.
- It reads its files in sorted order, as before. A directory that cannot be
  read is an error.

## Left as they are

- The depth limit of 64 stays as a backstop. With no link followed it counts
  real directories. The browser's own limit of 32 on the listings it walks
  (`collect_contracts_under`) stays its own.
- The startup log stays (`Contract ID is invalid: …`,
  `Serving N contract(s), M valid`; `contract-reading.md` §8), built from
  the store's walk and `get`.
- What `/events` reports per subscriber, but for `added` above.
- `PUT` reads the text with `contract::read` before anything is saved.

## The order of the parts

| Part | What |
|---|---|
| #71 | these decisions |
| #72 | `PUT` refuses what is not a contract name, and never writes through a link (built first, in `api/src/storage.rs`, for `PUT` alone) |
| #73 | the rule in the core, with the table as its test; every way in asks it; names on disk are asked too (built, with one mode) |
| #74 | the crate and the one walk; no link is followed; the CLI uses it (built) |
| #80 | the name mode, the guard, `--lowercase-names`, `GET /store` (built) |
| #75 | the map goes; the watcher remembers what it watches; `added` for a new file |
| #76 | the editor asks the rule, in the server's mode |
| #77 | one refusal type and one place for statuses; the docs and AGENTS.md describe the store |

#73 was built with one mode, as written; #80 added lowercase and its
refusal. #73 also gave the server `Refused`, with the cases there are so
far, and the one function that gives a refusal its status
(`api/src/server.rs`); #77 finishes both.

#74 is built. The crate is `store/`, and `Refused` lives there. `Store` has
the three calls, `list`, and those for the watcher. Nothing that reads or
writes follows a link: the startup walk, a listing, `GET`, `PUT`, the follow query,
the watcher and the CLI's walk all go through it. The startup log, the
watcher and the CLI say what is passed by. A watch is taken only where the
store says a real directory is, at the path the store gives for it.

#80 is built. The rule has its second mode, and the server is in one from
its start: `--lowercase-names`, or what `find_name_mode` finds in the base
directory. `GET /store` says which. The guard is `Store::reach`, under
`get`, `list`, `directory_on_disk` and `write`, with `Refused::Spelling` for
what it refuses, and the watcher asks it of what an event names. A run of
questions shares its listings (`Asking`). `PUT`, `GET` and the follow query
answer the two refusals about case as the table has them. A watched
directory has one name: the watcher's `Root` holds it with one pair of
counts, and `Storage::forget_missing_under` forgets what the walk does not
give. `look` is private to the store.

What is left:

- #75: `api`'s `Storage` still keeps the path map over the store, with the
  six methods. `GET` serves what the store's `get` gives and puts the
  contract in the map; the watcher reports against the map, and has no
  memory of its own yet.
- #76: the editor. It does not read `GET /store` yet, and asks the rule as
  written.
- #77: `GET`'s statuses by the table. Until then `GET` answers the plain
  `404` for everything it does not serve but the two refusals about case,
  a contract that cannot be read included.

Until a part lands, the code is as the part's issue describes it, and
`follow-server-files.md` says which of its lines still describe the old way.
