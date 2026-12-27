// SPDX-License-Identifier: MIT

use super::*;

#[pgrx::pg_schema]
mod tests {
    use super::*;
    use googletest::prelude::*;

    #[pgrx::pg_test]
    fn multi_statement_batch() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;
        harness.simple_query("SELECT 1; SELECT 2")?;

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
                    attributes: contains(eq(&KeyValue::new_string("db.operation.name", "SELECT"))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    trace_id: eq(&xact_span.trace_id),
                    parent_span_id: eq(&xact_span.span_id),
                    attributes: contains(eq(&KeyValue::new_string("db.operation.name", "SELECT"))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    parent_span_id: is_empty(),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.operation.name",
                        "TRANSACTION"
                    ))),
                    ..
                }),
            ]
        )?;
        Ok(())
    }

    #[pgrx::pg_test]
    fn multi_statement_batch_error() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;
        verify_that!(
            harness.simple_query("SELECT 1; SELECT 1/0; SELECT 2"),
            err(anything())
        )?;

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
                    attributes: contains(eq(&KeyValue::new_string("db.operation.name", "SELECT"))),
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
                    name: eq("TRANSACTION"),
                    kind: eq(&(SpanKind::Server as i32)),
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
        Ok(())
    }

    #[pgrx::pg_test]
    fn multi_statement_batch_with_mid_batch_begin() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;
        harness.simple_query("SELECT 1; BEGIN; SELECT 2; COMMIT")?;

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
        Ok(())
    }

    #[pgrx::pg_test]
    fn multi_statement_batch_with_mid_batch_commit() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;
        harness.simple_query("SELECT 1; COMMIT; SELECT 2")?;

        let all_spans = harness.collect_spans();

        verify_that!(all_spans, len(eq(5)))?;
        let first_xact = &all_spans[2];
        let second_xact = &all_spans[4];
        verify_that!(first_xact.name, eq("TRANSACTION"))?;
        verify_that!(second_xact.name, eq("TRANSACTION"))?;
        verify_that!(first_xact.trace_id, not(eq(&second_xact.trace_id)))?;

        verify_that!(
            all_spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    trace_id: eq(&first_xact.trace_id),
                    parent_span_id: eq(&first_xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("COMMIT"),
                    trace_id: eq(&first_xact.trace_id),
                    parent_span_id: eq(&first_xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    trace_id: eq(&first_xact.trace_id),
                    parent_span_id: is_empty(),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    trace_id: eq(&second_xact.trace_id),
                    parent_span_id: eq(&second_xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    trace_id: eq(&second_xact.trace_id),
                    parent_span_id: is_empty(),
                    ..
                }),
            ]
        )?;
        Ok(())
    }

    #[pgrx::pg_test]
    fn multi_statement_batch_with_comment_context() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;
        harness.simple_query(
            "SELECT 1 /* traceparent='00-11111111111111111111111111111111-2222222222222222-01' */; SELECT 2",
        )?;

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
                    trace_id: not(eq(&vec![0x11; 16])),
                    parent_span_id: is_empty(),
                    ..
                }),
            ]
        )?;
        Ok(())
    }

    #[pgrx::pg_test]
    fn multi_statement_batch_planning_error_starts_transaction() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        // Planner fails to fold constants; "first traced event" can be late in the batch.
        for sql in ["SELECT 1/0; SELECT 2", "SET work_mem = '16MB'; SELECT 1/0"] {
            scoped_trace!("{sql:?}");

            harness.enable_tracing()?;
            verify_that!(harness.simple_query(sql), err(anything()))?;

            let all_spans = harness.collect_spans();
            let xact_span = all_spans.last().or_fail()?;

            verify_that!(
                all_spans,
                elements_are![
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
                        name: eq("TRANSACTION"),
                        kind: eq(&(SpanKind::Server as i32)),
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

        harness.enable_tracing()?;
        harness.simple_query("SET otel.trace_statements = off")?;
        verify_that!(
            harness.simple_query("SELECT 1/0; SELECT 2"),
            err(anything())
        )?;

        let all_spans = harness.collect_spans();
        verify_that!(
            all_spans,
            elements_are![matches_pattern!(Span {
                name: eq("TRANSACTION"),
                kind: eq(&(SpanKind::Server as i32)),
                status: some(eq(&SpanStatus::error(""))),
                parent_span_id: is_empty(),
                attributes: contains(eq(&KeyValue::new_string(
                    "db.response.status_code",
                    "22012"
                ))),
                ..
            })]
        )?;
        harness.simple_query("SET otel.trace_statements = on")?;

        Ok(())
    }

    #[pgrx::pg_test]
    fn multi_statement_batch_set_then_transaction_control() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        for (sql, expected_name) in [
            ("SET work_mem = '16MB'; COMMIT", "COMMIT"),
            ("SET work_mem = '16MB'; ROLLBACK", "ROLLBACK"),
        ] {
            scoped_trace!("{sql:?}");

            harness.enable_tracing()?;
            harness.simple_query(sql)?;

            let all_spans = harness.collect_spans();
            let xact_span = all_spans.last().or_fail()?;

            verify_that!(
                all_spans,
                elements_are![
                    matches_pattern!(Span {
                        name: eq(expected_name),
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
    fn batch_cursor_preserved_across_mid_batch_commit_and_reset_between_messages() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;

        // Mid-batch COMMIT / ROLLBACK must preserve the `batch` cursor so a following planning error
        // does not reuse the first statement's leading `traceparent` comment.
        for end_cmd in ["COMMIT", "ROLLBACK"] {
            scoped_trace!("{end_cmd}");
            harness.simple_query("BEGIN")?;
            let _ = reqwest::blocking::get(harness.traces.clone());

            let sql = format!(
                "/* traceparent='00-11111111111111111111111111111111-2222222222222222-01' */ SELECT 1; {end_cmd}; SELECT 1/0"
            );
            verify_that!(harness.simple_query(&sql), err(anything()))?;

            let spans = harness.collect_spans();
            verify_that!(
                spans,
                elements_are![
                    matches_pattern!(Span {
                        name: eq("SELECT"),
                        trace_id: eq(&vec![0x11; 16]),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq(end_cmd),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("TRANSACTION"),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("postgresql"),
                        trace_id: not(eq(&vec![0x11; 16])),
                        status: some(eq(&SpanStatus::error(""))),
                        attributes: contains(eq(&KeyValue::new_string(
                            "db.response.status_code",
                            "22012"
                        ))),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("TRANSACTION"),
                        trace_id: not(eq(&vec![0x11; 16])),
                        status: some(eq(&SpanStatus::error(""))),
                        ..
                    }),
                ]
            )?;
            verify_that!(spans[3].parent_span_id, eq(&spans[4].span_id))?;
        }

        // Trailing comments and empty semicolons must reset via `MessageContext` before the next
        // client message, both inside `BEGIN` and after `COMMIT`.
        harness.simple_query("BEGIN")?;
        harness.simple_query("SELECT 1; -- trailing note")?;
        harness.simple_query("SELECT 2;;")?;
        harness.simple_query("COMMIT; -- end note")?;
        let _ = harness.collect_spans();

        // On PG 18+, `SELECT 1` recovers the leading comment from `sql[cursor..stmt_location]`,
        // so a stale non-zero cursor slices off the opening `/* ` delimiter.
        harness.simple_query(
            "/* traceparent='00-33333333333333333333333333333333-4444444444444444-01' */ SELECT 1",
        )?;
        let spans = harness.collect_spans();
        verify_that!(
            spans,
            elements_are![matches_pattern!(Span {
                name: eq("SELECT"),
                trace_id: eq(&vec![0x33; 16]),
                parent_span_id: eq(&vec![0x44; 8]),
                ..
            })]
        )?;

        // Unstarted errors also read leading comments from `batch::remainder()`.
        harness.simple_query("SELECT 1; -- trailing note")?;
        let _ = harness.collect_spans();

        verify_that!(
            harness.simple_query(
                "/* traceparent='00-55555555555555555555555555555555-6666666666666666-01' */ SELECT 1/0"
            ),
            err(anything())
        )?;
        let spans = harness.collect_spans();
        verify_that!(
            spans,
            elements_are![matches_pattern!(Span {
                name: eq("postgresql"),
                trace_id: eq(&vec![0x55; 16]),
                parent_span_id: eq(&vec![0x66; 8]),
                status: some(eq(&SpanStatus::error(""))),
                attributes: contains(eq(&KeyValue::new_string(
                    "db.response.status_code",
                    "22012"
                ))),
                ..
            })]
        )?;

        Ok(())
    }

    #[pgrx::pg_test]
    fn failing_set_and_begin_preserve_leading_comment_context() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;

        // Unframed `SET` failing inside `ProcessUtility` must keep `batch::remainder()` at the
        // failing statement so its leading `traceparent` comment is attached to the error span.
        verify_that!(
            harness.simple_query(
                "/* traceparent='00-11111111111111111111111111111111-2222222222222222-01' */ SET work_mem = 'invalid'; SELECT 1"
            ),
            err(anything())
        )?;
        let spans = harness.collect_spans();
        verify_that!(
            spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("postgresql"),
                    trace_id: eq(&vec![0x11; 16]),
                    parent_span_id: eq(&vec![0x22; 8]),
                    status: some(eq(&SpanStatus::error(""))),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "22023"
                    ))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    trace_id: not(eq(&vec![0x11; 16])),
                    parent_span_id: is_empty(),
                    status: some(eq(&SpanStatus::error(""))),
                    ..
                }),
            ]
        )?;

        // Same for an unframed `BEGIN` failing mid-batch (25001) after `SELECT 1`.
        verify_that!(
            harness.simple_query(
                "SELECT 1; /* traceparent='00-33333333333333333333333333333333-4444444444444444-01' */ BEGIN ISOLATION LEVEL SERIALIZABLE"
            ),
            err(anything())
        )?;
        let spans = harness.collect_spans();
        verify_that!(
            spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("postgresql"),
                    trace_id: eq(&vec![0x33; 16]),
                    parent_span_id: eq(&vec![0x44; 8]),
                    status: some(eq(&SpanStatus::error(""))),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "25001"
                    ))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    status: some(eq(&SpanStatus::error(""))),
                    ..
                }),
            ]
        )?;

        Ok(())
    }

    #[pgrx::pg_test]
    fn error_does_not_steal_later_statement_trailing_comment() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;

        // Multi-statement planning error must not inherit a later statement's trailing comment.
        verify_that!(
            harness.simple_query(
                "SELECT 1/0; SELECT 2 /* traceparent='00-99999999999999999999999999999999-aaaaaaaaaaaaaaaa-01' */"
            ),
            err(anything())
        )?;
        let spans = harness.collect_spans();
        verify_that!(
            spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("postgresql"),
                    trace_id: not(eq(&vec![0x99; 16])),
                    status: some(eq(&SpanStatus::error(""))),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "22012"
                    ))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    status: some(eq(&SpanStatus::error(""))),
                    ..
                }),
            ]
        )?;

        // Leading comment on the failing statement still wins over a later trailing comment.
        verify_that!(
            harness.simple_query(
                "/* traceparent='00-11111111111111111111111111111111-2222222222222222-01' */ SET work_mem = 'invalid'; SELECT 2 /* traceparent='00-99999999999999999999999999999999-aaaaaaaaaaaaaaaa-01' */"
            ),
            err(anything())
        )?;
        let spans = harness.collect_spans();
        verify_that!(
            spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("postgresql"),
                    trace_id: eq(&vec![0x11; 16]),
                    parent_span_id: eq(&vec![0x22; 8]),
                    status: some(eq(&SpanStatus::error(""))),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "22023"
                    ))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    status: some(eq(&SpanStatus::error(""))),
                    ..
                }),
            ]
        )?;

        // Single-statement planning error with a trailing comment (and semicolon) still works.
        verify_that!(
            harness.simple_query(
                "SELECT 1/0 /* traceparent='00-55555555555555555555555555555555-6666666666666666-01' */;"
            ),
            err(anything())
        )?;
        let spans = harness.collect_spans();
        verify_that!(
            spans,
            elements_are![matches_pattern!(Span {
                name: eq("postgresql"),
                trace_id: eq(&vec![0x55; 16]),
                parent_span_id: eq(&vec![0x66; 8]),
                status: some(eq(&SpanStatus::error(""))),
                attributes: contains(eq(&KeyValue::new_string(
                    "db.response.status_code",
                    "22012"
                ))),
                ..
            })]
        )?;

        Ok(())
    }

    #[pgrx::pg_test]
    fn batch_cursor_not_corrupted_by_nested_sql_when_telemetry_off() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        for nested_sql in ["PERFORM 1;", "SET LOCAL work_mem = '8MB';"] {
            scoped_trace!("nested_sql={nested_sql}");
            harness.simple_query("SET otel.export_traces = off; SET otel.export_logs = off")?;

            let sql = format!(
                "/* traceparent='00-11111111111111111111111111111111-2222222222222222-01' */ \
                 DO $$ BEGIN {nested_sql} PERFORM set_config('otel.export_traces', 'on', false); END $$; \
                 SELECT nonexistent_col"
            );
            verify_that!(
                harness.simple_query(&sql),
                err(predicate(|e: &postgres::Error| {
                    e.code() == Some(&postgres::error::SqlState::UNDEFINED_COLUMN)
                }))
            )?;

            let spans = harness.collect_spans();
            verify_that!(
                spans,
                elements_are![
                    matches_pattern!(Span {
                        name: eq("postgresql"),
                        trace_id: not(eq(&vec![0x11; 16])),
                        parent_span_id: not(eq(&vec![0x22; 8])),
                        status: some(eq(&SpanStatus::error(""))),
                        attributes: contains(eq(&KeyValue::new_string(
                            "db.response.status_code",
                            "42703",
                        ))),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("TRANSACTION"),
                        trace_id: not(eq(&vec![0x11; 16])),
                        status: some(eq(&SpanStatus::error(""))),
                        ..
                    }),
                ]
            )?;
        }

        Ok(())
    }

    #[pgrx::pg_test]
    fn implicit_commit_deferred_error_does_not_steal_first_comment() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness
            .client
            .batch_execute("CREATE TEMP TABLE p (id int PRIMARY KEY)")?;
        harness.client.batch_execute(
            "CREATE TEMP TABLE c (p_id int REFERENCES p(id) DEFERRABLE INITIALLY DEFERRED)",
        )?;

        harness.enable_tracing()?;

        for trailing_comment in [false, true] {
            scoped_trace!("trailing_comment={trailing_comment}");
            // Case 1 (no trailing semicolon): PostgreSQL reports `stmt_len == 0` for the final
            // statement, moving the cursor to `Cursor::End`.
            // Case 2 (semicolon + trailing comment): the trailing comment stays in `remainder()`.
            // In either case, the deferred FK error must not steal statement 1's leading comment.
            let sql = if trailing_comment {
                "/* traceparent='00-11111111111111111111111111111111-2222222222222222-01' */ \
                 INSERT INTO p VALUES (1); \
                 INSERT INTO c VALUES (999); \
                 /* traceparent='00-33333333333333333333333333333333-4444444444444444-01' */"
            } else {
                "/* traceparent='00-11111111111111111111111111111111-2222222222222222-01' */ \
                 INSERT INTO p VALUES (1); \
                 INSERT INTO c VALUES (999)"
            };
            verify_that!(
                harness.simple_query(sql),
                err(predicate(|e: &postgres::Error| {
                    e.code() == Some(&postgres::error::SqlState::FOREIGN_KEY_VIOLATION)
                }))
            )?;

            let spans = harness.collect_spans();
            let xact_span = spans.last().or_fail()?;
            let first_trace_id = [0x11; 16];
            let first_parent_id = [0x22; 8];
            let error_status = SpanStatus::error("");
            let fk_attr = KeyValue::new_string("db.response.status_code", "23503");
            let insert_first = matches_pattern!(Span {
                name: eq("INSERT"),
                trace_id: eq(&first_trace_id[..]),
                parent_span_id: eq(&first_parent_id[..]),
                ..
            });
            let insert_second = matches_pattern!(Span {
                name: eq("INSERT"),
                trace_id: eq(&xact_span.trace_id),
                parent_span_id: eq(&xact_span.span_id),
                ..
            });
            let trailing_trace_id = [0x33; 16];
            let trailing_parent_id = [0x44; 8];
            let (expected_fk_trace, expected_fk_parent): (&[u8], &[u8]) = if trailing_comment {
                (&trailing_trace_id, &trailing_parent_id)
            } else {
                (&xact_span.trace_id, &xact_span.span_id)
            };
            let fk_error = matches_pattern!(Span {
                name: eq("postgresql"),
                trace_id: eq(expected_fk_trace),
                parent_span_id: eq(expected_fk_parent),
                status: some(eq(&error_status)),
                attributes: contains(eq(&fk_attr)),
                ..
            });
            let transaction = matches_pattern!(Span {
                name: eq("TRANSACTION"),
                trace_id: not(eq(&first_trace_id[..])),
                status: some(eq(&error_status)),
                attributes: contains(eq(&fk_attr)),
                ..
            });
            std::cfg_select! {
                any(feature = "pg15", feature = "pg16", feature = "pg17", feature = "pg18") => {
                    verify_that!(
                        spans,
                        elements_are![
                            insert_first,
                            insert_second,
                            // Deferred FK check query (`RI_FKey_check_ins`) during implicit commit.
                            matches_pattern!(Span {
                                name: eq("SELECT"),
                                trace_id: eq(&xact_span.trace_id),
                                parent_span_id: eq(&xact_span.span_id),
                                status: is_empty(),
                                ..
                            }),
                            fk_error,
                            transaction,
                        ]
                    )?;
                }
                _ => {
                    // PG19+ probes the PK index directly (`ri_FastPathCheck`), bypassing SPI.
                    verify_that!(
                        spans,
                        elements_are![insert_first, insert_second, fk_error, transaction]
                    )?;
                }
            }
        }

        Ok(())
    }

    #[pgrx::pg_test]
    fn leading_comment_on_begin_sets_transaction_context() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;

        // On PostgreSQL 18+, `stmt_location` points past the leading comment; `UtilityCall::leave`
        // must read `batch::offset()` before advancing the cursor so `BEGIN` retains its caller.
        harness.simple_query(
            "/* traceparent='00-11111111111111111111111111111111-2222222222222222-01' */ BEGIN; COMMIT",
        )?;

        let spans = harness.collect_spans();
        let xact_span = spans.last().or_fail()?;
        verify_that!(xact_span.name, eq("TRANSACTION"))?;
        verify_that!(xact_span.trace_id, eq(&vec![0x11; 16]))?;
        verify_that!(xact_span.parent_span_id, eq(&vec![0x22; 8]))
    }

    #[pgrx::pg_test]
    fn executor_enabling_tracing_before_error_preserves_comment_context() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;
        harness.simple_query("SET otel.export_traces = off; SET otel.export_logs = off;")?;

        // `ExecutorStart` runs while telemetry is off, so no frame is opened. Deferring
        // `batch::advance` until `ExecutorEndCall::leave` keeps the cursor on the failing
        // statement so the error span inherits `A` instead of `B`.
        verify_that!(
            harness.simple_query(
                "/* traceparent='00-11111111111111111111111111111111-2222222222222222-01' */ SELECT CASE WHEN set_config('otel.export_traces', 'on', false) = 'on' THEN 1 / x END FROM generate_series(0, 0) AS v(x); /* traceparent='00-33333333333333333333333333333333-4444444444444444-01' */ SELECT 2"
            ),
            err(anything())
        )?;

        let spans = harness.collect_spans();
        verify_that!(
            spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("postgresql"),
                    trace_id: eq(&vec![0x11; 16]),
                    parent_span_id: eq(&vec![0x22; 8]),
                    status: some(eq(&SpanStatus::error(""))),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "22012"
                    ))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    status: some(eq(&SpanStatus::error(""))),
                    ..
                }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn immutable_function_constant_folding_preserves_leading_comment() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;
        harness.simple_query(
            "CREATE OR REPLACE FUNCTION fn_const_fold() RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$
             BEGIN
                 PERFORM 1;
                 RETURN 1;
             END;
             $$;",
        )?;
        let _ = harness.collect_spans();

        // Constant-folding runs `PERFORM 1` inside `planner()`. It must not advance the client
        // batch cursor (losing the leading comment on PG18+) or emit a spurious top-level span.
        harness.simple_query(
            "/* traceparent='00-11111111111111111111111111111111-2222222222222222-01' */ SELECT fn_const_fold()",
        )?;

        let spans = harness.collect_spans();
        verify_that!(
            spans,
            elements_are![matches_pattern!(Span {
                name: eq("SELECT"),
                kind: eq(&(SpanKind::Server as i32)),
                trace_id: eq(&vec![0x11; 16]),
                parent_span_id: eq(&vec![0x22; 8]),
                ..
            })]
        )
    }
}
