// docs/models/README.md maps every failing model config to the test that
// replays its counterexample. Keep that table true: each named test exists,
// and each failing config in expected.txt has exactly one row.
use std::{fs, path::Path};

fn read(name: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(name)).unwrap()
}

#[test]
fn models_name_real_tests() {
    let readme = read("docs/models/README.md");
    let section = readme
        .split("## The counterexamples and the tests that replay them")
        .nth(1)
        .expect("README has the counterexample section");
    let section = section.split("\n## ").next().unwrap();
    let mut rows = Vec::new();
    for line in section.lines() {
        let cells: Vec<&str> = line.split('|').map(str::trim).collect();
        // | Config | Shortest counterexample | Test |
        if cells.len() != 5 || cells[1] == "Config" || cells[1].starts_with("---") {
            continue;
        }
        let test = cells[3].trim_matches('`');
        let (file, name) = test
            .split_once("::")
            .unwrap_or_else(|| panic!("test cell {test:?} is not file::name"));
        let source = read(&format!("tests/{file}.rs"));
        assert!(
            source.contains(&format!("fn {name}(")),
            "docs/models/README.md names {test}, but tests/{file}.rs has no fn {name}"
        );
        rows.push(cells[1].to_owned());
    }
    assert!(!rows.is_empty(), "no rows in the counterexample table");
    let failing: Vec<String> = read("docs/models/expected.txt")
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let mut words = l.split_whitespace();
            let config = words.next()?;
            let outcome = words.next()?;
            (outcome != "pass").then(|| config.trim_end_matches(".cfg").to_owned())
        })
        .collect();
    for config in &failing {
        let count = rows.iter().filter(|r| *r == config).count();
        assert_eq!(
            count, 1,
            "{config} appears {count} times in the README's counterexample table"
        );
    }
    for row in &rows {
        assert!(
            failing.contains(row),
            "README row {row} is not a failing config in expected.txt"
        );
    }
}
