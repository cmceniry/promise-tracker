//! What a contract path is: the one name rule.
//!
//! A contract is kept under a path below a base directory. Whether a string
//! is such a path is asked here (`docs/design/contract-store.md`, "The name
//! rule"). Nothing here touches the filesystem, so the server and the CLI
//! ask the same function, and the browser build can.
//!
//! A contract path:
//!
//! - is segments separated by `/`;
//! - each segment is made of `a-z`, `A-Z`, `0-9`, `-`, `_` and `.` (in
//!   lowercase mode, [`NameMode::Lowercase`], there is no `A-Z` anywhere in a
//!   path);
//! - no segment is empty, so there is no leading `/`, no trailing `/` and no
//!   `//`;
//! - no segment starts with `.`, which refuses a hidden name and with it the
//!   segments `.` and `..`;
//! - the last segment ends in `.yaml` or `.yml`, in lowercase.
//!
//! A directory path is the same without the last line, and the empty path is
//! the base directory. A directory may be named `a.yaml`, so every contract
//! path is also a directory path and the name alone cannot say which a path
//! is: [`DirPath::as_contract`] asks the last line of a directory path.
//!
//! [`ContractPath::parse`] and [`DirPath::parse`] give the path or a
//! [`NotAPath`], the reason it is not one. A name may have several faults;
//! the reason is the first kind in the order of [`NotAPath`]'s cases, over
//! the whole path, and within a kind the first segment that has it. Its
//! `Display` is the sentence a client is shown.
//!
//! A value of one of the two types has been through the rule, and there is
//! no other way to make one. A walk builds its paths with [`DirPath::root`],
//! [`DirPath::child`] and [`DirPath::as_contract`], so a name on disk is asked
//! the same rule as a name a client sends.

use std::fmt;

/// Which names the rule takes. A server is in one mode from its start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameMode {
    /// A name has no capital letter, anywhere in its path.
    Lowercase,
    /// A name is taken as it is written, capitals included.
    AsWritten,
}

impl NameMode {
    /// The mode's name, as a server tells a client which it is in:
    /// `lowercase` or `as-written`.
    pub fn as_str(self) -> &'static str {
        match self {
            NameMode::Lowercase => "lowercase",
            NameMode::AsWritten => "as-written",
        }
    }

    /// The mode of a name [`as_str`](NameMode::as_str) gives, as a client
    /// reads what a server told it. Any other text names no mode.
    pub fn parse(name: &str) -> Option<NameMode> {
        [NameMode::Lowercase, NameMode::AsWritten]
            .into_iter()
            .find(|mode| mode.as_str() == name)
    }

    /// The letters a name may hold, as the sentence of a refused character
    /// lists them.
    fn letters(self) -> &'static str {
        match self {
            NameMode::Lowercase => "a-z",
            NameMode::AsWritten => "a-z, A-Z",
        }
    }

    /// The reason this mode refuses `path` for a capital letter in it, if it
    /// does. A capital is a kind of its own, looked for last, and never a
    /// character outside the rule.
    fn capital(self, path: &str) -> Option<NotAPath> {
        let has_one = path.contains(|c: char| c.is_ascii_uppercase());
        (self == NameMode::Lowercase && has_one).then(|| NotAPath::Capital(path.to_string()))
    }
}

/// Whether a segment may hold `c`, in either mode: a capital letter is asked
/// about apart ([`NameMode::capital`]).
fn in_the_rule(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')
}

/// Why a string is not a contract path, or not a directory path. The cases
/// are in the order they are looked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotAPath {
    /// A segment is empty: a leading or trailing `/`, `//`, or, for a
    /// contract path, the empty string. Holds the whole path.
    EmptySegment(String),
    /// A segment starts with `.`: a hidden name, `.` or `..`. Holds the
    /// segment.
    Hidden(String),
    /// A character outside the rule, and the mode it was asked in, for the
    /// letters its sentence lists. Never a capital letter.
    Character(char, NameMode),
    /// The path does not end in `.yaml` or `.yml`. Contract paths only. Holds
    /// the whole path.
    Extension(String),
    /// A capital letter, in lowercase mode. Holds the whole path.
    Capital(String),
}

impl NotAPath {
    /// Whether a walk that passes `name` by for this reason says so
    /// (`docs/design/contract-store.md`, "Saying what is passed by"). It
    /// does for a directory, and for a file that ends as a contract does,
    /// whether the reason is a character or a capital. A hidden name, and
    /// any other file, is passed by without a word.
    pub fn is_said_of(&self, name: &str, is_directory: bool) -> bool {
        !matches!(self, NotAPath::Hidden(_)) && (is_directory || ends_as_contract(name))
    }
}

impl fmt::Display for NotAPath {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            NotAPath::EmptySegment(path) => write!(f, "'{}' has an empty path segment", path),
            NotAPath::Hidden(segment) => write!(f, "'{}' starts with '.'", segment),
            NotAPath::Character(c, mode) => write!(
                f,
                "{:?} is not allowed in a contract path, only {}, 0-9, '-', '_' and '.'",
                c,
                mode.letters()
            ),
            NotAPath::Extension(path) => write!(f, "'{}' does not end in .yaml or .yml", path),
            NotAPath::Capital(path) => write!(
                f,
                "'{}' has a capital letter, and this server takes lowercase names",
                path
            ),
        }
    }
}

impl std::error::Error for NotAPath {}

/// The first fault of `text` as a directory path that is not the base
/// directory, of the kinds both modes look for: by kind over the whole path,
/// then by segment. A capital is looked for after these, and for a contract
/// path after the extension too ([`NameMode::capital`]).
fn fault(text: &str, mode: NameMode) -> Option<NotAPath> {
    if text.split('/').any(str::is_empty) {
        return Some(NotAPath::EmptySegment(text.to_string()));
    }
    if let Some(segment) = text.split('/').find(|segment| segment.starts_with('.')) {
        return Some(NotAPath::Hidden(segment.to_string()));
    }
    text.chars()
        .find(|&c| c != '/' && !in_the_rule(c))
        .map(|c| NotAPath::Character(c, mode))
}

/// True when `name` ends the way a contract path does, in `.yaml` or `.yml`:
/// the last line of the rule alone.
fn ends_as_contract(name: &str) -> bool {
    name.ends_with(".yaml") || name.ends_with(".yml")
}

/// A path that names a contract, relative to the base directory.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContractPath(String);

impl ContractPath {
    /// `text` as a contract path, or the reason it is not one.
    pub fn parse(text: &str, mode: NameMode) -> Result<ContractPath, NotAPath> {
        if let Some(reason) = fault(text, mode) {
            return Err(reason);
        }
        let contract = DirPath(text.to_string()).as_contract()?;
        match mode.capital(text) {
            Some(reason) => Err(reason),
            None => Ok(contract),
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The directory the contract is in.
    pub fn dir(&self) -> DirPath {
        match self.0.rsplit_once('/') {
            Some((dir, _)) => DirPath(dir.to_string()),
            None => DirPath::root(),
        }
    }

    /// The same path as a directory path, which every contract path is: what
    /// to ask with when the name cannot say which of the two is there.
    pub fn as_dir(&self) -> DirPath {
        DirPath(self.0.clone())
    }
}

/// A path that names a directory, relative to the base directory. The empty
/// path is the base directory itself.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DirPath(String);

impl DirPath {
    /// `text` as a directory path, or the reason it is not one. The empty
    /// string is the base directory.
    pub fn parse(text: &str, mode: NameMode) -> Result<DirPath, NotAPath> {
        if text.is_empty() {
            return Ok(DirPath::root());
        }
        match fault(text, mode).or_else(|| mode.capital(text)) {
            Some(reason) => Err(reason),
            None => Ok(DirPath(text.to_string())),
        }
    }

    /// The base directory.
    pub fn root() -> DirPath {
        DirPath(String::new())
    }

    pub fn is_root(&self) -> bool {
        self.0.is_empty()
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The path of `name`, one name as a directory holds it, or the reason
    /// the rule refuses it. A `/` in the name is a character outside the
    /// rule, so a child is one segment further down and no more. A capital
    /// in the name, in lowercase mode, is refused with the whole path: this
    /// directory and the name.
    pub fn child(&self, name: &str, mode: NameMode) -> Result<DirPath, NotAPath> {
        if name.contains('/') {
            return Err(NotAPath::Character('/', mode));
        }
        if let Some(reason) = fault(name, mode) {
            return Err(reason);
        }
        let child = if self.is_root() {
            name.to_string()
        } else {
            format!("{}/{}", self.0, name)
        };
        match mode.capital(name) {
            Some(_) => Err(NotAPath::Capital(child)),
            None => Ok(DirPath(child)),
        }
    }

    /// Every directory on the way to this one, as text: from the one just
    /// below the base directory down to this one itself. Nothing for the
    /// base directory.
    pub fn way_down(&self) -> impl Iterator<Item = &str> + '_ {
        let path = self.0.as_str();
        let ends = path
            .match_indices('/')
            .map(|(end, _)| end)
            .chain((!path.is_empty()).then_some(path.len()));
        ends.map(move |end| &path[..end])
    }

    /// Each segment of the path, from the first down: the name of each
    /// directory [`way_down`](DirPath::way_down) gives, in the same order.
    /// Nothing for the base directory.
    pub fn segments(&self) -> impl Iterator<Item = &str> + '_ {
        self.0.split('/').filter(|segment| !segment.is_empty())
    }

    /// The same path as a contract path, or the reason it is not one: it is
    /// the base directory, or it does not end as a contract path does.
    pub fn as_contract(&self) -> Result<ContractPath, NotAPath> {
        if self.is_root() {
            return Err(NotAPath::EmptySegment(String::new()));
        }
        if !ends_as_contract(&self.0) {
            return Err(NotAPath::Extension(self.0.clone()));
        }
        Ok(ContractPath(self.0.clone()))
    }

    /// True when `path` is below this directory, at any depth.
    pub fn is_above(&self, path: &ContractPath) -> bool {
        self.is_root()
            || path
                .0
                .strip_prefix(self.0.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    }
}

impl fmt::Display for ContractPath {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for DirPath {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODE: NameMode = NameMode::AsWritten;
    const LOWERCASE: NameMode = NameMode::Lowercase;

    /// What the table says of a path.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Said {
        Accepted,
        Empty,
        Hidden,
        Character,
        Extension,
        Capital,
    }
    use Said::*;

    fn said<T>(parsed: Result<T, NotAPath>) -> Said {
        match parsed {
            Ok(_) => Accepted,
            Err(NotAPath::EmptySegment(_)) => Empty,
            Err(NotAPath::Hidden(_)) => Hidden,
            Err(NotAPath::Character(..)) => Character,
            Err(NotAPath::Extension(_)) => Extension,
            Err(NotAPath::Capital(_)) => Capital,
        }
    }

    /// One row of the table: the paths, and what is said of them as written
    /// and in lowercase mode.
    type Row = (&'static [&'static str], Said, Said);

    /// Every path of `table` is said what its row has, in each mode, and one
    /// that is accepted is the text it was parsed from.
    fn assert_table<T>(
        table: &[Row],
        parse: impl Fn(&str, NameMode) -> Result<T, NotAPath>,
        text: impl Fn(&T) -> &str,
    ) {
        for (paths, as_written, lowercase) in table {
            for path in *paths {
                for (mode, expected) in [(MODE, as_written), (LOWERCASE, lowercase)] {
                    let parsed = parse(path, mode);
                    if let Ok(parsed) = &parsed {
                        assert_eq!(text(parsed), *path);
                    }
                    assert_eq!(said(parsed), *expected, "{:?} in {:?}", path, mode);
                }
            }
        }
    }

    /// The table of `docs/design/contract-store.md`, "The table of paths", in
    /// both of its columns. This is the one place the cases are spelled out.
    #[test]
    fn the_table_of_contract_paths() {
        let table: &[Row] = &[
            (&["a.yaml", "a.yml"], Accepted, Accepted),
            (&["sub/deep/a-b_c.1.yaml"], Accepted, Accepted),
            // A `.` inside a segment, at its end, and two together.
            (&["a.b/c.yaml", "a./b.yaml", "a..yml"], Accepted, Accepted),
            // A directory named `a.yaml`.
            (&["a.yaml/b.yaml"], Accepted, Accepted),
            (&["0.yaml", "-.yaml", "_/_.yml"], Accepted, Accepted),
            (&["Sub/a.yaml", "sub/A.yaml", "A.yml"], Accepted, Capital),
            // Every kind of character the rule has, in one name.
            (&["Az-09_.b.yaml"], Accepted, Capital),
            (&[""], Empty, Empty),
            (&["/a.yaml", "a//b.yaml", "sub/", "a.yaml/"], Empty, Empty),
            (
                &[".a.yaml", "sub/.a.yaml", ".git/a.yaml", ".yaml"],
                Hidden,
                Hidden,
            ),
            (&["./a.yaml", "../a.yaml", "sub/../a.yaml"], Hidden, Hidden),
            (
                &[
                    "a b.yaml",
                    "a%20b.yaml",
                    "a+b.yaml",
                    "a:b.yaml",
                    "a\\b.yaml",
                    "\u{e9}.yaml",
                ],
                Character,
                Character,
            ),
            (
                &["a", "notes.txt", "a.yaml.txt", "a.yamlx", "ayaml"],
                Extension,
                Extension,
            ),
            // The extension is lowercase in both modes, and is said before
            // the capital.
            (&["a.YAML", "a.Yml"], Extension, Extension),
            // A name with another fault is refused for that, in either mode.
            (&["Sub/.a.yaml"], Hidden, Hidden),
            (&["A b.yaml"], Character, Character),
            (&["Sub/notes.txt"], Extension, Extension),
            (&["/Sub/.a b.txt"], Empty, Empty),
        ];
        assert_table(table, ContractPath::parse, ContractPath::as_str);
    }

    #[test]
    fn the_table_of_directory_paths() {
        let table: &[Row] = &[
            // The base directory.
            (&[""], Accepted, Accepted),
            (
                &["sub", "sub/deep", "a.yaml", "notes.txt"],
                Accepted,
                Accepted,
            ),
            (&["Sub", "sub/Deep"], Accepted, Capital),
            (&["sub/", "/sub", "a//b"], Empty, Empty),
            (&[".git", "sub/.cache", ".", "..", "sub/.."], Hidden, Hidden),
            (&["my docs"], Character, Character),
            // A name with another fault is refused for that, in either mode.
            (&["Sub/"], Empty, Empty),
            (&["Sub/.cache"], Hidden, Hidden),
            (&["My docs"], Character, Character),
        ];
        assert_table(table, DirPath::parse, DirPath::as_str);
        // Every contract path is a directory path too, in the mode that
        // takes it.
        for path in ["a.yaml", "sub/deep/a-b_c.1.yaml", "a.yaml/b.yaml"] {
            for mode in [MODE, LOWERCASE] {
                assert!(DirPath::parse(path, mode).is_ok(), "{:?}", path);
            }
        }
        assert!(DirPath::parse("A.yml", MODE).is_ok());
        assert_eq!(DirPath::parse("", MODE).unwrap(), DirPath::root());
        assert_eq!(DirPath::parse("", LOWERCASE).unwrap(), DirPath::root());
        assert!(DirPath::root().is_root());
        assert!(!DirPath::parse("sub", MODE).unwrap().is_root());
    }

    #[test]
    fn a_mode_has_a_name() {
        assert_eq!(NameMode::Lowercase.as_str(), "lowercase");
        assert_eq!(NameMode::AsWritten.as_str(), "as-written");
    }

    #[test]
    fn a_mode_is_read_back_from_its_name_and_from_nothing_else() {
        for mode in [NameMode::Lowercase, NameMode::AsWritten] {
            assert_eq!(NameMode::parse(mode.as_str()), Some(mode));
        }
        for text in ["", "Lowercase", "as written", "as-written ", "\"lowercase\""] {
            assert_eq!(NameMode::parse(text), None, "{:?}", text);
        }
    }

    fn sentence(path: &str) -> String {
        ContractPath::parse(path, MODE).unwrap_err().to_string()
    }

    #[test]
    fn each_reason_has_its_sentence() {
        assert_eq!(
            sentence("a//b.yaml"),
            "'a//b.yaml' has an empty path segment"
        );
        assert_eq!(sentence(""), "'' has an empty path segment");
        // The hidden segment and the character name themselves, the others
        // the whole path.
        assert_eq!(sentence(".git"), "'.git' starts with '.'");
        assert_eq!(sentence("sub/../a.yaml"), "'..' starts with '.'");
        assert_eq!(
            sentence("sub/a b.yaml"),
            "' ' is not allowed in a contract path, only a-z, A-Z, 0-9, '-', '_' and '.'"
        );
        assert_eq!(
            sentence("a\\b.yaml"),
            "'\\\\' is not allowed in a contract path, only a-z, A-Z, 0-9, '-', '_' and '.'"
        );
        assert_eq!(
            sentence("sub/notes.txt"),
            "'sub/notes.txt' does not end in .yaml or .yml"
        );
        // A directory path gives the same ones.
        assert_eq!(
            DirPath::parse("sub/", MODE).unwrap_err().to_string(),
            "'sub/' has an empty path segment"
        );
        assert_eq!(
            DirPath::parse("sub/.cache", MODE).unwrap_err().to_string(),
            "'.cache' starts with '.'"
        );
        assert_eq!(
            DirPath::parse("my docs", MODE).unwrap_err().to_string(),
            "' ' is not allowed in a contract path, only a-z, A-Z, 0-9, '-', '_' and '.'"
        );
    }

    #[test]
    fn lowercase_mode_has_its_own_two_sentences() {
        let contract = |path| {
            ContractPath::parse(path, LOWERCASE)
                .unwrap_err()
                .to_string()
        };
        let dir = |path| DirPath::parse(path, LOWERCASE).unwrap_err().to_string();
        // The capital names the whole path, whichever segment has it.
        for path in ["Sub/A.yaml", "Sub/a.yaml", "sub/A.yaml"] {
            let sentence = format!(
                "'{}' has a capital letter, and this server takes lowercase names",
                path
            );
            assert_eq!(contract(path), sentence);
            assert_eq!(dir(path), sentence);
        }
        assert_eq!(
            dir("sub/Deep"),
            "'sub/Deep' has a capital letter, and this server takes lowercase names"
        );
        // The character lists the letters this mode takes.
        let character = "' ' is not allowed in a contract path, only a-z, 0-9, '-', '_' and '.'";
        assert_eq!(contract("sub/a b.yaml"), character);
        assert_eq!(dir("my docs"), character);
        // A capital is never a character outside the rule, and comes after
        // one that is.
        assert_eq!(contract("A b.yaml"), character);
        assert_eq!(dir("My docs"), character);
        // The other three are the same in both modes.
        for path in ["a//b.yaml", ".git/A.yaml", "Sub/notes.txt", "a.YAML"] {
            assert_eq!(contract(path), sentence(path), "{:?}", path);
        }
    }

    #[test]
    fn the_reason_is_the_first_kind_then_the_first_segment() {
        let reason = |path| ContractPath::parse(path, MODE).unwrap_err();
        // By kind over the whole path, not by segment.
        assert_eq!(
            reason("/Sub/.a b.txt"),
            NotAPath::EmptySegment("/Sub/.a b.txt".to_string())
        );
        assert_eq!(reason("a b/.c.yaml"), NotAPath::Hidden(".c.yaml".to_string()));
        assert_eq!(reason("a b/c.txt"), NotAPath::Character(' ', MODE));
        assert_eq!(reason(".a b.txt"), NotAPath::Hidden(".a b.txt".to_string()));
        // Within a kind, the first segment that has it.
        assert_eq!(reason(".a/.b/c.yaml"), NotAPath::Hidden(".a".to_string()));
        assert_eq!(reason("a+b/c d.yaml"), NotAPath::Character('+', MODE));
        assert_eq!(reason("a/.."), NotAPath::Hidden("..".to_string()));

        // The capital is the last kind: after the extension for a contract
        // path, after the character for a directory path.
        let lowercase = |path| ContractPath::parse(path, LOWERCASE).unwrap_err();
        assert_eq!(
            lowercase("Sub/A.yaml"),
            NotAPath::Capital("Sub/A.yaml".to_string())
        );
        assert_eq!(
            lowercase("Sub/A.txt"),
            NotAPath::Extension("Sub/A.txt".to_string())
        );
        assert_eq!(lowercase("A+b/c.yaml"), NotAPath::Character('+', LOWERCASE));
        assert_eq!(
            lowercase("A/.b.yaml"),
            NotAPath::Hidden(".b.yaml".to_string())
        );
        assert_eq!(
            lowercase("A//b.yaml"),
            NotAPath::EmptySegment("A//b.yaml".to_string())
        );
        // As a directory path the same name has no extension to be asked.
        assert_eq!(
            DirPath::parse("Sub/A.txt", LOWERCASE).unwrap_err(),
            NotAPath::Capital("Sub/A.txt".to_string())
        );
    }

    #[test]
    fn a_walk_builds_its_paths_through_the_rule() {
        let root = DirPath::root();
        let sub = root.child("sub", MODE).unwrap();
        assert_eq!(sub.as_str(), "sub");
        let deep = sub.child("a.yaml", MODE).unwrap();
        assert_eq!(deep.as_str(), "sub/a.yaml");
        assert_eq!(deep, DirPath::parse("sub/a.yaml", MODE).unwrap());

        assert_eq!(
            root.child("", MODE).unwrap_err(),
            NotAPath::EmptySegment(String::new())
        );
        assert_eq!(
            sub.child("", MODE).unwrap_err(),
            NotAPath::EmptySegment(String::new())
        );
        for hidden in [".git", ".", "..", ".a b"] {
            assert_eq!(
                sub.child(hidden, MODE).unwrap_err(),
                NotAPath::Hidden(hidden.to_string())
            );
        }
        assert_eq!(
            sub.child("my docs", MODE).unwrap_err(),
            NotAPath::Character(' ', MODE)
        );
        // One name is one segment.
        assert_eq!(
            sub.child("a/b", MODE).unwrap_err(),
            NotAPath::Character('/', MODE)
        );

        // In lowercase mode a capital in the name is refused with the whole
        // path, the directory and the name, and after the name's other
        // faults.
        assert_eq!(sub.child("deep", LOWERCASE).unwrap().as_str(), "sub/deep");
        assert_eq!(
            sub.child("Deep", LOWERCASE).unwrap_err(),
            NotAPath::Capital("sub/Deep".to_string())
        );
        assert_eq!(
            root.child("A.yaml", LOWERCASE).unwrap_err(),
            NotAPath::Capital("A.yaml".to_string())
        );
        assert_eq!(
            sub.child("A.yaml", LOWERCASE).unwrap_err().to_string(),
            "'sub/A.yaml' has a capital letter, and this server takes lowercase names"
        );
        assert_eq!(
            sub.child(".Git", LOWERCASE).unwrap_err(),
            NotAPath::Hidden(".Git".to_string())
        );
        assert_eq!(
            sub.child("My docs", LOWERCASE).unwrap_err(),
            NotAPath::Character(' ', LOWERCASE)
        );
        assert_eq!(sub.child("Deep", MODE).unwrap().as_str(), "sub/Deep");

        // The last line of the rule, asked of a directory path.
        assert_eq!(
            deep.as_contract().unwrap(),
            ContractPath::parse("sub/a.yaml", MODE).unwrap()
        );
        assert_eq!(
            sub.as_contract().unwrap_err(),
            NotAPath::Extension("sub".to_string())
        );
        assert_eq!(
            sub.child("a.YAML", MODE).unwrap().as_contract().unwrap_err(),
            NotAPath::Extension("sub/a.YAML".to_string())
        );
        assert_eq!(
            root.as_contract().unwrap_err(),
            NotAPath::EmptySegment(String::new())
        );
    }

    /// `docs/design/contract-store.md`, "Saying what is passed by".
    #[test]
    fn a_walk_says_a_refused_directory_or_contract_and_nothing_else() {
        let refused = |name| DirPath::root().child(name, MODE).unwrap_err();
        for (name, is_directory, said) in [
            ("my docs", true, true),
            ("a b.yaml", false, true),
            ("my notes.yml", false, true),
            // A file that is not meant as a contract.
            ("my notes.txt", false, false),
            ("a b.YAML", false, false),
            // A hidden name, whatever it is.
            (".git", true, false),
            (".a b.yaml", false, false),
        ] {
            assert_eq!(
                refused(name).is_said_of(name, is_directory),
                said,
                "{:?}",
                name
            );
        }

        // A capital, in lowercase mode, is said of the same two.
        let refused = |name| DirPath::root().child(name, LOWERCASE).unwrap_err();
        for (name, is_directory, said) in [
            ("Sub", true, true),
            ("A.yaml", false, true),
            ("a.Yml.yml", false, true),
            ("Notes.txt", false, false),
            ("a.YAML", false, false),
            (".Git", true, false),
        ] {
            assert_eq!(
                refused(name).is_said_of(name, is_directory),
                said,
                "{:?}",
                name
            );
        }
    }

    #[test]
    fn a_path_gives_its_directory() {
        let contract = |path| ContractPath::parse(path, MODE).unwrap();
        let dir = |path| DirPath::parse(path, MODE).unwrap();

        assert_eq!(contract("a.yaml").dir(), DirPath::root());
        assert_eq!(contract("sub/a.yaml").dir(), dir("sub"));
        assert_eq!(contract("sub/deep/a.yaml").dir(), dir("sub/deep"));

        let way_down = |path| -> Vec<String> {
            dir(path).way_down().map(str::to_string).collect()
        };
        assert_eq!(way_down("sub/deep/er"), ["sub", "sub/deep", "sub/deep/er"]);
        assert_eq!(way_down("sub"), ["sub"]);
        assert!(way_down("").is_empty());

        // The segments are the names of the same directories.
        let segments = |path| -> Vec<String> { dir(path).segments().map(str::to_string).collect() };
        assert_eq!(segments("sub/deep/er"), ["sub", "deep", "er"]);
        assert_eq!(segments("a.yaml"), ["a.yaml"]);
        assert!(segments("").is_empty());

        assert!(DirPath::root().is_above(&contract("a.yaml")));
        assert!(DirPath::root().is_above(&contract("sub/a.yaml")));
        assert!(dir("sub").is_above(&contract("sub/a.yaml")));
        assert!(dir("sub").is_above(&contract("sub/deep/a.yaml")));
        assert!(!dir("sub").is_above(&contract("a.yaml")));
        assert!(!dir("sub").is_above(&contract("subs/a.yaml")));
        assert!(!dir("sub/deep").is_above(&contract("sub/a.yaml")));
        // A directory named as a contract is not above itself.
        assert!(!dir("a.yaml").is_above(&contract("a.yaml")));
        assert!(dir("a.yaml").is_above(&contract("a.yaml/b.yaml")));

        let both = contract("sub/a.yaml").as_dir();
        assert_eq!(both, dir("sub/a.yaml"));
        assert_eq!(both.as_contract(), Ok(contract("sub/a.yaml")));

        assert_eq!(contract("sub/b.yml").to_string(), "sub/b.yml");
        assert_eq!(dir("sub").to_string(), "sub");
        assert_eq!(DirPath::root().to_string(), "");
    }
}
