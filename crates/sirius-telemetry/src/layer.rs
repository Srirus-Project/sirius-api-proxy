//! Writes one line for each event of the application and installs that as the log of the process.
use crate::{
    config::{invalid, Config, Level},
    fields::Fields,
    sink::Format,
    spans,
    targets::application_target,
};
use serde::Serialize;
use std::io::{self, Write};
use tracing::{
    span::{Attributes, Id, Record as Values},
    Event, Subscriber,
};
use tracing_appender::non_blocking::{NonBlocking, WorkerGuard};
use tracing_subscriber::{
    layer::{Context, SubscriberExt},
    registry::LookupSpan,
    Layer,
};

impl Config {
    /// Installs the log for the whole process. Dropping the guard writes what is still queued.
    pub fn init(&self) -> io::Result<WorkerGuard> {
        let (subscriber, guard) = subscriber(self)?;
        tracing::subscriber::set_global_default(subscriber).map_err(|_| invalid())?;
        Ok(guard)
    }
    /// The log without its installation, so a test can read what its own thread writes.
    #[cfg(any(test, feature = "test-support"))]
    pub fn subscriber(&self) -> io::Result<(impl Subscriber + Send + Sync + 'static, WorkerGuard)> {
        subscriber(self)
    }
}
fn subscriber(
    config: &Config,
) -> io::Result<(impl Subscriber + Send + Sync + 'static, WorkerGuard)> {
    let (writer, guard) = config
        .output
        .open(config.queue_capacity)
        .map_err(|_| invalid())?;
    Ok((
        tracing_subscriber::registry().with(AppLayer {
            level: config.level,
            format: config.format.clone(),
            writer,
        }),
        guard,
    ))
}
struct AppLayer {
    level: Level,
    format: Format,
    writer: NonBlocking,
}
#[derive(Serialize)]
struct Record<'a> {
    timestamp: String,
    level: &'a str,
    target: &'a str,
    queue_dropped_records: usize,
    fields: Fields,
}
impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for AppLayer {
    fn enabled(&self, metadata: &tracing::Metadata<'_>, _: Context<'_, S>) -> bool {
        // A span writes no line. Its level is ignored, so that an error still says where it belongs
        // when only errors are written.
        let level = if metadata.is_span() {
            &tracing::Level::ERROR
        } else {
            metadata.level()
        };
        application_target(metadata.target()) && self.level.accepts(level)
    }
    fn on_new_span(&self, attributes: &Attributes<'_>, id: &Id, context: Context<'_, S>) {
        spans::opened(attributes, id, &context);
    }
    fn on_record(&self, id: &Id, values: &Values<'_>, context: Context<'_, S>) {
        spans::recorded(id, values, &context);
    }
    fn on_event(&self, event: &Event<'_>, context: Context<'_, S>) {
        let mut fields = spans::around(event, &context);
        event.record(&mut fields);
        let record = Record {
            timestamp: chrono::Utc::now().to_rfc3339(),
            level: event.metadata().level().as_str(),
            target: event.metadata().target(),
            queue_dropped_records: self.writer.error_counter().dropped_lines(),
            fields,
        };
        let Ok(fields) = serde_json::to_string(&record.fields) else {
            return;
        };
        let line = match self.format {
            Format::Json => match serde_json::to_string(&record) {
                Ok(line) => line,
                Err(_) => return,
            },
            Format::Text => format!(
                "{} {} {} dropped={} {}",
                record.timestamp, record.level, record.target, record.queue_dropped_records, fields
            ),
        };
        let _ = writeln!(self.writer.clone(), "{line}");
    }
}
