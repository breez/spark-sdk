use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::{FutureExt, future::BoxFuture};

use testcontainers::core::logs::{LogFrame, consumer::LogConsumer};

/// A consumer that logs the output of container with the [`log`] crate.
///
/// By default, both standard out and standard error will both be emitted at INFO level.
#[derive(Debug)]
pub struct TracingConsumer {
    prefix: String,
    recent: Option<RecentLines>,
}

impl TracingConsumer {
    /// Creates a new instance of the logging consumer.
    pub fn new(prefix: impl Into<String>) -> Self {
        Self {
            prefix: prefix.into(),
            recent: None,
        }
    }

    /// Also keeps the standard out lines in `recent`.
    #[must_use]
    pub fn keeping(self, recent: RecentLines) -> Self {
        Self {
            recent: Some(recent),
            ..self
        }
    }

    fn format_message<'a>(&self, message: &'a str) -> Cow<'a, str> {
        // Remove trailing newlines
        let message = message.trim_end_matches(['\n', '\r']);

        Cow::Owned(format!("[{}] {}", self.prefix, message))
    }
}

impl Default for TracingConsumer {
    fn default() -> Self {
        Self::new("")
    }
}

impl LogConsumer for TracingConsumer {
    fn accept<'a>(&'a self, record: &'a LogFrame) -> BoxFuture<'a, ()> {
        async move {
            match record {
                LogFrame::StdOut(bytes) => {
                    let text = String::from_utf8_lossy(bytes);
                    let message = self.format_message(&text);
                    // Only log stdout if SPARK_ITEST_VERBOSE is set, but keep the
                    // lines either way: a test can wait on one.
                    if let Some(recent) = &self.recent {
                        recent.push(message.clone().into_owned());
                    }
                    if std::env::var("SPARK_ITEST_VERBOSE").is_ok() {
                        tracing::info!("{message}");
                    }
                }
                LogFrame::StdErr(bytes) => {
                    // Always log stderr (errors/warnings)
                    tracing::warn!("{}", self.format_message(&String::from_utf8_lossy(bytes)));
                }
            }
        }
        .boxed()
    }
}

/// The latest lines a container wrote, for a test to wait on or a failing one to
/// print.
#[derive(Clone, Debug, Default)]
pub struct RecentLines(Arc<Mutex<Kept>>);

#[derive(Debug, Default)]
struct Kept {
    lines: VecDeque<String>,
    /// How many lines were pushed, the dropped ones included.
    pushed: usize,
}

impl RecentLines {
    const LIMIT: usize = 2_000;

    fn push(&self, line: String) {
        let mut kept = self.lock();
        if kept.lines.len() == Self::LIMIT {
            kept.lines.pop_front();
        }
        kept.lines.push_back(line);
        kept.pushed += 1;
    }

    /// How many lines were pushed so far.
    pub fn pushed(&self) -> usize {
        self.lock().pushed
    }

    /// How many of the lines pushed after the first `pushed` contain `pattern`,
    /// of those still kept.
    pub fn matches_since(&self, pushed: usize, pattern: &str) -> usize {
        let kept = self.lock();
        let newer = kept.pushed.saturating_sub(pushed).min(kept.lines.len());
        kept.lines
            .iter()
            .rev()
            .take(newer)
            .filter(|line| line.contains(pattern))
            .count()
    }

    pub fn take(&self) -> Vec<String> {
        self.lock().lines.drain(..).collect()
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_lines_keep_the_latest() {
        let recent = RecentLines::default();
        for n in 0..=RecentLines::LIMIT {
            recent.push(n.to_string());
        }
        let lines = recent.take();
        assert_eq!(lines.len(), RecentLines::LIMIT);
        assert_eq!(lines.first().map(String::as_str), Some("1"));
        assert!(recent.take().is_empty());
    }

    #[test]
    fn matches_since_counts_only_later_lines() {
        let recent = RecentLines::default();
        recent.push("check".to_string());
        let start = recent.pushed();
        assert_eq!(recent.matches_since(start, "check"), 0);
        recent.push("check".to_string());
        recent.push("other".to_string());
        assert_eq!(recent.matches_since(start, "check"), 1);
    }
}
