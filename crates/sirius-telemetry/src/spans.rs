//! What the spans around an event say about it: the request, the worker or the region that it belongs
//! to. The fields of a span follow the same list as those of an event.
use crate::fields::Fields;
use tracing::{
    span::{Attributes, Id, Record},
    Event, Subscriber,
};
use tracing_subscriber::{layer::Context, registry::LookupSpan};

/// Keeps the fields of a new span with it.
pub(crate) fn opened<S>(attributes: &Attributes<'_>, id: &Id, context: &Context<'_, S>)
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    if let Some(span) = context.span(id) {
        let mut fields = Fields::default();
        attributes.record(&mut fields);
        span.extensions_mut().insert(fields);
    }
}
/// Adds what a span learns later.
pub(crate) fn recorded<S>(id: &Id, values: &Record<'_>, context: &Context<'_, S>)
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    if let Some(span) = context.span(id) {
        if let Some(fields) = span.extensions_mut().get_mut::<Fields>() {
            values.record(fields);
        }
    }
}
/// The fields of all spans around `event`. An inner span knows better than an outer one.
pub(crate) fn around<S>(event: &Event<'_>, context: &Context<'_, S>) -> Fields
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    let mut fields = Fields::default();
    let scope = context.event_scope(event);
    for span in scope.into_iter().flat_map(|scope| scope.from_root()) {
        if let Some(known) = span.extensions().get::<Fields>() {
            fields.extend(known);
        }
    }
    fields
}
