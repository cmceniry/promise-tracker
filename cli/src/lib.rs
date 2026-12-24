use promise_tracker::components::Item;
use promise_tracker::contract::{self, ProblemKind, Reading};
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
            // A directory is walked the way the API server scans one: only
            // contract files are taken, and dot-files are left alone. A file
            // named on the command line is taken as given.
            let entry_path = entry.path();
            if entry_path.is_file() && !is_contract_file(&entry_path) {
                continue;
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

/// True for a `.yaml` or `.yml` file whose name does not start with a dot.
fn is_contract_file(path: &std::path::Path) -> bool {
    let hidden = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with('.'));
    let yaml = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e == "yaml" || e == "yml");
    yaml && !hidden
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

/// Add one file's items to `tracker`, saying on stderr what `check_items`
/// found in them.
pub fn process_file(path: &str, tracker: &mut Tracker) -> Result<(), AddError> {
    add_file(path, tracker, &mut std::io::stderr())
}

/// [`process_file`] with the warnings written to `err`.
fn add_file(path: &str, tracker: &mut Tracker, err: &mut impl Write) -> Result<(), AddError> {
    for item in read_items(path, err)? {
        tracker.add_item(item);
    }
    Ok(())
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

    fn report(contents: &str) -> String {
        let reading = contract::read(contents);
        let problem = reading.reported()[0];
        assert_ne!(
            problem.kind,
            ProblemKind::Semantic,
            "expected a parse failure"
        );
        AddError::Contract {
            path: "contracts.yaml".to_string(),
            problem: problem.clone(),
        }
        .to_string()
    }

    #[test]
    fn a_directory_walk_takes_only_contract_files() {
        let dir = std::env::temp_dir().join(format!("pt-manifest-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        for name in ["a.yaml", "b.yml", "README.md", ".hidden.yaml", "sub/c.yaml"] {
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
        let out = report("kind: Agent\nname: a\nprovides:\n  - name: http\n    bogus: 1\n");
        assert_eq!(
            out.lines().next().unwrap(),
            "contracts.yaml:5:5: provides[0]: unknown field `bogus`, \
             expected one of `name`, `comment`, `forSome`, `conditions`"
        );
    }

    #[test]
    fn points_at_the_offending_column() {
        let out = report("kind: Agent\nname: a\nprovides:\n  - name: http\n    bogus: 1\n");
        assert_eq!(
            out.lines().skip(1).collect::<Vec<&str>>(),
            vec!["  |", "5 |     bogus: 1", "  |     ^"]
        );
    }

    #[test]
    fn keeps_a_single_copy_of_the_location() {
        let out = report("kind: Agent\nname:\n  - a\n");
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

    #[test]
    fn an_empty_file_has_no_items_and_no_error() {
        let path = temp_file("empty", "");
        let reading = check_file(&path).expect("an empty file reads");
        assert!(reading.items.is_empty());
        assert!(reading.problems.is_empty());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_bad_document_is_the_first_reading_problem() {
        let path = temp_file(
            "bad",
            "kind: Agent\nname: a\n---\nkind: Component\nname: b\n---\nname: [x\n",
        );
        let e = check_file(&path).expect_err("expected a reading problem");
        match &e {
            AddError::Contract { problem, .. } => {
                assert_eq!(problem.kind, ProblemKind::NotAnItem);
                assert_eq!(problem.document, 2);
            }
            AddError::Io { .. } => panic!("expected a contract problem: {}", e),
        }
        assert!(e.to_string().starts_with(&format!("{}:4:", path)), "{}", e);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_check_items_problem_comes_with_the_items() {
        let path = temp_file(
            "semantic",
            "kind: Agent\nname: a\nprovides:\n  - name: \"{{?svc}} is up\"\n",
        );
        let reading = check_file(&path).expect("a semantic problem is not an error");
        assert_eq!(reading.items.len(), 1);
        assert_eq!(reading.problems.len(), 1);
        assert_eq!(reading.problems[0].kind, ProblemKind::Semantic);
        assert!(
            reading.problems[0]
                .detail
                .starts_with("Agent/a provides[0]: `{{?svc}} is up`: "),
            "{}",
            reading.problems[0].detail
        );
        std::fs::remove_file(&path).unwrap();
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
        let expected = [
            format!(
                "warning: {}: Agent/a provides[0]: `{{{{?svc}}}} is up`: ",
                path
            ),
            format!(
                "warning: {}: Agent/a provides[1]: `{{{{?db}}}} is up`: ",
                path
            ),
        ];
        let check = |err: Vec<u8>| {
            let lines = warnings(err);
            assert_eq!(lines.len(), expected.len(), "{:?}", lines);
            for (line, start) in lines.iter().zip(&expected) {
                assert!(line.starts_with(start.as_str()), "{}", line);
            }
        };

        let mut tracker = Tracker::new();
        let mut err = vec![];
        add_file(&path, &mut tracker, &mut err).expect("process_file loads it");
        assert_eq!(tracker.get_agent_names(), vec!["a"]);
        check(err);

        let mut err = vec![];
        let tracker = load(&vec![path.clone()], false, &mut err).expect("load loads it");
        assert_eq!(tracker.get_agent_names(), vec!["a"]);
        check(err);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn loading_a_file_with_no_problem_warns_nothing() {
        let path = temp_file("load-clean", "kind: Agent\nname: a\n");
        let mut tracker = Tracker::new();
        let mut err = vec![];
        add_file(&path, &mut tracker, &mut err).expect("process_file loads it");
        load(&vec![path.clone()], false, &mut err).expect("load loads it");
        assert_eq!(warnings(err), Vec::<String>::new());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn loading_stops_at_a_file_that_does_not_read() {
        let path = temp_file("load-unreadable", UNREADABLE);
        let mut tracker = Tracker::new();
        let e = process_file(&path, &mut tracker).expect_err("process_file stops");
        assert!(e.to_string().starts_with(&format!("{}:", path)), "{}", e);
        let e = load(&vec![path.clone()], false, &mut vec![])
            .err()
            .expect("load stops");
        assert!(e.to_string().starts_with(&format!("{}:", path)), "{}", e);
        std::fs::remove_file(&path).unwrap();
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
