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
    todo.warn_passed_by(&mut std::io::stderr());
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
/// came before it. The number of problems is the answer. A note
/// (`SetProblem::is_note`) is written as `note: SENTENCE` and not counted.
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
        for problem in reading.reported() {
            problems += 1;
            writeln!(err, "{}: {}", file, problem.detail)
                .unwrap_or_else(|e| panic!("failed printing to stderr: {}", e));
        }
        tracker.add_items(reading.items);
    }

    // These need every file in play, so they wait until all of them are in: a
    // base may perfectly well live in a different document than its instance.
    for problem in tracker.problems() {
        let note = if problem.is_note() {
            "note: "
        } else {
            problems += 1;
            ""
        };
        writeln!(err, "{}{}", note, problem)
            .unwrap_or_else(|e| panic!("failed printing to stderr: {}", e));
    }

    Ok(problems)
}

#[cfg(test)]
mod tests {
    use super::*;
    use promise_tracker::contract::{self, SetProblem, UnknownMember};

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

    /// The line for [`LOOP`], as the core words it.
    fn loop_line() -> String {
        SetProblem::DependencyLoop(vec!["b1".to_string(), "b2".to_string()]).to_string()
    }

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
        let text = "kind: Agent\nname: a\nprovides:\n  - name: \"{{?svc}} is up\"\n";
        let detail = contract::read(text).problems[0].detail.clone();
        let (dir, paths) = files("semantic", &[("a.yaml", text)]);
        let (found, out, err) = run(&paths);
        assert_eq!(found, Ok(1));
        assert_eq!(out, "Found: Agent/a\n");
        assert_eq!(err, format!("{}: {}\n", paths[0], detail));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_dependency_loop_is_one_problem() {
        let (dir, paths) = files("loop", &[("a.yaml", LOOP)]);
        let (found, out, err) = run(&paths);
        assert_eq!(found, Ok(1));
        assert_eq!(out, "Found: Agent/p\n");
        assert_eq!(err, format!("{}\n", loop_line()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_member_that_names_nothing_is_one_problem() {
        let collective = "kind: SuperAgent\nname: s\nagents: [a, gone]\n";
        let (dir, paths) = files(
            "member",
            &[("a.yaml", collective), ("b.yaml", "kind: Agent\nname: a\n")],
        );
        let unknown = SetProblem::UnknownMember(UnknownMember {
            collective: "s".to_string(),
            member: "gone".to_string(),
            is_instance: false,
        });
        let (found, out, err) = run(&paths);
        assert_eq!(found, Ok(1));
        assert_eq!(out, "Found: SuperAgent/s\nFound: Agent/a\n");
        assert_eq!(err, format!("{}\n", unknown));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_folded_members_want_is_reported_under_the_member() {
        let (dir, paths) = files(
            "want",
            &[
                ("s.yaml", "kind: SuperAgent\nname: s\nagents: [a]\n"),
                (
                    "a.yaml",
                    "kind: Agent\nname: a\nwants:\n  - name: \"{{v}} up\"\n",
                ),
            ],
        );
        let (found, _, err) = run(&paths);
        assert_eq!(found, Ok(1));
        assert!(err.starts_with("a wants `{{v}} up`"), "{}", err);
        assert_eq!(err.lines().count(), 1, "{}", err);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `x on` leads on to ever longer names, and someone keeps it outright.
    const KEPT_NOT_IN_FULL: &str = "kind: Agent
name: g
provides:
  - name: \"{{n}} on\"
    conditions: [\"{{n}}x on\", \"{{n}}y on\"]
---
kind: Agent
name: z
provides:
  - name: x on
";

    #[test]
    fn a_note_is_written_and_is_not_a_problem() {
        let note = format!("note: {}\n", SetProblem::KeptNotInFull("x on".to_string()));
        let (dir, paths) = files("note", &[("a.yaml", KEPT_NOT_IN_FULL)]);
        let (found, out, err) = run(&paths);
        assert_eq!(found, Ok(0));
        assert_eq!(out, "Found: Agent/g\nFound: Agent/z\n");
        assert_eq!(err, note);
        std::fs::remove_dir_all(&dir).unwrap();

        // Beside a problem, only the problem counts.
        let (dir, paths) = files(
            "note-and-loop",
            &[("a.yaml", KEPT_NOT_IN_FULL), ("b.yaml", LOOP)],
        );
        let (found, _, err) = run(&paths);
        assert_eq!(found, Ok(1));
        assert_eq!(err, format!("{}\n{}", loop_line(), note));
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
        assert!(lines[0].starts_with(&format!("{}: ", paths[1])), "{}", err);
        assert_eq!(lines[1], loop_line());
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
        assert_eq!(err, format!("{}\n", loop_line()));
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
