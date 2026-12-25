use promise_tracker::components::Item;
use promise_tracker::contract::{self, ProblemKind, Reading};
use promise_tracker::contract_path::{ContractPath, NameMode};
use promise_tracker::display::ViewOptions;
use promise_tracker::Tracker;
use std::collections::HashSet;
use std::io::Write;

#[derive(Debug)]
pub enum AddError {
    Io {
        path: String,
        source: std::io::Error,
    },
    /// The first problem reading the file found, as the core reader made it.
    Contract {
        path: String,
        problem: contract::Problem,
    },
}

impl AddError {
    fn io(path: &str, source: std::io::Error) -> AddError {
        AddError::Io {
            path: path.to_string(),
            source: source,
        }
    }

    /// Where the problem is, as `line:column`, when known.
    pub fn location(&self) -> Option<(usize, usize)> {
        match self {
            AddError::Io { .. } => None,
            AddError::Contract { problem, .. } => problem.line.zip(problem.column),
        }
    }
}

impl std::fmt::Display for AddError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            AddError::Io { path, source } => write!(f, "{}: {}", path, source),
            AddError::Contract { path, problem } => {
                match self.location() {
                    Some((line, column)) => {
                        write!(f, "{}:{}:{}: {}", path, line, column, problem.message)?
                    }
                    None => write!(f, "{}: {}", path, problem.detail)?,
                }
                match &problem.snippet {
                    Some(s) => write!(f, "\n{}", s),
                    None => Ok(()),
                }
            }
        }
    }
}

impl std::error::Error for AddError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            AddError::Io { source, .. } => Some(source),
            AddError::Contract { .. } => None,
        }
    }
}

pub struct ManifestList {
    pub files: HashSet<String>,
}

impl ManifestList {
    pub fn new(files: &Vec<String>) -> Result<ManifestList, AddError> {
        let mut m = ManifestList {
            files: HashSet::new(),
        };
        for path in files {
            match m.add(&path) {
                Ok(_) => {}
                Err(e) => {
                    return Err(AddError::io(path, e));
                }
            };
        }
        Ok(m)
    }

    /// The paths in sorted order, so that a command reads its files, and
    /// prints what it finds in them, the same way on every run.
    pub fn sorted(self) -> Vec<String> {
        let mut paths: Vec<String> = self.files.into_iter().collect();
        paths.sort();
        paths
    }

    pub fn add(&mut self, path: &str) -> Result<(), std::io::Error> {
        if self.files.contains(path) {
            return Ok(());
        };
        let metadata = match std::fs::metadata(path) {
            Ok(m) => m,
            Err(e) => return Err(e),
        };
        if metadata.is_file() {
            self.files.insert(path.to_string());
            return Ok(());
        }
        if !metadata.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                "Path is not a file or directory",
            ));
        }
        let dir = match std::fs::read_dir(path) {
            Ok(d) => d,
            Err(e) => return Err(e),
        };
        for entry in dir {
            let entry = match entry {
                Ok(e) => e,
                Err(e) => return Err(e),
            };
            // A file in a directory is taken when the one name rule says
            // its name is a contract path, as written, so a dot-file and a
            // name the server would not serve are left alone. A directory
            // in it is walked whatever its name. A file named on the
            // command line is taken as given.
            let entry_path = entry.path();
            if entry_path.is_file() {
                let name = entry.file_name();
                let is_contract = name
                    .to_str()
                    .is_some_and(|name| ContractPath::parse(name, NameMode::AsWritten).is_ok());
                if !is_contract {
                    continue;
                }
            }
            match entry_path.to_str() {
                Some(p) => self.add(p)?,
                None => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Other,
                        "Path is not valid unicode",
                    ))
                }
            };
        }
        Ok(())
    }
}

/// Read one contract file. A reading problem (a syntax error, or a document
/// that is not an item) is the error; otherwise the reading holds the items
/// and what `check_items` found in them.
pub fn check_file(path: &str) -> Result<Reading, AddError> {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(e) => return Err(AddError::io(path, e)),
    };
    let reading = contract::read(&contents);
    // A reading problem is reported alone, so it can only come first.
    let stopper = reading
        .reported()
        .first()
        .filter(|p| p.kind != ProblemKind::Semantic)
        .map(|&p| p.clone());
    match stopper {
        Some(problem) => Err(AddError::Contract {
            path: path.to_string(),
            problem,
        }),
        None => Ok(reading),
    }
}

/// The items of one contract file, for the commands that carry on past a
/// `check_items` problem: each is a warning line on `err`.
fn read_items(path: &str, err: &mut impl Write) -> Result<Vec<Item>, AddError> {
    let reading = check_file(path)?;
    for problem in reading.reported() {
        writeln!(err, "warning: {}: {}", path, problem.detail)
            .unwrap_or_else(|e| panic!("failed printing to stderr: {}", e));
    }
    Ok(reading.items)
}

/// Load the given files and dirs into a tracker, stopping on the first
/// failure and saying on stderr what `check_items` found. `unfold` stands
/// collectives' members on their own (see
/// [`Tracker::set_fold_collectives`]); the default folds them.
pub fn load_tracker(files: &Vec<String>, unfold: bool) -> Tracker {
    match load(files, unfold, &mut std::io::stderr()) {
        Ok(tracker) => tracker,
        Err(e) => abort(e),
    }
}

/// [`load_tracker`] with the warnings written to `err` and the failure handed
/// back: the files in sorted order, up to the first that does not read.
fn load(files: &Vec<String>, unfold: bool, err: &mut impl Write) -> Result<Tracker, AddError> {
    let mut tracker = Tracker::new();
    tracker.set_fold_collectives(!unfold);
    let todo = ManifestList::new(files)?;
    let mut items: Vec<Item> = vec![];
    for path in todo.sorted() {
        items.extend(read_items(&path, err)?);
    }
    tracker.add_items(items);
    Ok(tracker)
}

/// The display flags, the same ones for every command that takes them. A
/// command says in its own help which of them change nothing there.
#[derive(clap::Args)]
pub struct DisplayFlags {
    /// Show SuperAgent members as agents of their own
    #[clap(long)]
    pub unfold: bool,

    /// Leave out promises an agent makes only to itself
    #[clap(long)]
    pub fold_self: bool,

    /// Collapse rows that differ only by agent
    #[clap(long)]
    pub bundle: bool,

    /// Leave out promises that are not kept, and everything they rest on,
    /// where something else keeps the same behavior; one nobody keeps is
    /// still listed
    #[clap(long)]
    pub fold_alternatives: bool,

    /// Wrap values a variable was replaced with in `<>`: the agent's own
    /// name where it wrote `{{!self}}`, an Instance binding, a value a
    /// condition found for a variable its promise declares (`forSome`)
    #[clap(long)]
    pub mark_bound: bool,
}

impl DisplayFlags {
    /// What the flags ask for. Every switch comes from a flag.
    pub fn options(&self) -> ViewOptions {
        ViewOptions {
            collectives: !self.unfold,
            bundle: self.bundle,
            fold_self: self.fold_self,
            fold_alternatives: self.fold_alternatives,
            mark_bound: self.mark_bound,
        }
    }
}

/// Several agents on one line, with a count when there is more than one.
pub fn agent_list(agents: &[String]) -> String {
    if agents.len() > 1 {
        format!("{} (\u{00d7}{})", agents.join(", "), agents.len())
    } else {
        agents.join(", ")
    }
}

/// Report a load failure and stop, for the commands that cannot continue
/// without their contracts.
pub fn abort(e: AddError) -> ! {
    eprintln!("error: {}", e);
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reader's first reported problem with `contents`, and the error the
    /// CLI prints for it.
    fn report(contents: &str) -> (contract::Problem, String) {
        let reading = contract::read(contents);
        let problem = reading.reported()[0];
        assert_ne!(
            problem.kind,
            ProblemKind::Semantic,
            "expected a parse failure"
        );
        let printed = AddError::Contract {
            path: "contracts.yaml".to_string(),
            problem: problem.clone(),
        }
        .to_string();
        (problem.clone(), printed)
    }

    #[test]
    fn each_display_flag_sets_its_own_switch() {
        #[derive(clap::Parser)]
        struct Parameters {
            #[clap(flatten)]
            display: DisplayFlags,
        }
        let options = |flags: &[&str]| {
            let args = ["cli"].into_iter().chain(flags.iter().copied());
            let parameters: Parameters = clap::Parser::parse_from(args);
            parameters.display.options()
        };
        let plain = ViewOptions::PLAIN;
        assert_eq!(options(&[]), plain);
        let each = [
            (
                "--unfold",
                ViewOptions {
                    collectives: false,
                    ..plain
                },
            ),
            (
                "--fold-self",
                ViewOptions {
                    fold_self: true,
                    ..plain
                },
            ),
            (
                "--bundle",
                ViewOptions {
                    bundle: true,
                    ..plain
                },
            ),
            (
                "--fold-alternatives",
                ViewOptions {
                    fold_alternatives: true,
                    ..plain
                },
            ),
            (
                "--mark-bound",
                ViewOptions {
                    mark_bound: true,
                    ..plain
                },
            ),
        ];
        for (flag, expected) in each {
            assert_eq!(options(&[flag]), expected, "{}", flag);
        }
    }

    #[test]
    fn a_directory_walk_takes_only_contract_files() {
        let dir = std::env::temp_dir().join(format!("pt-manifest-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let names = [
            "a.yaml",
            "b.yml",
            "README.md",
            ".hidden.yaml",
            "a b.yaml",
            "sub/c.yaml",
        ];
        for name in names {
            std::fs::write(dir.join(name), "").unwrap();
        }
        let list = ManifestList::new(&vec![dir.to_str().unwrap().to_string()]).unwrap();
        let mut names: Vec<String> = list
            .files
            .iter()
            .map(|f| f.strip_prefix(dir.to_str().unwrap()).unwrap().to_string())
            .collect();
        names.sort();
        assert_eq!(names, vec!["/a.yaml", "/b.yml", "/sub/c.yaml"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_named_outright_is_taken_whatever_it_is_called() {
        let path = std::env::temp_dir().join(format!("pt-manifest-{}.md", std::process::id()));
        std::fs::write(&path, "").unwrap();
        let list = ManifestList::new(&vec![path.to_str().unwrap().to_string()]).unwrap();
        assert_eq!(list.files.len(), 1);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn the_paths_come_sorted_however_they_were_given() {
        let dir = std::env::temp_dir().join(format!("pt-sorted-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let names = ["d", "b", "g", "a", "f", "c", "h", "e"];
        let given: Vec<String> = names
            .iter()
            .map(|n| dir.join(format!("{}.yaml", n)).to_str().unwrap().to_string())
            .collect();
        for path in &given {
            std::fs::write(path, "").unwrap();
        }
        let mut expected = given.clone();
        expected.sort();
        assert_eq!(ManifestList::new(&given).unwrap().sorted(), expected);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reports_file_line_and_column() {
        let (problem, out) = report("kind: Agent\nname: [x]\n");
        // Unequal, so that the two cannot change places unnoticed.
        assert_ne!(problem.line, problem.column);
        assert_eq!(
            out.lines().next().unwrap(),
            format!(
                "contracts.yaml:{}:{}: {}",
                problem.line.unwrap(),
                problem.column.unwrap(),
                problem.message
            )
        );
    }

    #[test]
    fn points_at_the_offending_column() {
        let (problem, out) =
            report("kind: Agent\nname: a\nprovides:\n  - name: http\n    bogus: 1\n");
        assert_eq!(
            out.lines().skip(1).collect::<Vec<&str>>(),
            problem.snippet.unwrap().lines().collect::<Vec<&str>>()
        );
    }

    #[test]
    fn keeps_a_single_copy_of_the_location() {
        let (_, out) = report("kind: Agent\nname:\n  - a\n");
        assert_eq!(out.matches("line").count(), 0);
        assert!(out.starts_with("contracts.yaml:3:3: "), "{}", out);
    }

    #[test]
    fn missing_files_name_the_path() {
        let e = check_file("no/such/contract.yaml").expect_err("expected a read failure");
        assert!(e.to_string().starts_with("no/such/contract.yaml: "), "{}", e);
        assert_eq!(e.location(), None);
    }

    #[test]
    fn a_problem_with_no_place_prints_its_detail_alone() {
        let e = AddError::Contract {
            path: "contracts.yaml".to_string(),
            problem: contract::Problem {
                kind: ProblemKind::NotAnItem,
                document: 1,
                line: None,
                column: None,
                message: "short".to_string(),
                detail: "the whole detail".to_string(),
                snippet: None,
            },
        };
        assert_eq!(e.to_string(), "contracts.yaml: the whole detail");
        assert_eq!(e.location(), None);
    }

    /// A file under the temp dir holding `contents`, named for this process
    /// and `name`.
    fn temp_file(name: &str, contents: &str) -> String {
        let path =
            std::env::temp_dir().join(format!("pt-check-{}-{}.yaml", std::process::id(), name));
        std::fs::write(&path, contents).unwrap();
        path.to_str().unwrap().to_string()
    }

    const SEMANTIC: &str = "kind: Agent\nname: a\nprovides:\n  - name: \"{{?svc}} is up\"\n";
    const UNREADABLE: &str = "kind: Agent\nname: [x\n";

    /// The warning lines `bytes` holds.
    fn warnings(bytes: Vec<u8>) -> Vec<String> {
        let text = String::from_utf8(bytes).unwrap();
        text.lines().map(str::to_string).collect()
    }

    #[test]
    fn loading_warns_of_each_check_items_problem_and_loads_the_items() {
        let two = format!("{}  - name: \"{{{{?db}}}} is up\"\n", SEMANTIC);
        let path = temp_file("load-semantic", &two);
        let expected: Vec<String> = contract::read(&two)
            .problems
            .iter()
            .map(|p| format!("warning: {}: {}", path, p.detail))
            .collect();
        assert_eq!(expected.len(), 2, "{:?}", expected);

        let mut err = vec![];
        let tracker = load(&vec![path.clone()], false, &mut err).expect("load loads it");
        assert_eq!(tracker.get_agent_names(), vec!["a"]);
        assert_eq!(warnings(err), expected);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn loading_a_file_with_no_problem_warns_nothing() {
        let path = temp_file("load-clean", "kind: Agent\nname: a\n");
        let mut err = vec![];
        load(&vec![path.clone()], false, &mut err).expect("load loads it");
        assert_eq!(warnings(err), Vec::<String>::new());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn loading_stops_at_a_file_that_does_not_read() {
        // A syntax error, and a document that is not an item.
        for (name, text) in [("syntax", UNREADABLE), ("not-an-item", "- a list\n")] {
            let path = temp_file(&format!("load-{}", name), text);
            let expected = AddError::Contract {
                path: path.clone(),
                problem: contract::read(text).problems[0].clone(),
            }
            .to_string();
            let e = load(&vec![path.clone()], false, &mut vec![])
                .err()
                .expect("load stops");
            assert_eq!(e.to_string(), expected);
            std::fs::remove_file(&path).unwrap();
        }
    }

    #[test]
    fn loading_reads_the_files_in_sorted_order() {
        // Every file fails, so the error names the one read first.
        let dir = std::env::temp_dir().join(format!("pt-load-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["d", "b", "g", "a", "f", "c", "h", "e"] {
            std::fs::write(dir.join(format!("{}.yaml", name)), UNREADABLE).unwrap();
        }
        let first = dir.join("a.yaml");
        // Several times over: an unsorted walk starts at `a` one time in eight.
        for _ in 0..16 {
            let e = load(&vec![dir.to_str().unwrap().to_string()], false, &mut vec![])
                .err()
                .expect("load stops");
            assert!(
                e.to_string()
                    .starts_with(&format!("{}:", first.to_str().unwrap())),
                "{}",
                e
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// Stop unless `behavior` names one concrete behavior. A command-line
/// argument is a question about one behavior; variables, open or not, belong
/// in contracts.
pub fn require_concrete(behavior: &str) {
    if behavior.contains("{{") {
        eprintln!(
            "error: `{}` holds a variable; name one concrete behavior",
            behavior
        );
        std::process::exit(2);
    }
}
