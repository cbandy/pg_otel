// SPDX-License-Identifier: MIT

use super::*;

#[pgrx::pg_schema]
mod tests {
    use super::*;
    use googletest::prelude::*;

    #[pgrx::pg_test]
    fn simple_query_error() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        for (sql, expected_name, expected_attrs) in [
            // This fails while planning, when Postgres folds constants.
            (
                "SELECT 1/0",
                "postgresql",
                vec![
                    KeyValue::new_string("db.system.name", "postgresql"),
                    KeyValue::new_string("db.response.status_code", "22012"),
                ],
            ),
            // This fails while running, when Postgres produces rows.
            (
                "WITH t(x) AS MATERIALIZED (SELECT 0) SELECT 1/x FROM t",
                "SELECT",
                vec![
                    KeyValue::new_string("db.operation.name", "SELECT"),
                    KeyValue::new_string("db.system.name", "postgresql"),
                    KeyValue::new_string("db.response.status_code", "22012"),
                ],
            ),
        ] {
            scoped_trace!("{sql:?}");

            harness.enable_tracing()?;
            verify_that!(harness.client.batch_execute(sql), err(anything()))?;

            let all_spans = harness.collect_spans();

            verify_that!(
                all_spans,
                elements_are![matches_pattern!(Span {
                    name: eq(expected_name),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: some(eq(&SpanStatus::error(""))),
                    trace_id: not(is_empty()),
                    parent_span_id: is_empty(),
                    span_id: not(is_empty()),
                    attributes: container_eq(expected_attrs),
                    ..
                })]
            )?;
        }
        Ok(())
    }

    #[pgrx::pg_test]
    fn query_error_in_transaction() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        for (sql, expected_name) in [
            // This fails while planning, when Postgres folds constants.
            ("SELECT 1/0", "postgresql"),
            // This fails while running, when Postgres produces rows.
            (
                "WITH t(x) AS MATERIALIZED (SELECT 0) SELECT 1/x FROM t",
                "SELECT",
            ),
        ] {
            for with_rejected_stmt in [false, true] {
                scoped_trace!("{sql:?} with_rejected_stmt={with_rejected_stmt}");

                harness.enable_tracing()?;
                harness.client.batch_execute("BEGIN")?;
                verify_that!(
                    harness.client.batch_execute(sql),
                    err(predicate(|e: &postgres::Error| {
                        e.code() == Some(&postgres::error::SqlState::DIVISION_BY_ZERO)
                    }))
                )?;
                if with_rejected_stmt {
                    verify_that!(
                        harness.client.batch_execute("SELECT 1"),
                        err(predicate(|e: &postgres::Error| {
                            e.code() == Some(&postgres::error::SqlState::IN_FAILED_SQL_TRANSACTION)
                        }))
                    )?;
                }
                harness.client.batch_execute("ROLLBACK")?;

                let all_spans = harness.collect_spans();

                let xact_span = all_spans.last().or_fail()?;
                verify_that!(
                    all_spans,
                    elements_are![
                        matches_pattern!(Span {
                            name: eq(expected_name),
                            kind: eq(&(SpanKind::Server as i32)),
                            status: some(eq(&SpanStatus::error(""))),
                            trace_id: eq(&xact_span.trace_id),
                            parent_span_id: eq(&xact_span.span_id),
                            attributes: contains(eq(&KeyValue::new_string(
                                "db.response.status_code",
                                "22012",
                            ))),
                            ..
                        }),
                        matches_pattern!(Span {
                            name: eq("ROLLBACK"),
                            kind: eq(&(SpanKind::Server as i32)),
                            status: is_empty(),
                            trace_id: eq(&xact_span.trace_id),
                            parent_span_id: eq(&xact_span.span_id),
                            ..
                        }),
                        matches_pattern!(Span {
                            name: eq("TRANSACTION"),
                            kind: eq(&(SpanKind::Server as i32)),
                            status: some(eq(&SpanStatus::error(""))),
                            trace_id: not(is_empty()),
                            parent_span_id: is_empty(),
                            attributes: container_eq([
                                KeyValue::new_string("db.operation.name", "TRANSACTION"),
                                KeyValue::new_string("db.system.name", "postgresql"),
                                KeyValue::new_string("db.response.status_code", "22012"),
                            ]),
                            ..
                        }),
                    ]
                )?;
            }
        }
        Ok(())
    }

    #[pgrx::pg_test]
    fn transaction_commit_failure() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        harness
            .client
            .batch_execute("CREATE TEMP TABLE p (id int PRIMARY KEY)")?;
        harness.client.batch_execute(
            "CREATE TEMP TABLE c (p_id int REFERENCES p(id) DEFERRABLE INITIALLY DEFERRED)",
        )?;

        harness.enable_tracing()?;
        harness.client.batch_execute("BEGIN")?;
        harness.client.batch_execute("INSERT INTO c VALUES (999)")?;
        verify_that!(harness.client.batch_execute("COMMIT"), err(anything()))?;

        let all_spans = harness.collect_spans();

        let xact_span = all_spans.last().or_fail()?;
        verify_that!(
            all_spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("INSERT"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    trace_id: eq(&xact_span.trace_id),
                    parent_span_id: eq(&xact_span.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("COMMIT"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: some(eq(&SpanStatus::error(""))),
                    trace_id: eq(&xact_span.trace_id),
                    parent_span_id: eq(&xact_span.span_id),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "23503",
                    ))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: some(eq(&SpanStatus::error(""))),
                    parent_span_id: is_empty(),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "23503",
                    ))),
                    ..
                }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn aborted_transaction_error_does_not_leak_to_next_transaction() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        harness.enable_tracing()?;
        harness.simple_query("BEGIN")?;
        verify_that!(harness.simple_query("SELECT 1/0"), err(anything()))?;
        verify_that!(
            harness.simple_query("SELECT 1"),
            err(predicate(|e: &postgres::Error| {
                e.code() == Some(&postgres::error::SqlState::IN_FAILED_SQL_TRANSACTION)
            }))
        )?;
        harness.simple_query("ROLLBACK")?;

        let first_spans = harness.collect_spans();
        verify_that!(first_spans, len(eq(3)))?;

        harness.simple_query("BEGIN")?;
        harness.simple_query("SELECT 1")?;
        harness.simple_query("ROLLBACK")?;

        let second_spans = harness.collect_spans();
        let xact_span = second_spans.last().or_fail()?;
        verify_that!(
            second_spans,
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
                    name: eq("ROLLBACK"),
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
        )
    }

    #[pgrx::pg_test]
    fn reverted_trace_guc_on_abort_does_not_leak() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;

        // Case 1 & 2: Session traceparent/tracestate consumed by an aborting autocommit query
        // (both planning error and runtime error) must not leak when AtEOXact_GUC(false) reverts
        // the GUC value.
        for error_sql in [
            "SELECT 1/0",
            "WITH t(x) AS MATERIALIZED (SELECT 0) SELECT 1/x FROM t",
        ] {
            scoped_trace!("{error_sql}");
            harness.simple_query(
                "SET otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01';
                 SET otel.tracestate = 'rojo=1';",
            )?;
            verify_that!(harness.simple_query(error_sql), err(anything()))?;
            harness.simple_query("SELECT 1")?;

            let spans = harness.collect_spans();
            verify_that!(
                spans,
                elements_are![
                    matches_pattern!(Span {
                        status: some(eq(&SpanStatus::error(""))),
                        trace_id: eq(&vec![0x11u8; 16]),
                        parent_span_id: eq(&vec![0x22u8; 8]),
                        trace_state: eq("rojo=1"),
                        attributes: contains(eq(&KeyValue::new_string(
                            "db.response.status_code",
                            "22012"
                        ))),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("SELECT"),
                        status: is_empty(),
                        trace_id: not(eq(&vec![0x11u8; 16])),
                        parent_span_id: is_empty(),
                        trace_state: eq(""),
                        ..
                    }),
                ]
            )?;
        }

        // Case 3: Session GUC consumed by BEGIN must not reappear on ROLLBACK or the next query
        // after an error inside the transaction reverts the in-hook clear.
        harness.simple_query(
            "SET otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01';
             SET otel.tracestate = 'rojo=1';",
        )?;
        harness.simple_query("BEGIN")?;
        verify_that!(harness.simple_query("SELECT 1/0"), err(anything()))?;
        harness.simple_query("ROLLBACK")?;
        harness.simple_query("SELECT 1")?;

        let tx_and_after = harness.collect_spans();
        let xact_span = tx_and_after
            .iter()
            .find(|s| s.name == "TRANSACTION")
            .or_fail()?;
        verify_that!(
            tx_and_after,
            elements_are![
                matches_pattern!(Span {
                    name: eq("postgresql"),
                    status: some(eq(&SpanStatus::error(""))),
                    trace_id: eq(&vec![0x11u8; 16]),
                    parent_span_id: eq(&xact_span.span_id),
                    trace_state: eq("rojo=1"),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("ROLLBACK"),
                    status: is_empty(),
                    trace_id: eq(&vec![0x11u8; 16]),
                    parent_span_id: eq(&xact_span.span_id),
                    trace_state: eq("rojo=1"),
                    links: is_empty(),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    status: some(eq(&SpanStatus::error(""))),
                    trace_id: eq(&vec![0x11u8; 16]),
                    parent_span_id: eq(&vec![0x22u8; 8]),
                    trace_state: eq("rojo=1"),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    status: is_empty(),
                    trace_id: not(eq(&vec![0x11u8; 16])),
                    parent_span_id: is_empty(),
                    trace_state: eq(""),
                    ..
                }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn rollback_to_missing_savepoint_in_aborted_block_and_subabort() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;

        // Case A: `TBLOCK_ABORT` — `ROLLBACK TO missing` (3B001) is ignored so the subsequent
        // `ROLLBACK` closes `T1` and `SELECT 1` runs standalone.
        harness.simple_query("BEGIN")?;
        verify_that!(harness.simple_query("SELECT 1/0"), err(anything()))?;
        verify_that!(
            harness.simple_query("ROLLBACK TO missing"),
            err(predicate(|e: &postgres::Error| {
                e.code().is_some_and(|c| c.code() == "3B001")
            }))
        )?;
        harness.simple_query("ROLLBACK")?;
        harness.simple_query("SELECT 1")?;

        let abort_spans = harness.collect_spans();
        let tx1 = abort_spans
            .iter()
            .find(|s| s.name == "TRANSACTION")
            .or_fail()?;
        verify_that!(
            abort_spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("postgresql"),
                    status: some(eq(&SpanStatus::error(""))),
                    trace_id: eq(&tx1.trace_id),
                    parent_span_id: eq(&tx1.span_id),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "22012"
                    ))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("ROLLBACK"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    trace_id: eq(&tx1.trace_id),
                    parent_span_id: eq(&tx1.span_id),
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
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    trace_id: not(eq(&tx1.trace_id)),
                    parent_span_id: is_empty(),
                    ..
                }),
            ]
        )?;

        // Case B: `TBLOCK_SUBABORT` — non-exit utilities (`ROLLBACK TO`) are ignored without
        // tainting `T2` or affecting the subsequent `COMMIT`.
        harness.simple_query("BEGIN")?;
        harness.simple_query("SAVEPOINT s1")?;
        verify_that!(harness.simple_query("SELECT 1/0"), err(anything()))?;
        verify_that!(
            harness.simple_query("ROLLBACK TO missing"),
            err(predicate(|e: &postgres::Error| {
                e.code().is_some_and(|c| c.code() == "3B001")
            }))
        )?;
        harness.simple_query("ROLLBACK TO s1")?;
        harness.simple_query("COMMIT")?;

        let subabort_spans = harness.collect_spans();
        let tx2 = subabort_spans
            .iter()
            .find(|s| s.name == "TRANSACTION")
            .or_fail()?;
        verify_that!(
            subabort_spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("SAVEPOINT"),
                    status: is_empty(),
                    trace_id: eq(&tx2.trace_id),
                    parent_span_id: eq(&tx2.span_id),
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
                    name: eq("COMMIT"),
                    status: is_empty(),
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
            ]
        )?;

        // Case C: Even when `emit_log_hook` is suppressed by `log_min_messages = fatal`, ignoring
        // `ROLLBACK TO missing` leaves `ROLLBACK`, `T3`, and `SELECT 1` clean.
        harness.simple_query("SET log_min_messages = fatal")?;
        harness.simple_query("BEGIN")?;
        verify_that!(harness.simple_query("SELECT 1/0"), err(anything()))?;
        verify_that!(
            harness.simple_query("ROLLBACK TO missing"),
            err(predicate(|e: &postgres::Error| {
                e.code().is_some_and(|c| c.code() == "3B001")
            }))
        )?;
        harness.simple_query("ROLLBACK")?;
        harness.simple_query("RESET log_min_messages")?;
        harness.simple_query("SELECT 1")?;

        let fatal_spans = harness.collect_spans();
        let tx3 = fatal_spans
            .iter()
            .find(|s| s.name == "TRANSACTION")
            .or_fail()?;
        verify_that!(
            fatal_spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("ROLLBACK"),
                    status: is_empty(),
                    trace_id: eq(&tx3.trace_id),
                    parent_span_id: eq(&tx3.span_id),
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
                    status: is_empty(),
                    trace_id: not(eq(&tx3.trace_id)),
                    parent_span_id: is_empty(),
                    ..
                }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn caught_plpgsql_exception_marks_multiple_failed_spans_without_sqlstate() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.simple_query(
            "CREATE TEMP TABLE t_exc (value int);
             INSERT INTO t_exc VALUES (0);
             CREATE PROCEDURE proc_boom() LANGUAGE plpgsql AS $$
             BEGIN
                 PERFORM 1 / value FROM t_exc;
             END;
             $$;
             CREATE PROCEDURE proc_catch() LANGUAGE plpgsql AS $$
             BEGIN
                 BEGIN
                     CALL proc_boom();
                 EXCEPTION WHEN division_by_zero THEN
                     PERFORM 1;
                 END;
             END;
             $$;",
        )?;

        harness.enable_tracing()?;
        harness.simple_query("SET otel.trace_nested_statements = 10")?;
        harness.simple_query("CALL proc_catch()")?;

        // Expected spans (in finish order):
        // 1. CALL proc_boom()   — failed inside subtransaction, no emit_log_hook
        // 2. SELECT (1 / value) — failed inside subtransaction, no emit_log_hook
        // 3. SELECT (1)         — ran in EXCEPTION handler, succeeded
        // 4. CALL proc_catch()  — outer statement, succeeded
        let spans = harness.collect_spans();
        let outer = spans
            .iter()
            .find(|s| s.kind == SpanKind::Server as i32)
            .or_fail()?;
        let inner_call = spans
            .iter()
            .find(|s| s.name == "CALL" && s.kind == SpanKind::Internal as i32)
            .or_fail()?;

        verify_that!(
            spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("CALL"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    status: some(eq(&SpanStatus::error(""))),
                    trace_id: eq(&outer.trace_id),
                    parent_span_id: eq(&outer.span_id),
                    attributes: not(contains(matches_pattern!(KeyValue {
                        key: eq("db.response.status_code"),
                        ..
                    }))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    status: some(eq(&SpanStatus::error(""))),
                    trace_id: eq(&outer.trace_id),
                    parent_span_id: eq(&inner_call.span_id),
                    attributes: not(contains(matches_pattern!(KeyValue {
                        key: eq("db.response.status_code"),
                        ..
                    }))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    status: is_empty(),
                    trace_id: eq(&outer.trace_id),
                    parent_span_id: eq(&outer.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("CALL"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    parent_span_id: is_empty(),
                    ..
                }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn suppressed_error_in_transaction_marks_failed_spans_and_transaction() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.simple_query(
            "CREATE TEMP TABLE t_fatal (value int);
             INSERT INTO t_fatal VALUES (0);
             CREATE PROCEDURE proc_fatal_boom() LANGUAGE plpgsql AS $$
             BEGIN
                 PERFORM 1 / value FROM t_fatal;
             END;
             $$;",
        )?;

        harness.enable_tracing()?;
        harness.simple_query("SET otel.trace_nested_statements = 10")?;
        harness.simple_query("SET log_min_messages = fatal")?;
        harness.simple_query("BEGIN")?;
        verify_that!(
            harness.simple_query("CALL proc_fatal_boom()"),
            err(predicate(|e: &postgres::Error| {
                e.code() == Some(&postgres::error::SqlState::DIVISION_BY_ZERO)
            }))
        )?;
        harness.simple_query("ROLLBACK")?;
        harness.simple_query("RESET log_min_messages")?;

        let all_spans = harness.collect_spans();
        let xact = all_spans
            .iter()
            .find(|s| s.name == "TRANSACTION")
            .or_fail()?;
        let call = all_spans.iter().find(|s| s.name == "CALL").or_fail()?;

        verify_that!(
            all_spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("CALL"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: some(eq(&SpanStatus::error(""))),
                    trace_id: eq(&xact.trace_id),
                    parent_span_id: eq(&xact.span_id),
                    attributes: not(contains(matches_pattern!(KeyValue {
                        key: eq("db.response.status_code"),
                        ..
                    }))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    status: some(eq(&SpanStatus::error(""))),
                    trace_id: eq(&xact.trace_id),
                    parent_span_id: eq(&call.span_id),
                    attributes: not(contains(matches_pattern!(KeyValue {
                        key: eq("db.response.status_code"),
                        ..
                    }))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("ROLLBACK"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    trace_id: eq(&xact.trace_id),
                    parent_span_id: eq(&xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: some(eq(&SpanStatus::error(""))),
                    parent_span_id: is_empty(),
                    attributes: not(contains(matches_pattern!(KeyValue {
                        key: eq("db.response.status_code"),
                        ..
                    }))),
                    ..
                }),
            ]
        )
    }
}
