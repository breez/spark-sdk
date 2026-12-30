use super::listed_suites;

#[test]
fn no_suite_is_listed_twice() {
    let listed = listed_suites().unwrap();
    let mut names: Vec<&str> = listed.iter().map(|suite| suite.name.as_str()).collect();
    names.sort_unstable();
    let mut distinct = names.clone();
    distinct.dedup();
    assert_eq!(distinct, names, "a suite is listed twice");
}

/// A spark-itest suite runs only when it is listed, so a new one that is not
/// would never run. The snapshot capture is run on its own.
#[test]
fn every_spark_itest_suite_is_listed() {
    let listed = listed_suites().unwrap();
    let listed: Vec<&str> = listed.iter().map(|suite| suite.name.as_str()).collect();
    let tests = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../spark-itest/tests");
    for entry in std::fs::read_dir(tests).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|extension| extension != "rs") {
            continue;
        }
        let name = path.file_stem().unwrap().to_str().unwrap();
        assert!(
            name == super::SNAPSHOT_SUITE || listed.contains(&name),
            "{name} is in no suite list, so it never runs"
        );
    }
}
