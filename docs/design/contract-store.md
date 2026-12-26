# The contract store

**Status**: Decided (issue #71) and built: #72 to #77, #80, #97 to #99
**Date**: 2026-12-26 (the owner's decisions are of 2026-12-05)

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
part below changed its share of it, and all have landed.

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
asks ("Where the rules are tested", below).

As contract paths:

| Path | As written | Lowercase |
|---|---|---|
| `a.yaml`, `a.yml` | accepted | accepted |
| `sub/deep/a-b_c.1.yaml` | accepted | accepted |
| `a.b/c.yaml`, `a./b.yaml`, `a..yml` (a `.` inside a segment, at its end, and two together) | accepted | accepted |
| `a.yaml/b.yaml` (a directory named `a.yaml`) | accepted | accepted |
| `0.yaml`, `-.yaml`, `_/_.yml` | accepted | accepted |
| `Sub/a.yaml`, `sub/A.yaml`, `A.yml` | accepted | refused: capital |
| `Az-09_.b.yaml` (every kind of character the rule has) | accepted | refused: capital |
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
  before. After that the store looks at the base directory itself, without
  following, before anything below it, for every question (#97). Where a
  link has taken its place while the server runs, the base directory is not
  there, whatever path is asked for ("Refusals", below), and nothing is read
  or written through that link. The store does not look at the way *to* the
  base directory: a link put in place of a directory above it is followed.
- A write looks at each directory on the way without following it, makes
  only real directories, and opens the file so that the last step does not
  follow a link (`O_NOFOLLOW` on Unix). No more than that: the store does
  not defend against a directory, the base directory included, being
  swapped for a link between the look and the write. #72 built this.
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

`Store::open` is given the mode and does not find it, so a test says which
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

- `Store::reach` is a look at each segment and the guard. `get` and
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
There is one for each request (`reach`, `get` and `directory_on_disk` on the
`Store` are each a run of one question), one for a subscription's whole
follow set and one more for what its new watches take from the disk once
they are registered, one for each batch of events, and one for reading every
contract at start. So a directory's listing is read once per request, per
batch and at start, and twice per subscribe that takes a new watch on it
(once for the guard, once for what the watch remembers), however many names
in it are asked about.

Beside the listings, each question makes one look at the base directory, an
`lstat` that reads no listing (#97; `write` makes it twice: first of all, and
again under the guard). An `Asking` does not hold what it said. A run can be
long, and a held answer would be stale for the rest of it, to save one small
call a question.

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
Measured again with #75 built, on the same machine with other work running
on it (six runs): the start 0.11 to 0.15 s, the subscribe 0.03 s (0.01 s
for `dir=` of the directory, which now walks it), the burst 0.4 to 0.7 s,
and a `GET` 1.5 to 2 ms. The build before #75, measured the same day under a
heavier load, gave 0.2 to 0.4 s, 0.06 to 0.11 s and 1.8 to 6.9 ms, so the
two say no more than that #75 made none of these slower. What it changed is
a burst of removals: `follow-server-files.md`, "Watching".

**What a follower hears of a rename in case alone**, where the file system
does not tell case apart:

- `mv ok.yaml OK.yaml`: `removed: ["ok.yaml"]`, for whoever follows the file
  or a directory above it. It is never `changed`. As written, whoever
  follows a directory above hears `added: ["OK.yaml"]` when the disk names
  the new spelling in an event, which a Mac does; nothing is put in a name's
  place when it does not. In lowercase mode `OK.yaml` is passed by, with the
  warning.
- `mv low Low`: `removed` for every contract remembered under `low/`, to
  whoever follows the base directory, `low` or a file in it. A file made in
  `Low/` afterwards is never reported under `low/`.

So no watch remembers a spelling the watcher has been told the disk no
longer has: what it is told is gone is forgotten by every watch that
remembered it. It is told of a rename only where a watch covers the
directory renamed, and that was so before the guard for any rename
(`mv low tmp`):

- Where the only watch is on something deeper (`dir=low/deep`, or a file
  there, and nobody follows `low` or above), nothing is heard of
  `mv low Low`. A `GET` then answers with the guard's sentence. That watch
  goes on remembering the contracts under the old spelling until an event
  names one of them under it, the operating system says events were lost,
  or its last subscriber lets go; a new subscription under the old spelling
  is refused.
- Whoever follows `low`, or a file in it, hears of the rename back
  (`mv Low low`) when the disk names the directory in an event, which a Mac
  does: the watched directory is there again, so it is compared with what
  its watch remembers, which is nothing. Each contract in it is `added`
  (`changed` to whoever follows that file itself). Where the disk does not
  name it, the contracts stay removed for that follower until each is
  touched, or it subscribes again. Before #75 nothing was heard of the
  rename back. Whoever follows something deeper (`dir=low/deep`) hears of
  its own contracts by the same event, though the watch that heard it is
  another follower's and looks no further than its own directory (#99).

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

The editor also asks before every connect of the event stream, first or
retry, and fetches what it follows only after the answer. #71 said "when it
loads"; #76 added the rest, so that a server that came back in another mode
is heard before a `404` for a name it no longer takes could remove a card.
An answer that fails, or names neither mode, is no mode heard, and the
editor stays in the mode it has. That mode may not be the server's, so until
`/store` answers the editor fetches nothing it follows and opens no stream:
it asks again, with the stream's backoff. Cards are kept as stored meanwhile.
With nothing followed there is no stream to retry for, and it asks again at
the next load. A request that never answers is waited for: nothing ends it
but the browser.

## The interface

`Store` is opened on a base directory with a name mode, and answers three
calls. It keeps no path map, holds no lock, and reads the disk each time.
Opening it is the one place a link is resolved: the base directory's own.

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

#74 built a fourth, `list(&DirPath)`, the directory half of `get` alone,
for `api`'s `Storage`. It went with `Storage` (#75): `get` gives a
directory's listing, and nothing asks for the listing alone.

Each call, of any path, looks first at the base directory itself, and is
refused as a failure of the disk when no real directory is there (#97;
"Refusals", below).

Under those is **`reach(&DirPath)`** (#80): a look at each segment on the
way that does not follow, and the guard. It says what is at a path:
`There::Nothing`, `There::File` (a file at a contract path, whether or not
it reads) or `There::Directory`. It refuses a link, and it refuses the path
when a segment of it that is there is not in the listing of the directory
above it under the spelling asked (`Refused::Spelling`). It reads no file,
and one listing for each segment that is there. `get` reaches its path
once, and `GET` asks `get` once and keeps nothing of the answer.

**`asking()`** gives an `Asking`, a run of questions that shares its
listings ("What it costs", above), with `reach`, `get` and
`directory_on_disk` as the `Store` has them. The watcher asks one for each
batch and two for a subscription (its follow set, then what its new watches
take from the disk), and the start asks one for every contract it reads.
`listings_read()` counts, for a test.

`look` is private to the store (#80): what is at a path by a look at each
segment, with no listing read and so no guard. A walk starts with it, of a
directory its caller has reached. It goes down the same way `reach` does
(`way_there`), which starts with the look at the base directory. The store's
test `a_look_reads_no_listing` pins that it reads none. Until the watcher
asked the guard it was the third of the watcher's calls; nothing outside the
store asks it now.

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
  says is decided where the walk decides it. When the base directory is not
  there it says nothing, and does not look through a link in its place.

`get` adopts nothing. A file made while nothing watched it is served because
every read looks at the disk.

**The store has no lock, and the server has one, for a contract's text**
(#75; the owner decided this on 2026-12-25). `PUT` holds it alone around
`write`, and every `GET` under `/contracts` shares it around its one `get`,
while the store reads a contract or lists a directory: what the lock on
`Storage` gave. So a `GET` is never given text that a `PUT` to the same
server has half written, and two `PUT`s do not write at once. A `PUT` also
waits for every read and listing in flight, the base directory's listing
included, and a `GET` for a `PUT` that is writing. It is between the
server's own requests and nothing else: another program that writes a file
is not held back by it. Nothing but `GET` and `PUT` takes it: not the
watcher, not the start. (As #75 built it, `GET /contracts` did not take it.
It has since #77, which made it `GET` of the empty path under the one
function, though a listing reads no text.)

## Who remembers what was there

**The watcher.** The one thing the map knew that the disk does not is which
contracts were under a directory that has just gone, and that is only ever
asked about a directory something is watching. The map was right only there
anyway; elsewhere it was what the startup scan saw.

As built (#75, `api/src/watch.rs`):

- **What a watch remembers.** Each watched directory (`Root`) holds the
  contract paths last seen under its watch, for as long as it watches.
  - A watch for followed files (not recursive) remembers the contracts
    directly in that one directory, taken from its listing (`get`).
  - A watch for a followed directory (recursive) remembers every contract
    under it, taken with the store's walk.
  - Beside them it marks those that may have changed unseen (`unsure`, #98):
    the disk failed where an event was to be looked into. A new watch has
    none, and a mark goes when its contract is reported or forgotten.
  - It is taken after the watch is registered, so that nothing falls between
    the two.
  - A watch that goes from the one directory to the tree below it takes the
    rest of the tree then, and keeps what it remembers of the directory
    itself. One that goes back keeps only the one directory's.
  - It goes with the watch, when the last subscriber lets go. A later watch
    starts from the disk and from nothing else.
  - A walk or a listing the disk fails changes nothing, with a warning: the
    watch is taken all the same, and remembers what it had. For a new watch
    that is nothing, and the walk fails whole: if one directory under a
    followed tree cannot be read when the watch is taken, the watch
    remembers no contract of the tree. Each is then `added` when it is
    first heard of, and one removed before that is not reported. This is
    new with #75: the map had them from the startup scan.
- **Taking it and applying a batch never overlap**, so what was read from
  the disk before an event was handled is never stored after it. One lock in
  the watcher gives this: a subscription holds it from registering its
  watches until what they remember is stored, and a batch from its first
  question of the disk until what it found is applied. (The write lock on
  `Storage` did this until #75.) Dropping a subscription does not wait for
  it.
- **A batch compares the disk with what is remembered**, for each path it
  names. What is at a path is asked of the batch's one `Asking`:
  - a file at a contract path: remembered already, it is `changed`; not
    remembered, it is remembered and is `added` (`changed` to whoever
    follows that file itself);
  - nothing there: what was remembered at that path, and everything
    remembered under it, is forgotten and is `removed`. So a removed
    directory reports `removed` for every contract remembered under it, and
    a directory named like a contract (`x.yaml/`) is swept as any other is.
    A contract and a directory that take each other's place take what was
    remembered there with them;
  - a directory that is there, under a recursive watch, or the watched
    directory itself when an event names it: it is walked (listed, for a
    watch that is not recursive) and compared with what is remembered under
    it. What is new is `added`, and what is gone is `removed`. Before #75
    only what was new was looked for. The comparison is one function of the
    two sets (`compare`), with its own test;
  - every watched directory below a path an event names, as well (#99): each
    is compared with the disk too, as far as its own watch covers. An event
    reaches the watcher through whichever watch heard it, and that one may
    look no further than its own directory (a followed file in `x`, with
    `x/sub` followed too). Until #99 only that watch was compared. When `x`
    went, what was remembered under `x/sub` was forgotten with the rest, and
    when it came back the follower of `x/sub` heard nothing.
    It is done for every such event, and not only where something had been
    forgotten: that needs nothing kept from one batch to the next, and it
    covers a directory put in another's place within one batch
    (`mv x old; mv new x`), where nothing is ever found gone.
    What it costs is a walk of each watch below (a listing, for one that is
    not recursive), once a batch however many events name a directory above
    it. Measured on a Mac, in a release build, with a file in the base
    directory followed and `dir=big` of 3000 contracts: a batch that names
    the base directory takes 2.8 ms, where it took 0.3 ms.
    Known limit: a directory put in another's place within one batch is
    compared by name, so a contract of the same name in both is not
    reported, though its text may differ;
  - the disk fails at the path (it is in a directory that cannot be listed
    or looked into), or in the walk or the listing of a directory: what is
    there is not known. What is remembered there stays, nothing is reported
    for that path, and the log has a warning. The rest of the batch is
    applied. Every watch marks what it remembers at the path and under it,
    since the event may have been about any of it. (A walk fails whole for one
    directory in the tree that cannot be read. Where that is not the directory
    named, the rest is marked only if events were lost: closing a directory is
    an event that names it, and a directory that can never be read would have
    the whole tree reported `changed` over and over. The same goes for a
    watched directory that is looked at only because an event named one above
    it, #99.) The next look that finds a marked contract there reports it
    `changed`, once, and one that does not find it, `removed`. That look comes
    with the next event that names the contract, or a directory above it that
    is looked into, or with word that events were lost; where that look fails
    as well, the marks stay. Until #98 a path the disk failed at was taken as
    nothing there, and was `removed` though the file was still on disk.
    Known limit: nothing looks again of itself. After a failure that passes
    with no event of its own (too many open files, a network mount) nothing
    is heard until an event names the path or a directory above it.
    (Opening a closed directory under a followed one is an event that names
    it.)
  - a base directory that is gone is a failure of the disk too, and the one
    that says what is there: nothing. What was remembered at the path and
    under it is `removed` ("Refusals").
  - A path covered by two watches, one inside the other, is brought in line
    in both and reported once. It counts as remembered when either
    remembered it.
- **Where the operating system says it lost events** (`notify`'s `Rescan`
  flag), every watched directory is compared with the disk as above,
  whatever directory the event names, and every other contract remembered,
  under every watch, is reported `changed`: its text may have changed
  unseen, and a walk gives names, not times. Before #75 the flag was
  dropped, and a burst that removed 3000 files was heard for 700 to 1000 of
  them.
  - Why every watch: FSEvents names the directory and inotify names none,
    but the debouncer keeps one such event for a batch and gives only the
    last. With two directories that lose events together, the path names
    one of them. With the path trusted, and followers of two directories of
    3000 contracts each, all removed at once, one follower heard 376 to 464
    of its 3000; with every watch looked at, both hear all 3000.
  - What it costs, measured (`follow-server-files.md`, "Watching"): a rescan
    reports every remembered contract of every watch. A burst that removes
    3000 contracts from one followed directory gives the follower of
    another followed directory of 3000, where nothing happened, 3000
    `changed` for each rescan: 3000 or 6000 paths, to fetch again.
- A new subscription reconciles nothing in the store: a new watch starts
  from the disk, and one that exists is kept up to date by its batches.
  Known limits of that, each as it was before #75:
  - On a Mac, when a subscription or its end changes the set of watched
    directories, `notify` stops its one FSEvents stream and starts it again
    from now. Events still pending, for every watch there is, are dropped,
    and nothing says events were lost. A follower of a directory heard 117
    to 132 of 3000 removals when other clients subscribed elsewhere during
    the burst. What heals it now: the next event that names the directory,
    or the next word that events were lost, compares it with the disk.
  - A directory above a lone watch that is removed or renamed (`rm -r sub`
    with only `dir=sub/deep` followed) is heard by nobody. #99 does not
    change that: it takes a watch that hears of the directory.
  - A watched directory that is absent when another subscriber's coming or
    going registers its watch again (to cover the tree, or the one
    directory once more) loses the watch, and whoever still follows it
    hears nothing after.
- A new file saved with `PUT` under a followed directory is reported as
  `added`: `PUT` tells the watcher nothing, and the watcher hears of the
  file from the disk. Before, it was in the map before the watcher saw it,
  and so was `changed`. The editor treats the two alike
  (`frontend/src/follow.rs`, `plan_event`). A directly followed file that
  comes back is still `changed`.
- The methods that kept the map (`knows_contract`, `register_contract`,
  `forget_contract`, `forget_contracts_under`, `forget_missing_under`,
  `scan_new_under`) and `list_contracts` went with `api`'s `Storage` (#75).
  Three more went with #80, when `GET` and the watcher came to ask the
  store what is at a path: `contract_exists`, `is_scannable_contract` and
  `adopt_contract`.

## Refusals

A refusal is one type, `Refused` (in `store/`), with a case for each row of
this table but one, and the handlers turn it into a status in one place:
`refused_status` (`api/src/server.rs`), from the refusal and the way in. No
handler writes the status of a refusal itself. #73 gave the server the type
and the function, and #77 brought `GET` under them.

The row that is not a refusal is "nothing there". The store does not refuse
a path with nothing at it: `get` answers `Found::Nothing`. Its `404` is
written in one other place, `get_nothing_there` (`api/src/server.rs`), which
`GET` calls for `Found::Nothing` and for nothing else. The follow query
takes such a path, and `PUT` writes to it.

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

- `GET /contracts` is in the table as `GET` of the empty path, the base
  directory. One function is under both `GET` routes (`get_path`), which
  asks the rule once, as a directory path, and the store once. Only
  `GET /contracts` asks it for the empty path. `GET /contracts/`, with a
  trailing `/`, is no path of the store's: the route for a path does not
  take an empty one, so it never reaches the function, and the fallback
  that serves the page answers `404`, as it did before #77.
- When the disk fails, the sentence says what was being done, to which
  path from the base directory, and what the disk said:
  `Failed to look at 'sub/closed': Permission denied (os error 13)`. It
  never says where the base directory is. `PUT` puts
  `Failed to save contract: ` before it. `GET` and the follow query answer
  the store's sentence alone: the follow query as plain text, and `GET` as
  plain text or as the HTML error page (the owner decided this of `GET` on
  2026-12-26). So `GET` of a contract that is not text is `500`,
  `Failed to read 'a.yaml': stream did not contain valid UTF-8`, and of a
  path in a directory that cannot be listed `500`,
  `Failed to list 'xo': Permission denied (os error 13)`. Until #77 `GET`
  answered the plain `404` for both, and `GET /contracts` put
  `Failed to list directory: ` before the sentence.
- **A base directory that is gone** is a failure of the disk, which the
  store says: `The base directory is not there` (the owner decided this on
  2026-12-26; until then it was a path with nothing there). The base
  directory was a directory when the store was opened. Where it has since
  been removed, or a file or a link is in its place, or a file is on the way
  to it (#98), every call is refused with that sentence, whatever path is
  asked for: `reach`, `get`, `write`, `walk` and `directory_on_disk`. As #77
  built it, only the base directory itself was refused, and a path below it
  was "nothing there": a `404` from `GET`, and a follow taken and not
  watched. The owner decided the `500` for the paths below on 2026-12-26,
  with #97. So:
  - `GET` is `500`, of `/contracts` and of every path the rule takes (one
    it refuses is `404` as ever: the disk is not asked). The editor keeps
    the card of a file in a followed directory, and shows the error, where a
    `404` removed it (`follow-server-files.md`, "Missing files"). A directly
    followed card is kept either way, and reads "missing" once the watcher
    has reported the file `removed`.
  - A follow of any path is `500`, and no watch is taken. The editor tries
    again until the directory is back.
  - `PUT` is `500`
    (`Failed to save contract: The base directory is not there`). It does
    not make the base directory again, and writes nothing through a link.
  - The watcher, told by an event of the base directory or of a path below
    it, finds nothing there, and what its watches remembered there is
    `removed`, as for any directory that goes. It asks the refusal whether
    it is this one (`Refused::is_base_directory_gone`) and does not read the
    sentence: after any other failure of the disk it forgets nothing ("Who
    remembers what was there").
  - Nothing of this is held, so when the directory is back the server serves
    it again with no restart.
  - A server does not start on one: opening the store resolves it. One that
    goes between that and the startup walk stops the start, with the
    sentence.
  - The CLI opens a store on a directory it is given before it walks it,
    so it says the sentence (`error: DIR: The base directory is not there`)
    only of one that goes in between.
- For `PUT` the sentence is `Cannot save contract: REASON`, in the three
  forms `PUT` answers in (`contract-reading.md` §8). The follow query answers
  the reason alone, as plain text.
- For `GET`, only the two reasons about case say why:
  `Contract not found: REASON`. Every other `404` is the plain
  `Contract not found: PATH`, so the server does not describe what it passes
  by. (Before, the plain one read
  `Contract not found: Contract not found: PATH`.) #80 built the two that
  say why. The handler asks the refusal whether it is one of the two
  (`Refused::is_about_case`) and names no case of the rule.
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

## Where the rules are tested

Each rule is tested where it is held, and nowhere else are its cases spelled
out:

- **The name rule**, in the core (`src/contract_path.rs`): the two tables of
  paths (`the_table_of_contract_paths`, `the_table_of_directory_paths`),
  the reasons and their sentences (`each_reason_has_its_sentence`,
  `lowercase_mode_has_its_own_two_sentences`,
  `the_reason_is_the_first_kind_then_the_first_segment`).
- **Links, the walk, the guard, the name mode and what a failure of the
  disk says**, in the store (`store/src/lib.rs`): each kind of link and
  each place one can be, what a walk takes and passes by, each spelling the
  guard refuses, what is passed by in lowercase mode, the directory that
  cannot be listed, the base directory that is gone (nothing, a file or a
  link in its place, or a file on the way to it, for each call and each kind
  of path: `a_base_directory_that_is_gone_is_a_disk_failure`), and which
  refusals are about case or say that the base directory is gone.

A caller's tests do not assert these again. They hold one case for each
answer the caller gives of its own, to show that it asks, and what it does
with what it was told:

- **The server** (`api/src/server.rs`): one test walks the table of
  "Refusals", with one path for each row, asked through `PUT`, the follow
  query (as `file=`, and as `dir=` too for a hidden name, a capital,
  another spelling and a link) and `GET`, for the status and the sentence
  of each
  (`each_row_of_the_refusals_table_is_answered_on_each_way_in`). The reason
  in a sentence is taken from the rule or the store, not spelled out. The
  status of each kind of refusal is `a_refusal_has_one_status_for_each_way_in`.
  `GET`'s `500` and the base directory that is gone have their own
  (`get_answers_500_with_the_stores_sentence_when_the_disk_fails`,
  `a_base_directory_that_is_gone_is_a_disk_failure_on_each_way_in`), and so
  has `GET /contracts` as the listing the one function gives for the empty
  path (`get_contracts_is_the_listing_the_one_function_gives_for_the_empty_path`),
  and a lowercase name in lowercase mode
  (`in_lowercase_mode_a_lowercase_name_is_saved_served_and_followed`).
- **The watcher** (`api/src/watch.rs`): one refused path for each question
  it asks (the rule of a `file` and of a `dir` in the query, `reach` of a
  followed file and `directory_on_disk` of a followed directory at
  subscribe, the rule and `reach` of what an event names), the base
  directory gone and a link in its place, a path the disk fails at
  (`a_path_the_disk_fails_at_changes_nothing`,
  `what_may_have_changed_while_the_disk_failed_is_changed_at_the_next_look`),
  and in full what is its own: what a watch remembers and what a follower
  hears.
- **The CLI** (`cli/src/lib.rs`): one walk with one name of each kind
  (`a_directory_walk_takes_only_contract_files`), one link
  (`a_directory_walk_follows_no_link`), and its own: that what is named is
  taken as given, and the warnings.
- **The editor** (`frontend/`): `validate_filename` against the rule for one
  name it takes, one it refuses and one the modes differ on, and its own:
  what a card with a refused name does (`contract-set.md`).

A case moved from a caller's tests to the rule's or the store's when #77 cut
them: none was dropped. A new case of a rule goes in the rule's table or the
store's tests, and a caller gains a test only for an answer of its own.

### The review's table

The review that led to #70 found each way in making the same checks, and not
the same way. This is its table as it reads now, with the tests that show
each cell.

A cell is shown in one of two ways. `(N)`: the test carries the case itself.
`(N with M)`: it is the two together, and neither alone. `N` is the rule's
test, or the store's, that holds the case, and `M` is the caller's test that
shows the caller asks that rule; the caller's test does not carry the case,
since #77 cut it.

| | skips dot-names | `.yaml` / `.yml` only | stays in the base directory | guards link loops |
|---|---|---|---|---|
| server scan | yes (1) | yes (1) | yes (2) | does not apply: no link is followed (2) |
| server listing | yes (3) | yes (4) | yes (2), (5 with 3) | does not apply (2) |
| `PUT` | yes (3) | yes (6 with 3) | yes (6 with 3), (7) | does not apply (7) |
| CLI walk | yes (8) | yes (8) | n/a | does not apply (9) |
| editor filename | yes (6 with 10) | yes (6 with 10) | n/a | n/a |

1. `store/src/lib.rs`,
   `a_walk_says_what_it_passes_by_but_for_hidden_names_and_other_files`:
   the walk and a listing, which is the same code one level deep. The
   server's scan is that walk: the start (`api/src/main.rs`) calls
   `Store::walk`, holds no check of a name, and has no test of its own.
2. `store/src/lib.rs`, `no_kind_of_link_is_there`: a link out of the base
   directory and one that loops are not there for the walk, a listing or
   `get`.
3. `api/src/server.rs`,
   `each_row_of_the_refusals_table_is_answered_on_each_way_in`. It carries
   the hidden name itself: `.git/a.yaml` is refused by `PUT`, the follow
   query and `GET`, `GET` of `.git` is not found, and `.git` is not listed.
   For the other names it shows only that each way in asks the rule: its
   names that are not contract names are `a b.yaml`, which is not listed or
   served, and `new/a b.yaml`, on the way to which `PUT` makes nothing.
4. `api/src/server.rs`, `get_serves_a_contract_and_lists_a_directory`:
   `notes.txt` is not listed or served.
5. `src/contract_path.rs`, `the_table_of_directory_paths`: `..` and `sub/..`
   are not directory paths, so no listing is asked for above the base
   directory. `GET` asks that rule of a directory (3).
6. `src/contract_path.rs`, `the_table_of_contract_paths`: the hidden names,
   the extensions (`notes.txt`, `a.yamlx`, `a.YAML`), and `../a.yaml` and
   `sub/../a.yaml`. `PUT` asks that rule (3), and the editor's filename is
   that rule (10).
7. `store/src/lib.rs`, `a_write_does_not_follow_a_link`: nothing is written
   through a link, out of the base directory or inside it.
8. `cli/src/lib.rs`, `a_directory_walk_takes_only_contract_files`: it
   carries `.git/d.yaml` and `README.md` itself.
9. `cli/src/lib.rs`, `a_directory_walk_follows_no_link`: a link that leads
   back up the tree.
10. `frontend/src/utils/validation.rs`,
    `a_filename_is_asked_the_name_rule_trimmed_and_the_sentence_is_the_rules`:
    the editor's answer is the rule's own, of the name as it is kept. Its
    names are one the rule takes, one with a space, the empty name and one
    with a capital: no hidden name and no other extension.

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
- What `/events` reports per subscriber, but for what "Who remembers what
  was there" says: `added` for a new file saved with `PUT`, what went from a
  directory an event names, and `changed` where events were lost.
- `PUT` reads the text with `contract::read` before anything is saved.

## The order of the parts

| Part | What |
|---|---|
| #71 | these decisions |
| #72 | `PUT` refuses what is not a contract name, and never writes through a link (built first, in `api/src/storage.rs`, for `PUT` alone) |
| #73 | the rule in the core, with the table as its test; every way in asks it; names on disk are asked too (built, with one mode) |
| #74 | the crate and the one walk; no link is followed; the CLI uses it (built) |
| #80 | the name mode, the guard, `--lowercase-names`, `GET /store` (built) |
| #75 | the map goes; the watcher remembers what it watches; `added` for a new file (built) |
| #76 | the editor asks the rule, in the server's mode (built) |
| #77 | one refusal type and one place for statuses; the docs and AGENTS.md describe the store (built) |
| #97 | the base directory is looked at for every path, so a link in its place is not followed (built after the rest) |
| #98 | a failure of the disk at a path is not `removed` to the watcher (built after the rest) |
| #99 | a directory that comes back is compared for the watches below it too (built after the rest) |

#73 was built with one mode, as written; #80 added lowercase and its
refusal. #73 also gave the server `Refused`, with the cases there are so
far, and the one function that gives a refusal its status
(`api/src/server.rs`); #77 finished both.

#74 is built. The crate is `store/`, and `Refused` lives there. `Store` has
the three calls and those for the watcher (and had `list`, until #75).
Nothing that reads or writes follows a link: the startup walk, a listing,
`GET`, `PUT`, the follow query, the watcher and the CLI's walk all go
through it. The startup log, the
watcher and the CLI say what is passed by. A watch is taken only where the
store says a real directory is, at the path the store gives for it.

#80 is built. The rule has its second mode, and the server is in one from
its start: `--lowercase-names`, or what `find_name_mode` finds in the base
directory. `GET /store` says which. The guard is `Store::reach`, under
`get`, `directory_on_disk` and `write`, with `Refused::Spelling` for what it
refuses, and the watcher asks it of what an event names. A run of questions
shares its listings (`Asking`). `PUT`, `GET` and the follow query answer the
two refusals about case as the table has them. A watched directory has one
name: the watcher's `Root` holds it with one pair of counts. `look` is
private to the store.

#75 is built. `api`'s `Storage` is gone, with `api/src/storage.rs`, the path
map and every method that kept it, and `Store::list` with them. The handlers
and the start ask the `Store`: `GET` makes one call and keeps nothing, the
startup log is the walk and one `Asking`, and the one lock is the server's,
for a contract's text. The watcher remembers what it watches, compares the
disk with that for every batch, and answers the operating system's word
that events were lost ("Who remembers what was there").

#76 is built. The editor has no rule of its own: `validate_filename` is
`ContractPath::parse`, and the set of loaded contracts asks it in the mode
the server said (`contract-set.md`, "The name mode"). The editor reads
`GET /store` at load and before every connect of the event stream, and
keeps the mode in the browser's storage. Until it answers, nothing followed
is fetched and no stream is opened. The follow query it builds holds
only paths the rule accepts, so one name followed from before #73 cannot
stop the stream for the rest; such a card, and such a directory, stop being
followed and say why (`follow-server-files.md`). `NameMode::parse` is the
other way of `as_str`.

#77 is built. `GET /contracts` and `GET /contracts/{path}` are one function
(`get_path`), and no handler writes the status of a refusal: `GET` answers
`500` where the disk failed, with the store's sentence alone. `Refused` says
of itself whether it is about case (`is_about_case`), so `api/src/server.rs`
names no case of the rule, and neither it nor `api/src/watch.rs` holds a
check of a name: each asks the rule or the store. A base directory that is
gone is the store's to say (`The base directory is not there`), since #97 for
every path and not only its own. The HTML
pages build their links from the parsed path (`DirPath::segments`), with no
encoding, since the rule's characters need none in a URL, and are byte for
byte what they were. The callers' tests were cut to one case for
each answer of their own ("Where the rules are tested").
