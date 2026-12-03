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

    /// SQLSTATE code of the most recent aborting error (`ERROR`, `FATAL`, `PANIC`).
    ///
    /// Populated when an aborting error is recorded and consumed on transaction or subtransaction abort.
    static LAST_ERROR: RefCell<Option<String>> = const { RefCell::new(None) };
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

    /// Initializes and tracks an active statement span in `ACTIVE_SPANS`.
    fn start(
        id: StatementId,
        op_name: &'static str,
        is_root: bool,
        is_worker: bool,
        is_trigger: bool,
        span: StatementContext,
        now: time::SystemTime,
    ) {
        let kind = if is_root && !is_worker {
            SpanKind::Server
        } else {
            SpanKind::Internal
        };

        let mut builder = Self::builder(kind, span)
            .name(op_name)
            .start_time(now)
            .attributes([
                KeyValue::new_string("db.operation.name", op_name),
                KeyValue::new_string("db.system.name", "postgresql"),
            ]);

        if is_trigger {
            builder = builder.attribute(KeyValue::new_bool("db.postgresql.trigger", true));
        }

        ACTIVE_SPANS.with_borrow_mut(|spans| {
            spans.push(StatementSpan::new(id, builder.finish()));
        });
    }

    /// Emits a one-shot error span for a statement that failed before execution.
    fn emit_unstarted_error(sqlstate: &str, now: time::SystemTime, stmt: Option<StatementContext>) {
        let Some(stmt) = stmt else {
            return;
        };

        let span = Self::builder(SpanKind::Server, stmt)
            .name("postgresql")
            .start_time(now)
            .attribute(KeyValue::new_string("db.system.name", "postgresql"))
            .finish();

        StatementSpan::new(StatementId::default(), span)
            .error(sqlstate)
            .finish_and_export(now, 0);
    }

    fn error(mut self, sqlstate: &str) -> Self {
        self.span.status = Some(SpanStatus::error(""));
        self.span
            .attribute(KeyValue::new_string("db.response.status_code", sqlstate));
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
    fn finish(now: time::SystemTime, tx: Option<TransactionContext>) {
        LAST_ERROR.set(None);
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

fn finish_spans(now: time::SystemTime, spans: &[EndedSpan], error_code: Option<&str>) {
    for ended in spans {
        let Some(entry) = take_span(ended.id) else {
            continue;
        };
        let entry = match error_code {
            Some(code) => entry.error(code),
            None => entry,
        };
        entry.finish_and_export(now, ended.dropped_children);
    }
}

fn finish_aborted(
    now: time::SystemTime,
    failed: &[EndedSpan],
    finished: &[EndedSpan],
    unstarted: Option<StatementContext>,
) -> Option<String> {
    let error_code = LAST_ERROR.take();
    finish_spans(now, failed, error_code.as_deref());
    if let Some(code) = error_code.as_deref() {
        StatementSpan::emit_unstarted_error(code, now, unstarted);
    }
    finish_spans(now, finished, None);
    error_code
}

/// Applies a semantic [`Event`] emitted by [`crate::execution`] to the active trace span state.
pub fn record(now: time::SystemTime, event: Event) {
    match event {
        Event::TransactionStarted => TransactionSpan::start_once(now),
        Event::StatementStarted {
            id,
            name,
            is_root,
            is_worker,
            is_trigger,
            has_transaction,
            span,
        } => {
            if is_root && has_transaction {
                TransactionSpan::start_once(now);
            }
            StatementSpan::start(id, name, is_root, is_worker, is_trigger, span, now);
        }
        Event::StatementEnded { span } => {
            if let Some(entry) = take_span(span.id) {
                entry.finish_and_export(now, span.dropped_children);
            }
        }
        Event::StatementsFinished(spans) => finish_spans(now, &spans, None),
        Event::ErrorRecorded {
            sqlstate,
            has_transaction,
        } => {
            // An error before execution (e.g. a parse or planning failure) can arrive before any
            // statement starts and be the first traced event in an implicit transaction.
            if has_transaction {
                TransactionSpan::start_once(now);
            }
            LAST_ERROR.set(Some(sqlstate));
        }
        Event::SubtransactionAborted {
            failed,
            finished,
            unstarted,
        } => {
            finish_aborted(now, &failed, &finished, unstarted);
        }
        Event::TransactionAborted {
            failed,
            finished,
            unstarted,
            transaction,
            ended,
            start_next,
        } => {
            let error_code = finish_aborted(now, &failed, &finished, unstarted);

            CURRENT_TRANSACTION.with_borrow_mut(|t| {
                if let Some(code) = error_code
                    && let Some(xact) = t.as_mut()
                    && xact.span.status.is_none()
                {
                    xact.span.status = Some(SpanStatus::error(""));
                    xact.span
                        .attribute(KeyValue::new_string("db.response.status_code", code));
                }

                if ended
                    && let Some(xact) = t.take()
                    && let Some(tx) = transaction
                {
                    xact.finish_and_export(now, tx);
                }
            });

            if start_next {
                TransactionSpan::start_once(now);
            }
        }
        Event::TransactionEnded {
            transaction,
            start_next,
        } => {
            TransactionSpan::finish(now, transaction);
            if start_next {
                TransactionSpan::start_once(now);
            }
        }
    }
}
