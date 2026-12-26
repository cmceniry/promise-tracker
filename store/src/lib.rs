//! The contract store: contracts as files below a base directory.
//!
//! A [`Store`] answers three questions and keeps nothing between them
//! (`docs/design/contract-store.md`, "The interface"): what a path holds
//! ([`Store::get`]), save this text here ([`Store::write`]), and what
//! contracts are under this directory ([`Store::walk`]). It reads the disk
//! each time it is asked. Two smaller calls are for a watcher, which hears
//! of paths from the operating system and not from a walk: what a walk would
//! say of one path ([`Store::passed_by`]), and where a directory is on disk
//! ([`Store::directory_on_disk`]), which is the one place a path below the
//! base directory is handed out.
//!
//! Every call takes a path that has been through the one name rule
//! (`promise_tracker::contract_path`), and every name on disk is asked the
//! same rule before it is listed or gone into.
//!
//! **A path is reached only under the spelling its directory lists**
//! (`docs/design/contract-store.md`, "The guard"). Where a file system does
//! not tell case apart, a name answers under every spelling, so
//! [`Store::reach`] asks, of every segment that is there, whether its
//! directory's listing holds it as it was asked for, and refuses the path
//! when it does not ([`Refused::Spelling`]). [`Store::get`] and
//! [`Store::directory_on_disk`] are built on it, and [`Store::write`] asks
//! the same. That costs a listing a segment. A caller with many paths
//! to ask about in one go (a subscription, a batch of events, the contracts
//! read at start) asks them of one [`Asking`] ([`Store::asking`]), which
//! reads each directory's listing once and is dropped when the run is over.
//! Which of the two name modes a server runs in is found out by
//! [`find_name_mode`], in the base directory.
//!
//! **No link is followed.** The base directory may be a link, and is resolved
//! once, in [`Store::open`]. Every look at a path below it is one that does
//! not follow. A link is passed by when reading, and a write over or through
//! one is refused.
//!
//! **The base directory is looked at for every question**
//! (`Store::base_directory`), whatever path it is about. One that has gone
//! since the store was opened, or has a file or a link in its place, is a
//! failure of the disk: `The base directory is not there`. Nothing is read
//! or written through that link.
//!
//! One function says what a name in a directory is (`Store::entry`), and one
//! reads a directory through it (`Store::entries`). The walk goes down
//! through that, and the listing [`Store::get`] gives is the same, one level
//! deep. One function goes down to a path (`Store::way_there`), under
//! [`Store::reach`] and so under [`Store::get`], and under the look a walk
//! starts with.
//!
//! A failure of the disk names the path from the base directory, never where
//! the base directory is: its sentence may reach a client.

use anyhow::Context;
use promise_tracker::contract_path::{ContractPath, DirPath, NameMode, NotAPath};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{FileType, Metadata};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

/// A walk goes into no directory nested deeper than this below the base
/// directory. With no link followed it counts real directories, so it is a
/// backstop and no more.
const MAX_DEPTH: usize = 64;

/// What an entry of a directory is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryType {
    Directory,
    Contract,
}

/// One entry of a directory: a contract, or a directory in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryEntry {
    pub name: String,
    #[serde(rename = "type")]
    pub entry_type: EntryType,
}

/// What [`Store::get`] found at a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// A contract, and its text.
    Contract(String),
    /// A directory, and the directories and contracts directly in it that the
    /// name rule accepts, sorted by name. Hidden names and links are left
    /// out. A directory with nothing in it is still listed.
    Directory(Vec<DirectoryEntry>),
    /// Nothing the store gives: nothing is there, a file is on the way, or
    /// what is there is neither a directory nor a file at a contract path.
    Nothing,
}

/// What [`Store::reach`] found at a path, with no file read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum There {
    /// Nothing the store gives: what [`Found::Nothing`] is.
    Nothing,
    /// A file, at a contract path. It may not be one that reads.
    File,
    /// A real directory.
    Directory,
}

/// Why a request was refused. Its `Display` is the reason alone; a caller
/// gives it a status and puts its own words before it.
#[derive(Debug)]
pub enum Refused {
    /// The name is not a contract path, or not a directory path.
    NotAPath(NotAPath),
    /// The path named is a link. Nothing was read, made or written.
    Link(String),
    /// The path named is on the way to the contract and is not a directory.
    /// Nothing was made or written.
    NotADirectory(String),
    /// The path is there under another spelling than the one asked for: its
    /// directory does not list a segment of it as asked (the guard).
    /// `asked` is the whole path. `on_disk` is that path with each segment
    /// that is there written as its directory lists it, or `None` where a
    /// segment has no one such spelling.
    Spelling {
        asked: String,
        on_disk: Option<String>,
    },
    /// The disk failed. The sentence says what was being done, to which
    /// path from the base directory, and what the disk said.
    Disk(anyhow::Error),
}

impl Refused {
    /// Whether the reason is one of the two about case: a capital letter in
    /// lowercase mode, or another spelling of the name on disk. A name
    /// refused for either is one a caller may have meant, so a caller that
    /// otherwise says only that nothing is there says why for these two
    /// (`docs/design/contract-store.md`, "Refusals").
    pub fn is_about_case(&self) -> bool {
        matches!(
            self,
            Refused::NotAPath(NotAPath::Capital(_)) | Refused::Spelling { .. }
        )
    }

    /// Whether the disk failed because the base directory is no longer
    /// there. To most callers that is a failure of the disk as any other. To
    /// a caller that remembers what was there (the watcher) it is not: all of
    /// it has gone, and after another failure what is there is not known.
    pub fn is_base_directory_gone(&self) -> bool {
        matches!(self, Refused::Disk(error) if error.is::<BaseDirectoryGone>())
    }
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Refused::NotAPath(reason) => write!(f, "{}", reason),
            Refused::Link(path) => write!(f, "'{}' is a link", path),
            Refused::NotADirectory(path) => write!(f, "'{}' is not a directory", path),
            Refused::Spelling {
                asked,
                on_disk: Some(on_disk),
            } => write!(f, "'{}' is spelled '{}' on disk", asked, on_disk),
            Refused::Spelling {
                asked,
                on_disk: None,
            } => write!(f, "'{}' is not spelled that way on disk", asked),
            Refused::Disk(error) => write!(f, "{}", error),
        }
    }
}

impl From<anyhow::Error> for Refused {
    fn from(error: anyhow::Error) -> Self {
        Refused::Disk(error)
    }
}

/// What the name rule says against a name is a refusal as it stands: a
/// caller that asks the rule itself need not name the case.
impl From<NotAPath> for Refused {
    fn from(reason: NotAPath) -> Self {
        Refused::NotAPath(reason)
    }
}

/// Why a walk passed something by. Its `Display` ends the sentence a caller
/// says: `Passing by 'PATH': REASON`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// The name rule refuses the name.
    Name(NotAPath),
    /// It is a link, to anything.
    Link,
    /// It is a directory nested deeper than 64 below the base directory:
    /// its path has more than 64 segments.
    TooDeep,
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Reason::Name(reason) => write!(f, "{}", reason),
            Reason::Link => write!(f, "it is a link"),
            Reason::TooDeep => write!(f, "it is nested deeper than {} directories", MAX_DEPTH),
        }
    }
}

/// Something on disk a walk did not take or go into, and says so
/// (`docs/design/contract-store.md`, "Saying what is passed by").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassedBy {
    /// Where it is, from the base directory, as the disk spells it.
    pub path: String,
    pub reason: Reason,
}

/// What [`Store::walk`] found under a directory. The walk says nothing
/// itself; its caller says what was passed by.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Walked {
    /// The contract paths, sorted.
    pub contracts: Vec<ContractPath>,
    /// What was passed by and is said, in path order. A hidden name, and a
    /// file that does not end in `.yaml` or `.yml`, is passed by and is not
    /// here.
    pub passed_by: Vec<PassedBy>,
}

/// What one name in a directory is to the store. A name it passes by without
/// a word is none of these.
enum Entry {
    Directory(DirPath),
    Contract(ContractPath),
    PassedBy(PassedBy),
}

/// A failure of the disk as a refusal: `Failed to DOING 'PATH': DETAIL`,
/// where `relative` is the path from the base directory and the detail is
/// the disk's own. The disk's error stays underneath for a caller that wants
/// its kind.
fn disk(doing: &str, relative: &str, e: std::io::Error) -> Refused {
    let sentence = if relative.is_empty() {
        format!("Failed to {} the base directory: {}", doing, e)
    } else {
        format!("Failed to {} '{}': {}", doing, relative, e)
    };
    Refused::Disk(anyhow::Error::new(e).context(sentence))
}

/// What is under a refusal that says the base directory is gone, so that
/// [`Refused::is_base_directory_gone`] need not read the sentence.
#[derive(Debug)]
struct BaseDirectoryGone;

impl fmt::Display for BaseDirectoryGone {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("The base directory is not there")
    }
}

impl std::error::Error for BaseDirectoryGone {}

/// The base directory is no longer a real directory: it has gone, or a file
/// or a link is in its place, or a file is on the way to it. A failure of the
/// disk, since the store was opened on one, whatever path was asked for. The
/// sentence says no more than that, and not where it was.
fn base_directory_gone() -> Refused {
    Refused::Disk(anyhow::Error::new(BaseDirectoryGone))
}

/// How a directory spells a name that answered there.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Spelled {
    /// As it was asked for: the listing holds that name.
    AsAsked,
    /// Another way: the listing does not hold the name, and holds one name
    /// that differs from it only in the case of ASCII letters.
    Otherwise(String),
    /// In no one way: the listing does not hold the name, and holds no name
    /// that differs from it only in case, or several.
    NoOneSpelling,
}

/// The names one directory lists, as the disk spells them, read once and
/// held so that many names can be asked of it. A name as asked is looked up
/// in a set, not looked for along the listing: a directory of 3000 contracts
/// is asked 3000 names in one run.
#[derive(Debug, Default)]
struct Listing {
    names: HashSet<String>,
    /// The names again, by what each is with its ASCII letters in lowercase.
    /// Made the first time a name is asked that the listing does not hold as
    /// asked, which is seldom.
    folded: Option<HashMap<String, Vec<String>>>,
}

impl Listing {
    fn of(names: impl IntoIterator<Item = String>) -> Listing {
        Listing {
            names: names.into_iter().collect(),
            folded: None,
        }
    }

    /// The guard's comparison: how this directory spells `asked`.
    ///
    /// Where a file system does not tell case apart, a name answers under
    /// every spelling, and this says whether the one asked for is the one
    /// the disk has.
    fn spelling_of(&mut self, asked: &str) -> Spelled {
        if self.names.contains(asked) {
            return Spelled::AsAsked;
        }
        let names = &self.names;
        let folded = self.folded.get_or_insert_with(|| {
            let mut folded: HashMap<String, Vec<String>> = HashMap::new();
            for name in names {
                let key = name.to_ascii_lowercase();
                folded.entry(key).or_default().push(name.clone());
            }
            folded
        });
        match folded.get(&asked.to_ascii_lowercase()).map(Vec::as_slice) {
            Some([only]) => Spelled::Otherwise(only.clone()),
            _ => Spelled::NoOneSpelling,
        }
    }
}

/// Why [`find_name_mode`] settled on the mode it did. Its `Display` is what
/// a server puts in brackets after the mode when it logs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// An entry of the base directory answers to another spelling of its
    /// name, which the listing does not hold: one entry answered to both.
    Answers { entry: String, asked: String },
    /// Nothing answers to another spelling of an entry's name.
    DoesNotAnswer { entry: String, asked: String },
    /// Something answers to another spelling of an entry's name, and the
    /// listing holds that spelling as well: two entries.
    BothListed { entry: String, asked: String },
    /// No entry has a letter in its name, and a probe file written there
    /// answers to its name in capitals.
    ProbeAnswers,
    /// The same, and the probe file does not answer.
    ProbeDoesNotAnswer,
    /// Neither could be done. Holds what failed, with no path in it but one
    /// from the base directory.
    CouldNotFindOut(String),
}

impl Why {
    /// The mode this comes to: lowercase where one entry answers to two
    /// spellings, and where that could not be found out.
    pub fn mode(&self) -> NameMode {
        match self {
            Why::Answers { .. } | Why::ProbeAnswers | Why::CouldNotFindOut(_) => {
                NameMode::Lowercase
            }
            Why::DoesNotAnswer { .. } | Why::BothListed { .. } | Why::ProbeDoesNotAnswer => {
                NameMode::AsWritten
            }
        }
    }
}

impl fmt::Display for Why {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Why::Answers { entry, asked } => write!(
                f,
                "'{}' also answers to '{}' in the base directory",
                entry, asked
            ),
            Why::DoesNotAnswer { entry, asked } => write!(
                f,
                "'{}' does not answer to '{}' in the base directory",
                entry, asked
            ),
            Why::BothListed { entry, asked } => write!(
                f,
                "'{}' and '{}' are both in the base directory",
                entry, asked
            ),
            Why::ProbeAnswers => write!(
                f,
                "a probe file in the base directory answers to its name in capitals"
            ),
            Why::ProbeDoesNotAnswer => write!(
                f,
                "a probe file in the base directory does not answer to its name in capitals"
            ),
            Why::CouldNotFindOut(reason) => write!(f, "could not find out: {}", reason),
        }
    }
}

/// What a probe file is named, before the number of the process that made
/// it.
const PROBE_PREFIX: &str = ".promise-tracker-probe-";

/// How many times the base directory is listed and an entry chosen before
/// finding the mode gives up on a directory that keeps changing.
const MODE_TRIES: usize = 8;

/// Which entry of a directory to ask about, and the spelling to ask for,
/// given the names the directory lists: the first name, in name order, that
/// has an ASCII letter, and that name with its case changed (to capitals if
/// it has a lowercase letter, else to lowercase). `None` when no name has a
/// letter. Hidden names count, but for a probe file: it is another server's,
/// finding its own mode, and will be gone.
fn spelling_to_ask_for(listed: &[String]) -> Option<(&str, String)> {
    let entry = listed
        .iter()
        .filter(|name| !name.starts_with(PROBE_PREFIX))
        .filter(|name| name.contains(|c: char| c.is_ascii_alphabetic()))
        .min()?;
    let asked = if entry.contains(|c: char| c.is_ascii_lowercase()) {
        entry.to_ascii_uppercase()
    } else {
        entry.to_ascii_lowercase()
    };
    Some((entry, asked))
}

/// What the disk said of the entry chosen and of its other spelling, in the
/// order it was asked: the entry, the other spelling, the entry again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Lookups {
    /// The entry was there under its own spelling, before the other was
    /// asked for.
    entry_answered: bool,
    /// Something is at the other spelling.
    other_answers: bool,
    /// The listing the entry was chosen from holds the other spelling too.
    other_is_listed: bool,
    /// The entry is still there under its own spelling, after.
    entry_answers: bool,
}

/// What the lookups come to, for the entry `entry` asked for as `asked`.
/// `None` when the entry was not there before its other spelling was asked
/// for, or not after: it went after it was listed, and nothing was learned,
/// for the other spelling of a name that is not there answers on no file
/// system. The directory is listed and an entry chosen again.
fn what_the_lookups_say(entry: &str, asked: &str, said: Lookups) -> Option<Why> {
    let (entry, asked) = (entry.to_string(), asked.to_string());
    Some(match said {
        Lookups {
            entry_answered: false,
            ..
        }
        | Lookups {
            entry_answers: false,
            ..
        } => return None,
        Lookups {
            other_answers: false,
            ..
        } => Why::DoesNotAnswer { entry, asked },
        Lookups {
            other_is_listed: true,
            ..
        } => Why::BothListed { entry, asked },
        _ => Why::Answers { entry, asked },
    })
}

/// Whether something is at `path` itself. A link there is something, and is
/// not followed.
fn answers(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Find out whether the file system `base_dir` is on tells `A.yaml` from
/// `a.yaml`, and so which name mode a server over it runs in, and why
/// (`docs/design/contract-store.md`, "Finding the mode").
///
/// It is found out inside the base directory, never from the base
/// directory's own name in its parent, which may be the other side of a
/// mount. An entry that is there is asked for with the case of its name
/// changed, and under its own name before and after: one that has gone
/// meanwhile says nothing, and another is chosen. That nothing answers is
/// believed when it is said twice. With no entry to ask about, a hidden
/// probe file is written, asked for in capitals and removed. Nothing is
/// followed. Where neither can be done the mode is lowercase.
pub fn find_name_mode(base_dir: impl AsRef<Path>) -> (NameMode, Why) {
    let base_dir = base_dir.as_ref();
    let why = settle_name_mode(
        || names_that_are_text(base_dir),
        |name| answers(&base_dir.join(name)),
        || probe_name_mode(base_dir),
    );
    (why.mode(), why)
}

/// The names `dir` lists, but for one that is not text: it cannot be asked
/// for in another case.
fn names_that_are_text(dir: &Path) -> std::io::Result<Vec<String>> {
    let mut names = Vec::new();
    for listed in std::fs::read_dir(dir)? {
        if let Ok(name) = listed?.file_name().into_string() {
            names.push(name);
        }
    }
    Ok(names)
}

fn could_not_find_out(what: &str, e: std::io::Error) -> Why {
    Why::CouldNotFindOut(format!("{}: {}", what, e))
}

/// Finding the mode, with the disk as three questions: what the base
/// directory lists, whether a name in it answers, and what a probe file
/// says, asked only when the listing has no entry to ask about.
///
/// An entry may go between the listing and the lookups (another server's
/// probe, a file being saved). Then the directory is listed again, up to
/// [`MODE_TRIES`] times; one that never holds still gives lowercase.
///
/// "Nothing answers" is the one answer that gives as written from a single
/// entry, and given wrongly it is the fault the mode is there to remove. So
/// it is believed only when the lookups say the same a second time.
///
/// "It answers" may be a second entry, made under the other spelling since
/// the listing, on a file system that tells case apart. So it is believed
/// only when the lookups say the same a second time and a listing taken
/// after them still holds the entry and not its other spelling. One that
/// holds both is two entries, and the next round says so.
fn settle_name_mode(
    mut list: impl FnMut() -> std::io::Result<Vec<String>>,
    mut answers: impl FnMut(&str) -> std::io::Result<bool>,
    probe: impl FnOnce() -> Why,
) -> Why {
    for _ in 0..MODE_TRIES {
        let listed = match list() {
            Ok(listed) => listed,
            Err(e) => return could_not_find_out("the base directory cannot be listed", e),
        };
        let Some((entry, asked)) = spelling_to_ask_for(&listed) else {
            return probe();
        };
        // The entry, its other spelling, the entry again: asked in the
        // order the fields are written.
        let mut ask = || -> std::io::Result<Lookups> {
            Ok(Lookups {
                entry_answered: answers(entry)?,
                other_answers: answers(&asked)?,
                other_is_listed: listed.contains(&asked),
                entry_answers: answers(entry)?,
            })
        };
        let failed = |e| could_not_find_out("the base directory cannot be looked into", e);
        let said = match ask() {
            Ok(said) => said,
            Err(e) => return failed(e),
        };
        match what_the_lookups_say(entry, &asked, said) {
            Some(why @ Why::DoesNotAnswer { .. }) => match ask() {
                Ok(again) if again == said => return why,
                // It changed between the two: nothing is believed of it.
                Ok(_) => {}
                Err(e) => return failed(e),
            },
            Some(why @ Why::Answers { .. }) => {
                let again = match ask() {
                    Ok(again) => again,
                    Err(e) => return failed(e),
                };
                let now = match list() {
                    Ok(now) => now,
                    Err(e) => return could_not_find_out("the base directory cannot be listed", e),
                };
                let one_entry = now.iter().any(|name| name == entry) && !now.contains(&asked);
                if again == said && one_entry {
                    return why;
                }
            }
            Some(why) => return why,
            None => {}
        }
    }
    Why::CouldNotFindOut("the base directory kept changing while it was looked at".to_string())
}

/// What a probe file says: written in `base_dir`, asked for by its name in
/// capitals, and removed.
fn probe_name_mode(base_dir: &Path) -> Why {
    // Hidden, so that a walk and a watcher pass it by without a word. Made
    // only if nothing is there, so nothing is written over or through.
    let probe = format!("{}{}", PROBE_PREFIX, std::process::id());
    let made = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(base_dir.join(&probe));
    if let Err(e) = made {
        return could_not_find_out("a probe file cannot be written in the base directory", e);
    }
    let answered = answers(&base_dir.join(probe.to_ascii_uppercase()));
    let _ = std::fs::remove_file(base_dir.join(&probe));
    match answered {
        Ok(true) => Why::ProbeAnswers,
        Ok(false) => Why::ProbeDoesNotAnswer,
        Err(e) => could_not_find_out("the base directory cannot be looked into", e),
    }
}

/// How to open the file at `path` itself. On Unix the open fails when a link
/// is there, so one put there after it was looked at is not gone through.
fn no_follow() -> std::fs::OpenOptions {
    let mut options = std::fs::OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW);
    options
}

/// The text of the file at `path`.
fn read_no_follow(path: &Path) -> std::io::Result<String> {
    let mut text = String::new();
    no_follow()
        .read(true)
        .open(path)?
        .read_to_string(&mut text)?;
    Ok(text)
}

/// Write `content` to `path`, making the file if there is none.
fn write_no_follow(path: &Path, content: &str) -> std::io::Result<()> {
    let mut options = no_follow();
    options.write(true).create(true).truncate(true);
    options.open(path)?.write_all(content.as_bytes())
}

/// The contracts below one base directory.
#[derive(Debug, Clone)]
pub struct Store {
    /// Resolved when the store was opened, so it is a link nowhere.
    base_dir: PathBuf,
    names: NameMode,
}

impl Store {
    /// The store of the contracts below `base_dir`, with names taken in
    /// `names`. The base directory may be a link, or be reached through one:
    /// it is resolved here, once, and nothing below it ever is.
    pub fn open(base_dir: impl AsRef<Path>, names: NameMode) -> anyhow::Result<Store> {
        let base_dir = base_dir
            .as_ref()
            .canonicalize()
            .context("Failed to canonicalize base directory")?;
        let found = std::fs::symlink_metadata(&base_dir)
            .with_context(|| format!("Failed to look at: {:?}", base_dir))?;
        if !found.is_dir() {
            anyhow::bail!("Base directory is not a directory: {:?}", base_dir);
        }
        Ok(Store { base_dir, names })
    }

    /// The name mode every path given to this store is parsed in.
    pub fn name_mode(&self) -> NameMode {
        self.names
    }

    /// Where `path` (relative) is on disk.
    fn on_disk(&self, path: &str) -> PathBuf {
        if path.is_empty() {
            self.base_dir.clone()
        } else {
            self.base_dir.join(path)
        }
    }

    /// What is at the one place `relative`, without following a link there.
    /// `None` when nothing is.
    fn lstat(&self, relative: &str) -> Result<Option<Metadata>, Refused> {
        match std::fs::symlink_metadata(self.on_disk(relative)) {
            Ok(found) => Ok(Some(found)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(disk("look at", relative, e)),
        }
    }

    /// A look at the base directory itself that does not follow: a real
    /// directory, or a failure of the disk ([`base_directory_gone`]).
    ///
    /// It is one `lstat`, made for each question and never held, by an
    /// [`Asking`] either: a run can be long, and the answer would be stale
    /// for the rest of it.
    fn base_directory(&self) -> Result<(), Refused> {
        match std::fs::symlink_metadata(&self.base_dir) {
            Ok(found) if found.is_dir() => Ok(()),
            Ok(_) => Err(base_directory_gone()),
            // Nothing is there, or a file is on the way to it.
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                Err(base_directory_gone())
            }
            Err(e) => Err(disk("look at", "", e)),
        }
    }

    /// What is at each segment of `path` that is there, from the first down,
    /// with a look at each that does not follow. It ends at the first
    /// segment with nothing there, and after one that is not a directory, so
    /// it is as long as the path only when something is at the path. A
    /// link, on the way or at the path itself, is refused.
    ///
    /// The base directory is looked at first, and is none of the segments:
    /// one that is not there is refused, whatever the path.
    fn way_there(&self, path: &DirPath) -> Result<Vec<Metadata>, Refused> {
        self.base_directory()?;
        let mut found: Vec<Metadata> = Vec::new();
        for segment in path.way_down() {
            if found.last().is_some_and(|above| !above.is_dir()) {
                break;
            }
            let Some(here) = self.lstat(segment)? else {
                break;
            };
            if here.is_symlink() {
                return Err(Refused::Link(segment.to_string()));
            }
            found.push(here);
        }
        Ok(found)
    }

    /// What is at `path`, where `found` is what `Store::way_there` gave for
    /// it: a directory, a file when the path is a contract path too, and
    /// otherwise nothing. The base directory has no segments, and is a
    /// directory: the way there is refused when it is not.
    fn there(path: &DirPath, found: &[Metadata]) -> There {
        if path.is_root() {
            return There::Directory;
        }
        let is_there = found.len() == path.way_down().count();
        match found.last().filter(|_| is_there) {
            Some(found) if found.is_dir() => There::Directory,
            Some(found) if found.is_file() && path.as_contract().is_ok() => There::File,
            _ => There::Nothing,
        }
    }

    /// What is at `path`, with nothing read: no file's text and no
    /// directory's listing, only a look at each segment on the way down that
    /// does not follow. It does not ask how the path is spelled, so where
    /// the file system does not tell case apart it answers to every
    /// spelling: [`Store::reach`] is what a caller asks. A walk starts with
    /// this, of a directory its caller reached.
    ///
    /// A file is [`There::File`] only when the path is a contract path too.
    /// A file on the way is [`There::Nothing`]. A link at the path, or on the
    /// way to it, is refused ([`Refused::Link`], holding the path of the
    /// link).
    ///
    /// The base directory is a directory, or the disk has failed: where it
    /// has gone, or has a file or a link in its place, every path is refused
    /// ([`Refused::Disk`]: `The base directory is not there`).
    fn look(&self, path: &DirPath) -> Result<There, Refused> {
        Ok(Store::there(path, &self.way_there(path)?))
    }

    /// A run of questions, with each directory's listing read once for all
    /// of them. See [`Asking`].
    pub fn asking(&self) -> Asking<'_> {
        Asking {
            store: self,
            listings: HashMap::new(),
            listings_read: 0,
        }
    }

    /// What is at `path`, when every segment of it that is there is spelled
    /// as its directory lists it (`docs/design/contract-store.md`, "The
    /// guard"): one question, of an [`Asking`] of its own. See
    /// [`Asking::reach`].
    pub fn reach(&self, path: &DirPath) -> Result<There, Refused> {
        self.asking().reach(path)
    }

    /// The names the directory `dir` lists, as the disk spells them. `None`
    /// when nothing is there. `dir` is a real directory its caller has
    /// looked at. The base directory, gone since, is said to be gone.
    fn listing(&self, dir: &str) -> Result<Option<Listing>, Refused> {
        let failed = |e: std::io::Error| disk("list", dir, e);
        let listing = match std::fs::read_dir(self.on_disk(dir)) {
            Ok(listing) => listing,
            Err(e) if e.kind() == ErrorKind::NotFound && dir.is_empty() => {
                return Err(base_directory_gone());
            }
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(failed(e)),
        };
        let mut names = Vec::new();
        for listed in listing {
            let name = listed.map_err(failed)?.file_name();
            names.push(name.to_string_lossy().into_owned());
        }
        Ok(Some(Listing::of(names)))
    }

    /// What `path` holds: one reaching of it on disk, and one reading of
    /// what is there. One question, of an [`Asking`] of its own. See
    /// [`Asking::get`].
    pub fn get(&self, path: &DirPath) -> Result<Found, Refused> {
        self.asking().get(path)
    }

    /// What a listing of `dir` shows: the directories and the contracts.
    /// What is passed by is left out and nothing is said of it: every
    /// listing would say it again.
    fn listed(&self, dir: &DirPath) -> Result<Vec<DirectoryEntry>, Refused> {
        let listed = self.entries(dir)?.into_iter().filter_map(|(name, entry)| {
            let entry_type = match entry {
                Entry::Directory(_) => EntryType::Directory,
                Entry::Contract(_) => EntryType::Contract,
                Entry::PassedBy(_) => return None,
            };
            Some(DirectoryEntry { name, entry_type })
        });
        Ok(listed.collect())
    }

    /// Save `text` at `contract`, making real directories as needed. Nothing
    /// is written over or through a link, or at a path that is there under
    /// another spelling ([`Refused::Spelling`]: every segment that is there,
    /// the file included, is asked as [`Store::reach`] asks it; one that is
    /// not there under any spelling may be made). A link, and a file on the
    /// way, are said before a spelling is. A refusal leaves nothing behind.
    ///
    /// A base directory that is not there is said before any of them
    /// ([`Refused::Disk`]). It is not made again, and nothing is written
    /// through a link in its place.
    pub fn write(&self, contract: &ContractPath, text: &str) -> Result<(), Refused> {
        // Look at the base directory, each directory on the way, then the
        // file, then how each is spelled, before making anything: a refusal
        // leaves nothing behind. One at a time, so a way too long for the
        // disk stops at the first name it will not take. The guard's way
        // there looks at the base directory again.
        self.base_directory()?;
        let way = contract.dir();
        let mut missing_dirs = Vec::new();
        for dir in way.way_down() {
            match self.lstat(dir)? {
                Some(found) if found.is_symlink() => {
                    return Err(Refused::Link(dir.to_string()));
                }
                Some(found) if !found.is_dir() => {
                    return Err(Refused::NotADirectory(dir.to_string()));
                }
                Some(_) => {}
                None => missing_dirs.push(dir),
            }
        }
        if self
            .lstat(contract.as_str())?
            .is_some_and(|found| found.is_symlink())
        {
            return Err(Refused::Link(contract.to_string()));
        }
        let path = contract.as_dir();
        self.asking().guard(&path, &self.way_there(&path)?)?;

        for dir in missing_dirs {
            std::fs::create_dir(self.on_disk(dir)).map_err(|e| disk("create directory", dir, e))?;
        }
        write_no_follow(&self.on_disk(contract.as_str()), text)
            .map_err(|e| disk("write", contract.as_str(), e))
    }

    /// The contract paths under `dir`, at any depth, and beside them what was
    /// passed by and is said: a link, a directory or a `.yaml`/`.yml` file
    /// whose name the rule refuses, and a directory nested deeper than 64.
    /// Nothing is logged here.
    ///
    /// A directory that is not there, or where a file is, gives nothing. One
    /// with a link on the way to it is refused as a link. One that is there
    /// and cannot be read, at any depth, is an error, and so is any `dir`
    /// when the base directory is not there.
    pub fn walk(&self, dir: &DirPath) -> Result<Walked, Refused> {
        let mut walked = Walked::default();
        if self.look(dir)? == There::Directory {
            self.walk_into(dir, &mut walked)?;
            walked.contracts.sort();
            walked.passed_by.sort_by(|a, b| a.path.cmp(&b.path));
        }
        Ok(walked)
    }

    fn walk_into(&self, dir: &DirPath, walked: &mut Walked) -> Result<(), Refused> {
        if dir.way_down().count() > MAX_DEPTH {
            walked.passed_by.push(PassedBy {
                path: dir.to_string(),
                reason: Reason::TooDeep,
            });
            return Ok(());
        }
        for (_, entry) in self.entries(dir)? {
            match entry {
                Entry::Directory(child) => self.walk_into(&child, walked)?,
                Entry::Contract(contract) => walked.contracts.push(contract),
                Entry::PassedBy(passed) => walked.passed_by.push(passed),
            }
        }
        Ok(())
    }

    /// Where the directory `dir` is on disk, when a real directory is
    /// reached there: one question, of an [`Asking`] of its own. See
    /// [`Asking::directory_on_disk`].
    pub fn directory_on_disk(&self, dir: &DirPath) -> Result<Option<PathBuf>, Refused> {
        self.asking().directory_on_disk(dir)
    }

    /// What a walk says of `seen`, a path below the base directory as the
    /// disk spells it: the first thing on the way to it, or at it, that is
    /// there and is a link or has a name the rule refuses, when a walk would
    /// say so. `None` when a walk would take it or pass it by without a word,
    /// and when the base directory is not there: nothing is looked at through
    /// a link in its place.
    ///
    /// For a caller that hears of a name from the disk and not from a walk:
    /// such a name may be one the rule refuses, which no other call takes.
    pub fn passed_by(&self, seen: &str) -> Option<PassedBy> {
        self.base_directory().ok()?;
        let mut dir = DirPath::root();
        for name in seen.split('/') {
            if name.is_empty() {
                return None;
            }
            let path = self.on_disk(dir.as_str()).join(name);
            let kind = || std::fs::symlink_metadata(&path).map(|found| found.file_type());
            match self.entry(&dir, name, kind).ok()?? {
                Entry::PassedBy(passed) => return Some(passed),
                Entry::Directory(child) => dir = child,
                Entry::Contract(_) => return None,
            }
        }
        None
    }

    /// What the name `name` in `dir` is: the one place that decides it, for
    /// the walk and the listing alike. `kind` looks at it without following,
    /// and is not asked about a hidden name.
    ///
    /// In this order: a hidden name is passed by without a word, whatever it
    /// is; a link is passed by and said; a directory, or a file ending in
    /// `.yaml` or `.yml`, whose name the rule refuses is passed by and said
    /// (`NotAPath::is_said_of`); a directory is a directory, and a file at a
    /// contract path a contract. Anything else is passed by without a word.
    fn entry(
        &self,
        dir: &DirPath,
        name: &str,
        kind: impl FnOnce() -> std::io::Result<FileType>,
    ) -> std::io::Result<Option<Entry>> {
        let child = dir.child(name, self.names);
        if matches!(child, Err(NotAPath::Hidden(_))) {
            return Ok(None);
        }
        let kind = kind()?;
        let passed_by = |reason| {
            let path = if dir.is_root() {
                name.to_string()
            } else {
                format!("{}/{}", dir, name)
            };
            Some(Entry::PassedBy(PassedBy { path, reason }))
        };
        if kind.is_symlink() {
            return Ok(passed_by(Reason::Link));
        }
        let is_either = kind.is_dir() || kind.is_file();
        Ok(match child {
            Err(reason) if is_either && reason.is_said_of(name, kind.is_dir()) => {
                passed_by(Reason::Name(reason))
            }
            Err(_) => None,
            Ok(child) if kind.is_dir() => Some(Entry::Directory(child)),
            Ok(child) if kind.is_file() => child.as_contract().ok().map(Entry::Contract),
            Ok(_) => None,
        })
    }

    /// What is directly in the real directory `dir`, by name. A name that is
    /// passed by without a word is left out.
    fn entries(&self, dir: &DirPath) -> Result<Vec<(String, Entry)>, Refused> {
        let failed = |e: std::io::Error| disk("list", dir.as_str(), e);
        let listing = match std::fs::read_dir(self.on_disk(dir.as_str())) {
            Ok(listing) => listing,
            // Gone since it was looked at. The base directory is said to be
            // gone, as a look says it; nothing is in any other.
            Err(e) if e.kind() == ErrorKind::NotFound && dir.is_root() => {
                return Err(base_directory_gone());
            }
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(failed(e)),
        };

        let mut entries = Vec::new();
        for listed in listing {
            let listed = listed.map_err(failed)?;
            // A name that is not text reads with a character the rule refuses.
            let name = listed.file_name();
            let name = name.to_string_lossy();
            // `file_type` is the entry's own: it does not follow a link.
            match self.entry(dir, &name, || listed.file_type()) {
                Ok(Some(entry)) => entries.push((name.into_owned(), entry)),
                Ok(None) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(failed(e)),
            }
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(entries)
    }
}

/// A run of questions asked of a [`Store`] together: one request, one
/// subscription, one batch of events, the contracts read at start. It holds
/// the listing of each directory it has had to read, so that the guard reads
/// a directory once for the run however many names in it are asked about.
/// Asking 3000 contracts of one directory one at a time reads 3000 listings
/// of 3000 names; asking them of one of these reads one.
///
/// **It is never kept across requests, subscriptions or batches.** A listing
/// it holds may be stale for as long as the run lasts, and no longer: the
/// next run reads the disk again. Within a run, a name the disk finds and a
/// held listing does not have has that listing read once more before
/// anything is said of its spelling.
///
/// Only the listings are held. Each question still looks at the base
/// directory and at each segment of its path, and reads what it gives.
#[derive(Debug)]
pub struct Asking<'a> {
    store: &'a Store,
    /// By directory, from the base directory: what it lists, or `None`
    /// where nothing was there to list.
    listings: HashMap<String, Option<Listing>>,
    listings_read: usize,
}

impl Asking<'_> {
    /// How many directory listings this run has read for the guard so far.
    pub fn listings_read(&self) -> usize {
        self.listings_read
    }

    /// What is at `path`, when every segment of the path that is there is
    /// spelled as its directory lists it (`docs/design/contract-store.md`,
    /// "The guard"). A directory, a file at a contract path, or nothing.
    ///
    /// A link is refused first, at the path or on the way to it
    /// ([`Refused::Link`], holding the path of the link). Then a path the
    /// disk finds under a spelling its directory does not list is refused
    /// ([`Refused::Spelling`]), whether or not anything is at its end: a
    /// segment that is there under no spelling is simply not there. This
    /// needs the listing of the directory above each segment that is there;
    /// one that cannot be listed is a failure of the disk, for nothing can
    /// be said of a spelling in it.
    ///
    /// A file that is not at a contract path is one the store passes by
    /// without a word, so nothing is said of its spelling either: whatever
    /// it is called, nothing is there.
    ///
    /// Before all of these, the base directory is a directory, or the disk
    /// has failed: where it is no longer a real directory every path is
    /// refused ([`Refused::Disk`]), and so [`Asking::get`] and
    /// [`Asking::directory_on_disk`] of every path are.
    pub fn reach(&mut self, path: &DirPath) -> Result<There, Refused> {
        let found = self.store.way_there(path)?;
        if !self.guard(path, &found)? {
            return Ok(There::Nothing);
        }
        Ok(Store::there(path, &found))
    }

    /// The guard: refuses `path` when a segment of it that is there is not
    /// in the listing of the directory above it as it was asked for.
    /// `found` is what is at each segment that is there, as
    /// `Store::way_there` gives it, so a link has been refused already and
    /// is said before a spelling. `false` when a segment has gone since:
    /// nothing is at the path.
    ///
    /// A segment that is neither a directory nor at a contract path is not
    /// asked about, and ends it: the store says nothing of such a file.
    fn guard(&mut self, path: &DirPath, found: &[Metadata]) -> Result<bool, Refused> {
        let asked = path.as_str();
        let refused = |on_disk| Refused::Spelling {
            asked: asked.to_string(),
            on_disk,
        };
        let names = self.store.names;
        // Each segment that is there, as its directory lists it.
        let mut as_listed: Vec<String> = Vec::new();
        let mut differs = false;
        let mut above = "";
        for (here, found) in path.way_down().zip(found) {
            let is_contract = || DirPath::parse(here, names).is_ok_and(|p| p.as_contract().is_ok());
            if !found.is_dir() && !is_contract() {
                break;
            }
            let name = here.rsplit('/').next().unwrap_or(here);
            match self.spelling(above, name)? {
                // The directory above has gone since it was looked at.
                None => return Ok(false),
                Some(Spelled::AsAsked) => as_listed.push(name.to_string()),
                Some(Spelled::Otherwise(other)) => {
                    differs = true;
                    as_listed.push(other);
                }
                // Gone since it was looked at, or a name the disk finds
                // under more than the case of ASCII letters.
                Some(Spelled::NoOneSpelling) if self.store.lstat(here)?.is_none() => {
                    return Ok(false);
                }
                Some(Spelled::NoOneSpelling) => return Err(refused(None)),
            }
            above = here;
        }
        if !differs {
            return Ok(true);
        }
        // What is not there, or is not asked about, stays as it was asked
        // for.
        let rest = asked.split('/').skip(as_listed.len());
        let on_disk: Vec<&str> = as_listed.iter().map(String::as_str).chain(rest).collect();
        Err(refused(Some(on_disk.join("/"))))
    }

    /// How the directory `dir` spells `name`, which the disk has just found
    /// in it, from the listing held for `dir`, read now if none is. `None`
    /// when no directory is there to list.
    ///
    /// A held listing may be older than the name. So when it does not have
    /// the name in one spelling, it is read again, once, before that is
    /// believed.
    fn spelling(&mut self, dir: &str, name: &str) -> Result<Option<Spelled>, Refused> {
        let was_held = self.listings.contains_key(dir);
        let mut spelled = self.spelling_held(dir, name)?;
        let found_one = matches!(spelled, Some(Spelled::AsAsked | Spelled::Otherwise(_)));
        if was_held && !found_one {
            self.listings.remove(dir);
            spelled = self.spelling_held(dir, name)?;
        }
        Ok(spelled)
    }

    fn spelling_held(&mut self, dir: &str, name: &str) -> Result<Option<Spelled>, Refused> {
        if !self.listings.contains_key(dir) {
            let listing = self.store.listing(dir)?;
            self.listings_read += 1;
            self.listings.insert(dir.to_string(), listing);
        }
        let listing = self.listings.get_mut(dir).and_then(Option::as_mut);
        Ok(listing.map(|listing| listing.spelling_of(name)))
    }

    /// What `path` holds: one reaching of it on disk ([`Asking::reach`]),
    /// and one reading of what is there.
    ///
    /// It takes the wider of the two path types because the name cannot say
    /// which will be found. A file is given only when the path is a contract
    /// path too, so `notes.txt` on disk is [`Found::Nothing`]. A link at the
    /// path, or on the way to it, is refused ([`Refused::Link`]), and so is
    /// a path spelled another way on disk ([`Refused::Spelling`]).
    pub fn get(&mut self, path: &DirPath) -> Result<Found, Refused> {
        let store = self.store;
        match self.reach(path)? {
            There::Nothing => Ok(Found::Nothing),
            There::Directory => Ok(Found::Directory(store.listed(path)?)),
            There::File => match read_no_follow(&store.on_disk(path.as_str())) {
                Ok(text) => Ok(Found::Contract(text)),
                // Gone since it was looked at.
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(Found::Nothing),
                Err(e) => Err(disk("read", path.as_str(), e)),
            },
        }
    }

    /// Where the directory `dir` is on disk, when a real directory is there
    /// with no link on the way to it. `None` when nothing is there, or what
    /// is there or on the way is not a directory. A link, on the way or at
    /// the path itself, is refused, and so is every path when the base
    /// directory is not there.
    ///
    /// For taking a watch: the watcher must hand the operating system a
    /// path, and is told of changes under the disk's spelling of it. So the
    /// directory is reached as a request reaches one ([`Asking::reach`]): a
    /// spelling the disk does not have is refused, and the path given is the
    /// one asked for, which is the disk's. Nothing is put in a name's place,
    /// and nothing is resolved.
    pub fn directory_on_disk(&mut self, dir: &DirPath) -> Result<Option<PathBuf>, Refused> {
        let is_there = self.reach(dir)? == There::Directory;
        Ok(is_there.then(|| self.store.on_disk(dir.as_str())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODE: NameMode = NameMode::AsWritten;
    const TEXT: &str = "kind: Agent\nname: a\n";

    /// A base directory of its own, and the store opened on it. The base
    /// directory is `base` in a temporary one, so a test can put things
    /// beside it.
    struct Fixture {
        temp: tempfile::TempDir,
        store: Store,
    }

    impl Fixture {
        fn new(files: &[&str]) -> Fixture {
            Fixture::in_mode(files, MODE)
        }

        /// The same, with the store taking names in `mode`.
        fn in_mode(files: &[&str], mode: NameMode) -> Fixture {
            let temp = tempfile::tempdir().expect("temp dir");
            std::fs::create_dir(temp.path().join("base")).expect("base dir");
            let fixture = Fixture {
                store: Store::open(temp.path().join("base"), mode).expect("store"),
                temp,
            };
            for file in files {
                fixture.put(file, TEXT);
            }
            fixture
        }

        /// Where `relative` is, from the temporary directory.
        fn path(&self, relative: &str) -> PathBuf {
            self.temp.path().join(relative)
        }

        /// Write a file below the temporary directory, with its directories.
        fn put(&self, relative: &str, content: &str) {
            let target = self.path(relative);
            std::fs::create_dir_all(target.parent().unwrap()).expect("create parent");
            std::fs::write(target, content).expect("write");
        }

        fn read(&self, relative: &str) -> String {
            std::fs::read_to_string(self.path(relative)).expect("read")
        }

        #[cfg(unix)]
        fn link(&self, target: &str, relative: &str) {
            std::os::unix::fs::symlink(target, self.path(relative)).expect("link");
        }

        /// The contract paths a walk of `dir` finds.
        fn walked(&self, dir: &str) -> Vec<String> {
            let walked = self.store.walk(&directory(dir)).expect("walk");
            walked.contracts.iter().map(|c| c.to_string()).collect()
        }

        /// What a walk of `dir` passed by, each as `PATH: REASON`.
        fn passed_by(&self, dir: &str) -> Vec<String> {
            let walked = self.store.walk(&directory(dir)).expect("walk");
            walked.passed_by.iter().map(said).collect()
        }

        /// The listing of `dir`, a directory as `NAME/`.
        fn listed(&self, dir: &str) -> Vec<String> {
            match self.store.get(&directory(dir)).expect("get") {
                Found::Directory(entries) => entries
                    .into_iter()
                    .map(|entry| match entry.entry_type {
                        EntryType::Directory => format!("{}/", entry.name),
                        EntryType::Contract => entry.name,
                    })
                    .collect(),
                other => panic!("{:?} is not a directory: {:?}", dir, other),
            }
        }
    }

    fn contract(path: &str) -> ContractPath {
        ContractPath::parse(path, MODE).expect("a contract path")
    }

    fn directory(path: &str) -> DirPath {
        DirPath::parse(path, MODE).expect("a directory path")
    }

    fn said(passed: &PassedBy) -> String {
        format!("{}: {}", passed.path, passed.reason)
    }

    /// The link a call was refused for.
    fn link_of<T: fmt::Debug>(answer: Result<T, Refused>) -> String {
        match answer {
            Err(Refused::Link(path)) => path,
            other => panic!("not refused as a link: {:?}", other),
        }
    }

    const CHARACTER: &str =
        "is not allowed in a contract path, only a-z, A-Z, 0-9, '-', '_' and '.'";

    /// `docs/design/contract-store.md`, "Links": every kind of link gets the
    /// one answer from the walk, a listing and `get`. It is not there.
    #[test]
    #[cfg(unix)]
    fn no_kind_of_link_is_there() {
        let fx = Fixture::new(&[
            "base/plain.yaml",
            "base/real/inside.yaml",
            "outside/secret.yaml",
        ]);
        // To a file, and to a directory, inside the base directory.
        fx.link("plain.yaml", "base/linkfile.yaml");
        fx.link("real", "base/linkdir");
        // Out of it.
        fx.link("../outside/secret.yaml", "base/out.yaml");
        fx.link("../outside", "base/outdir");
        // Ones that loop: back up the tree, and to itself.
        fx.link("..", "base/real/loop");
        fx.link("self.yaml", "base/self.yaml");
        // A broken one.
        fx.link("nowhere.yaml", "base/broken.yaml");
        // A hidden one is passed by without a word, like any hidden name.
        fx.link("real", "base/.hidden");
        let links = [
            "broken.yaml",
            "linkdir",
            "linkfile.yaml",
            "out.yaml",
            "outdir",
            "real/loop",
            "self.yaml",
        ];

        assert_eq!(fx.walked(""), ["plain.yaml", "real/inside.yaml"]);
        let expected: Vec<String> = links
            .iter()
            .map(|link| format!("{}: it is a link", link))
            .collect();
        assert_eq!(fx.passed_by(""), expected);
        assert_eq!(fx.walked("real"), ["real/inside.yaml"]);
        assert_eq!(fx.passed_by("real"), ["real/loop: it is a link"]);

        assert_eq!(fx.listed(""), ["plain.yaml", "real/"]);
        assert_eq!(fx.listed("real"), ["inside.yaml"]);

        // Asked for outright, each is refused, and so is a path through it.
        for link in links {
            assert_eq!(link_of(fx.store.get(&directory(link))), link);
            for below in ["inside.yaml", "real/inside.yaml", "deep/er"] {
                let through = directory(&format!("{}/{}", link, below));
                assert_eq!(link_of(fx.store.get(&through)), link, "{}", through);
            }
            assert_eq!(link_of(fx.store.walk(&directory(link))), link);
            assert_eq!(link_of(fx.store.look(&directory(link))), link);
            let below = format!("{}/x.yaml", link);
            assert_eq!(link_of(fx.store.walk(&directory(&below))), link);
            assert_eq!(link_of(fx.store.write(&contract(&below), "new")), link);
        }
        assert_eq!(fx.read("outside/secret.yaml"), TEXT);
        assert_eq!(fx.read("base/plain.yaml"), TEXT);
    }

    #[test]
    fn a_walk_gives_the_contract_paths_sorted() {
        let fx = Fixture::new(&[
            "base/b.yml",
            "base/a.yaml",
            "base/a/b.yaml",
            "base/sub/deep/c.yaml",
            "base/sub/a.yaml",
            "base/Sub2/z.yaml",
            "base/a.yaml.d/in.yml",
        ]);
        std::fs::create_dir(fx.path("base/empty")).unwrap();
        // By path, which is not the order a walk goes down in.
        assert_eq!(
            fx.walked(""),
            [
                "Sub2/z.yaml",
                "a.yaml",
                "a.yaml.d/in.yml",
                "a/b.yaml",
                "b.yml",
                "sub/a.yaml",
                "sub/deep/c.yaml",
            ]
        );
        assert_eq!(fx.walked("sub"), ["sub/a.yaml", "sub/deep/c.yaml"]);
        assert_eq!(fx.walked("sub/deep"), ["sub/deep/c.yaml"]);
        assert_eq!(fx.walked("empty"), Vec::<String>::new());
        assert_eq!(fx.passed_by(""), Vec::<String>::new());
    }

    /// `docs/design/contract-store.md`, "Saying what is passed by".
    #[test]
    fn a_walk_says_what_it_passes_by_but_for_hidden_names_and_other_files() {
        let fx = Fixture::new(&[
            "base/ok.yaml",
            "base/sub/ok.yml",
            // Said: a contract and a directory the rule refuses.
            "base/a b.yaml",
            "base/my docs/inside.yaml",
            "base/sub/c+d.yml",
            // Not said: hidden names, and files that are not contracts
            // whatever their names.
            "base/.hidden.yaml",
            "base/.hidden dir/inside.yaml",
            "base/.git/config.yaml",
            "base/sub/.cache/inside.yaml",
            "base/notes.txt",
            "base/my notes.txt",
            "base/sub/a.YAML",
        ]);
        assert_eq!(fx.walked(""), ["ok.yaml", "sub/ok.yml"]);
        assert_eq!(
            fx.passed_by(""),
            [
                format!("a b.yaml: ' ' {}", CHARACTER),
                format!("my docs: ' ' {}", CHARACTER),
                format!("sub/c+d.yml: '+' {}", CHARACTER),
            ]
        );
        assert_eq!(
            fx.passed_by("sub"),
            [format!("sub/c+d.yml: '+' {}", CHARACTER)]
        );
        assert_eq!(fx.listed(""), ["ok.yaml", "sub/"]);
        assert_eq!(fx.listed("sub"), ["ok.yml"]);
    }

    #[test]
    fn a_walk_goes_no_deeper_than_the_limit() {
        let fx = Fixture::new(&[]);
        let at = |depth: usize| vec!["d"; depth].join("/");
        for depth in [MAX_DEPTH, MAX_DEPTH + 1, MAX_DEPTH + 2] {
            fx.put(&format!("base/{}/a.yaml", at(depth)), TEXT);
        }
        let too_deep = format!(
            "{}: it is nested deeper than 64 directories",
            at(MAX_DEPTH + 1)
        );

        assert_eq!(fx.walked(""), [format!("{}/a.yaml", at(MAX_DEPTH))]);
        assert_eq!(fx.passed_by(""), [too_deep.clone()]);
        // The depth is counted from the base directory, wherever a walk
        // starts.
        assert_eq!(
            fx.walked(&at(MAX_DEPTH)),
            [format!("{}/a.yaml", at(MAX_DEPTH))]
        );
        assert_eq!(fx.walked(&at(MAX_DEPTH + 1)), Vec::<String>::new());
        assert_eq!(fx.passed_by(&at(MAX_DEPTH + 1)), [too_deep]);
    }

    #[test]
    fn a_walk_of_a_directory_that_is_not_there_gives_nothing() {
        let fx = Fixture::new(&["base/a.yaml", "base/sub/b.yaml"]);
        // Nothing there, a file there, and a file on the way.
        for dir in [
            "nope",
            "nope/deeper",
            "a.yaml",
            "a.yaml/deeper",
            "sub/b.yaml",
        ] {
            let walked = fx.store.walk(&directory(dir)).expect("walk");
            assert_eq!(walked, Walked::default(), "{}", dir);
            let there = fx.store.look(&directory(dir)).expect("look");
            assert!(!matches!(there, There::Directory), "{}: {:?}", dir, there);
        }
    }

    /// A directory held at a mode that takes its listing away, and opened
    /// again when this is dropped: an assertion that fails meanwhile leaves
    /// nothing the temporary directory cannot delete.
    #[cfg(unix)]
    struct Closed(PathBuf);

    #[cfg(unix)]
    impl Closed {
        /// Close `path` to `mode`. `None` for whoever may list it all the
        /// same (root): the test has nothing to show there.
        fn new(path: PathBuf, mode: u32) -> Option<Closed> {
            let closed = Closed(path);
            closed.set(mode);
            std::fs::read_dir(&closed.0).is_err().then_some(closed)
        }

        fn set(&self, mode: u32) {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(mode));
        }
    }

    #[cfg(unix)]
    impl Drop for Closed {
        fn drop(&mut self) {
            self.set(0o755);
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_walk_of_a_directory_that_cannot_be_read_is_an_error() {
        let fx = Fixture::new(&["base/a.yaml", "base/sub/closed/b.yaml"]);
        let Some(_closed) = Closed::new(fx.path("base/sub/closed"), 0o000) else {
            return;
        };

        for dir in ["", "sub", "sub/closed"] {
            let walked = fx.store.walk(&directory(dir));
            assert!(
                matches!(walked, Err(Refused::Disk(_))),
                "{}: {:?}",
                dir,
                walked
            );
        }
        let listing = fx.store.get(&directory("sub/closed"));
        assert!(matches!(listing, Err(Refused::Disk(_))), "{:?}", listing);
        // It is there, and its own directory lists it.
        assert_eq!(fx.listed("sub"), ["closed/"]);
    }

    /// A look goes down by name and asks for no listing, so it sees into a
    /// directory that may be gone through and not listed.
    #[test]
    #[cfg(unix)]
    fn a_look_reads_no_listing() {
        let fx = Fixture::new(&["base/sub/quiet/a.yaml", "base/sub/quiet/deep/b.yaml"]);
        let Some(_quiet) = Closed::new(fx.path("base/sub/quiet"), 0o111) else {
            return;
        };
        let look = |path: &str| fx.store.look(&directory(path)).unwrap();
        assert_eq!(look("sub/quiet"), There::Directory);
        assert_eq!(look("sub/quiet/a.yaml"), There::File);
        assert_eq!(look("sub/quiet/deep"), There::Directory);
        assert_eq!(look("sub/quiet/nope.yaml"), There::Nothing);
        assert_eq!(fx.store.passed_by("sub/quiet/a.yaml"), None);

        // What lists it is refused by the disk.
        let listing = fx.store.get(&directory("sub/quiet"));
        assert!(matches!(listing, Err(Refused::Disk(_))), "{:?}", listing);
        let walked = fx.store.walk(&DirPath::root());
        assert!(matches!(walked, Err(Refused::Disk(_))), "{:?}", walked);
    }

    /// The guard cannot say how a name is spelled in a directory that cannot
    /// be listed, so a request for what is there below one is refused as a
    /// failure of the disk. A look still sees through it.
    #[test]
    #[cfg(unix)]
    fn nothing_is_reached_in_a_directory_that_cannot_be_listed() {
        let fx = Fixture::new(&["base/sub/quiet/a.yaml", "base/sub/quiet/deep/b.yaml"]);
        // May be gone into and written in, and not listed.
        let Some(quiet) = Closed::new(fx.path("base/sub/quiet"), 0o333) else {
            return;
        };
        let denied = std::fs::read_dir(&quiet.0)
            .map(|_| ())
            .map_err(|e| e.to_string());
        let sentence = format!("Failed to list 'sub/quiet': {}", denied.unwrap_err());
        let file = directory("sub/quiet/a.yaml");
        let deep = directory("sub/quiet/deep");

        assert_eq!(fx.store.look(&file).unwrap(), There::File);
        assert_eq!(fx.store.look(&deep).unwrap(), There::Directory);

        assert_eq!(disk_sentence(&fx, fx.store.reach(&file)), sentence);
        assert_eq!(disk_sentence(&fx, fx.store.reach(&deep)), sentence);
        assert_eq!(disk_sentence(&fx, fx.store.get(&file)), sentence);
        assert_eq!(disk_sentence(&fx, fx.store.get(&deep)), sentence);
        assert_eq!(
            disk_sentence(&fx, fx.store.directory_on_disk(&deep)),
            sentence
        );
        for path in [
            "sub/quiet/a.yaml",
            "sub/quiet/deep/b.yaml",
            "sub/quiet/deep/new/c.yaml",
        ] {
            let written = fx.store.write(&contract(path), "new");
            assert_eq!(disk_sentence(&fx, written), sentence, "{}", path);
        }

        // The directory itself is listed by the one above it, and is reached.
        // So is a path in it with nothing there, under any spelling: a write
        // may make it.
        assert_eq!(
            fx.store.reach(&directory("sub/quiet")).unwrap(),
            There::Directory
        );
        let nope = directory("sub/quiet/nope/c.yaml");
        assert_eq!(fx.store.reach(&nope).unwrap(), There::Nothing);
        assert_eq!(fx.store.get(&nope).unwrap(), Found::Nothing);
        let made = contract("sub/quiet/new/c.yaml");
        fx.store.write(&made, "made").expect("write");

        drop(quiet);
        assert_eq!(fx.read("base/sub/quiet/a.yaml"), TEXT);
        assert_eq!(fx.read("base/sub/quiet/deep/b.yaml"), TEXT);
        assert_eq!(fx.read("base/sub/quiet/new/c.yaml"), "made");
        assert_eq!(fx.listed("sub/quiet/deep"), ["b.yaml"]);
    }

    #[test]
    fn get_gives_a_contract_a_directory_or_nothing() {
        let fx = Fixture::new(&[
            "base/b.yaml",
            "base/a.yml",
            "base/notes.txt",
            "base/sub/c.yaml",
            "base/sub/notes.txt",
            "base/a.yaml/inside.yaml",
        ]);
        fx.put("base/sub/c.yaml", "the text");
        std::fs::create_dir(fx.path("base/empty")).unwrap();
        let get = |path: &str| fx.store.get(&directory(path)).expect("get");

        assert_eq!(get("sub/c.yaml"), Found::Contract("the text".to_string()));
        assert_eq!(get("a.yml"), Found::Contract(TEXT.to_string()));

        // A directory, with what is directly in it by name. One named as a
        // contract is a directory all the same, and an empty one is listed.
        assert_eq!(fx.listed("sub"), ["c.yaml"]);
        assert_eq!(fx.listed("a.yaml"), ["inside.yaml"]);
        assert_eq!(fx.listed("empty"), Vec::<String>::new());
        // The base directory.
        let root = ["a.yaml/", "a.yml", "b.yaml", "empty/", "sub/"];
        assert_eq!(fx.listed(""), root);

        // Nothing there, a file that is not at a contract path, and a file
        // on the way.
        for nothing in [
            "nope",
            "nope.yaml",
            "sub/nope/c.yaml",
            "notes.txt",
            "sub/notes.txt",
            "b.yaml/c.yaml",
            "notes.txt/deeper/c.yaml",
        ] {
            assert_eq!(get(nothing), Found::Nothing, "{}", nothing);
        }
    }

    #[test]
    fn get_of_a_contract_that_is_not_text_is_a_disk_failure() {
        let fx = Fixture::new(&[]);
        std::fs::write(fx.path("base/a.yaml"), [0xff, 0xfe]).unwrap();
        let found = fx.store.get(&directory("a.yaml"));
        assert!(matches!(found, Err(Refused::Disk(_))), "{:?}", found);
        // The walk and the listing do not read it.
        assert_eq!(fx.walked(""), ["a.yaml"]);
        assert_eq!(fx.listed(""), ["a.yaml"]);
    }

    #[test]
    fn an_entry_is_written_with_its_name_and_type() {
        let fx = Fixture::new(&["base/sub/a.yaml", "base/b.yaml"]);
        let Found::Directory(entries) = fx.store.get(&DirPath::root()).unwrap() else {
            panic!("the base directory is a directory");
        };
        assert_eq!(
            serde_json::to_string(&entries).unwrap(),
            r#"[{"name":"b.yaml","type":"contract"},{"name":"sub","type":"directory"}]"#
        );
    }

    #[test]
    fn a_write_saves_the_text_and_makes_directories() {
        let fx = Fixture::new(&["base/a.yaml"]);
        for path in ["a.yaml", "new/deep/b.yml", "new/c.yaml"] {
            fx.store.write(&contract(path), "saved").expect("write");
            assert_eq!(fx.read(&format!("base/{}", path)), "saved");
            let found = fx.store.get(&directory(path)).unwrap();
            assert_eq!(found, Found::Contract("saved".to_string()));
        }
        assert_eq!(fx.walked(""), ["a.yaml", "new/c.yaml", "new/deep/b.yml"]);
    }

    #[test]
    fn a_write_with_a_file_on_the_way_is_refused() {
        let fx = Fixture::new(&["base/a.yaml"]);
        for path in ["a.yaml/b.yaml", "a.yaml/new/b.yaml"] {
            let refused = fx.store.write(&contract(path), "new");
            assert!(
                matches!(&refused, Err(Refused::NotADirectory(file)) if file == "a.yaml"),
                "{}: {:?}",
                path,
                refused
            );
        }
        assert_eq!(fx.read("base/a.yaml"), TEXT);
    }

    #[test]
    fn a_write_the_disk_will_not_take_is_a_disk_failure() {
        let fx = Fixture::new(&["base/a.yaml/inside.yaml"]);
        // A directory is where the contract would be.
        let refused = fx.store.write(&contract("a.yaml"), "new");
        assert!(matches!(refused, Err(Refused::Disk(_))), "{:?}", refused);
        assert_eq!(fx.listed("a.yaml"), ["inside.yaml"]);
    }

    #[test]
    #[cfg(unix)]
    fn a_write_does_not_follow_a_link() {
        let fx = Fixture::new(&["base/real/in.yaml", "outside/out.yaml"]);
        fx.link("real/in.yaml", "base/link.yaml");
        fx.link("nowhere.yaml", "base/dangling.yaml");
        fx.link("real", "base/linked");
        fx.link("../outside", "base/away");
        // To a file out of the base directory, and to another link.
        fx.link("../outside/out.yaml", "base/out.yaml");
        fx.link("../link.yaml", "base/real/again.yaml");

        // The open itself does not follow, whatever was looked at before.
        assert!(write_no_follow(&fx.path("base/link.yaml"), "new").is_err());
        assert!(write_no_follow(&fx.path("base/dangling.yaml"), "new").is_err());
        assert!(read_no_follow(&fx.path("base/link.yaml")).is_err());

        for (path, link) in [
            ("link.yaml", "link.yaml"),
            ("dangling.yaml", "dangling.yaml"),
            ("out.yaml", "out.yaml"),
            ("real/again.yaml", "real/again.yaml"),
            ("linked/in.yaml", "linked"),
            ("linked/new/b.yaml", "linked"),
            ("away/new/b.yaml", "away"),
        ] {
            assert_eq!(link_of(fx.store.write(&contract(path), "new")), link);
        }
        assert_eq!(fx.read("base/real/in.yaml"), TEXT);
        assert_eq!(fx.read("outside/out.yaml"), TEXT);
        assert!(std::fs::symlink_metadata(fx.path("base/nowhere.yaml")).is_err());
        assert!(std::fs::symlink_metadata(fx.path("base/real/new")).is_err());
        assert!(std::fs::symlink_metadata(fx.path("outside/new")).is_err());

        fx.store.write(&contract("real/in.yaml"), "new").unwrap();
        assert_eq!(fx.read("base/real/in.yaml"), "new");
    }

    #[test]
    fn a_look_says_what_is_there_and_reads_nothing() {
        let fx = Fixture::new(&["base/sub/deep/a.yaml", "base/sub/notes.txt"]);
        // Not text: a look does not find that out.
        std::fs::write(fx.path("base/sub/b.yml"), [0xff, 0xfe]).unwrap();
        let look = |path: &str| fx.store.look(&directory(path)).unwrap();

        assert_eq!(look(""), There::Directory);
        assert_eq!(look("sub"), There::Directory);
        assert_eq!(look("sub/deep"), There::Directory);

        assert_eq!(look("sub/deep/a.yaml"), There::File);
        assert_eq!(look("sub/b.yml"), There::File);

        // Nothing there, a file that is not at a contract path, and a file
        // on the way.
        for nothing in [
            "nope",
            "sub/nope.yaml",
            "nope/a.yaml",
            "sub/notes.txt",
            "sub/b.yml/c.yaml",
            "sub/notes.txt/deeper/c.yaml",
        ] {
            assert_eq!(look(nothing), There::Nothing, "{}", nothing);
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_look_refuses_a_link_at_the_path_and_on_the_way() {
        let fx = Fixture::new(&["base/real/in.yaml"]);
        fx.link("real", "base/linked");
        fx.link("real/in.yaml", "base/link.yaml");
        fx.link("nowhere", "base/real/broken");
        for (path, link) in [
            ("linked", "linked"),
            ("linked/in.yaml", "linked"),
            ("linked/nope/deeper", "linked"),
            ("link.yaml", "link.yaml"),
            ("link.yaml/x.yaml", "link.yaml"),
            ("real/broken", "real/broken"),
            ("real/broken/x.yaml", "real/broken"),
        ] {
            assert_eq!(link_of(fx.store.look(&directory(path))), link, "{}", path);
        }
    }

    /// The sentence of a disk failure other than a base directory that is
    /// gone, which must not say where the base directory is.
    fn disk_sentence<T: fmt::Debug>(fx: &Fixture, answer: Result<T, Refused>) -> String {
        let sentence = match answer {
            Err(refused @ Refused::Disk(_)) => {
                assert!(!refused.is_base_directory_gone(), "{}", refused);
                refused.to_string()
            }
            other => panic!("not a disk failure: {:?}", other),
        };
        for base in [fx.path("base"), fx.path("base").canonicalize().unwrap()] {
            assert!(!sentence.contains(base.to_str().unwrap()), "{}", sentence);
        }
        sentence
    }

    #[test]
    fn a_disk_failure_names_the_path_from_the_base_directory() {
        let fx = Fixture::new(&["base/sub/a.yaml/inside.yaml"]);
        std::fs::write(fx.path("base/sub/b.yaml"), [0xff, 0xfe]).unwrap();

        // A directory is where the contract would be.
        let written = fx.store.write(&contract("sub/a.yaml"), "new");
        let sentence = disk_sentence(&fx, written);
        assert!(
            sentence.starts_with("Failed to write 'sub/a.yaml': "),
            "{}",
            sentence
        );

        let read = fx.store.get(&directory("sub/b.yaml"));
        let sentence = disk_sentence(&fx, read);
        assert!(
            sentence.starts_with("Failed to read 'sub/b.yaml': "),
            "{}",
            sentence
        );

        // A name too long for the disk.
        let long = format!("sub/{}/c.yaml", "x".repeat(300));
        let dir = long.strip_suffix("/c.yaml").unwrap();
        let sentence = disk_sentence(&fx, fx.store.look(&directory(&long)));
        assert!(
            sentence.starts_with(&format!("Failed to look at '{}': ", dir)),
            "{}",
            sentence
        );
        let sentence = disk_sentence(&fx, fx.store.write(&contract(&long), "new"));
        assert!(
            sentence.starts_with(&format!("Failed to look at '{}': ", dir)),
            "{}",
            sentence
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_closed_directory_is_a_disk_failure_that_names_it_from_the_base_directory() {
        let fx = Fixture::new(&["base/sub/closed/in/b.yaml"]);
        let Some(closed) = Closed::new(fx.path("base/sub/closed"), 0o000) else {
            return;
        };
        let denied = std::fs::read_dir(&closed.0)
            .map(|_| ())
            .map_err(|e| e.to_string());
        let denied = denied.unwrap_err();

        let listed = disk_sentence(&fx, fx.store.walk(&DirPath::root()));
        assert_eq!(listed, format!("Failed to list 'sub/closed': {}", denied));
        let looked = disk_sentence(&fx, fx.store.look(&directory("sub/closed/in")));
        assert_eq!(
            looked,
            format!("Failed to look at 'sub/closed/in': {}", denied)
        );
        let written = fx.store.write(&contract("sub/closed/new/c.yaml"), "new");
        let written = disk_sentence(&fx, written);
        assert_eq!(
            written,
            format!("Failed to look at 'sub/closed/new': {}", denied)
        );

        // Open to look into and not to write in.
        closed.set(0o555);
        let made = fx.store.write(&contract("sub/closed/new/c.yaml"), "new");
        let made = disk_sentence(&fx, made);
        assert!(
            made.starts_with("Failed to create directory 'sub/closed/new': "),
            "{}",
            made
        );
    }

    /// The base directory was a directory when the store was opened. Where it
    /// is no longer, with nothing, a file or a link in its place, or a file on
    /// the way to it, each call is refused for every path as a failure of the
    /// disk, in one sentence that does not say where it was, and the refusal
    /// says of itself that it is this one. Nothing is read, made or written
    /// through the link, and once the directory is back the same store
    /// serves and writes again.
    #[test]
    fn a_base_directory_that_is_gone_is_a_disk_failure() {
        fn assert_gone<T: fmt::Debug>(what: &str, answer: Result<T, Refused>) {
            match answer {
                Err(refused @ Refused::Disk(_)) => {
                    let said = refused.to_string();
                    assert_eq!(said, "The base directory is not there", "{}", what);
                    assert!(refused.is_base_directory_gone(), "{}", what);
                }
                other => panic!("{}: not a disk failure: {:?}", what, other),
            }
        }
        // The base directory, a file, a directory, a file in a directory, and
        // paths that were never there.
        const PATHS: [&str; 6] = ["", "a.yaml", "sub", "sub/b.yaml", "no.yaml", "no/way.yaml"];
        let assert_all_gone = |fx: &Fixture, place: &str| {
            let store = &fx.store;
            // One run of questions says it of each, as a question alone does.
            let mut asking = store.asking();
            for path in PATHS {
                let what = |call: &str| format!("{}: {} of '{}'", place, call, path);
                let asked = directory(path);
                assert_gone(&what("reach"), store.reach(&asked));
                assert_gone(&what("reach in a run"), asking.reach(&asked));
                assert_gone(&what("get"), store.get(&asked));
                assert_gone(&what("walk"), store.walk(&asked));
                let on_disk = store.directory_on_disk(&asked);
                assert_gone(&what("directory_on_disk"), on_disk);
                if let Ok(contract) = asked.as_contract() {
                    assert_gone(&what("write"), store.write(&contract, "new"));
                }
            }
        };
        let assert_serves = |fx: &Fixture| {
            assert_eq!(fx.store.reach(&DirPath::root()).unwrap(), There::Directory);
            assert_eq!(fx.listed(""), ["a.yaml", "sub/"]);
            assert_eq!(fx.walked(""), ["a.yaml", "sub/b.yaml"]);
            let b = directory("sub/b.yaml");
            assert_eq!(fx.store.get(&b).unwrap(), Found::Contract(TEXT.to_string()));
            fx.store.write(&contract("sub/b.yaml"), "again").unwrap();
            assert_eq!(fx.read("base/sub/b.yaml"), "again");
            fx.store.write(&contract("sub/b.yaml"), TEXT).unwrap();
        };

        let fx = Fixture::new(&["base/a.yaml", "base/sub/b.yaml"]);
        assert_serves(&fx);
        let away = || std::fs::rename(fx.path("base"), fx.path("real")).unwrap();
        let back = || std::fs::rename(fx.path("real"), fx.path("base")).unwrap();

        away();
        assert_all_gone(&fx, "nothing");
        // Its listings say the same, should it go after it was looked at.
        assert_gone("entries", fx.store.entries(&DirPath::root()).map(|_| ()));
        assert_gone("listing", fx.store.listing(""));
        // It was not made again.
        assert!(!fx.path("base").exists());
        back();
        assert_serves(&fx);

        away();
        std::fs::write(fx.path("base"), "a file").unwrap();
        assert_all_gone(&fx, "a file");
        assert_eq!(fx.read("base"), "a file");
        std::fs::remove_file(fx.path("base")).unwrap();
        back();
        assert_serves(&fx);

        #[cfg(unix)]
        {
            // To the same tree, so every path would answer through it. A
            // link in the tree is one `passed_by` has a word for.
            fx.link("a.yaml", "base/link.yaml");
            let passed = fx.store.passed_by("link.yaml").expect("passed by");
            assert_eq!(said(&passed), "link.yaml: it is a link");
            // A run that has found the base directory there looks again.
            let mut asking = fx.store.asking();
            let b = directory("sub/b.yaml");
            assert_eq!(asking.reach(&b).unwrap(), There::File);
            away();
            fx.link("real", "base");
            assert_gone("a run begun before", asking.reach(&b));
            assert_all_gone(&fx, "a link");
            assert_eq!(fx.store.passed_by("link.yaml"), None);
            // Nothing was written or made behind it.
            assert_eq!(fx.read("real/a.yaml"), TEXT);
            assert_eq!(fx.read("real/sub/b.yaml"), TEXT);
            assert!(!fx.path("real/no.yaml").exists());
            assert!(!fx.path("real/no").exists());
            std::fs::remove_file(fx.path("base")).unwrap();
            back();
            assert_serves(&fx);
        }

        // A file on the way to the base directory, which is `base/in` here.
        let temp = tempfile::tempdir().expect("temp dir");
        std::fs::create_dir_all(temp.path().join("base/in")).unwrap();
        let store = Store::open(temp.path().join("base/in"), MODE).expect("store");
        let below = Fixture { temp, store };
        std::fs::rename(below.path("base"), below.path("moved")).unwrap();
        std::fs::write(below.path("base"), "a file").unwrap();
        assert_all_gone(&below, "a file on the way");
        std::fs::remove_file(below.path("base")).unwrap();
        std::fs::rename(below.path("moved"), below.path("base")).unwrap();
        assert_eq!(below.store.reach(&DirPath::root()).unwrap(), There::Directory);

        // One that cannot be looked at is not known to be gone.
        #[cfg(unix)]
        if let Some(_closed) = Closed::new(below.path("base"), 0o000) {
            let sentence = disk_sentence(&below, below.store.reach(&DirPath::root()));
            let start = "Failed to look at the base directory: ";
            assert!(sentence.starts_with(start), "{}", sentence);
        }
    }

    /// The two reasons about case, which a caller may say why for, and every
    /// other, which it may not tell from a path with nothing there. None of
    /// them is a base directory that is gone, not even a failure of the disk
    /// in the same words.
    #[test]
    fn a_refusal_says_whether_it_is_about_case() {
        let rule = |path: &str, mode: NameMode| {
            let reason = ContractPath::parse(path, mode).unwrap_err();
            // What the rule says is a refusal as it stands, in its sentence.
            let refused = Refused::from(reason.clone());
            assert_eq!(refused.to_string(), reason.to_string());
            refused
        };
        let spelled = |on_disk: Option<&str>| Refused::Spelling {
            asked: "sub/a.yaml".to_string(),
            on_disk: on_disk.map(str::to_string),
        };
        let a_directory = DirPath::parse("sub/Deep", NameMode::Lowercase).unwrap_err();
        for about_case in [
            rule("Sub/a.yaml", NameMode::Lowercase),
            Refused::from(a_directory),
            spelled(Some("Sub/a.yaml")),
            spelled(None),
        ] {
            assert!(about_case.is_about_case(), "{}", about_case);
            assert!(!about_case.is_base_directory_gone(), "{}", about_case);
        }
        for other in [
            rule("a//b.yaml", MODE),
            rule(".git/a.yaml", MODE),
            rule("a b.yaml", MODE),
            rule("notes.txt", MODE),
            // A name with a capital and another fault is refused for the
            // other, in lowercase mode too.
            rule("A b.yaml", NameMode::Lowercase),
            rule("Sub/.a.yaml", NameMode::Lowercase),
            Refused::Link("in.yaml".to_string()),
            Refused::NotADirectory("a.yaml".to_string()),
            Refused::Disk(anyhow::anyhow!("disk full")),
            Refused::Disk(anyhow::anyhow!("The base directory is not there")),
        ] {
            assert!(!other.is_about_case(), "{}", other);
            assert!(!other.is_base_directory_gone(), "{}", other);
        }
    }

    fn names(listed: &[&str]) -> Vec<String> {
        listed.iter().map(|name| name.to_string()).collect()
    }

    /// The guard's comparison, as a function of a spelling and a listing.
    #[test]
    fn a_name_is_spelled_as_asked_another_way_or_in_no_one_way() {
        /// What the comparison says: `=` as asked, `?` no one spelling, else
        /// the other spelling.
        fn spelled(asked: &str, listed: &[&str]) -> String {
            let mut listing = Listing::of(names(listed));
            // Asked twice: the second answer is from what the first made.
            let first = listing.spelling_of(asked);
            assert_eq!(listing.spelling_of(asked), first);
            match first {
                Spelled::AsAsked => "=".to_string(),
                Spelled::Otherwise(other) => other,
                Spelled::NoOneSpelling => "?".to_string(),
            }
        }
        // The name itself, when it is listed, alone or beside another case.
        assert_eq!(spelled("sub", &["a", "sub", "z"]), "=");
        assert_eq!(spelled("sub", &["SUB", "sub"]), "=");
        assert_eq!(spelled("SUB", &["SUB", "sub", "Sub"]), "=");
        // The one name that differs only in case.
        assert_eq!(spelled("SUB", &["other", "sub"]), "sub");
        assert_eq!(spelled("a.yaml", &["A.Yaml", "b.yaml"]), "A.Yaml");
        // Several that differ in case and none is it: no one spelling.
        assert_eq!(spelled("Sub", &["SUB", "sub"]), "?");
        assert_eq!(spelled("sub", &["SUB", "Sub", "sUb", "x"]), "?");
        // None.
        assert_eq!(spelled("sub", &["a", "subs", "su"]), "?");
        assert_eq!(spelled("sub", &[]), "?");
        // Only ASCII letters are folded.
        assert_eq!(spelled("\u{e9}", &["\u{c9}"]), "?");
        assert_eq!(spelled("k", &["\u{212a}"]), "?");
        assert_eq!(spelled("\u{e9}", &["\u{c9}", "\u{e9}"]), "=");

        // One listing answers for many names, whichever was asked first.
        let mut listing = Listing::of(names(&["Sub", "a.yaml", "B.yaml", "b.YAML"]));
        assert_eq!(
            listing.spelling_of("sub"),
            Spelled::Otherwise("Sub".to_string())
        );
        assert_eq!(listing.spelling_of("a.yaml"), Spelled::AsAsked);
        assert_eq!(listing.spelling_of("b.yaml"), Spelled::NoOneSpelling);
        assert_eq!(listing.spelling_of("B.yaml"), Spelled::AsAsked);
        assert_eq!(listing.spelling_of("nope"), Spelled::NoOneSpelling);
    }

    /// One run of questions reads the listing of a directory once, however
    /// many names in it are asked about.
    #[test]
    fn one_asking_reads_a_directorys_listing_once() {
        let files: Vec<String> = (0..50).map(|i| format!("base/d/{:03}.yaml", i)).collect();
        let mut files: Vec<&str> = files.iter().map(String::as_str).collect();
        files.push("base/d/deep/x.yaml");
        let fx = Fixture::new(&files);

        let mut asking = fx.store.asking();
        assert_eq!(asking.listings_read(), 0);
        for i in 0..50 {
            let path = directory(&format!("d/{:03}.yaml", i));
            assert_eq!(asking.reach(&path).unwrap(), There::File);
        }
        // The base directory's, for `d`, and `d`'s, for the fifty.
        assert_eq!(asking.listings_read(), 2);

        // The other calls of the run ask the same listings.
        let found = asking.get(&directory("d/007.yaml")).unwrap();
        assert_eq!(found, Found::Contract(TEXT.to_string()));
        let deep = asking.directory_on_disk(&directory("d/deep")).unwrap();
        assert_eq!(deep, Some(fx.store.on_disk("d/deep")));
        assert_eq!(asking.reach(&directory("d")).unwrap(), There::Directory);
        assert_eq!(asking.reach(&DirPath::root()).unwrap(), There::Directory);
        assert_eq!(asking.listings_read(), 2);

        // A directory further down is one listing more, and a name with
        // nothing there asks for none.
        let below = directory("d/deep/x.yaml");
        assert_eq!(asking.reach(&below).unwrap(), There::File);
        assert_eq!(asking.listings_read(), 3);
        for nothing in ["d/nope.yaml", "d/deep/nope/x.yaml", "nope/x.yaml"] {
            assert_eq!(asking.reach(&directory(nothing)).unwrap(), There::Nothing);
        }
        assert_eq!(asking.listings_read(), 3);
    }

    /// A listing held for a run may be older than a name asked about. It is
    /// read again before the name is said not to be spelled that way.
    #[test]
    fn a_held_listing_is_read_again_for_a_name_it_does_not_have() {
        let fx = Fixture::new(&["base/d/a.yaml"]);
        let mut asking = fx.store.asking();
        assert_eq!(asking.reach(&directory("d/a.yaml")).unwrap(), There::File);
        assert_eq!(asking.listings_read(), 2);

        // Made after the listing of `d` was read, and of `new` after the
        // base directory's.
        fx.put("base/d/late.yaml", TEXT);
        fx.put("base/new/b.yaml", TEXT);
        assert_eq!(
            asking.reach(&directory("d/late.yaml")).unwrap(),
            There::File
        );
        assert_eq!(asking.listings_read(), 3);
        assert_eq!(asking.reach(&directory("new/b.yaml")).unwrap(), There::File);
        assert_eq!(asking.listings_read(), 5);

        // One that has gone is not there, and no listing is read to say so.
        std::fs::remove_file(fx.path("base/d/a.yaml")).unwrap();
        assert_eq!(
            asking.reach(&directory("d/a.yaml")).unwrap(),
            There::Nothing
        );
        assert_eq!(asking.get(&directory("d/a.yaml")).unwrap(), Found::Nothing);
        assert_eq!(asking.listings_read(), 5);
    }

    /// A file that is not at a contract path is passed by without a word, so
    /// nothing is said of how it is spelled: whatever it is asked for as,
    /// nothing is there.
    #[test]
    fn a_file_that_is_not_a_contract_is_not_there_however_it_is_spelled() {
        let fx = Fixture::new(&["base/Notes.txt", "base/Sub/Notes.txt", "base/Sub/a.yaml"]);
        let nothing_at = |path: &str| {
            let path = directory(path);
            assert_eq!(fx.store.reach(&path).unwrap(), There::Nothing, "{}", path);
            assert_eq!(fx.store.get(&path).unwrap(), Found::Nothing, "{}", path);
            assert_eq!(fx.store.directory_on_disk(&path).unwrap(), None, "{}", path);
        };
        for path in [
            "Notes.txt",
            "Sub/Notes.txt",
            "Notes.txt/x.yaml",
            "Sub/Notes.txt/deeper",
        ] {
            nothing_at(path);
        }
        if tells_case_apart(fx.temp.path()) {
            println!("this file system tells case apart: other spellings do not apply");
            return;
        }
        // At the path, and on the way.
        for path in [
            "notes.txt",
            "NOTES.TXT",
            "Sub/notes.txt",
            "notes.txt/x.yaml",
            "Sub/NOTES.txt/deeper",
        ] {
            nothing_at(path);
        }
        // A directory on the way is still asked about, and a file at a
        // contract path still is.
        for (asked, on_disk) in [
            ("sub/Notes.txt", "Sub/Notes.txt"),
            ("sub/notes.txt", "Sub/notes.txt"),
            ("SUB/notes.txt/deeper", "Sub/notes.txt/deeper"),
            ("Sub/A.yaml", "Sub/a.yaml"),
        ] {
            assert_eq!(
                spelling_of(fx.store.reach(&directory(asked))),
                format!("'{}' is spelled '{}' on disk", asked, on_disk)
            );
        }
    }

    #[test]
    fn another_spelling_has_its_two_sentences() {
        let refused = |on_disk: Option<&str>| Refused::Spelling {
            asked: "sub/a.yaml".to_string(),
            on_disk: on_disk.map(str::to_string),
        };
        assert_eq!(
            refused(Some("Sub/a.yaml")).to_string(),
            "'sub/a.yaml' is spelled 'Sub/a.yaml' on disk"
        );
        assert_eq!(
            refused(Some("Sub/A.yaml")).to_string(),
            "'sub/a.yaml' is spelled 'Sub/A.yaml' on disk"
        );
        assert_eq!(
            refused(None).to_string(),
            "'sub/a.yaml' is not spelled that way on disk"
        );
    }

    /// The spelling a call was refused for: the sentence.
    fn spelling_of<T: fmt::Debug>(answer: Result<T, Refused>) -> String {
        match answer {
            Err(refused @ Refused::Spelling { .. }) => refused.to_string(),
            other => panic!("not refused for its spelling: {:?}", other),
        }
    }

    /// The guard, on disk: where the file system does not tell case apart, a
    /// path is reached only under the spelling its directories list.
    #[test]
    fn a_request_reaches_a_path_only_as_its_directories_spell_it() {
        let fx = Fixture::new(&["base/Sub/Deep/A.yaml", "base/low/b.yaml"]);
        let reach = |path: &str| fx.store.reach(&directory(path));

        // As the disk spells it, a path is reached, in both kinds of file
        // system.
        assert_eq!(reach("").unwrap(), There::Directory);
        assert_eq!(reach("Sub/Deep").unwrap(), There::Directory);
        assert_eq!(reach("Sub/Deep/A.yaml").unwrap(), There::File);
        assert_eq!(reach("low/b.yaml").unwrap(), There::File);
        assert_eq!(reach("Sub/nope/x.yaml").unwrap(), There::Nothing);
        assert_eq!(reach("low/b.yaml/x.yaml").unwrap(), There::Nothing);
        assert_eq!(fx.listed("Sub/Deep"), ["A.yaml"]);

        if tells_case_apart(fx.temp.path()) {
            println!("this file system tells case apart: other spellings do not apply");
            assert_eq!(reach("sub/deep/a.yaml").unwrap(), There::Nothing);
            assert_eq!(reach("LOW").unwrap(), There::Nothing);
            return;
        }

        // The second name is the path asked for, with each segment that is
        // there written as its directory lists it.
        for (asked, on_disk) in [
            ("sub", "Sub"),
            ("SUB/Deep", "Sub/Deep"),
            ("sub/deep", "Sub/Deep"),
            ("sub/deep/a.yaml", "Sub/Deep/A.yaml"),
            ("Sub/Deep/a.yaml", "Sub/Deep/A.yaml"),
            ("Sub/deep/A.yaml", "Sub/Deep/A.yaml"),
            ("LOW/b.yaml", "low/b.yaml"),
            ("low/B.yaml", "low/b.yaml"),
            // What is not there stays as asked, and is refused all the same.
            ("sub/nope/x.yaml", "Sub/nope/x.yaml"),
            ("SUB/Deep/new.yaml", "Sub/Deep/new.yaml"),
        ] {
            let sentence = format!("'{}' is spelled '{}' on disk", asked, on_disk);
            let path = directory(asked);
            assert_eq!(spelling_of(fx.store.reach(&path)), sentence);
            assert_eq!(spelling_of(fx.store.get(&path)), sentence);
            assert_eq!(spelling_of(fx.store.directory_on_disk(&path)), sentence);
            if let Ok(contract) = path.as_contract() {
                assert_eq!(spelling_of(fx.store.write(&contract, "new")), sentence);
            }
        }
        // A file on the way is a segment that is there. A write says that
        // it is in the way first, as it says a link first.
        let through = directory("low/B.yaml/x.yaml");
        assert_eq!(
            spelling_of(fx.store.reach(&through)),
            "'low/B.yaml/x.yaml' is spelled 'low/b.yaml/x.yaml' on disk"
        );
        let written = fx.store.write(&through.as_contract().unwrap(), "new");
        assert!(
            matches!(&written, Err(Refused::NotADirectory(file)) if file == "low/B.yaml"),
            "{:?}",
            written
        );
        // A write through another spelling of a directory makes nothing.
        let written = fx.store.write(&contract("sub/new/deeper/c.yaml"), "new");
        assert_eq!(
            spelling_of(written),
            "'sub/new/deeper/c.yaml' is spelled 'Sub/new/deeper/c.yaml' on disk"
        );
        assert!(std::fs::symlink_metadata(fx.path("base/Sub/new")).is_err());
        assert!(std::fs::symlink_metadata(fx.path("base/Sub/Deep/new.yaml")).is_err());
        assert_eq!(fx.read("base/Sub/Deep/A.yaml"), TEXT);
        assert_eq!(fx.read("base/low/b.yaml"), TEXT);

        // The look under it is not guarded: the disk answers to the name.
        let looked = fx.store.look(&directory("sub/deep/a.yaml")).unwrap();
        assert_eq!(looked, There::File);

        // As the disk spells it, a write is taken, and makes what is not
        // there.
        fx.store
            .write(&contract("Sub/Deep/A.yaml"), "saved")
            .expect("write");
        fx.store
            .write(&contract("Sub/New/c.yaml"), "saved")
            .expect("write");
        assert_eq!(fx.read("base/Sub/Deep/A.yaml"), "saved");
        assert_eq!(fx.listed("Sub"), ["Deep/", "New/"]);
    }

    /// A link on the way is said before a spelling is.
    #[test]
    #[cfg(unix)]
    fn a_link_is_refused_before_another_spelling_is() {
        let fx = Fixture::new(&["base/Sub/real/a.yaml"]);
        fx.link("real", "base/Sub/linked");
        if tells_case_apart(fx.temp.path()) {
            println!("this file system tells case apart: other spellings do not apply");
            return;
        }
        for (path, link) in [
            ("sub/linked", "sub/linked"),
            ("sub/linked/a.yaml", "sub/linked"),
            ("SUB/LINKED/A.yaml", "SUB/LINKED"),
        ] {
            let path = directory(path);
            assert_eq!(link_of(fx.store.reach(&path)), link);
            assert_eq!(link_of(fx.store.get(&path)), link);
            assert_eq!(link_of(fx.store.directory_on_disk(&path)), link);
            if let Ok(contract) = path.as_contract() {
                assert_eq!(link_of(fx.store.write(&contract, "new")), link);
            }
        }
        assert_eq!(fx.read("base/Sub/real/a.yaml"), TEXT);
    }

    /// A name the disk finds and its directory lists in no spelling that
    /// differs only in the case of ASCII letters: where the file system
    /// takes the Kelvin sign for `k`.
    #[test]
    fn a_name_its_directory_lists_in_no_one_spelling_is_not_spelled_that_way() {
        let fx = Fixture::new(&[]);
        std::fs::create_dir(fx.path("base/sub")).unwrap();
        if std::fs::write(fx.path("base/sub/\u{212a}.yaml"), TEXT).is_err()
            || std::fs::symlink_metadata(fx.path("base/sub/k.yaml")).is_err()
        {
            println!("this file system does not take the Kelvin sign for 'k': it does not apply");
            return;
        }
        let path = directory("sub/k.yaml");
        let sentence = "'sub/k.yaml' is not spelled that way on disk";
        assert_eq!(spelling_of(fx.store.reach(&path)), sentence);
        assert_eq!(spelling_of(fx.store.get(&path)), sentence);
        assert_eq!(
            spelling_of(fx.store.write(&contract("sub/k.yaml"), "new")),
            sentence
        );
        assert_eq!(fx.read("base/sub/\u{212a}.yaml"), TEXT);
    }

    /// In lowercase mode a name on disk with a capital is passed by, and
    /// said; it is not served under a lowercase spelling either.
    #[test]
    fn in_lowercase_mode_a_capital_on_disk_is_passed_by() {
        let fx = Fixture::in_mode(
            &[
                "base/ok.yaml",
                "base/low/b.yaml",
                "base/Upper.yaml",
                "base/Caps/a.yaml",
                "base/low/Deep/c.yaml",
                "base/low/D.yml",
                // Not said: not contracts, and hidden names.
                "base/Notes.txt",
                "base/low/e.YAML",
                "base/.Hidden/f.yaml",
            ],
            NameMode::Lowercase,
        );
        let capital = |path: &str| {
            format!(
                "{}: '{}' has a capital letter, and this server takes lowercase names",
                path, path
            )
        };
        assert_eq!(fx.walked(""), ["low/b.yaml", "ok.yaml"]);
        assert_eq!(
            fx.passed_by(""),
            [
                capital("Caps"),
                capital("Upper.yaml"),
                capital("low/D.yml"),
                capital("low/Deep"),
            ]
        );
        assert_eq!(fx.listed(""), ["low/", "ok.yaml"]);
        assert_eq!(fx.listed("low"), ["b.yaml"]);

        // What a watcher hears of is said the same way.
        let said_of = |seen: &str| fx.store.passed_by(seen).as_ref().map(said);
        assert_eq!(said_of("Upper.yaml"), Some(capital("Upper.yaml")));
        assert_eq!(said_of("Caps/a.yaml"), Some(capital("Caps")));
        assert_eq!(said_of("low/Deep/c.yaml"), Some(capital("low/Deep")));
        assert_eq!(said_of("Notes.txt"), None);
        assert_eq!(said_of("low/b.yaml"), None);

        // The name with the capital cannot be asked for at all.
        assert_eq!(
            DirPath::parse("Caps", NameMode::Lowercase).unwrap_err(),
            NotAPath::Capital("Caps".to_string())
        );
        // Its lowercase spelling finds nothing, or is refused by the guard
        // where the disk answers to it.
        let lowercase = |path: &str| DirPath::parse(path, NameMode::Lowercase).unwrap();
        for (asked, on_disk) in [
            ("caps", "Caps"),
            ("caps/a.yaml", "Caps/a.yaml"),
            ("upper.yaml", "Upper.yaml"),
            ("low/deep/c.yaml", "low/Deep/c.yaml"),
        ] {
            let found = fx.store.get(&lowercase(asked));
            if tells_case_apart(fx.temp.path()) {
                assert_eq!(found.unwrap(), Found::Nothing, "{}", asked);
            } else {
                let sentence = format!("'{}' is spelled '{}' on disk", asked, on_disk);
                assert_eq!(spelling_of(found), sentence);
            }
        }
    }

    #[test]
    fn the_entry_to_ask_about_is_the_first_with_a_letter_with_its_case_changed() {
        let ask = |listed: &[&str]| {
            let listed = names(listed);
            spelling_to_ask_for(&listed).map(|(entry, asked)| (entry.to_string(), asked))
        };
        let pair = |entry: &str, asked: &str| Some((entry.to_string(), asked.to_string()));

        // To capitals when it has a lowercase letter, else to lowercase.
        assert_eq!(ask(&["Cargo.toml"]), pair("Cargo.toml", "CARGO.TOML"));
        assert_eq!(ask(&["a.yaml"]), pair("a.yaml", "A.YAML"));
        assert_eq!(ask(&["README"]), pair("README", "readme"));
        assert_eq!(ask(&["A1-B_2"]), pair("A1-B_2", "a1-b_2"));
        // The first in name order, whatever order the disk lists in. Hidden
        // names count, and names with no letter do not.
        assert_eq!(ask(&["b", "a", "c"]), pair("a", "A"));
        assert_eq!(ask(&["b", "B"]), pair("B", "b"));
        assert_eq!(ask(&["sub", ".git", "a"]), pair(".git", ".GIT"));
        assert_eq!(ask(&["123", "_", "-.-", "x1", "0"]), pair("x1", "X1"));
        // Only ASCII letters are letters here.
        assert_eq!(ask(&["\u{e9}", "z"]), pair("z", "Z"));
        assert_eq!(
            ask(&["\u{e9}t\u{e9}"]),
            pair("\u{e9}t\u{e9}", "\u{e9}T\u{e9}")
        );
        // Nothing to ask about.
        assert_eq!(ask(&[]), None);
        assert_eq!(ask(&["123", "_", "-.-", "\u{e9}"]), None);

        // A probe file is another server's, and will be gone: it is not
        // chosen, though a hidden name sorts first.
        let probe = ".promise-tracker-probe-4242";
        assert_eq!(ask(&[probe]), None);
        assert_eq!(ask(&[probe, "123"]), None);
        assert_eq!(ask(&[probe, "z.yaml", ".zz"]), pair(".zz", ".ZZ"));
        assert_eq!(
            ask(&[probe, ".promise-tracker-probe-7", "sub"]),
            pair("sub", "SUB")
        );
        // Only that name is left out.
        assert_eq!(
            ask(&[".promise-tracker-probes", "sub"]),
            pair(".promise-tracker-probes", ".PROMISE-TRACKER-PROBES")
        );
    }

    #[test]
    fn an_entry_that_has_gone_says_nothing_of_the_file_system() {
        let said = |other_answers, other_is_listed, entry_answers| Lookups {
            entry_answered: true,
            other_answers,
            other_is_listed,
            entry_answers,
        };
        let say = |other_answers, other_is_listed, entry_answers| {
            let said = said(other_answers, other_is_listed, entry_answers);
            what_the_lookups_say("a.yaml", "A.YAML", said)
        };
        let (entry, asked) = ("a.yaml".to_string(), "A.YAML".to_string());

        // The entry is still there: what its other spelling did is believed.
        let does_not = Why::DoesNotAnswer {
            entry: entry.clone(),
            asked: asked.clone(),
        };
        assert_eq!(say(false, false, true), Some(does_not.clone()));
        assert_eq!(say(false, true, true), Some(does_not));
        let answers = Why::Answers {
            entry: entry.clone(),
            asked: asked.clone(),
        };
        assert_eq!(say(true, false, true), Some(answers));
        let both = Why::BothListed { entry, asked };
        assert_eq!(say(true, true, true), Some(both));

        // It has gone, or was not there before: nothing is learned, whatever
        // the other spelling did.
        for other_answers in [false, true] {
            for other_is_listed in [false, true] {
                assert_eq!(say(other_answers, other_is_listed, false), None);
                for entry_answers in [false, true] {
                    let mut said = said(other_answers, other_is_listed, entry_answers);
                    said.entry_answered = false;
                    assert_eq!(what_the_lookups_say("a.yaml", "A.YAML", said), None);
                }
            }
        }
    }

    /// Finding the mode on a disk that answers each lookup as a script says,
    /// in turn, and lists `a.yaml` every time: how many listings and lookups
    /// it took, and what it came to.
    fn mode_by_script(script: &[bool]) -> (Why, usize, usize) {
        let (listings, lookups) = (std::cell::Cell::new(0), std::cell::Cell::new(0));
        let why = settle_name_mode(
            || {
                listings.set(listings.get() + 1);
                Ok(names(&["a.yaml"]))
            },
            |_| {
                lookups.set(lookups.get() + 1);
                Ok(script[lookups.get() - 1])
            },
            || Why::ProbeAnswers,
        );
        (why, listings.get(), lookups.get())
    }

    /// "Nothing answers" gives as written, so it is believed only when the
    /// entry was there before and after, and the lookups say so twice.
    #[test]
    fn nothing_answers_is_believed_only_when_it_is_said_twice() {
        // The lookups, in order: the entry, its other spelling, the entry.
        const NOT: [bool; 3] = [true, false, true];
        const BOTH: [bool; 3] = [true, true, true];
        let script = |rounds: &[[bool; 3]]| rounds.concat();

        // A file system that tells case apart: one listing, two rounds.
        let (why, listings, lookups) = mode_by_script(&script(&[NOT, NOT]));
        assert_eq!(why.mode(), NameMode::AsWritten);
        assert_eq!(
            why.to_string(),
            "'a.yaml' does not answer to 'A.YAML' in the base directory"
        );
        assert_eq!((listings, lookups), (1, 6));

        // One that does not, with the entry gone for the one lookup of its
        // other spelling and back for the next: said once, and not again.
        // "It answers" takes two rounds and a listing after them.
        let (why, listings, lookups) = mode_by_script(&script(&[NOT, BOTH, BOTH, BOTH]));
        assert_eq!(why.mode(), NameMode::Lowercase);
        assert_eq!(
            why.to_string(),
            "'a.yaml' also answers to 'A.YAML' in the base directory"
        );
        assert_eq!((listings, lookups), (3, 12));

        // Gone at the second asking: listed and asked again.
        let gone = [false, false, false];
        let (why, listings, _) = mode_by_script(&script(&[NOT, gone, BOTH, BOTH]));
        assert_eq!(why.mode(), NameMode::Lowercase);
        assert_eq!(listings, 3);

        // Not there before the other spelling was asked for, and there
        // after: nothing is learned from that round.
        let came = [false, false, true];
        let (why, listings, lookups) = mode_by_script(&script(&[came, BOTH, BOTH]));
        assert_eq!(why.mode(), NameMode::Lowercase);
        assert_eq!((listings, lookups), (3, 9));

        // Said once and never twice: lowercase, in the end.
        let rounds: Vec<[bool; 3]> = [NOT, gone].repeat(MODE_TRIES);
        let (why, listings, _) = mode_by_script(&script(&rounds));
        assert!(matches!(why, Why::CouldNotFindOut(_)), "{}", why);
        assert_eq!(why.mode(), NameMode::Lowercase);
        assert_eq!(listings, MODE_TRIES);
    }

    /// On a file system that tells case apart, the other spelling may be a
    /// second entry made just after the listing. Read as one entry answering
    /// to both, it would make the server lowercase there.
    #[test]
    fn it_answers_is_not_believed_of_an_entry_made_since_the_listing() {
        let listed = std::cell::Cell::new(0);
        let why = settle_name_mode(
            || {
                listed.set(listed.get() + 1);
                Ok(match listed.get() {
                    1 => names(&["a.yaml"]),
                    _ => names(&["A.YAML", "a.yaml"]),
                })
            },
            // Both are there, each under its own spelling.
            |_| Ok(true),
            || Why::ProbeAnswers,
        );
        assert_eq!(why.mode(), NameMode::AsWritten);
        assert_eq!(
            why.to_string(),
            "'A.YAML' and 'a.yaml' are both in the base directory"
        );
        assert_eq!(listed.get(), 3);

        // The second entry there for the lookups and gone again by the
        // listing after them: said once, and asked again.
        let (listed, asked) = (std::cell::Cell::new(0), std::cell::Cell::new(0));
        let why = settle_name_mode(
            || {
                listed.set(listed.get() + 1);
                Ok(names(&["a.yaml"]))
            },
            |name| {
                asked.set(asked.get() + 1);
                // The other spelling answers in the first round only.
                Ok(name == "a.yaml" || asked.get() <= 3)
            },
            || Why::ProbeAnswers,
        );
        assert_eq!(why.mode(), NameMode::AsWritten);
        assert_eq!(
            why.to_string(),
            "'a.yaml' does not answer to 'A.YAML' in the base directory"
        );
    }

    /// A disk for finding the mode that does not tell case apart, and whose
    /// listing may name entries that have gone by the time they are asked
    /// for.
    struct FakeDisk {
        /// What each listing in turn gives. The last is given again.
        listings: Vec<Vec<&'static str>>,
        /// The names that are really there.
        there: Vec<&'static str>,
        listed: std::cell::Cell<usize>,
    }

    impl FakeDisk {
        fn why(&self) -> Why {
            settle_name_mode(
                || {
                    let turn = self.listed.get();
                    self.listed.set(turn + 1);
                    let listing = &self.listings[turn.min(self.listings.len() - 1)];
                    Ok(names(listing))
                },
                |name| {
                    Ok(self
                        .there
                        .iter()
                        .any(|there| there.eq_ignore_ascii_case(name)))
                },
                || Why::ProbeAnswers,
            )
        }
    }

    #[test]
    fn finding_the_mode_chooses_again_when_the_entry_has_gone() {
        // The first entry has gone by the time it is asked for. Read as "does
        // not answer", it would make this file system one that tells case
        // apart.
        let disk = FakeDisk {
            listings: vec![vec!["flicker.tmp", "keep.yaml"], vec!["keep.yaml"]],
            there: vec!["keep.yaml"],
            listed: Default::default(),
        };
        let why = disk.why();
        assert_eq!(
            why.to_string(),
            "'keep.yaml' also answers to 'KEEP.YAML' in the base directory"
        );
        assert_eq!(why.mode(), NameMode::Lowercase);
        assert_eq!(disk.listed.get(), 3);

        // An entry that stays is chosen once, and the directory listed once
        // more after it answered.
        let disk = FakeDisk {
            listings: vec![vec!["keep.yaml"]],
            there: vec!["keep.yaml"],
            listed: Default::default(),
        };
        assert_eq!(disk.why().mode(), NameMode::Lowercase);
        assert_eq!(disk.listed.get(), 2);

        // Another server's probe is not chosen, gone or not: with nothing
        // else to ask about, this one writes its own.
        let disk = FakeDisk {
            listings: vec![vec![".promise-tracker-probe-4242", "123"]],
            there: vec!["123"],
            listed: Default::default(),
        };
        assert_eq!(disk.why(), Why::ProbeAnswers);
        assert_eq!(disk.listed.get(), 1);

        // A directory that never holds still: lowercase, after a bounded
        // number of listings.
        let disk = FakeDisk {
            listings: vec![vec!["flicker.tmp"]],
            there: vec![],
            listed: Default::default(),
        };
        let why = disk.why();
        assert_eq!(
            why.to_string(),
            "could not find out: the base directory kept changing while it was looked at"
        );
        assert_eq!(why.mode(), NameMode::Lowercase);
        assert_eq!(disk.listed.get(), MODE_TRIES);
    }

    #[test]
    fn finding_the_mode_gives_lowercase_when_the_disk_fails() {
        let failed = || std::io::Error::from(ErrorKind::PermissionDenied);
        let unlisted = settle_name_mode(|| Err(failed()), |_| Ok(true), || Why::ProbeAnswers);
        let unasked = settle_name_mode(
            || Ok(names(&["a.yaml"])),
            |_| Err(failed()),
            || Why::ProbeAnswers,
        );
        for (why, what) in [
            (unlisted, "the base directory cannot be listed: "),
            (unasked, "the base directory cannot be looked into: "),
        ] {
            assert_eq!(why.mode(), NameMode::Lowercase);
            let said = why.to_string();
            assert!(
                said.starts_with(&format!("could not find out: {}", what)),
                "{}",
                said
            );
        }
    }

    #[test]
    fn why_a_mode_was_found_is_a_sentence_and_gives_the_mode() {
        let pair = |entry: &str, asked: &str| (entry.to_string(), asked.to_string());
        let (entry, asked) = pair("Cargo.toml", "CARGO.TOML");
        let why = Why::Answers { entry, asked };
        assert_eq!(
            why.to_string(),
            "'Cargo.toml' also answers to 'CARGO.TOML' in the base directory"
        );
        assert_eq!(why.mode(), NameMode::Lowercase);

        let (entry, asked) = pair("cargo.toml", "CARGO.TOML");
        let why = Why::DoesNotAnswer { entry, asked };
        assert_eq!(
            why.to_string(),
            "'cargo.toml' does not answer to 'CARGO.TOML' in the base directory"
        );
        assert_eq!(why.mode(), NameMode::AsWritten);

        let (entry, asked) = pair("a.yaml", "A.YAML");
        let why = Why::BothListed { entry, asked };
        assert_eq!(
            why.to_string(),
            "'a.yaml' and 'A.YAML' are both in the base directory"
        );
        assert_eq!(why.mode(), NameMode::AsWritten);

        assert_eq!(
            Why::ProbeAnswers.to_string(),
            "a probe file in the base directory answers to its name in capitals"
        );
        assert_eq!(Why::ProbeAnswers.mode(), NameMode::Lowercase);
        assert_eq!(
            Why::ProbeDoesNotAnswer.to_string(),
            "a probe file in the base directory does not answer to its name in capitals"
        );
        assert_eq!(Why::ProbeDoesNotAnswer.mode(), NameMode::AsWritten);

        let why = Why::CouldNotFindOut("the disk said no".to_string());
        assert_eq!(why.to_string(), "could not find out: the disk said no");
        assert_eq!(why.mode(), NameMode::Lowercase);
    }

    /// What is found out agrees with a probe made directly in the same
    /// directory, whichever of the two ways it was found out.
    #[test]
    fn the_mode_found_agrees_with_a_probe_made_directly() {
        let temp = tempfile::tempdir().expect("temp dir");
        let expected = if tells_case_apart(temp.path()) {
            NameMode::AsWritten
        } else {
            NameMode::Lowercase
        };
        println!("a probe made directly says: {}", expected.as_str());
        let names_in = |dir: &Path| {
            let mut names = names_that_are_text(dir).expect("listing");
            names.sort();
            names
        };

        // An empty directory: the probe file, which is gone again after.
        let empty = temp.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        let (mode, why) = find_name_mode(&empty);
        assert_eq!(mode, expected, "{}", why);
        assert!(
            matches!(why, Why::ProbeAnswers | Why::ProbeDoesNotAnswer),
            "{}",
            why
        );
        assert!(names_in(&empty).is_empty());

        // Only names with no letter: the probe file again.
        let no_letter = temp.path().join("no-letter");
        std::fs::create_dir_all(no_letter.join("123")).unwrap();
        std::fs::write(no_letter.join("_-.0"), "").unwrap();
        let (mode, why) = find_name_mode(&no_letter);
        assert_eq!(mode, expected, "{}", why);
        assert!(
            matches!(why, Why::ProbeAnswers | Why::ProbeDoesNotAnswer),
            "{}",
            why
        );
        assert_eq!(names_in(&no_letter), ["123", "_-.0"]);

        // An entry with a letter is asked about, and nothing is written. A
        // file, a directory and a hidden name each do.
        for entry in ["Cargo.toml", "sub", ".git", "README"] {
            let with_entry = temp
                .path()
                .join(format!("with-{}", entry.trim_start_matches('.')));
            std::fs::create_dir(&with_entry).unwrap();
            if entry == "Cargo.toml" || entry == "README" {
                std::fs::write(with_entry.join(entry), "").unwrap();
            } else {
                std::fs::create_dir(with_entry.join(entry)).unwrap();
            }
            std::fs::write(with_entry.join("zz.yaml"), "").unwrap();
            let (mode, why) = find_name_mode(&with_entry);
            assert_eq!(mode, expected, "{}", why);
            let asked = if entry == "README" {
                "readme".to_string()
            } else {
                entry.to_ascii_uppercase()
            };
            let entry = entry.to_string();
            let said = match expected {
                NameMode::Lowercase => Why::Answers { entry, asked },
                NameMode::AsWritten => Why::DoesNotAnswer { entry, asked },
            };
            assert_eq!(why, said);
            assert_eq!(names_in(&with_entry).len(), 2);
        }

        // Two entries that differ only in case, where there can be two.
        if expected == NameMode::AsWritten {
            let both = temp.path().join("both");
            std::fs::create_dir(&both).unwrap();
            std::fs::write(both.join("a.yaml"), "").unwrap();
            std::fs::write(both.join("A.YAML"), "").unwrap();
            let (mode, why) = find_name_mode(&both);
            assert_eq!(mode, NameMode::AsWritten);
            assert_eq!(
                why.to_string(),
                "'A.YAML' and 'a.yaml' are both in the base directory"
            );
        } else {
            println!("this file system does not tell case apart: two entries do not apply");
        }
    }

    /// Nothing is followed to find the mode: a link is asked about by its
    /// own name.
    #[test]
    #[cfg(unix)]
    fn the_mode_is_found_from_a_link_without_following_it() {
        let fx = Fixture::new(&[]);
        fx.link("nowhere", "base/broken");
        let expected = if tells_case_apart(fx.temp.path()) {
            NameMode::AsWritten
        } else {
            NameMode::Lowercase
        };
        let (mode, why) = find_name_mode(fx.path("base"));
        assert_eq!(mode, expected, "{}", why);
        assert!(why.to_string().starts_with("'broken' "), "{}", why);
        // The base directory may itself be a link.
        fx.link("base", "linked-base");
        assert_eq!(find_name_mode(fx.path("linked-base")), (mode, why));
    }

    #[test]
    #[cfg(unix)]
    fn where_the_mode_cannot_be_found_out_it_is_lowercase() {
        let fx = Fixture::new(&["base/closed/a.yaml"]);
        std::fs::create_dir(fx.path("base/empty")).unwrap();

        // No directory is there to list.
        let (mode, why) = find_name_mode(fx.path("base/nope"));
        assert_eq!(mode, NameMode::Lowercase);
        let said = why.to_string();
        assert!(
            said.starts_with("could not find out: the base directory cannot be listed: "),
            "{}",
            said
        );

        // One that cannot be listed.
        let Some(_closed) = Closed::new(fx.path("base/closed"), 0o000) else {
            return;
        };
        let (mode, why) = find_name_mode(fx.path("base/closed"));
        assert_eq!(mode, NameMode::Lowercase);
        let said = why.to_string();
        assert!(
            said.starts_with("could not find out: the base directory cannot be listed: "),
            "{}",
            said
        );
        assert!(!said.contains(fx.temp.path().to_str().unwrap()), "{}", said);

        // One with nothing to ask about, where the probe cannot be written.
        let read_only = fx.path("base/empty");
        let before = std::fs::metadata(&read_only).unwrap().permissions();
        std::fs::set_permissions(
            &read_only,
            std::os::unix::fs::PermissionsExt::from_mode(0o555),
        )
        .unwrap();
        let found = find_name_mode(&read_only);
        std::fs::set_permissions(&read_only, before).unwrap();
        let (mode, why) = found;
        assert_eq!(mode, NameMode::Lowercase);
        let said = why.to_string();
        assert!(
            said.starts_with(
                "could not find out: a probe file cannot be written in the base directory: "
            ),
            "{}",
            said
        );
    }

    /// Whether the file system `dir` is on tells `probe` from `PROBE`: found
    /// out by making one and looking for the other.
    fn tells_case_apart(dir: &Path) -> bool {
        std::fs::write(dir.join("probe"), "").expect("probe");
        let other = std::fs::symlink_metadata(dir.join("PROBE")).is_ok();
        std::fs::remove_file(dir.join("probe")).expect("remove probe");
        !other
    }

    #[test]
    fn a_watch_is_told_where_a_directory_is_as_the_disk_spells_it() {
        let fx = Fixture::new(&["base/Sub/deep/a.yaml"]);
        let base = fx.path("base").canonicalize().unwrap();
        let on_disk = |dir: &str| fx.store.directory_on_disk(&directory(dir)).unwrap();
        assert_eq!(on_disk(""), Some(base.clone()));
        assert_eq!(on_disk("Sub"), Some(base.join("Sub")));
        assert_eq!(on_disk("Sub/deep"), Some(base.join("Sub/deep")));
        // Nothing there, a file, and a file on the way.
        assert_eq!(on_disk("nope"), None);
        assert_eq!(on_disk("Sub/nope/deeper"), None);
        assert_eq!(on_disk("Sub/deep/a.yaml"), None);
        assert_eq!(on_disk("Sub/deep/a.yaml/deeper"), None);

        if tells_case_apart(fx.temp.path()) {
            println!("this file system tells case apart: other spellings do not apply");
            assert_eq!(on_disk("sub"), None);
            return;
        }
        // Another spelling answers on disk, and is refused: no path is given
        // for it, so a watched directory has one name.
        for other in ["sub/deep", "SUB/DEEP", "Sub/Deep", "sUB/deep", "SUB/nope"] {
            let refused = fx.store.directory_on_disk(&directory(other));
            let on_disk = if other == "SUB/nope" {
                "Sub/nope"
            } else {
                "Sub/deep"
            };
            assert_eq!(
                spelling_of(refused),
                format!("'{}' is spelled '{}' on disk", other, on_disk)
            );
        }
        let refused = fx.store.directory_on_disk(&directory("SUB"));
        assert_eq!(spelling_of(refused), "'SUB' is spelled 'Sub' on disk");
    }

    #[test]
    #[cfg(unix)]
    fn no_directory_is_given_at_a_link_or_through_one() {
        let fx = Fixture::new(&["base/real/deep/a.yaml"]);
        fx.link("real", "base/linked");
        fx.link("deep", "base/real/again");
        for (dir, link) in [
            ("linked", "linked"),
            ("linked/deep", "linked"),
            ("real/again", "real/again"),
            ("real/again/deeper", "real/again"),
        ] {
            let on_disk = fx.store.directory_on_disk(&directory(dir));
            assert_eq!(link_of(on_disk), link, "{}", dir);
        }
    }

    /// The base directory is the one place a link is resolved.
    #[test]
    #[cfg(unix)]
    fn the_base_directory_may_be_a_link() {
        let fx = Fixture::new(&["base/sub/a.yaml"]);
        fx.link("base", "linked-base");
        let store = Store::open(fx.path("linked-base"), MODE).expect("store");
        let walked = store.walk(&DirPath::root()).unwrap();
        assert_eq!(walked.contracts, [contract("sub/a.yaml")]);
        assert_eq!(
            store.directory_on_disk(&directory("sub")).unwrap(),
            Some(fx.path("base").canonicalize().unwrap().join("sub"))
        );

        assert!(Store::open(fx.path("nope"), MODE).is_err());
        assert!(Store::open(fx.path("base/sub/a.yaml"), MODE).is_err());
    }

    #[test]
    fn a_name_heard_of_is_said_as_a_walk_says_it() {
        let fx = Fixture::new(&[
            "base/ok.yaml",
            "base/sub/ok.yaml",
            "base/a b.yaml",
            "base/my docs/in.yaml",
            "base/sub/c+d.yml",
            "base/.git/in.yaml",
            "base/my notes.txt",
        ]);
        let said_of = |seen: &str| fx.store.passed_by(seen).as_ref().map(said);
        assert_eq!(
            said_of("a b.yaml"),
            Some(format!("a b.yaml: ' ' {}", CHARACTER))
        );
        assert_eq!(
            said_of("my docs"),
            Some(format!("my docs: ' ' {}", CHARACTER))
        );
        // What is below a directory passed by is not looked at.
        assert_eq!(said_of("my docs/in.yaml"), said_of("my docs"));
        assert_eq!(
            said_of("sub/c+d.yml"),
            Some(format!("sub/c+d.yml: '+' {}", CHARACTER))
        );
        // Taken, passed by without a word, or not there.
        for seen in [
            "",
            "ok.yaml",
            "sub",
            "sub/ok.yaml",
            "sub/ok.yaml/deeper",
            ".git",
            ".git/in.yaml",
            "..",
            "../outside",
            "my notes.txt",
            "gone b.yaml",
            "gone docs/in.yaml",
            "sub//ok.yaml",
        ] {
            assert_eq!(said_of(seen), None, "{:?}", seen);
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_link_heard_of_is_said_as_a_link() {
        let fx = Fixture::new(&["base/real/in.yaml"]);
        fx.link("real", "base/linked");
        fx.link("real/in.yaml", "base/a b.yaml");
        fx.link("real", "base/.hidden");
        let said_of = |seen: &str| fx.store.passed_by(seen).as_ref().map(said);
        assert_eq!(said_of("linked"), Some("linked: it is a link".to_string()));
        assert_eq!(said_of("linked/in.yaml"), said_of("linked"));
        // A link before the name it has.
        assert_eq!(
            said_of("a b.yaml"),
            Some("a b.yaml: it is a link".to_string())
        );
        assert_eq!(said_of(".hidden"), None);
        assert_eq!(said_of(".hidden/in.yaml"), None);
    }
}
