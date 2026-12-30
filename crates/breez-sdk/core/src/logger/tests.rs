use std::sync::{Arc, Mutex};

use tracing::{debug, error, info, trace, warn};
use tracing_subscriber::{EnvFilter, Registry, layer::Filter};

use super::{
    Context, DEFAULT_FILTER, Event, GlobalSdkLogger, Layer, SubscriberExt, app_log_filter,
    file_log_filter, instance_span, parse_log_filter, reload, sdk_log_filter,
};
use crate::{LogEntry, Logger};

/// External logger that records the level of every entry it receives.
struct CapturingLogger {
    levels: Arc<Mutex<Vec<String>>>,
}

impl Logger for CapturingLogger {
    fn log(&self, l: LogEntry) {
        self.levels.lock().unwrap().push(l.level);
    }
}

/// Runs `emit` with a [`GlobalSdkLogger`] filtered by `filter` installed as
/// the thread-local default, returning the levels that reached the external
/// logger. `emit` must use a literal `target:` (the macros bake it into a
/// `static` callsite) matching a directive in `filter`.
fn forwarded_levels(filter: &str, emit: impl FnOnce()) -> Vec<String> {
    let levels = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(
        GlobalSdkLogger {
            log_listener: Box::new(CapturingLogger {
                levels: levels.clone(),
            }),
        }
        .with_filter(parse_log_filter(filter)),
    );

    tracing::subscriber::with_default(subscriber, emit);

    levels.lock().unwrap().clone()
}

#[test]
fn external_logger_respects_filter_level() {
    // A `debug` filter forwards debug (and above) but not trace: this is
    // the behaviour that regressed when the layer hard-capped at INFO.
    let levels = forwarded_levels("brz_logtest_debug=debug", || {
        info!(target: "brz_logtest_debug", "info");
        debug!(target: "brz_logtest_debug", "debug");
        trace!(target: "brz_logtest_debug", "trace");
    });
    assert!(levels.contains(&"INFO".to_string()), "got {levels:?}");
    assert!(levels.contains(&"DEBUG".to_string()), "got {levels:?}");
    assert!(!levels.contains(&"TRACE".to_string()), "got {levels:?}");

    // A `trace` filter forwards trace too.
    let levels = forwarded_levels("brz_logtest_trace=trace", || {
        debug!(target: "brz_logtest_trace", "debug");
        trace!(target: "brz_logtest_trace", "trace");
    });
    assert!(levels.contains(&"DEBUG".to_string()), "got {levels:?}");
    assert!(levels.contains(&"TRACE".to_string()), "got {levels:?}");
}

/// Records the target and level of every event that passes the filter.
struct EventRecorder(Arc<Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> Layer<S> for EventRecorder {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        self.0
            .lock()
            .unwrap()
            .push(format!("{}:{}", meta.target(), meta.level()));
    }
}

/// Emits an event at every level for a fixed set of targets and returns
/// the ones `filter` lets through.
fn enabled_events(filter: impl Filter<Registry> + Send + Sync + 'static) -> Vec<String> {
    let events = Arc::new(Mutex::new(Vec::new()));
    let subscriber =
        tracing_subscriber::registry().with(EventRecorder(events.clone()).with_filter(filter));
    tracing::subscriber::with_default(subscriber, || {
        macro_rules! at_all_levels {
            ($($target:literal),*) => {$(
                trace!(target: $target, "");
                debug!(target: $target, "");
                info!(target: $target, "");
                warn!(target: $target, "");
                error!(target: $target, "");
            )*};
        }
        at_all_levels!(
            "breez_sdk_spark",
            "breez_sdk_spark::sdk",
            "spark",
            "spark::tree",
            "sparkle",
            "h2::codec",
            "Connection",
            "other"
        );
    });
    events.lock().unwrap().clone()
}

#[test]
fn log_filter_matches_env_filter() {
    let filters = [
        DEFAULT_FILTER,
        "",
        "info",
        "debug",
        "TRACE",
        "5",
        "off",
        "warn,spark=trace",
        "spark",
        "spark=",
        "spark::=debug",
        "spark=debug,spark=warn",
        "debug,info",
        "info,debug",
        "info,,debug",
        "spark=debug,",
        "debug,spark=off",
        "error,breez_sdk_spark::sdk=trace,breez_sdk_spark=info",
        "garbage!!,debug",
        "=debug",
        "spark=verbose",
        "info;spark=debug",
        "Spark=debug",
    ];
    for filter in filters {
        assert_eq!(
            enabled_events(parse_log_filter(filter)),
            enabled_events(EnvFilter::new(filter)),
            "filter `{filter}`"
        );
    }
}

#[test]
fn log_filter_ignores_span_and_field_directives() {
    assert_eq!(
        enabled_events(parse_log_filter("warn,spark[sync]=debug,[{id=1}]=trace")),
        enabled_events(parse_log_filter("warn"))
    );
}

#[test]
fn log_filter_tolerates_whitespace() {
    assert_eq!(
        enabled_events(parse_log_filter("info, spark = debug ")),
        enabled_events(parse_log_filter("info,spark=debug"))
    );
}

/// External logger that records the message and instance of every entry.
#[derive(Clone, Default)]
struct EntryRecorder(Arc<Mutex<Vec<LogEntry>>>);

impl Logger for EntryRecorder {
    fn log(&self, l: LogEntry) {
        self.0.lock().unwrap().push(l);
    }
}

impl EntryRecorder {
    /// A subscriber forwarding to this recorder through `sdk_log_filter(filter)`.
    fn subscriber(&self, filter: &str) -> impl tracing::Subscriber + Send + Sync {
        tracing_subscriber::registry().with(
            GlobalSdkLogger {
                log_listener: Box::new(self.clone()),
            }
            .with_filter(sdk_log_filter(Some(filter))),
        )
    }

    fn instance_of(&self, line: &str) -> Option<String> {
        let entries = self.0.lock().unwrap();
        let entry = entries
            .iter()
            .find(|entry| entry.line == line)
            .unwrap_or_else(|| panic!("`{line}` not logged, got {entries:?}"));
        entry.instance_id.clone()
    }
}

#[test]
fn external_logger_receives_closest_instance() {
    let recorder = EntryRecorder::default();
    tracing::subscriber::with_default(recorder.subscriber("brz_logtest_instance=info"), || {
        info!(target: "brz_logtest_instance", "outside");
        instance_span("alice").in_scope(|| {
            // Spans between the instance span and the event don't hide it.
            tracing::info_span!(target: "brz_logtest_instance", "inner").in_scope(|| {
                info!(target: "brz_logtest_instance", "in alice");
            });
            instance_span("bob").in_scope(|| {
                info!(target: "brz_logtest_instance", "in bob");
            });
        });
    });
    assert_eq!(recorder.instance_of("outside"), None);
    assert_eq!(recorder.instance_of("in alice").as_deref(), Some("alice"));
    assert_eq!(recorder.instance_of("in bob").as_deref(), Some("bob"));
}

#[test]
fn logger_set_later_receives_the_instance_of_an_earlier_span() {
    let recorder = EntryRecorder::default();
    let (filter, handle) = reload::Layer::new(app_log_filter(false, None));
    let subscriber = tracing_subscriber::registry().with(
        GlobalSdkLogger {
            log_listener: Box::new(recorder.clone()),
        }
        .with_filter(filter),
    );
    tracing::subscriber::with_default(subscriber, || {
        // Made while no logger is set, as when the SDK connects before
        // `init_logging` gives it one.
        let span = instance_span("alice");
        handle
            .reload(app_log_filter(true, Some("brz_logtest_later=info")))
            .unwrap();
        span.in_scope(|| info!(target: "brz_logtest_later", "later"));
    });
    assert_eq!(recorder.instance_of("later").as_deref(), Some("alice"));
}

#[test]
fn instance_survives_filters_that_exclude_its_span() {
    let recorder = EntryRecorder::default();
    // `off` disables every target the filter doesn't name, the instance
    // span's included.
    let filter = "off,brz_logtest_filtered=warn";
    tracing::subscriber::with_default(recorder.subscriber(filter), || {
        instance_span("alice").in_scope(|| {
            warn!(target: "brz_logtest_filtered", "warned");
        });
    });
    assert_eq!(recorder.instance_of("warned").as_deref(), Some("alice"));
}

/// Collects what a formatting layer writes.
#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Buffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Buffer {
    /// A subscriber formatting what passes `filter` into this buffer, spans
    /// included, the way the log file does.
    fn subscriber(
        &self,
        filter: tracing_subscriber::filter::Targets,
    ) -> impl tracing::Subscriber + Send + Sync {
        let writer = self.clone();
        tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .with_filter(filter),
        )
    }

    fn contents(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

#[test]
fn log_file_leaves_out_instance_spans() {
    let buffer = Buffer::default();
    tracing::subscriber::with_default(buffer.subscriber(file_log_filter(None)), || {
        instance_span("alice").in_scope(|| {
            tracing::info_span!(target: "brz_logtest_file", "inner").in_scope(|| {
                info!(target: "brz_logtest_file", "logged");
            });
        });
    });

    let output = buffer.contents();
    assert!(
        output.contains("inner: brz_logtest_file: logged"),
        "got {output}"
    );
    assert!(!output.contains("alice"), "got {output}");
}

struct Instance {
    instance_id: String,
}

#[macros::instance_span]
impl Instance {
    pub async fn log_here_and_in_task(&self) {
        info!(target: "brz_logtest_macro", "in method");
        platform_utils::spawn(async { info!(target: "brz_logtest_macro", "in task") })
            .await
            .unwrap();
    }

    #[tracing::instrument(
        target = "brz_logtest_record",
        skip_all,
        fields(payment_id = tracing::field::Empty),
    )]
    pub fn record_in_own_span(&self) {
        tracing::Span::current().record("payment_id", "abc");
        info!(target: "brz_logtest_record", "recorded");
    }
}

#[test]
fn instance_span_macro_leaves_method_span_current() {
    let buffer = Buffer::default();
    let subscriber = buffer.subscriber(sdk_log_filter(Some("brz_logtest_record=info")));
    tracing::subscriber::with_default(subscriber, || {
        Instance {
            instance_id: "alice".to_string(),
        }
        .record_in_own_span();
    });
    let output = buffer.contents();
    assert!(
        output.contains("record_in_own_span{payment_id=\"abc\"}"),
        "got {output}"
    );
}

#[macros::async_test_all]
async fn instance_span_macro_attributes_method_and_spawned_tasks() {
    let recorder = EntryRecorder::default();
    let _guard = tracing::subscriber::set_default(recorder.subscriber("brz_logtest_macro=info"));
    Instance {
        instance_id: "alice".to_string(),
    }
    .log_here_and_in_task()
    .await;
    assert_eq!(recorder.instance_of("in method").as_deref(), Some("alice"));
    assert_eq!(recorder.instance_of("in task").as_deref(), Some("alice"));
}
