//! `init_logging` in a process that already has a `log` logger. Both are
//! process-wide, so this test runs in a binary of its own.
#![allow(
    clippy::expect_used,
    clippy::get_unwrap,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::string_slice,
    clippy::todo,
    clippy::unimplemented,
    clippy::unreachable,
    clippy::unwrap_used,
    reason = "a panic in a test is a failed assertion"
)]
#![cfg(not(all(target_family = "wasm", target_os = "unknown")))]

use std::sync::{Arc, Mutex};

use breez_sdk_spark::{LogEntry, Logger, init_logging};

struct AppLogLogger;

impl log::Log for AppLogLogger {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, _: &log::Record<'_>) {}

    fn flush(&self) {}
}

#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<String>>>);

impl Logger for Recorder {
    fn log(&self, l: LogEntry) {
        self.0.lock().unwrap().push(l.line);
    }
}

#[test]
fn logging_works_when_the_app_already_has_a_log_logger() {
    log::set_logger(&AppLogLogger).unwrap();
    log::set_max_level(log::LevelFilter::Debug);
    let (first, second) = (Recorder::default(), Recorder::default());

    init_logging(
        None,
        Some(Box::new(first.clone())),
        Some("brz_log_logger=info".into()),
    )
    .unwrap();
    tracing::info!(target: "brz_log_logger", "first");

    init_logging(
        None,
        Some(Box::new(second.clone())),
        Some("brz_log_logger=info".into()),
    )
    .unwrap();
    tracing::info!(target: "brz_log_logger", "second");
    // The app's `log` logger keeps its level across calls.
    assert_eq!(log::max_level(), log::LevelFilter::Debug);

    assert_eq!(*first.0.lock().unwrap(), ["first"]);
    assert_eq!(*second.0.lock().unwrap(), ["second"]);
}
