// SPDX-License-Identifier: MIT

use super::*;

#[pgrx::pg_schema]
mod tests {
    use super::*;
    use googletest::prelude::*;

    #[pgrx::pg_test]
    fn single_query_in_transaction() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        for sqls in [
            &["BEGIN", "SELECT 1", "COMMIT"][..], // Three Query ('Q') messages
            &["BEGIN; SELECT 1; COMMIT"][..],     // One Query ('Q') message with three statements
        ] {
            scoped_trace!("{sqls:?}");

            harness.enable_tracing()?;
            for sql in sqls {
                harness.client.batch_execute(sql)?;
            }

            let all_spans = harness.collect_spans();

            let xact_span = all_spans.last().or_fail()?;
            verify_that!(
                all_spans,
                elements_are![
                    matches_pattern!(Span {
                        name: eq("SELECT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&xact_span.trace_id),
                        parent_span_id: eq(&xact_span.span_id),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("COMMIT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&xact_span.trace_id),
                        parent_span_id: eq(&xact_span.span_id),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("TRANSACTION"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        parent_span_id: is_empty(),
                        ..
                    }),
                ]
            )?;
        }
        Ok(())
    }

    #[pgrx::pg_test]
    fn multiple_queries_in_transaction() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        for sqls in [
            &["BEGIN", "SELECT 1", "SELECT 2", "COMMIT"][..], // Four Query ('Q') messages
            &["BEGIN; SELECT 1; SELECT 2; COMMIT"][..], // One Query ('Q') message with four statements
        ] {
            scoped_trace!("{sqls:?}");

            harness.enable_tracing()?;
            for sql in sqls {
                harness.client.batch_execute(sql)?;
            }

            let all_spans = harness.collect_spans();

            let xact_span = all_spans.last().or_fail()?;
            verify_that!(
                all_spans,
                elements_are![
                    matches_pattern!(Span {
                        name: eq("SELECT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&xact_span.trace_id),
                        parent_span_id: eq(&xact_span.span_id),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("SELECT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&xact_span.trace_id),
                        parent_span_id: eq(&xact_span.span_id),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("COMMIT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&xact_span.trace_id),
                        parent_span_id: eq(&xact_span.span_id),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("TRANSACTION"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        parent_span_id: is_empty(),
                        ..
                    }),
                ]
            )?;
        }
        Ok(())
    }

    #[pgrx::pg_test]
    fn single_query_in_transaction_with_context() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        for sqls in [
            // Three Query ('Q') messages
            &[
                "BEGIN /* traceparent='00-11111111111111111111111111111111-2222222222222222-01',tracestate='rojo=1' */",
                "SELECT 1",
                "COMMIT",
            ][..],
            // One Query ('Q') message with three statements
            &[
                "BEGIN /* traceparent='00-11111111111111111111111111111111-2222222222222222-01',tracestate='rojo=1' */; SELECT 1; COMMIT",
            ][..],
        ] {
            scoped_trace!("{sqls:?}");

            harness.enable_tracing()?;
            for sql in sqls {
                harness.client.batch_execute(sql)?;
            }

            let all_spans = harness.collect_spans();

            let xact_span = all_spans.last().or_fail()?;
            verify_that!(
                all_spans,
                elements_are![
                    matches_pattern!(Span {
                        name: eq("SELECT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&vec![0x11; 16]),
                        parent_span_id: eq(&xact_span.span_id),
                        trace_state: eq("rojo=1"),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("COMMIT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&vec![0x11; 16]),
                        parent_span_id: eq(&xact_span.span_id),
                        trace_state: eq("rojo=1"),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("TRANSACTION"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&vec![0x11; 16]),
                        parent_span_id: eq(&vec![0x22; 8]),
                        trace_state: eq("rojo=1"),
                        ..
                    }),
                ]
            )?;
        }
        Ok(())
    }

    #[pgrx::pg_test]
    fn single_query_with_context_in_transaction() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;
        harness.client.batch_execute("BEGIN")?;
        harness.client.batch_execute(
            "SELECT 1 /* traceparent='00-11111111111111111111111111111111-2222222222222222-01' */",
        )?;
        harness.client.batch_execute("COMMIT")?;

        let all_spans = harness.collect_spans();

        let xact_span = all_spans.last().or_fail()?;
        verify_that!(
            all_spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    trace_id: eq(&vec![0x11; 16]),
                    parent_span_id: eq(&vec![0x22; 8]),
                    links: elements_are![matches_pattern!(Link {
                        trace_id: eq(&xact_span.trace_id),
                        span_id: eq(&xact_span.span_id),
                        ..
                    })],
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("COMMIT"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    trace_id: eq(&xact_span.trace_id),
                    parent_span_id: eq(&xact_span.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    trace_id: not(eq(&vec![0x11; 16])),
                    parent_span_id: is_empty(),
                    ..
                }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn parent_override_in_transaction_with_context() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        for (label, sqls) in [
            (
                "sqlcommenter",
                &[
                    "BEGIN /* traceparent='00-11111111111111111111111111111111-2222222222222222-01',tracestate='rojo=1' */",
                    "SELECT 1 /* traceparent='00-33333333333333333333333333333333-4444444444444444-01',tracestate='congo=2' */",
                    "SELECT 2",
                    "COMMIT",
                ][..],
            ),
            (
                "set_local",
                &[
                    "BEGIN /* traceparent='00-11111111111111111111111111111111-2222222222222222-01',tracestate='rojo=1' */",
                    "SET LOCAL otel.traceparent = '00-33333333333333333333333333333333-4444444444444444-01'",
                    "SET LOCAL otel.tracestate = 'congo=2'",
                    "SELECT 1",
                    "SELECT 2",
                    "COMMIT",
                ][..],
            ),
        ] {
            scoped_trace!("{label}");

            harness.enable_tracing()?;
            for sql in sqls {
                harness.client.batch_execute(sql)?;
            }

            let all_spans = harness.collect_spans();

            let xact_span = all_spans.last().or_fail()?;
            verify_that!(
                all_spans,
                elements_are![
                    matches_pattern!(Span {
                        name: eq("SELECT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&vec![0x33; 16]),
                        parent_span_id: eq(&vec![0x44; 8]),
                        trace_state: eq("congo=2"),
                        links: elements_are![matches_pattern!(Link {
                            trace_id: eq(&xact_span.trace_id),
                            span_id: eq(&xact_span.span_id),
                            trace_state: eq("rojo=1"),
                            ..
                        })],
                        attributes: contains(eq(&KeyValue::new_string(
                            "db.operation.name",
                            "SELECT"
                        ))),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("SELECT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&xact_span.trace_id),
                        parent_span_id: eq(&xact_span.span_id),
                        trace_state: eq("rojo=1"),
                        attributes: contains(eq(&KeyValue::new_string(
                            "db.operation.name",
                            "SELECT"
                        ))),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("COMMIT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&xact_span.trace_id),
                        parent_span_id: eq(&xact_span.span_id),
                        trace_state: eq("rojo=1"),
                        attributes: contains(eq(&KeyValue::new_string(
                            "db.operation.name",
                            "COMMIT"
                        ))),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("TRANSACTION"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&vec![0x11; 16]),
                        parent_span_id: eq(&vec![0x22; 8]),
                        trace_state: eq("rojo=1"),
                        attributes: contains(eq(&KeyValue::new_string(
                            "db.operation.name",
                            "TRANSACTION"
                        ))),
                        ..
                    }),
                ]
            )?;
        }
        Ok(())
    }

    #[pgrx::pg_test]
    fn transaction_with_context() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        for sqls in [
            // A connection pooler might use GUC *before* the transaction
            &[
                "SET otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'",
                "SET otel.tracestate = 'rojo=1'",
                "BEGIN",
                "SELECT 1",
                "COMMIT",
                "SELECT 2",
            ][..],
            &[
                "SET otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'; SET otel.tracestate = 'rojo=1'",
                "BEGIN; SELECT 1; COMMIT",
                "SELECT 2",
            ][..],
            // Reversed SET order before transaction
            &[
                "SET otel.tracestate = 'rojo=1'",
                "SET otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'",
                "BEGIN",
                "SELECT 1",
                "COMMIT",
                "SELECT 2",
            ][..],
            &[
                "SET otel.tracestate = 'rojo=1'; SET otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'",
                "BEGIN; SELECT 1; COMMIT",
                "SELECT 2",
            ][..],
            // A client that allows properties on a transaction might use GUC *in* the transaction
            &[
                "BEGIN",
                "SET LOCAL otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'",
                "SET LOCAL otel.tracestate = 'rojo=1'",
                "SELECT 1",
                "COMMIT",
                "SELECT 2",
            ][..],
            &[
                "BEGIN; SET LOCAL otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'; SET LOCAL otel.tracestate = 'rojo=1'; SELECT 1; COMMIT",
                "SELECT 2",
            ][..],
            // Reversed SET LOCAL order
            &[
                "BEGIN",
                "SET LOCAL otel.tracestate = 'rojo=1'",
                "SET LOCAL otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'",
                "SELECT 1",
                "COMMIT",
                "SELECT 2",
            ][..],
            &[
                "BEGIN; SET LOCAL otel.tracestate = 'rojo=1'; SET LOCAL otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'; SELECT 1; COMMIT",
                "SELECT 2",
            ][..],
        ] {
            scoped_trace!("{sqls:?}");

            harness.enable_tracing()?;
            for sql in sqls {
                harness.client.batch_execute(sql)?;
            }

            let all_spans = harness.collect_spans();

            let xact_span = all_spans
                .iter()
                .find(|s| s.name == "TRANSACTION")
                .or_fail()?;

            verify_that!(
                all_spans,
                elements_are![
                    matches_pattern!(Span {
                        name: eq("SELECT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&xact_span.trace_id),
                        parent_span_id: eq(&xact_span.span_id),
                        trace_state: eq("rojo=1"),
                        attributes: contains(eq(&KeyValue::new_string(
                            "db.operation.name",
                            "SELECT"
                        ))),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("COMMIT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&xact_span.trace_id),
                        parent_span_id: eq(&xact_span.span_id),
                        trace_state: eq("rojo=1"),
                        attributes: contains(eq(&KeyValue::new_string(
                            "db.operation.name",
                            "COMMIT"
                        ))),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("TRANSACTION"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&vec![0x11u8; 16]),
                        parent_span_id: eq(&vec![0x22u8; 8]),
                        trace_state: eq("rojo=1"),
                        attributes: contains(eq(&KeyValue::new_string(
                            "db.operation.name",
                            "TRANSACTION"
                        ))),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("SELECT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: not(eq(&xact_span.trace_id)),
                        parent_span_id: is_empty(),
                        trace_state: eq(""),
                        attributes: contains(eq(&KeyValue::new_string(
                            "db.operation.name",
                            "SELECT"
                        ))),
                        ..
                    }),
                ]
            )?;
        }
        Ok(())
    }

    #[pgrx::pg_test]
    fn transaction_with_context_no_queries() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        for sqls in [
            // A connection pooler might use GUC *before* the transaction
            &[
                "SET otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'",
                "SET otel.tracestate = 'rojo=1'",
                "BEGIN",
                "COMMIT",
                "SELECT 2",
            ][..],
            &[
                "SET otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'; SET otel.tracestate = 'rojo=1'",
                "BEGIN; COMMIT",
                "SELECT 2",
            ][..],
            // Reversed SET order before transaction
            &[
                "SET otel.tracestate = 'rojo=1'",
                "SET otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'",
                "BEGIN",
                "COMMIT",
                "SELECT 2",
            ][..],
            &[
                "SET otel.tracestate = 'rojo=1'; SET otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'",
                "BEGIN; COMMIT",
                "SELECT 2",
            ][..],
            // A client that allows properties on a transaction might use GUC *in* the transaction
            &[
                "BEGIN",
                "SET LOCAL otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'",
                "SET LOCAL otel.tracestate = 'rojo=1'",
                "COMMIT",
                "SELECT 2",
            ][..],
            &[
                "BEGIN; SET LOCAL otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'; SET LOCAL otel.tracestate = 'rojo=1'; COMMIT",
                "SELECT 2",
            ][..],
            // Reversed SET LOCAL order
            &[
                "BEGIN",
                "SET LOCAL otel.tracestate = 'rojo=1'",
                "SET LOCAL otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'",
                "COMMIT",
                "SELECT 2",
            ][..],
            &[
                "BEGIN; SET LOCAL otel.tracestate = 'rojo=1'; SET LOCAL otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'; COMMIT",
                "SELECT 2",
            ][..],
        ] {
            scoped_trace!("{sqls:?}");

            harness.enable_tracing()?;
            for sql in sqls {
                harness.client.batch_execute(sql)?;
            }

            let all_spans = harness.collect_spans();
            let xact_span = all_spans
                .iter()
                .find(|s| s.name == "TRANSACTION")
                .or_fail()?;

            verify_that!(
                all_spans,
                elements_are![
                    matches_pattern!(Span {
                        name: eq("COMMIT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&xact_span.trace_id),
                        parent_span_id: eq(&xact_span.span_id),
                        trace_state: eq("rojo=1"),
                        attributes: contains(eq(&KeyValue::new_string(
                            "db.operation.name",
                            "COMMIT"
                        ))),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("TRANSACTION"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&vec![0x11u8; 16]),
                        parent_span_id: eq(&vec![0x22u8; 8]),
                        trace_state: eq("rojo=1"),
                        attributes: contains(eq(&KeyValue::new_string(
                            "db.operation.name",
                            "TRANSACTION"
                        ))),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("SELECT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: not(eq(&xact_span.trace_id)),
                        parent_span_id: is_empty(),
                        trace_state: eq(""),
                        attributes: contains(eq(&KeyValue::new_string(
                            "db.operation.name",
                            "SELECT"
                        ))),
                        ..
                    }),
                ]
            )?;
        }
        Ok(())
    }

    #[pgrx::pg_test]
    fn savepoint_and_release_in_transaction() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        for sqls in [
            // Five Query ('Q') messages
            &[
                "BEGIN",
                "SAVEPOINT s1",
                "SELECT 1",
                "RELEASE SAVEPOINT s1",
                "COMMIT",
            ][..],
            // Some statements combined in Query ('Q') messages
            &[
                "BEGIN; SAVEPOINT s1",
                "SELECT 1",
                "RELEASE SAVEPOINT s1; COMMIT",
            ][..],
            // One Query ('Q') message with all statements
            &["BEGIN; SAVEPOINT s1; SELECT 1; RELEASE SAVEPOINT s1; COMMIT"][..],
        ] {
            scoped_trace!("{sqls:?}");

            harness.enable_tracing()?;
            for sql in sqls {
                harness.client.batch_execute(sql)?;
            }

            let all_spans = harness.collect_spans();

            let xact_span = all_spans.last().or_fail()?;
            verify_that!(
                all_spans,
                elements_are![
                    matches_pattern!(Span {
                        name: eq("SAVEPOINT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&xact_span.trace_id),
                        parent_span_id: eq(&xact_span.span_id),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("SELECT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&xact_span.trace_id),
                        parent_span_id: eq(&xact_span.span_id),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("RELEASE"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&xact_span.trace_id),
                        parent_span_id: eq(&xact_span.span_id),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("COMMIT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&xact_span.trace_id),
                        parent_span_id: eq(&xact_span.span_id),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("TRANSACTION"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        parent_span_id: is_empty(),
                        ..
                    }),
                ]
            )?;
        }
        Ok(())
    }

    #[pgrx::pg_test]
    fn savepoint_error_recovery() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        for (error_sql, expected_name) in [
            // This fails while planning, when Postgres folds constants.
            ("SELECT 1/0", "postgresql"),
            // This fails while running, when Postgres produces rows.
            (
                "WITH t(x) AS MATERIALIZED (SELECT 0) SELECT 1/x FROM t",
                "SELECT",
            ),
        ] {
            for (sqls, error_idx) in [
                // Six Query ('Q') messages
                (
                    &[
                        "BEGIN",
                        "SAVEPOINT s1",
                        error_sql,
                        "ROLLBACK TO s1",
                        "SELECT 2",
                        "COMMIT",
                    ][..],
                    2,
                ),
                // Some statements combined before and after the error
                (
                    &[
                        "BEGIN; SAVEPOINT s1",
                        error_sql,
                        "ROLLBACK TO s1; SELECT 2; COMMIT",
                    ][..],
                    1,
                ),
            ] {
                scoped_trace!("{sqls:?}");

                harness.enable_tracing()?;
                for (idx, sql) in sqls.iter().enumerate() {
                    if idx == error_idx {
                        verify_that!(harness.client.batch_execute(sql), err(anything()))?;
                    } else {
                        harness.client.batch_execute(sql)?;
                    }
                }

                let all_spans = harness.collect_spans();

                let xact_span = all_spans.last().or_fail()?;
                verify_that!(
                    all_spans,
                    elements_are![
                        matches_pattern!(Span {
                            name: eq("SAVEPOINT"),
                            kind: eq(&(SpanKind::Server as i32)),
                            status: is_empty(),
                            trace_id: eq(&xact_span.trace_id),
                            parent_span_id: eq(&xact_span.span_id),
                            ..
                        }),
                        matches_pattern!(Span {
                            name: eq(expected_name),
                            kind: eq(&(SpanKind::Server as i32)),
                            status: some(eq(&SpanStatus::error(""))),
                            trace_id: eq(&xact_span.trace_id),
                            parent_span_id: eq(&xact_span.span_id),
                            attributes: contains(eq(&KeyValue::new_string(
                                "db.response.status_code",
                                "22012"
                            ))),
                            ..
                        }),
                        matches_pattern!(Span {
                            name: eq("SELECT"),
                            kind: eq(&(SpanKind::Server as i32)),
                            status: is_empty(),
                            trace_id: eq(&xact_span.trace_id),
                            parent_span_id: eq(&xact_span.span_id),
                            ..
                        }),
                        matches_pattern!(Span {
                            name: eq("COMMIT"),
                            kind: eq(&(SpanKind::Server as i32)),
                            status: is_empty(),
                            trace_id: eq(&xact_span.trace_id),
                            parent_span_id: eq(&xact_span.span_id),
                            ..
                        }),
                        matches_pattern!(Span {
                            name: eq("TRANSACTION"),
                            kind: eq(&(SpanKind::Server as i32)),
                            status: is_empty(),
                            parent_span_id: is_empty(),
                            ..
                        }),
                    ]
                )?;
            }
        }
        Ok(())
    }

    #[pgrx::pg_test]
    fn commit_and_rollback_can_have_their_own_context() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        for (cmd, sqls) in [
            (
                "COMMIT",
                &[
                    "BEGIN",
                    "SELECT 1",
                    "COMMIT /* traceparent='00-33333333333333333333333333333333-4444444444444444-01',tracestate='congo=2' */",
                ][..],
            ),
            (
                "COMMIT",
                &[
                    "BEGIN",
                    "SELECT 1",
                    "SET otel.traceparent = '00-33333333333333333333333333333333-4444444444444444-01'",
                    "SET otel.tracestate = 'congo=2'",
                    "COMMIT",
                ][..],
            ),
            (
                "ROLLBACK",
                &[
                    "BEGIN",
                    "SELECT 1",
                    "ROLLBACK /* traceparent='00-33333333333333333333333333333333-4444444444444444-01',tracestate='congo=2' */",
                ][..],
            ),
            (
                "ROLLBACK",
                &[
                    "BEGIN",
                    "SELECT 1",
                    "SET otel.traceparent = '00-33333333333333333333333333333333-4444444444444444-01'",
                    "SET otel.tracestate = 'congo=2'",
                    "ROLLBACK",
                ][..],
            ),
        ] {
            scoped_trace!("{sqls:?}");

            harness.enable_tracing()?;
            for sql in sqls {
                harness.client.batch_execute(sql)?;
            }

            let all_spans = harness.collect_spans();

            let xact_span = all_spans.last().or_fail()?;
            verify_that!(
                all_spans,
                elements_are![
                    matches_pattern!(Span {
                        name: eq("SELECT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&xact_span.trace_id),
                        parent_span_id: eq(&xact_span.span_id),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq(cmd),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&vec![0x33; 16]),
                        parent_span_id: eq(&vec![0x44; 8]),
                        trace_state: eq("congo=2"),
                        links: elements_are![matches_pattern!(Link {
                            trace_id: eq(&xact_span.trace_id),
                            span_id: eq(&xact_span.span_id),
                            ..
                        })],
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("TRANSACTION"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: not(eq(&vec![0x33; 16])),
                        parent_span_id: is_empty(),
                        ..
                    }),
                ]
            )?;
        }
        Ok(())
    }

    #[pgrx::pg_test]
    fn tracestate_cleared_without_traceparent() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;
        harness
            .client
            .batch_execute("SET otel.tracestate = 'rojo=1'")?;
        harness.client.batch_execute("SELECT 1")?;
        harness.client.batch_execute("SELECT 2")?;

        let all_spans = harness.collect_spans();
        verify_that!(all_spans, len(eq(2)))?;
        verify_that!(all_spans[0].trace_state, eq(""))?;
        verify_that!(all_spans[1].trace_state, eq(""))?;
        Ok(())
    }

    /// Verifies that ending a transaction in `TBLOCK_SUBABORT` via `ROLLBACK` or `COMMIT` closes
    /// the transaction and the end command without error status, since the savepoint abort already
    /// settled the `22012` error.
    #[pgrx::pg_test]
    fn savepoint_error_ends_transaction() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        for end_cmd in ["ROLLBACK", "COMMIT"] {
            for with_rejected_stmt in [false, true] {
                scoped_trace!("{end_cmd} with_rejected_stmt={with_rejected_stmt}");

                harness.enable_tracing()?;
                harness.simple_query("BEGIN")?;
                harness.simple_query("SAVEPOINT s1")?;
                verify_that!(harness.simple_query("SELECT 1/0"), err(anything()))?;
                if with_rejected_stmt {
                    verify_that!(
                        harness.simple_query("SELECT 1"),
                        err(predicate(|e: &postgres::Error| {
                            e.code() == Some(&postgres::error::SqlState::IN_FAILED_SQL_TRANSACTION)
                        }))
                    )?;
                }
                harness.simple_query(end_cmd)?;

                let all_spans = harness.collect_spans();

                let xact_span = all_spans.last().or_fail()?;
                verify_that!(
                    all_spans,
                    elements_are![
                        matches_pattern!(Span {
                            name: eq("SAVEPOINT"),
                            kind: eq(&(SpanKind::Server as i32)),
                            status: is_empty(),
                            trace_id: eq(&xact_span.trace_id),
                            parent_span_id: eq(&xact_span.span_id),
                            ..
                        }),
                        matches_pattern!(Span {
                            name: eq("postgresql"),
                            kind: eq(&(SpanKind::Server as i32)),
                            status: some(eq(&SpanStatus::error(""))),
                            trace_id: eq(&xact_span.trace_id),
                            parent_span_id: eq(&xact_span.span_id),
                            attributes: contains(eq(&KeyValue::new_string(
                                "db.response.status_code",
                                "22012"
                            ))),
                            ..
                        }),
                        matches_pattern!(Span {
                            name: eq(end_cmd),
                            kind: eq(&(SpanKind::Server as i32)),
                            status: is_empty(),
                            trace_id: eq(&xact_span.trace_id),
                            parent_span_id: eq(&xact_span.span_id),
                            ..
                        }),
                        matches_pattern!(Span {
                            name: eq("TRANSACTION"),
                            kind: eq(&(SpanKind::Server as i32)),
                            status: is_empty(),
                            parent_span_id: is_empty(),
                            ..
                        }),
                    ]
                )?;
            }
        }
        Ok(())
    }

    #[pgrx::pg_test]
    fn export_toggled_off_mid_transaction_cleans_up_on_rollback() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;

        harness.simple_query("BEGIN")?;
        harness.simple_query("SELECT 1")?;
        harness.simple_query("SET otel.export_traces = off")?;
        harness.simple_query("ROLLBACK")?;

        let all_spans = harness.collect_spans();
        let xact_span = all_spans.last().or_fail()?;
        verify_that!(
            all_spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    trace_id: eq(&xact_span.trace_id),
                    parent_span_id: eq(&xact_span.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    parent_span_id: is_empty(),
                    ..
                }),
            ]
        )?;

        harness.simple_query(
            "SET otel.traceparent = '00-55555555555555555555555555555555-6666666666666666-01'",
        )?;
        harness.enable_tracing()?;
        harness.simple_query("SELECT 2")?;

        let next_spans = harness.collect_spans();
        verify_that!(
            next_spans,
            elements_are![matches_pattern!(Span {
                name: eq("SELECT"),
                kind: eq(&(SpanKind::Server as i32)),
                trace_id: eq(&vec![0x55u8; 16]),
                parent_span_id: eq(&vec![0x66u8; 8]),
                ..
            })]
        )
    }

    #[pgrx::pg_test]
    fn export_toggled_off_before_first_statement_finalizes_transaction() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        for export_logs in ["off", "on"] {
            for end_cmd in ["ROLLBACK", "COMMIT"] {
                scoped_trace!("export_logs={export_logs} end_cmd={end_cmd}");

                harness.enable_tracing()?;
                harness.simple_query(&format!("SET otel.export_logs = {export_logs}"))?;
                harness.simple_query("BEGIN")?;
                harness.simple_query("SET otel.export_traces = off")?;
                harness.simple_query(end_cmd)?;

                let spans = harness.collect_spans();
                verify_that!(
                    spans,
                    elements_are![matches_pattern!(Span {
                        name: eq("TRANSACTION"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        parent_span_id: is_empty(),
                        ..
                    })]
                )?;
            }
        }
        harness.simple_query("SET otel.export_logs = off")?;

        // A `SET LOCAL otel.traceparent` issued before disabling export still attaches `C1`
        // to the already-started `TRANSACTION` span upon `COMMIT`.
        harness.enable_tracing()?;
        harness.simple_query("BEGIN")?;
        harness.simple_query(
            "SET LOCAL otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'",
        )?;
        harness.simple_query("SET otel.export_traces = off")?;
        harness.simple_query("COMMIT")?;

        let c1_spans = harness.collect_spans();
        verify_that!(
            c1_spans,
            elements_are![matches_pattern!(Span {
                name: eq("TRANSACTION"),
                kind: eq(&(SpanKind::Server as i32)),
                status: is_empty(),
                trace_id: eq(&vec![0x11u8; 16]),
                parent_span_id: eq(&vec![0x22u8; 8]),
                ..
            })]
        )?;

        // Subsequent transactions start cleanly with fresh trace IDs.
        harness.enable_tracing()?;
        harness.simple_query("SELECT 2")?;
        let next_spans = harness.collect_spans();
        verify_that!(
            next_spans,
            elements_are![matches_pattern!(Span {
                name: eq("SELECT"),
                kind: eq(&(SpanKind::Server as i32)),
                trace_id: not(eq(&vec![0x11u8; 16])),
                parent_span_id: is_empty(),
                ..
            })]
        )
    }

    #[pgrx::pg_test]
    fn commit_and_rollback_and_chain_preserve_transaction_block() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;

        // Case 1: Active chaining with a mid-block abort in the chained transaction retains the
        // chained TRANSACTION span through 25P02 and ROLLBACK.
        harness.simple_query("BEGIN")?;
        harness.simple_query("SELECT 1")?;
        harness.simple_query("COMMIT AND CHAIN")?;
        verify_that!(harness.simple_query("SELECT 1/0"), err(anything()))?;
        verify_that!(
            harness.simple_query("SELECT 2"),
            err(predicate(|e: &postgres::Error| {
                e.code() == Some(&postgres::error::SqlState::IN_FAILED_SQL_TRANSACTION)
            }))
        )?;
        harness.simple_query("ROLLBACK")?;

        let chain_spans = harness.collect_spans();
        let tx1 = chain_spans
            .iter()
            .find(|s| s.name == "TRANSACTION" && s.status.is_none())
            .or_fail()?;
        let tx2 = chain_spans
            .iter()
            .find(|s| s.name == "TRANSACTION" && s.status.is_some())
            .or_fail()?;
        verify_that!(
            chain_spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    trace_id: eq(&tx1.trace_id),
                    parent_span_id: eq(&tx1.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("COMMIT"),
                    trace_id: eq(&tx1.trace_id),
                    parent_span_id: eq(&tx1.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    status: is_empty(),
                    parent_span_id: is_empty(),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("postgresql"),
                    status: some(eq(&SpanStatus::error(""))),
                    trace_id: eq(&tx2.trace_id),
                    parent_span_id: eq(&tx2.span_id),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "22012"
                    ))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("ROLLBACK"),
                    status: is_empty(),
                    trace_id: eq(&tx2.trace_id),
                    parent_span_id: eq(&tx2.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    status: some(eq(&SpanStatus::error(""))),
                    parent_span_id: is_empty(),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "22012"
                    ))),
                    ..
                }),
            ]
        )?;

        // Case 2: Chaining out of TBLOCK_ABORT via ROLLBACK AND CHAIN and COMMIT AND CHAIN.
        harness.simple_query("BEGIN")?;
        verify_that!(harness.simple_query("SELECT 1/0"), err(anything()))?;
        harness.simple_query("ROLLBACK AND CHAIN")?;
        harness.simple_query("SELECT 1")?;
        harness.simple_query("COMMIT AND CHAIN")?;
        harness.simple_query("SELECT 2")?;
        harness.simple_query("COMMIT")?;

        let abort_chain = harness.collect_spans();
        let txs: Vec<&Span> = abort_chain
            .iter()
            .filter(|s| s.name == "TRANSACTION")
            .collect();
        verify_that!(txs, len(eq(3)))?;
        verify_that!(
            abort_chain,
            elements_are![
                matches_pattern!(Span {
                    name: eq("postgresql"),
                    status: some(eq(&SpanStatus::error(""))),
                    trace_id: eq(&txs[0].trace_id),
                    parent_span_id: eq(&txs[0].span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("ROLLBACK"),
                    status: is_empty(),
                    trace_id: eq(&txs[0].trace_id),
                    parent_span_id: eq(&txs[0].span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    status: some(eq(&SpanStatus::error(""))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    status: is_empty(),
                    trace_id: eq(&txs[1].trace_id),
                    parent_span_id: eq(&txs[1].span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("COMMIT"),
                    status: is_empty(),
                    trace_id: eq(&txs[1].trace_id),
                    parent_span_id: eq(&txs[1].span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    status: is_empty(),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    status: is_empty(),
                    trace_id: eq(&txs[2].trace_id),
                    parent_span_id: eq(&txs[2].span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("COMMIT"),
                    status: is_empty(),
                    trace_id: eq(&txs[2].trace_id),
                    parent_span_id: eq(&txs[2].span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    status: is_empty(),
                    ..
                }),
            ]
        )?;

        // Case 3: Deferred FK failure on COMMIT AND CHAIN does not start a phantom transaction block.
        harness.simple_query(
            "CREATE TEMP TABLE p_chain (id int PRIMARY KEY);
             CREATE TEMP TABLE c_chain (p_id int REFERENCES p_chain(id) DEFERRABLE INITIALLY DEFERRED);",
        )?;
        let _ = harness.collect_spans();

        harness.simple_query("BEGIN")?;
        harness.simple_query("INSERT INTO c_chain VALUES (999)")?;
        verify_that!(harness.simple_query("COMMIT AND CHAIN"), err(anything()))?;
        harness.simple_query("SELECT 1")?;

        let fk_and_after = harness.collect_spans();
        verify_that!(
            fk_and_after,
            elements_are![
                matches_pattern!(Span {
                    name: eq("INSERT"),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("COMMIT"),
                    status: some(eq(&SpanStatus::error(""))),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "23503"
                    ))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    status: some(eq(&SpanStatus::error(""))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    status: is_empty(),
                    parent_span_id: is_empty(),
                    ..
                }),
            ]
        )?;

        // Case 4: COMMIT AND CHAIN outside a transaction block (25P01) does not start a phantom
        // transaction block.
        verify_that!(
            harness.simple_query("COMMIT AND CHAIN"),
            err(predicate(|e: &postgres::Error| {
                e.code() == Some(&postgres::error::SqlState::NO_ACTIVE_SQL_TRANSACTION)
            }))
        )?;
        harness.simple_query("SELECT 1")?;

        let no_tx_and_after = harness.collect_spans();
        verify_that!(
            no_tx_and_after,
            elements_are![
                matches_pattern!(Span {
                    name: eq("COMMIT"),
                    status: some(eq(&SpanStatus::error(""))),
                    parent_span_id: is_empty(),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "25P01"
                    ))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    status: is_empty(),
                    parent_span_id: is_empty(),
                    ..
                }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn two_phase_commit_ends_transaction() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;

        // Case 1: PREPARE TRANSACTION + COMMIT PREPARED.
        harness.simple_query("BEGIN")?;
        harness.simple_query("SELECT 1")?;
        harness.simple_query("PREPARE TRANSACTION 'pg_otel_2pc_commit'")?;
        harness.simple_query("SELECT 2")?;
        harness.simple_query("COMMIT PREPARED 'pg_otel_2pc_commit'")?;

        let commit_spans = harness.collect_spans();
        let tx1 = commit_spans
            .iter()
            .find(|s| s.name == "TRANSACTION")
            .or_fail()?;
        verify_that!(
            commit_spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    trace_id: eq(&tx1.trace_id),
                    parent_span_id: eq(&tx1.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("PREPARE TRANSACTION"),
                    trace_id: eq(&tx1.trace_id),
                    parent_span_id: eq(&tx1.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    status: is_empty(),
                    parent_span_id: is_empty(),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    trace_id: not(eq(&tx1.trace_id)),
                    parent_span_id: is_empty(),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("COMMIT PREPARED"),
                    trace_id: not(eq(&tx1.trace_id)),
                    parent_span_id: is_empty(),
                    ..
                }),
            ]
        )?;

        // Case 2: PREPARE TRANSACTION + ROLLBACK PREPARED.
        harness.simple_query("BEGIN")?;
        harness.simple_query("SELECT 1")?;
        harness.simple_query("PREPARE TRANSACTION 'pg_otel_2pc_rollback'")?;
        harness.simple_query("ROLLBACK PREPARED 'pg_otel_2pc_rollback'")?;

        let rb_spans = harness.collect_spans();
        let tx2 = rb_spans
            .iter()
            .find(|s| s.name == "TRANSACTION")
            .or_fail()?;
        verify_that!(
            rb_spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    trace_id: eq(&tx2.trace_id),
                    parent_span_id: eq(&tx2.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("PREPARE TRANSACTION"),
                    trace_id: eq(&tx2.trace_id),
                    parent_span_id: eq(&tx2.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    status: is_empty(),
                    parent_span_id: is_empty(),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("ROLLBACK PREPARED"),
                    trace_id: not(eq(&tx2.trace_id)),
                    parent_span_id: is_empty(),
                    ..
                }),
            ]
        )?;

        // Case 3: PREPARE TRANSACTION inside an aborted block ends cleanly without leaking.
        harness.simple_query("BEGIN")?;
        verify_that!(harness.simple_query("SELECT 1/0"), err(anything()))?;
        harness.simple_query("PREPARE TRANSACTION 'pg_otel_2pc_aborted'")?;
        harness.simple_query("SELECT 1")?;

        let abort_spans = harness.collect_spans();
        let tx3 = abort_spans
            .iter()
            .find(|s| s.name == "TRANSACTION")
            .or_fail()?;
        verify_that!(
            abort_spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("postgresql"),
                    status: some(eq(&SpanStatus::error(""))),
                    trace_id: eq(&tx3.trace_id),
                    parent_span_id: eq(&tx3.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("PREPARE TRANSACTION"),
                    status: is_empty(),
                    trace_id: eq(&tx3.trace_id),
                    parent_span_id: eq(&tx3.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    status: some(eq(&SpanStatus::error(""))),
                    parent_span_id: is_empty(),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    status: is_empty(),
                    trace_id: not(eq(&tx3.trace_id)),
                    parent_span_id: is_empty(),
                    ..
                }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn failed_begin_does_not_leak_transaction_state() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;

        // `SELECT 1` starts an implicit block, then `BEGIN ISOLATION LEVEL SERIALIZABLE` calls
        // `BeginTransactionBlock()` (`TBLOCK_BEGIN`, `IsTransactionBlock() == true`) before
        // throwing 25001 and rolling back to `TBLOCK_DEFAULT`.
        verify_that!(
            harness.simple_query("SELECT 1; BEGIN ISOLATION LEVEL SERIALIZABLE;"),
            err(predicate(|e: &postgres::Error| {
                e.code() == Some(&postgres::error::SqlState::ACTIVE_SQL_TRANSACTION)
            }))
        )?;
        harness.simple_query("SELECT 42")?;

        let spans = harness.collect_spans();
        let tx = spans.iter().find(|s| s.name == "TRANSACTION").or_fail()?;
        verify_that!(
            spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    status: is_empty(),
                    trace_id: eq(&tx.trace_id),
                    parent_span_id: eq(&tx.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("postgresql"),
                    status: some(eq(&SpanStatus::error(""))),
                    trace_id: eq(&tx.trace_id),
                    parent_span_id: eq(&tx.span_id),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "25001"
                    ))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    status: some(eq(&SpanStatus::error(""))),
                    parent_span_id: is_empty(),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "25001"
                    ))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    trace_id: not(eq(&tx.trace_id)),
                    parent_span_id: is_empty(),
                    ..
                }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn late_enabled_tracing_in_explicit_transaction_retains_on_abort() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        for enable_sql in [
            "SET LOCAL otel.export_traces = on",
            "SET otel.export_traces = on",
        ] {
            scoped_trace!("{enable_sql}");
            harness.simple_query("SET otel.export_traces = off; SET otel.export_logs = off;")?;
            let _ = reqwest::blocking::get(harness.traces.clone());

            harness.simple_query("BEGIN")?;
            harness.simple_query(enable_sql)?;
            harness.simple_query("SELECT 1")?;
            verify_that!(harness.simple_query("SELECT 1/0"), err(anything()))?;
            verify_that!(
                harness.simple_query("SELECT 2"),
                err(predicate(|e: &postgres::Error| {
                    e.code() == Some(&postgres::error::SqlState::IN_FAILED_SQL_TRANSACTION)
                }))
            )?;

            // The transaction span must remain retained while in `TBLOCK_ABORT` until `ROLLBACK`.
            let before_rollback = harness.collect_spans();
            verify_that!(
                before_rollback,
                elements_are![
                    matches_pattern!(Span {
                        name: eq("SELECT"),
                        status: is_empty(),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("postgresql"),
                        status: some(eq(&SpanStatus::error(""))),
                        attributes: contains(eq(&KeyValue::new_string(
                            "db.response.status_code",
                            "22012"
                        ))),
                        ..
                    }),
                ]
            )?;

            harness.simple_query("ROLLBACK")?;
            let after_rollback = harness.collect_spans();
            verify_that!(
                after_rollback,
                elements_are![matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    status: some(eq(&SpanStatus::error(""))),
                    parent_span_id: is_empty(),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "22012"
                    ))),
                    ..
                })]
            )?;
        }
        Ok(())
    }

    #[pgrx::pg_test]
    fn chained_transaction_evaluates_policy_after_guc_reset() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        // Case 1: `SET LOCAL otel.export_traces = on` reverted by `COMMIT AND CHAIN` must not
        // produce a spurious `TRANSACTION` span on the untraced chained transaction.
        harness.simple_query("SET otel.export_traces = off; SET otel.export_logs = off;")?;
        let _ = reqwest::blocking::get(harness.traces.clone());

        harness.simple_query("BEGIN")?;
        harness.simple_query("SET LOCAL otel.export_traces = on")?;
        harness.simple_query("SELECT 1")?;
        harness.simple_query("COMMIT AND CHAIN")?;
        harness.simple_query("SELECT 2")?;
        harness.simple_query("COMMIT")?;

        let case1 = harness.collect_spans();
        verify_that!(
            case1,
            elements_are![
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("COMMIT"),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    status: is_empty(),
                    ..
                }),
            ]
        )?;

        // Case 2: `SET LOCAL otel.export_traces = off` reverted by `COMMIT AND CHAIN` when session
        // `otel.export_traces = on` must trace the entire chained transaction cleanly.
        harness.enable_tracing()?;
        harness.simple_query("BEGIN")?;
        harness.simple_query("SET LOCAL otel.export_traces = off")?;
        harness.simple_query("SELECT 1")?;
        harness.simple_query("COMMIT AND CHAIN")?;
        harness.simple_query("SELECT 2")?;
        harness.simple_query("COMMIT")?;

        let case2 = harness.collect_spans();
        let txs: Vec<&Span> = case2.iter().filter(|s| s.name == "TRANSACTION").collect();
        verify_that!(txs, len(eq(2)))?;
        verify_that!(
            case2,
            elements_are![
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    status: is_empty(),
                    trace_id: eq(&txs[0].trace_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    trace_id: eq(&txs[1].trace_id),
                    parent_span_id: eq(&txs[1].span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("COMMIT"),
                    trace_id: eq(&txs[1].trace_id),
                    parent_span_id: eq(&txs[1].span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    status: is_empty(),
                    parent_span_id: is_empty(),
                    ..
                }),
            ]
        )?;

        // Case 3: `ROLLBACK AND CHAIN` rolling back `SET otel.export_traces = on` must not emit
        // a spurious `TRANSACTION` span on the chained transaction.
        harness.simple_query("SET otel.export_traces = off")?;
        let _ = reqwest::blocking::get(harness.traces.clone());

        harness.simple_query("BEGIN")?;
        harness.simple_query("SET otel.export_traces = on")?;
        harness.simple_query("SELECT 1")?;
        harness.simple_query("ROLLBACK AND CHAIN")?;
        harness.simple_query("SELECT 2")?;
        harness.simple_query("COMMIT")?;

        let case3 = harness.collect_spans();
        verify_that!(
            case3,
            elements_are![
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("ROLLBACK"),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    ..
                }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn late_enabled_tracing_after_untraced_statement_shares_transaction_span() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        harness.simple_query("SET otel.export_traces = off; SET otel.export_logs = on;")?;
        let _ = reqwest::blocking::get(harness.traces.clone());

        harness.simple_query("BEGIN")?;
        harness.simple_query("SELECT 1")?;
        harness.simple_query("SET LOCAL otel.export_traces = on")?;
        harness.simple_query("SELECT 2")?;
        harness.simple_query("COMMIT")?;

        let spans = harness.collect_spans();
        verify_that!(
            spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    parent_span_id: not(is_empty()),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("COMMIT"),
                    parent_span_id: not(is_empty()),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    parent_span_id: is_empty(),
                    ..
                }),
            ]
        )?;
        verify_that!(spans[0].parent_span_id, eq(&spans[2].span_id))?;
        verify_that!(spans[1].parent_span_id, eq(&spans[2].span_id))
    }

    #[pgrx::pg_test]
    fn export_disabled_mid_transaction_preserves_error_on_rollback() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        for export_logs in ["off", "on"] {
            scoped_trace!("export_logs={export_logs}");
            harness.enable_tracing()?;
            harness.simple_query(&format!("SET otel.export_logs = {export_logs}"))?;
            let _ = harness.collect_logs();

            harness.simple_query("BEGIN")?;
            harness.simple_query("SET otel.export_traces = off")?;
            verify_that!(harness.simple_query("SELECT 1/0"), err(anything()))?;
            harness.simple_query("ROLLBACK")?;

            let spans = harness.collect_spans();
            let xact = spans.last().or_fail()?;
            verify_that!(
                spans,
                elements_are![
                    matches_pattern!(Span {
                        name: eq("ROLLBACK"),
                        status: is_empty(),
                        trace_id: eq(&xact.trace_id),
                        parent_span_id: eq(&xact.span_id),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("TRANSACTION"),
                        status: some(eq(&SpanStatus::error(""))),
                        parent_span_id: is_empty(),
                        attributes: contains(eq(&KeyValue::new_string(
                            "db.response.status_code",
                            "22012"
                        ))),
                        ..
                    }),
                ]
            )?;
        }

        Ok(())
    }
}
