// SPDX-License-Identifier: MIT

// This intentionally does not import `pg_sys` or use `unsafe`; this module is about assembling
// OpenTelemetry spans with information gathered by the `execution` module.
use crate::execution::{EndedSpan, Event, StatementContext, StatementId, TransactionContext};
use crate::otlp::*;
use core::cell::RefCell;
use std::time;

#[cfg(any(test, feature = "pg_test"))]
mod tests;

thread_local! {
    /// The current top-level transaction span, if any, of this backend process.
    ///
    /// Populated at the beginning of an explicit transaction (`BEGIN`, `START`) or when the first
    /// traced statement enters an implicit transaction, and cleared on transaction commit or abort.
    static CURRENT_TRANSACTION: RefCell<Option<TransactionSpan>> = const { RefCell::new(None) };

    /// Live statement spans awaiting completion (`StatementEnded`), subtransaction unwind, or
    /// transaction completion/abort.
    static ACTIVE_SPANS: RefCell<Vec<StatementSpan>> = const { RefCell::new(Vec::new()) };
}

#[derive(Debug)]
struct StatementSpan {
    id: StatementId,
    span: Span,
}

impl StatementSpan {
    fn new(id: StatementId, span: Span) -> Self {
        Self { id, span }
    }

    fn builder(kind: SpanKind, stmt: StatementContext) -> SpanBuilder {
        let mut builder = Span::build()
            .kind(kind as i32)
            .span_id(stmt.context.span_id)
            .trace_id(stmt.context.trace_id)
            .flags(stmt.context.trace_flags)
            .trace_state(&*stmt.context.trace_state)
            .parent_span_id(stmt.parent);

        if let Some(tx) = stmt.link {
            builder = builder.links([Link::build()
                .span_id(tx.span_id)
                .trace_id(tx.trace_id)
                .flags(tx.trace_flags)
                .trace_state(&*tx.trace_state)
                .finish()]);
        }

        builder
    }

    fn error(mut self, sqlstate: Option<crate::SqlState>) -> Self {
        self.span.status = Some(SpanStatus::error(""));
        if let Some(code) = sqlstate {
            self.span
                .attribute(KeyValue::new_string("db.response.status_code", code));
        }
        self
    }

    fn finish_and_export(mut self, end_time: time::SystemTime, dropped_children: usize) {
        if dropped_children > 0 {
            self.span.attribute(KeyValue::new_int(
                "otel.dropped_child_spans",
                dropped_children as i64,
            ));
        }
        self.span.end(end_time);
        export_span(&self.span);
    }
}

#[derive(Debug)]
struct TransactionSpan {
    span: Span,
}

impl TransactionSpan {
    /// Starts the current transaction span of this backend process when appropriate.
    fn start_once(now: time::SystemTime) {
        CURRENT_TRANSACTION.with_borrow_mut(|t| {
            t.get_or_insert_with(|| {
                let span = Span::build()
                    .kind(SpanKind::Server as i32)
                    .name("TRANSACTION")
                    .start_time(now)
                    .attributes([
                        KeyValue::new_string("db.operation.name", "TRANSACTION"),
                        KeyValue::new_string("db.system.name", "postgresql"),
                    ])
                    .finish();

                Self { span }
            });
        });
    }

    /// Finishes and exports the current transaction and any remaining active spans.
    fn finish(now: time::SystemTime, finished: Vec<EndedSpan>, tx: Option<TransactionContext>) {
        for (entry, dropped) in take_spans(&finished) {
            entry.finish_and_export(now, dropped);
        }
        let remaining = ACTIVE_SPANS.with_borrow_mut(core::mem::take);
        for entry in remaining {
            entry.finish_and_export(now, 0);
        }
        if let Some(xact) = CURRENT_TRANSACTION.with_borrow_mut(|t| t.take())
            && let Some(tx) = tx
        {
            xact.finish_and_export(now, tx);
        }
    }

    /// Sets the error status and records the SQLSTATE of the cause, if any.
    fn error_once(&mut self, sqlstate: Option<crate::SqlState>) {
        if self.span.status.is_none() {
            self.span.status = Some(SpanStatus::error(""));

            if let Some(code) = sqlstate {
                self.span
                    .attribute(KeyValue::new_string("db.response.status_code", code));
            }
        }
    }

    fn finish_and_export(mut self, end_time: time::SystemTime, tx: TransactionContext) {
        self.span.parent_span_id = tx.parent.map(Into::into).unwrap_or_default();
        self.span.span_id = tx.context.span_id.into();
        self.span.trace_id = tx.context.trace_id.into();
        self.span.flags = tx.context.trace_flags.into();
        self.span.trace_state = tx.context.trace_state.to_string();
        self.span.end(end_time);
        export_span(&self.span);
    }
}

fn export_span(span: &Span) {
    let mut buffer = crate::BytesMut::new();
    if let Err(e) = prost::Message::encode(span, &mut buffer) {
        pgrx::warning!("pg_otel: failed to encode span: {e}");
        return;
    }
    crate::exporter::send_one(&buffer);
}

fn take_span(id: StatementId) -> Option<StatementSpan> {
    ACTIVE_SPANS.with_borrow_mut(|spans| {
        spans
            .iter()
            .rposition(|entry| entry.id == id)
            .map(|pos| spans.remove(pos))
    })
}

fn take_spans(spans: &[EndedSpan]) -> impl Iterator<Item = (StatementSpan, usize)> {
    spans
        .iter()
        .filter_map(|ended| Some((take_span(ended.id)?, ended.dropped_children)))
}

/// Applies a semantic [`Event`] emitted by [`crate::execution`] to the active trace span state.
pub fn record(now: time::SystemTime, event: Event) {
    match event {
        Event::StatementStarted {
            id,
            name,
            kind,
            span,
        } => record_statement_started(now, id, name, kind, span),
        Event::StatementEnded { span } => {
            if let Some(entry) = take_span(span.id) {
                entry.finish_and_export(now, span.dropped_children);
            }
        }
        Event::StatementsFinished(spans) => {
            for (entry, dropped) in take_spans(&spans) {
                entry.finish_and_export(now, dropped);
            }
        }
        Event::TransactionStarted { at } => TransactionSpan::start_once(at.unwrap_or(now)),
        Event::TransactionEnded {
            finished,
            transaction,
        } => {
            TransactionSpan::finish(now, finished, transaction);
        }
        Event::Aborted {
            aborted,
            scope,
            sqlstate,
        } => record_aborted(now, aborted, scope, sqlstate),
    }
}

fn record_aborted(
    now: time::SystemTime,
    aborted: crate::execution::Aborted,
    scope: crate::execution::AbortScope,
    sqlstate: Option<crate::SqlState>,
) {
    use crate::execution::AbortScope;

    let any_failed = !aborted.failed.is_empty();

    for (entry, dropped) in take_spans(&aborted.failed) {
        entry.error(sqlstate).finish_and_export(now, dropped);
    }
    for (entry, dropped) in take_spans(&aborted.finished) {
        entry.finish_and_export(now, dropped);
    }

    // Errors raised before execution have no span, so emit a zero-width failed one now.
    if let Some(stmt) = aborted.unstarted {
        let span = StatementSpan::builder(SpanKind::Server, stmt)
            .name("postgresql")
            .start_time(now)
            .attribute(KeyValue::new_string("db.system.name", "postgresql"))
            .finish();

        StatementSpan::new(StatementId::default(), span)
            .error(sqlstate)
            .finish_and_export(now, 0);
    }

    if !matches!(scope, AbortScope::Subtransaction) {
        CURRENT_TRANSACTION.with_borrow_mut(|t| {
            // A successful `ROLLBACK` aborts the transaction. Set the error status only when an
            // error occurred.
            if (any_failed || sqlstate.is_some())
                && let Some(span) = t.as_mut()
            {
                span.error_once(sqlstate);
            }

            // Clear `CURRENT_TRANSACTION` and export it when we have its context.
            if let AbortScope::TransactionEnded(transaction) = scope
                && let Some(span) = t.take()
                && let Some(context) = transaction
            {
                span.finish_and_export(now, context);
            }
        });
    }
}

fn record_statement_started(
    now: time::SystemTime,
    id: StatementId,
    name: &'static str,
    kind: crate::execution::StatementKind,
    span: StatementContext,
) {
    use crate::execution::StatementKind;

    let builder = match kind {
        // A top-level statement is a client request. Capture the surrounding transaction when
        // applicable.
        StatementKind::Root { has_transaction } => {
            if has_transaction {
                TransactionSpan::start_once(now);
            }
            StatementSpan::builder(SpanKind::Server, span)
        }

        // Nested statements are internal. Distinguish trigger invocations from others.
        StatementKind::Child { is_trigger } => {
            let builder = StatementSpan::builder(SpanKind::Internal, span);
            if is_trigger {
                builder.attribute(KeyValue::new_bool("db.postgresql.trigger", true))
            } else {
                builder
            }
        }

        // Worker processes are internal.
        StatementKind::Worker => StatementSpan::builder(SpanKind::Internal, span),
    };

    let span = builder
        .name(name)
        .start_time(now)
        .attribute(KeyValue::new_string("db.operation.name", name))
        .attribute(KeyValue::new_string("db.system.name", "postgresql"))
        .finish();

    ACTIVE_SPANS.with_borrow_mut(|spans| {
        spans.push(StatementSpan::new(id, span));
    });
}
