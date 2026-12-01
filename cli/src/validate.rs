use clap::Parser;
use promise_tracker::Tracker;
use std::io::Write;
use std::process;

#[derive(Parser)]
pub struct Parameters {
    /// File(s) to validate
    #[clap(short, long = "file")]
    files: Vec<String>,
}

pub fn command(parameters: &Parameters) {
    let todo = match cli::ManifestList::new(&parameters.files) {
        Ok(todo) => todo,
        Err(e) => cli::abort(e),
    };
    let found = validate(
        &todo.sorted(),
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    );
    match found {
        Ok(0) => {}
        Ok(_) => process::exit(1),
        Err(e) => cli::abort(e),
    }
}

/// Read `paths` in the order given and say what is in them: a `Found:` line
/// per item on `out`, and a line per problem on `err`, each written as it is
/// found. Stops at the first file that does not read, having written what
/// came before it. The number of problems is the answer.
fn validate(
    paths: &[String],
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<usize, cli::AddError> {
    let mut problems = 0;
    let mut tracker = Tracker::new();
    for file in paths {
        let reading = cli::check_file(file)?;
        for item in reading.items.iter() {
            writeln!(out, "Found: {}", item.get_name())
                .unwrap_or_else(|e| panic!("failed printing to stdout: {}", e));
        }
        // Only `check_items` problems are left: a reading problem is the error.
        for problem in reading.problems.iter() {
            problems += 1;
            writeln!(err, "{}: {}", file, problem.detail)
                .unwrap_or_else(|e| panic!("failed printing to stderr: {}", e));
        }
        tracker.add_items(reading.items);
    }

    // These need every file in play, so they wait until all of them are in: a
    // base may perfectly well live in a different document than its instance.
    for problem in tracker.problems() {
        problems += 1;
        writeln!(err, "{}", problem).unwrap_or_else(|e| panic!("failed printing to stderr: {}", e));
    }

    Ok(problems)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Contract files in a fresh dir under the temp dir, named for this
    /// process and `test`, in the order given.
    fn files(test: &str, contents: &[(&str, &str)]) -> (std::path::PathBuf, Vec<String>) {
        let dir = std::env::temp_dir().join(format!("pt-validate-{}-{}", std::process::id(), test));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = contents
            .iter()
            .map(|(name, text)| {
                let path = dir.join(name);
                std::fs::write(&path, text).unwrap();
                path.to_str().unwrap().to_string()
            })
            .collect();
        (dir, paths)
    }

    /// What `validate` answers for `paths`, and what it wrote on each stream.
    fn run(paths: &[String]) -> (Result<usize, String>, String, String) {
        let mut out = vec![];
        let mut err = vec![];
        let found = validate(paths, &mut out, &mut err).map_err(|e| e.to_string());
        (
            found,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    const LOOP: &str = "kind: Agent
name: p
provides:
  - name: b1
    conditions: [b2]
  - name: b2
    conditions: [b1]
";

    const LOOP_LINE: &str = "circular dependency: b1 -> b2 -> b1; these promises depend on themselves, so nothing can keep them";

    #[test]
    fn a_clean_file_is_found_and_has_no_problems() {
        let (dir, paths) = files(
            "clean",
            &[(
                "a.yaml",
                "kind: Agent\nname: a\nprovides:\n  - name: x\n---\nkind: Agent\nname: b\nwants:\n  - name: x\n",
            )],
        );
        let (found, out, err) = run(&paths);
        assert_eq!(found, Ok(0));
        assert_eq!(out, "Found: Agent/a\nFound: Agent/b\n");
        assert_eq!(err, "");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_check_items_problem_is_the_file_and_the_detail() {
        let (dir, paths) = files(
            "semantic",
            &[(
                "a.yaml",
                "kind: Agent\nname: a\nprovides:\n  - name: \"{{?svc}} is up\"\n",
            )],
        );
        let (found, out, err) = run(&paths);
        assert_eq!(found, Ok(1));
        assert_eq!(out, "Found: Agent/a\n");
        assert!(
            err.starts_with(&format!(
                "{}: Agent/a provides[0]: `{{{{?svc}}}} is up`: ",
                paths[0]
            )),
            "{}",
            err
        );
        assert_eq!(err.lines().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_dependency_loop_is_one_problem() {
        let (dir, paths) = files("loop", &[("a.yaml", LOOP)]);
        let (found, out, err) = run(&paths);
        assert_eq!(found, Ok(1));
        assert_eq!(out, "Found: Agent/p\n");
        assert_eq!(err, format!("{}\n", LOOP_LINE));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_set_level_lines_come_after_every_file() {
        let (dir, paths) = files(
            "order",
            &[
                ("a.yaml", LOOP),
                (
                    "b.yaml",
                    "kind: Agent\nname: q\nprovides:\n  - name: \"{{?svc}} is up\"\n",
                ),
            ],
        );
        let (found, out, err) = run(&paths);
        assert_eq!(found, Ok(2));
        assert_eq!(out, "Found: Agent/p\nFound: Agent/q\n");
        let lines: Vec<&str> = err.lines().collect();
        assert_eq!(lines.len(), 2, "{}", err);
        assert!(
            lines[0].starts_with(&format!("{}: Agent/q provides[0]: ", paths[1])),
            "{}",
            err
        );
        assert_eq!(lines[1], LOOP_LINE);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_loop_across_two_files_is_found() {
        let (dir, paths) = files(
            "across",
            &[
                (
                    "a.yaml",
                    "kind: Agent\nname: p\nprovides:\n  - name: b1\n    conditions: [b2]\n",
                ),
                (
                    "b.yaml",
                    "kind: Agent\nname: q\nprovides:\n  - name: b2\n    conditions: [b1]\n",
                ),
            ],
        );
        let (found, out, err) = run(&paths);
        assert_eq!(found, Ok(1));
        assert_eq!(out, "Found: Agent/p\nFound: Agent/q\n");
        assert_eq!(err, format!("{}\n", LOOP_LINE));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_empty_file_is_no_problem() {
        let (dir, paths) = files("empty", &[("a.yaml", ""), ("b.yaml", "# nothing\n---\n")]);
        let (found, out, err) = run(&paths);
        assert_eq!(found, Ok(0));
        assert_eq!(out, "");
        assert_eq!(err, "");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_unreadable_file_stops_after_what_came_before() {
        let (dir, paths) = files(
            "abort",
            &[
                ("a.yaml", "kind: Agent\nname: a\n"),
                ("b.yaml", "name: [x\n"),
                ("c.yaml", "kind: Agent\nname: c\n"),
            ],
        );
        let (found, out, err) = run(&paths);
        let e = found.expect_err("expected the second file to stop it");
        assert!(e.starts_with(&format!("{}:", paths[1])), "{}", e);
        assert_eq!(out, "Found: Agent/a\n");
        assert_eq!(err, "");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
