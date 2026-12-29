use std::{
    fmt::Debug,
    fs::{File, OpenOptions},
    io::{self, Write},
    sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock},
};
use tracing::{
    Event, Span, Subscriber,
    field::{Field, Visit},
    span::{Attributes, Id},
};
use tracing_log::{AsLog, LogTracer};
use tracing_subscriber::{
    Layer,
    filter::{LevelFilter, Targets},
    fmt::{FormatFields, MakeWriter, format::Writer},
    layer::{Context, SubscriberExt},
    registry::LookupSpan,
    reload,
};

use crate::{LogEntry, Logger, SdkError};

/// Default tracing filter: `info` globally, `debug` for first-party crates,
/// and noisy third-party crates silenced below `warn`. Shared with the WASM
/// bindings so both default to the same behaviour.
pub const DEFAULT_FILTER: &str = concat!(
    "info",
    // First-party crates: keep debug logging.
    ",breez_sdk_spark=debug",
    ",breez_sdk_common=debug",
    ",breez_sdk_spark_wasm=debug",
    ",breez_sdk_spark_bindings=debug",
    ",spark=debug",
    ",spark_wallet=debug",
    ",spark_postgres=debug",
    ",spark_mysql=debug",
    ",flashnet=debug",
    ",platform_utils=debug",
    // Noisy third-party crates: silence below warn.
    ",h2=warn",
    ",rustls=warn",
    ",rustyline=warn",
    ",hyper=warn",
    ",hyper_util=warn",
    ",tower=warn",
    ",Connection=warn",
    ",tonic=warn",
);

/// Target of the spans that carry an SDK instance's identifier in their
/// `instance` field. It must match the target `macros::instance_span` emits.
const INSTANCE_SPAN_TARGET: &str = "breez_sdk_spark_instance";
const INSTANCE_FIELD: &str = "instance";

/// The filter of the layers that forward log entries to the app: `filter` in
/// `RUST_LOG` syntax, or [`DEFAULT_FILTER`], with instance spans always enabled
/// so that every entry that passes it can be attributed to its instance. They
/// are error spans, so `ERROR` enables them without raising the `log` bridge's
/// level.
#[doc(hidden)]
pub fn sdk_log_filter(filter: Option<&str>) -> Targets {
    parse_log_filter(filter.unwrap_or(DEFAULT_FILTER))
        .with_target(INSTANCE_SPAN_TARGET, LevelFilter::ERROR)
}

/// The filter of the layer that forwards log entries to the app logger.
/// Without a logger it enables only instance spans, so that a logger a later
/// `init_logging` sets still sees the instance of tasks spawned before it.
fn app_log_filter(has_logger: bool, filter: Option<&str>) -> Targets {
    if has_logger {
        sdk_log_filter(filter)
    } else {
        Targets::new().with_target(INSTANCE_SPAN_TARGET, LevelFilter::ERROR)
    }
}

/// The filter of the log file. Instance spans are left out: the file prints the
/// spans each line was emitted in, and every line would carry the identity key.
fn file_log_filter(filter: Option<&str>) -> Targets {
    parse_log_filter(filter.unwrap_or(DEFAULT_FILTER))
        .with_target(INSTANCE_SPAN_TARGET, LevelFilter::OFF)
}

/// A span attributing what runs in it to the SDK instance `instance_id`.
pub(crate) fn instance_span(instance_id: &str) -> Span {
    tracing::error_span!(target: INSTANCE_SPAN_TARGET, "sdk", instance = instance_id)
}

/// Parses a log filter in `RUST_LOG` syntax: comma-separated `target=level`
/// directives and bare levels, where the most specific target wins. Directives
/// that filter on spans or fields (`target[span{field=value}]=level`) are not
/// supported and are ignored, like any other directive that does not parse.
fn parse_log_filter(filter: &str) -> Targets {
    let directives: Vec<_> = filter
        .split(',')
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .filter_map(parse_directive)
        .collect();
    // Like `EnvFilter`, a filter with no usable directive shows errors only.
    if directives.is_empty() {
        return Targets::new().with_default(LevelFilter::ERROR);
    }
    directives
        .into_iter()
        .fold(Targets::new(), |targets, (target, level)| match target {
            Some(target) => targets.with_target(target, level),
            None => targets.with_default(level),
        })
}

/// A target (`None` for a bare level) and its level. A target without a level,
/// or with an empty one, enables every level.
fn parse_directive(directive: &str) -> Option<(Option<&str>, LevelFilter)> {
    let first = directive.chars().next()?;
    let valid_start = first.is_alphanumeric() || matches!(first, '-' | ':' | '_');
    if !valid_start || directive.contains(['[', '{']) {
        return None;
    }
    match directive.split_once('=') {
        Some((target, level)) => {
            let level = match level.trim() {
                "" => LevelFilter::TRACE,
                level => level.parse().ok()?,
            };
            Some((Some(target.trim()), level))
        }
        None => Some(match directive.parse() {
            Ok(level) => (None, level),
            Err(_) => (Some(directive), LevelFilter::TRACE),
        }),
    }
}

/// An instance identifier, stored in the extensions of the span that carries it.
struct InstanceId(String);

#[derive(Default)]
struct InstanceVisitor(Option<String>);

impl Visit for InstanceVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == INSTANCE_FIELD {
            self.0 = Some(value.to_string());
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        if field.name() == INSTANCE_FIELD {
            self.0 = Some(format!("{value:?}"));
        }
    }
}

/// Stores the instance identifier of a new instance span, for
/// [`event_instance_id`] to find. Call from `Layer::on_new_span`.
#[doc(hidden)]
pub fn record_instance_id<S>(attrs: &Attributes<'_>, id: &Id, ctx: &Context<'_, S>)
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    if attrs.metadata().target() != INSTANCE_SPAN_TARGET {
        return;
    }
    let mut visitor = InstanceVisitor::default();
    attrs.record(&mut visitor);
    if let (Some(instance_id), Some(span)) = (visitor.0, ctx.span(id)) {
        span.extensions_mut().replace(InstanceId(instance_id));
    }
}

/// The identifier of the SDK instance an event was emitted in: the one carried
/// by its closest instance span.
#[doc(hidden)]
pub fn event_instance_id<S>(event: &Event<'_>, ctx: &Context<'_, S>) -> Option<String>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    ctx.event_scope(event)?.find_map(|span| {
        span.extensions()
            .get::<InstanceId>()
            .map(|instance| instance.0.clone())
    })
}

pub(crate) struct GlobalSdkLogger {
    /// The logger that receives each log entry.
    pub(crate) log_listener: Box<dyn Logger>,
}

impl<S> Layer<S> for GlobalSdkLogger
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        record_instance_id(attrs, id, &ctx);
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let mut buf = String::new();
        let writer = Writer::new(&mut buf);

        if tracing_subscriber::fmt::format::DefaultFields::new()
            .format_fields(writer, event)
            .is_ok()
        {
            self.log_listener.log(LogEntry {
                line: buf,
                level: event.metadata().level().to_string(),
                instance_id: event_instance_id(event, &ctx),
            });
        }
    }
}

// A process can install a global subscriber only once, so `init_logging`
// installs one that reads the app logger and log file from here and keeps
// handles to reload its filters. Later calls replace all three in place.
static APP_LOGGER: RwLock<Option<Arc<dyn Logger>>> = RwLock::new(None);
static LOG_FILE: Mutex<Option<File>> = Mutex::new(None);
type ReloadFilters = Box<dyn Fn(Targets, Targets) -> Result<(), reload::Error> + Send>;
static RELOAD_FILTERS: Mutex<Option<ReloadFilters>> = Mutex::new(None);

/// Forwards each entry to the app logger `init_logging` last set.
struct CurrentAppLogger;

impl Logger for CurrentAppLogger {
    fn log(&self, l: LogEntry) {
        // Cloned out of the lock, so a slow logger never holds up its replacement.
        let logger = APP_LOGGER
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(logger) = logger {
            logger.log(l);
        }
    }
}

/// Writes to the log file `init_logging` last set, or nowhere.
struct CurrentLogFile;

impl<'a> MakeWriter<'a> for CurrentLogFile {
    type Writer = LogFileWriter;

    fn make_writer(&'a self) -> Self::Writer {
        LogFileWriter(LOG_FILE.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// Holds the log file for one entry, so concurrent entries don't interleave.
struct LogFileWriter(MutexGuard<'static, Option<File>>);

impl Write for LogFileWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.0.as_mut() {
            Some(file) => file.write(buf),
            None => Ok(buf.len()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.as_mut().map_or(Ok(()), Write::flush)
    }
}

pub(super) fn init_logging(
    log_dir: Option<&str>,
    app_logger: Option<Box<dyn Logger>>,
    log_filter: Option<&str>,
) -> Result<(), SdkError> {
    let log_file = log_dir
        .map(|log_dir| {
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(format!("{log_dir}/sdk.log"))
        })
        .transpose()
        .map_err(|e| SdkError::Generic(e.to_string()))?;
    let app_filter = app_log_filter(app_logger.is_some(), log_filter);
    // An empty `Targets` enables nothing, so a missing file costs no formatting.
    let file_filter = if log_file.is_some() {
        file_log_filter(log_filter)
    } else {
        Targets::new()
    };

    let mut reload_filters = RELOAD_FILTERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let mut log_bridge_error = None;
    if let Some(reload_filters) = reload_filters.as_ref() {
        reload_filters(app_filter, file_filter).map_err(|e| SdkError::Generic(e.to_string()))?;
    } else {
        let (app_filter, app_filter_handle) = reload::Layer::new(app_filter);
        let (file_filter, file_filter_handle) = reload::Layer::new(file_filter);
        let fmt_layer = tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_line_number(true)
            .with_writer(CurrentLogFile);
        // Bench-only: render span CLOSE lines (`time.busy` / `time.idle`)
        // so the breez-bench aggregator can attribute per-RPC latency.
        // The user's filter (`spark::operator_rpc=info`, etc.) controls
        // which spans actually emit.
        #[cfg(feature = "span-trace")]
        let fmt_layer = fmt_layer.with_span_events(tracing_subscriber::fmt::format::FmtSpan::CLOSE);
        let subscriber = tracing_subscriber::registry()
            .with(
                GlobalSdkLogger {
                    log_listener: Box::new(CurrentAppLogger),
                }
                .with_filter(app_filter),
            )
            .with(fmt_layer.with_filter(file_filter));
        tracing::subscriber::set_global_default(subscriber).map_err(|_| {
            SdkError::Generic("Another global tracing subscriber is already installed".to_string())
        })?;
        // Forwards records of the `log` crate, which fails when the process
        // already has a `log` logger. Logging works without it.
        log_bridge_error = LogTracer::builder()
            .with_max_level(LevelFilter::current().as_log())
            .init()
            .err();
        let has_log_bridge = log_bridge_error.is_none();
        *reload_filters = Some(Box::new(move |app_filter, file_filter| {
            // A reload sets `log`'s max level to the filters' level, which only
            // the bridge should follow: the app's own `log` logger keeps its own.
            let log_level = tracing_log::log::max_level();
            app_filter_handle.reload(app_filter)?;
            file_filter_handle.reload(file_filter)?;
            if !has_log_bridge {
                tracing_log::log::set_max_level(log_level);
            }
            Ok(())
        }));
    }

    // The replaced logger and file are dropped outside their locks.
    let _previous_logger = std::mem::replace(
        &mut *APP_LOGGER.write().unwrap_or_else(PoisonError::into_inner),
        app_logger.map(Arc::from),
    );
    let _previous_file = std::mem::replace(
        &mut *LOG_FILE.lock().unwrap_or_else(PoisonError::into_inner),
        log_file,
    );
    // Released first, since the warning reaches the app logger, which may call
    // `init_logging` again.
    drop(reload_filters);
    if let Some(e) = log_bridge_error {
        tracing::warn!("Not forwarding `log` records: {e}");
    }
    Ok(())
}

#[cfg(test)]
mod tests;
