//! Runs `cargo test` and reads libtest's report, so that a run ends with one line
//! that says what ran, and so that tests needing Docker can be told apart from tests
//! that failed.

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use regex_lite::Regex;

/// The Docker host a `--no-docker` run points the tests at. Nothing listens there, so
/// a test that starts a container fails at once, with this path in its message.
const NO_DOCKER_HOST: &str = "unix:///xtask-no-docker/docker.sock";
const NO_DOCKER_MARKER: &str = "xtask-no-docker";

/// What one or more test runs reported.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub passed: usize,
    pub failed: usize,
    pub ignored: usize,
    pub filtered_out: usize,
    /// Failed only because they could not reach Docker. Counted under `--no-docker`.
    pub need_docker: usize,
    /// Binaries that printed `running N tests` and never their result: a crash.
    pub unfinished: usize,
}

impl Tally {
    pub fn add(&mut self, other: Tally) {
        self.passed += other.passed;
        self.failed += other.failed;
        self.ignored += other.ignored;
        self.filtered_out += other.filtered_out;
        self.need_docker += other.need_docker;
        self.unfinished += other.unfinished;
    }

    /// One line on what ran. Every `cargo xtask test` ends with it.
    pub fn summary(&self, no_docker: bool) -> String {
        let mut line = format!(
            "test summary: {} passed, {} failed, {} ignored",
            self.passed, self.failed, self.ignored
        );
        if no_docker {
            line.push_str(&format!(
                ", {} left out because they need Docker",
                self.need_docker
            ));
        }
        if self.filtered_out > 0 {
            line.push_str(&format!(", {} filtered out", self.filtered_out));
        }
        line
    }

    /// The run's verdict: an error unless every test that ran passed and at least
    /// one did.
    pub fn verdict(&self, no_docker: bool) -> Result<()> {
        if self.unfinished > 0 {
            bail!(
                "{} test binary(ies) stopped before reporting a result: see the output above",
                self.unfinished
            );
        }
        if self.failed > 0 {
            if no_docker {
                bail!(
                    "{} test(s) failed for a reason other than Docker: see the failures above",
                    self.failed
                );
            }
            bail!("{} test(s) failed", self.failed);
        }
        if self.passed + self.ignored + self.need_docker == 0 {
            bail!(
                "no test ran. The name filter matched none, or the tests sit in a module \
                 behind a cargo feature this build leaves off: core's own dev-dependency \
                 on itself lists the features its tests build with."
            );
        }
        Ok(())
    }
}

/// Runs `cargo`, a `cargo test` command, and reads its report. Under `no_docker`, a
/// test that fails reaching Docker is counted as needing it, not as failed, and only
/// the other failures are printed.
pub fn run(mut cargo: Command, no_docker: bool) -> Result<Tally> {
    if no_docker {
        cargo.env("DOCKER_HOST", NO_DOCKER_HOST);
    }
    cargo.stdout(Stdio::piped());
    let mut child = cargo.spawn().context("failed to run cargo test")?;
    let stdout = child.stdout.take().context("no stdout from cargo test")?;
    let mut report = String::new();
    let mut reader = BufReader::new(stdout);
    let mut bytes = Vec::new();
    // Read bytes, not lines: a test may print output that is not UTF-8.
    while reader.read_until(b'\n', &mut bytes)? > 0 {
        let line = String::from_utf8_lossy(&bytes);
        if !no_docker {
            print!("{line}");
        }
        report.push_str(&line);
        bytes.clear();
    }
    let status = child.wait()?;
    let tally = read_report(&report, no_docker);
    if no_docker {
        for failure in failures(&report)
            .into_iter()
            .filter(|f| !f.contains(NO_DOCKER_MARKER))
        {
            println!("{failure}");
        }
    }
    // cargo also fails when a test binary does not build or run, which leaves no
    // failed test in the report.
    if !status.success() && tally.failed == 0 && tally.need_docker == 0 && tally.unfinished == 0 {
        bail!("cargo test failed before running every test: see the output above");
    }
    Ok(tally)
}

fn read_report(report: &str, no_docker: bool) -> Tally {
    let result = Regex::new(
        r"(?m)^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored; \d+ measured; (\d+) filtered out",
    )
    .unwrap();
    let running = Regex::new(r"(?m)^running \d+ tests?$").unwrap();
    let mut tally = Tally::default();
    let mut results = 0;
    for c in result.captures_iter(report) {
        results += 1;
        tally.passed += c[1].parse::<usize>().unwrap_or(0);
        tally.failed += c[2].parse::<usize>().unwrap_or(0);
        tally.ignored += c[3].parse::<usize>().unwrap_or(0);
        tally.filtered_out += c[4].parse::<usize>().unwrap_or(0);
    }
    tally.unfinished = running.find_iter(report).count().saturating_sub(results);
    if no_docker {
        tally.need_docker = failures(report)
            .iter()
            .filter(|f| f.contains(NO_DOCKER_MARKER))
            .count();
        tally.failed = tally.failed.saturating_sub(tally.need_docker);
    }
    tally
}

/// The `---- <test> stdout ----` section libtest prints for each failed test.
fn failures(report: &str) -> Vec<String> {
    let mut sections = Vec::new();
    let mut current: Option<String> = None;
    for line in report.lines() {
        let starts = line.starts_with("---- ") && line.ends_with(" stdout ----");
        let ends = line == "failures:" || line.starts_with("test result:");
        if starts || ends {
            sections.extend(current.take());
        }
        if starts {
            current = Some(String::new());
        }
        if let Some(section) = current.as_mut() {
            section.push_str(line);
            section.push('\n');
        }
    }
    sections.extend(current);
    sections
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPORT: &str = "\
running 3 tests
test a ... ok
test db::b ... FAILED
test c ... FAILED

failures:

---- db::b stdout ----
thread 'db::b' panicked at src/db.rs:9:5:
Failed to start PostgreSQL container: Client(Init(SocketNotFoundError(\"/xtask-no-docker/docker.sock\")))

---- c stdout ----
thread 'c' panicked at src/lib.rs:3:5:
assertion failed: 1 == 2


failures:
    c
    db::b

test result: FAILED. 1 passed; 2 failed; 1 ignored; 0 measured; 4 filtered out; finished in 0.01s

running 1 test
test d ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
";

    #[test]
    fn a_report_adds_up_across_binaries() {
        let tally = read_report(REPORT, false);
        assert_eq!(
            tally,
            Tally {
                passed: 2,
                failed: 2,
                ignored: 1,
                filtered_out: 4,
                need_docker: 0,
                unfinished: 0,
            }
        );
        assert_eq!(
            tally.summary(false),
            "test summary: 2 passed, 2 failed, 1 ignored, 4 filtered out"
        );
    }

    #[test]
    fn without_docker_a_container_failure_is_left_out_not_failed() {
        let tally = read_report(REPORT, true);
        assert_eq!((tally.failed, tally.need_docker), (1, 1));
        assert!(
            tally
                .summary(true)
                .contains("1 left out because they need Docker")
        );
        let real: Vec<String> = failures(REPORT)
            .into_iter()
            .filter(|f| !f.contains(NO_DOCKER_MARKER))
            .collect();
        assert_eq!(real.len(), 1);
        assert!(real[0].starts_with("---- c stdout ----"));
    }

    #[test]
    fn a_binary_without_a_result_is_unfinished() {
        let tally = read_report("running 2 tests\ntest a ... ok\n", false);
        assert_eq!(tally.unfinished, 1);
        assert!(tally.verdict(false).is_err());
    }

    #[test]
    fn a_run_where_no_test_ran_fails() {
        let report = "running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; \
                      0 measured; 1273 filtered out; finished in 0.00s\n";
        let tally = read_report(report, false);
        let error = tally.verdict(false).unwrap_err().to_string();
        assert!(error.starts_with("no test ran."));
    }
}
