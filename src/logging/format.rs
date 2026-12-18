//! Preserve the standard tracing envelope for existing events. Request failures
//! expose searchable top-level fields and a structured error in both sinks.
use std::fmt;
use tracing::{Event, Subscriber};
use tracing_serde::fields::AsMap;
use tracing_subscriber::{
    fmt::{
        self as log_fmt, FmtContext, FormatEvent, FormatFields,
        format::Writer,
        time::{FormatTime, SystemTime},
    },
    registry::LookupSpan,
};

pub(super) struct JsonLog;

impl<S, N> FormatEvent<S, N> for JsonLog
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        context: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let metadata = event.metadata();
        if metadata.fields().field("error_message").is_none() {
            return log_fmt::format()
                .json()
                .with_current_span(false)
                .with_span_list(false)
                .format_event(context, writer, event);
        }
        let mut timestamp = String::new();
        SystemTime.format_time(&mut Writer::new(&mut timestamp))?;
        let mut record = serde_json::to_value(event.field_map()).map_err(|_| fmt::Error)?;
        let fields = record.as_object_mut().ok_or(fmt::Error)?;
        fields.insert("timestamp".into(), timestamp.into());
        fields.insert("level".into(), metadata.level().as_str().into());
        fields.insert("target".into(), metadata.target().into());
        let mut error = serde_json::Map::new();
        for key in ["code", "message", "field", "received"] {
            if let Some(value) = fields.remove(&format!("error_{key}")) {
                error.insert(key.into(), value);
            }
        }
        if let Some(serde_json::Value::String(labels)) = fields.remove("error_supported") {
            error.insert(
                "supported".into(),
                labels.split(',').collect::<Vec<_>>().into(),
            );
        }
        fields.insert("error".into(), error.into());
        writeln!(writer, "{record}")
    }
}
