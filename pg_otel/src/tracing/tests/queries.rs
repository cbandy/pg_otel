// SPDX-License-Identifier: MIT

use super::*;

#[pgrx::pg_schema]
mod tests {
    use super::*;
    use googletest::prelude::*;

    #[pgrx::pg_test]
    fn simple_query_single_span() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;
        harness.simple_query("SELECT 1")?;

        let all_spans = harness.collect_spans();

        verify_that!(all_spans, len(eq(1)))?;
        verify_that!(all_spans[0].name, eq("SELECT"))?;
        verify_that!(all_spans[0].kind, eq(SpanKind::Server as i32))?;
        verify_that!(all_spans[0].status, is_empty())?;
        verify_that!(all_spans[0].parent_span_id, is_empty())?;
        verify_that!(
            all_spans[0].attributes,
            contains(eq(&KeyValue::new_string("db.operation.name", "SELECT")))
        )
    }

    #[pgrx::pg_test]
    fn query_resource_attached() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;
        harness.simple_query("SELECT 1")?;

        let resource_spans = harness.collect_resource_spans();
        verify_that!(resource_spans, len(gt(0)))?;
        let resource = resource_spans[0]
            .resource
            .as_ref()
            .expect("missing resource");
        verify_that!(
            resource.attributes,
            contains(eq(&KeyValue::new_string("service.name", "postgresql")))
        )?;
        verify_that!(
            resource.attributes,
            contains(eq(&KeyValue::new_string(
                "service.version",
                crate::config::service_version()
            )))
        )
    }

    #[pgrx::pg_test]
    fn query_with_comment_context() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;
        harness.simple_query(
            "SELECT 1 /* traceparent='00-11111111111111111111111111111111-2222222222222222-01',tracestate='rojo=1' */",
        )?;

        let all_spans = harness.collect_spans();

        verify_that!(all_spans, len(eq(1)))?;
        verify_that!(all_spans[0].name, eq("SELECT"))?;
        verify_that!(all_spans[0].kind, eq(SpanKind::Server as i32))?;
        verify_that!(all_spans[0].status, is_empty())?;
        verify_that!(all_spans[0].trace_id, eq(&vec![0x11u8; 16]))?;
        verify_that!(all_spans[0].parent_span_id, eq(&vec![0x22u8; 8]))?;
        verify_that!(all_spans[0].trace_state, eq("rojo=1"))?;
        verify_that!(
            all_spans[0].attributes,
            contains(eq(&KeyValue::new_string("db.operation.name", "SELECT")))
        )
    }

    #[pgrx::pg_test]
    fn query_with_guc_context() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        for sqls in [
            // Four Query ('Q') messages
            &[
                "SET otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'",
                "SET otel.tracestate = 'rojo=1'",
                "SELECT 1",
                "SELECT 2",
            ][..],
            // SET statements combined in one Query ('Q') message
            &[
                "SET otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'; SET otel.tracestate = 'rojo=1'",
                "SELECT 1",
                "SELECT 2",
            ][..],
            // Reversed SET statements
            &[
                "SET otel.tracestate = 'rojo=1'",
                "SET otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'",
                "SELECT 1",
                "SELECT 2",
            ][..],
            &[
                "SET otel.tracestate = 'rojo=1'; SET otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'",
                "SELECT 1",
                "SELECT 2",
            ][..],
        ] {
            scoped_trace!("{sqls:?}");

            harness.enable_tracing()?;
            for sql in sqls {
                harness.simple_query(sql)?;
            }

            let all_spans = harness.collect_spans();

            let first_span = all_spans.first().or_fail()?;
            verify_that!(
                all_spans,
                elements_are![
                    matches_pattern!(Span {
                        name: eq("SELECT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&vec![0x11u8; 16]),
                        parent_span_id: eq(&vec![0x22u8; 8]),
                        trace_state: eq("rojo=1"),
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
                        trace_id: not(eq(&vec![0x11u8; 16])),
                        span_id: not(eq(&first_span.span_id)),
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
    fn multiple_queries_multiple_spans() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        for sqls in [
            &["SELECT 1", "SELECT 2"][..], // Two Query ('Q') messages
        ] {
            scoped_trace!("{sqls:?}");

            harness.enable_tracing()?;
            for sql in sqls {
                harness.simple_query(sql)?;
            }

            let all_spans = harness.collect_spans();

            let first_span = all_spans.first().or_fail()?;
            verify_that!(
                all_spans,
                elements_are![
                    matches_pattern!(Span {
                        name: eq("SELECT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: not(is_empty()),
                        span_id: not(is_empty()),
                        parent_span_id: is_empty(),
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
                        trace_id: not(eq(&first_span.trace_id)),
                        span_id: not(eq(&first_span.span_id)),
                        parent_span_id: is_empty(),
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
    fn parallel_query_child_spans() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        harness.simple_query(cfg_select! {
            any(feature = "pg15") => {
                "SET force_parallel_mode = regress; SET max_parallel_workers_per_gather = 1"
            }
            _ => {
                "SET debug_parallel_query = regress; SET max_parallel_workers_per_gather = 1"
            }
        })?;

        harness.simple_query("CREATE TABLE t_par AS SELECT generate_series(1, 1000) AS id")?;
        harness.simple_query("SET otel.trace_parallel_workers = on")?;
        harness.enable_tracing()?;
        harness.simple_query("SELECT count(*) FROM t_par")?;

        let all_spans = harness.collect_spans();

        verify_that!(all_spans, len(eq(2)))?;

        let leader_span = all_spans
            .iter()
            .find(|s| s.parent_span_id.is_empty())
            .or_fail()?;
        let worker_span = all_spans
            .iter()
            .find(|s| !s.parent_span_id.is_empty())
            .or_fail()?;

        // Verify leader span
        verify_that!(leader_span.name, eq("SELECT"))?;
        verify_that!(leader_span.kind, eq(SpanKind::Server as i32))?;
        verify_that!(leader_span.status, is_empty())?;
        verify_that!(
            leader_span.attributes,
            contains(eq(&KeyValue::new_string("db.operation.name", "SELECT")))
        )?;

        // Verify worker span
        verify_that!(worker_span.name, eq("SELECT"))?;
        verify_that!(worker_span.kind, eq(SpanKind::Internal as i32))?;
        verify_that!(worker_span.status, is_empty())?;
        verify_that!(worker_span.trace_id, eq(&leader_span.trace_id))?;
        verify_that!(worker_span.parent_span_id, eq(&leader_span.span_id))?;
        verify_that!(worker_span.span_id, not(eq(&leader_span.span_id)))?;

        Ok(())
    }

    #[pgrx::pg_test]
    fn parallel_query_child_spans_include_context() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        harness.simple_query(cfg_select! {
            any(feature = "pg15") => {
                "SET force_parallel_mode = regress; SET max_parallel_workers_per_gather = 1"
            }
            _ => {
                "SET debug_parallel_query = regress; SET max_parallel_workers_per_gather = 1"
            }
        })?;

        harness.simple_query("CREATE TABLE t_par_ctx AS SELECT generate_series(1, 1000) AS id")?;
        harness.simple_query("SET otel.trace_parallel_workers = on")?;
        harness.enable_tracing()?;

        for sqls in [
            &[
                "SELECT count(*) FROM t_par_ctx /* traceparent='00-11111111111111111111111111111111-2222222222222222-01',tracestate='rojo=1' */",
            ][..],
            &[
                "SET otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'",
                "SET otel.tracestate = 'rojo=1'",
                "SELECT count(*) FROM t_par_ctx",
            ][..],
        ] {
            for sql in sqls {
                harness.simple_query(sql)?;
            }

            let all_spans = harness.collect_spans();

            let leader_span = all_spans
                .iter()
                .find(|s| s.kind == SpanKind::Server as i32)
                .or_fail()?;

            verify_that!(
                all_spans,
                unordered_elements_are![
                    matches_pattern!(Span {
                        name: eq("SELECT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&vec![0x11u8; 16]),
                        parent_span_id: eq(&vec![0x22u8; 8]),
                        trace_state: eq("rojo=1"),
                        attributes: contains(eq(&KeyValue::new_string(
                            "db.operation.name",
                            "SELECT"
                        ))),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("SELECT"),
                        kind: eq(&(SpanKind::Internal as i32)),
                        status: is_empty(),
                        trace_id: eq(&vec![0x11u8; 16]),
                        span_id: not(eq(&leader_span.span_id)),
                        parent_span_id: eq(&leader_span.span_id),
                        trace_state: eq("rojo=1"),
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
    fn trace_target_matrix() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.simple_query(cfg_select! {
            any(feature = "pg15") => {
                "SET force_parallel_mode = regress; SET max_parallel_workers_per_gather = 1"
            }
            _ => {
                "SET debug_parallel_query = regress; SET max_parallel_workers_per_gather = 1"
            }
        })?;
        harness.simple_query("CREATE TABLE t_matrix AS SELECT generate_series(1, 1000) AS id")?;

        #[rustfmt::skip]
        let cases = [
            // (export, set (txns,  stmts, parallel), has (txns,  stmts, parallel))
            (   false,      (true,  true,  true ),        (false, false, false)   ), // Main off, targets on
            (   true,       (false, false, false),        (false, false, false)   ), // Main on, targets off

            (   true,       (true,  false, false),        (true,  false, false)   ), // Transactions only
            (   true,       (false, true,  false),        (false, true,  false)   ), // Statements only
            (   true,       (true,  false, true ),        (true,  false, false)   ), // Parallel needs statements
            (   true,       (false, true,  true ),        (false, true,  true )   ), // Transactions off

            (   true,       (true,  true,  false),        (true,  true,  false)   ), // Defaults
            (   true,       (true,  true,  true ),        (true,  true,  true )   ), // Full visibility
        ];

        for (export, (txns, stmts, parallel), (has_txn, has_stmt, has_parallel)) in cases {
            harness.simple_query(&format!(
                "SET otel.export_traces = {export}; \
                 SET otel.trace_transactions = {txns}; \
                 SET otel.trace_statements = {stmts}; \
                 SET otel.trace_parallel_workers = {parallel};"
            ))?;

            harness.simple_query("BEGIN; SELECT count(*) FROM t_matrix; COMMIT;")?;

            let spans = harness.collect_spans();

            let txn_count = spans.iter().filter(|s| s.name == "TRANSACTION").count();
            let leader_count = spans
                .iter()
                .filter(|s| s.name == "SELECT" && s.kind == SpanKind::Server as i32)
                .count();
            let parallel_count = spans
                .iter()
                .filter(|s| s.name == "SELECT" && s.kind == SpanKind::Internal as i32)
                .count();
            let commit_count = spans.iter().filter(|s| s.name == "COMMIT").count();

            verify_that!(txn_count, eq(if has_txn { 1 } else { 0 }))?;
            verify_that!(leader_count, eq(if has_stmt { 1 } else { 0 }))?;
            verify_that!(commit_count, eq(if has_stmt { 1 } else { 0 }))?;
            verify_that!(parallel_count, eq(if has_parallel { 1 } else { 0 }))?;
        }

        Ok(())
    }

    #[pgrx::pg_test]
    fn sqlcommenter_disabled() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.simple_query("SET otel.sqlcommenter = off")?;
        harness.enable_tracing()?;
        harness.simple_query(
            "SELECT 1 /* traceparent='00-11111111111111111111111111111111-2222222222222222-01' */;",
        )?;

        let spans = harness.collect_spans();
        verify_that!(spans, len(eq(1)))?;
        let span = &spans[0];
        verify_that!(span.trace_id, not(eq(&vec![0x11u8; 16])))?;
        verify_that!(span.parent_span_id, is_empty())
    }

    #[pgrx::pg_test]
    fn log_correlation_without_tracing() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_telemetry("logs")?;
        harness.simple_query("SET otel.export_traces = off; SET otel.export_logs = on;")?;

        harness.simple_query(
            "DO $$ BEGIN RAISE WARNING 'warning without trace export'; END $$ /* traceparent='00-11111111111111111111111111111111-2222222222222222-01' */;",
        )?;

        let logs = harness.collect_logs();
        let warning_log = logs
            .iter()
            .find(|l| l.severity_text == "WARNING")
            .or_fail()?;
        verify_that!(warning_log.trace_id, eq(&vec![0x11u8; 16]))?;
        verify_that!(warning_log.span_id, eq(&vec![0x22u8; 8]))?;

        // Verify no trace spans were emitted
        let spans = harness.collect_spans();
        verify_that!(spans, is_empty())
    }

    #[pgrx::pg_test]
    fn export_toggled_off_mid_statement_cleans_up() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        // Case 1: Top-level DML toggles `otel.export_traces` off.
        harness.enable_tracing()?;
        harness.simple_query("SELECT set_config('otel.export_traces', 'off', false)")?;

        let dml_spans = harness.collect_spans();
        verify_that!(
            dml_spans,
            elements_are![matches_pattern!(Span {
                name: eq("SELECT"),
                kind: eq(&(SpanKind::Server as i32)),
                status: is_empty(),
                parent_span_id: is_empty(),
                ..
            })]
        )?;

        harness.simple_query(
            "SET otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'",
        )?;
        harness.enable_tracing()?;
        harness.simple_query("SELECT 1")?;
        let next_spans = harness.collect_spans();
        verify_that!(
            next_spans,
            elements_are![matches_pattern!(Span {
                name: eq("SELECT"),
                trace_id: eq(&vec![0x11u8; 16]),
                parent_span_id: eq(&vec![0x22u8; 8]),
                ..
            })]
        )?;

        // Case 2: Nested statement inside `DO` toggles `otel.export_traces` off.
        harness.enable_tracing()?;
        harness.simple_query("SET otel.trace_nested_statements = 2")?;
        harness.simple_query(
            "DO $$ BEGIN PERFORM set_config('otel.export_traces', 'off', false); END $$",
        )?;

        let do_spans = harness.collect_spans();
        let do_span = do_spans.iter().find(|s| s.name == "DO").or_fail()?;
        verify_that!(
            do_spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    trace_id: eq(&do_span.trace_id),
                    parent_span_id: eq(&do_span.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("DO"),
                    kind: eq(&(SpanKind::Server as i32)),
                    parent_span_id: is_empty(),
                    ..
                }),
            ]
        )?;

        harness.simple_query(
            "SET otel.traceparent = '00-33333333333333333333333333333333-4444444444444444-01'",
        )?;
        harness.enable_tracing()?;
        harness.simple_query("SELECT 1")?;
        let next_spans = harness.collect_spans();
        verify_that!(
            next_spans,
            elements_are![matches_pattern!(Span {
                name: eq("SELECT"),
                trace_id: eq(&vec![0x33u8; 16]),
                parent_span_id: eq(&vec![0x44u8; 8]),
                ..
            })]
        )?;

        // Case 3: `export_logs = on` remains active when `export_traces` toggles off inside `DO`.
        harness.enable_telemetry("traces,logs")?;
        harness.simple_query("SET otel.trace_nested_statements = 2")?;
        harness.simple_query(
            "DO $$ BEGIN PERFORM set_config('otel.export_traces', 'off', false); END $$",
        )?;

        let log_do_spans = harness.collect_spans();
        verify_that!(log_do_spans, len(eq(2)))?;
        harness.simple_query("SET otel.export_logs = off")?;
        harness.simple_query(
            "SET otel.traceparent = '00-77777777777777777777777777777777-8888888888888888-01'",
        )?;

        Ok(())
    }

    #[pgrx::pg_test]
    fn export_toggled_off_then_on_inside_do_preserves_outer_scope() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;
        harness.simple_query("SET otel.trace_nested_statements = 5")?;
        harness.simple_query(
            "DO $$
            BEGIN
                PERFORM set_config('otel.export_traces', 'off', false);
                PERFORM set_config('otel.export_traces', 'on', false);
                PERFORM 1;
            END $$",
        )?;

        let all_spans = harness.collect_spans();
        let do_span = all_spans.iter().find(|s| s.name == "DO").or_fail()?;
        verify_that!(
            all_spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    trace_id: eq(&do_span.trace_id),
                    parent_span_id: eq(&do_span.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    trace_id: eq(&do_span.trace_id),
                    parent_span_id: eq(&do_span.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("DO"),
                    kind: eq(&(SpanKind::Server as i32)),
                    parent_span_id: is_empty(),
                    ..
                }),
            ]
        )?;

        harness.simple_query(
            "SET otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'",
        )?;

        Ok(())
    }

    #[pgrx::pg_test]
    fn extended_query_portal_suspension_interleaves_and_aborts() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;

        // Case 1: Interleaved query and SET otel.traceparent succeed while a portal is suspended,
        // under both nested_statements = 0 and > 0.
        for nested in [0, 5] {
            scoped_trace!("nested={nested}");
            harness.simple_query(&format!("SET otel.trace_nested_statements = {nested}"))?;

            {
                let mut tx = harness.client.transaction()?;
                let stmt = tx.prepare("SELECT i FROM generate_series(1, 3) AS i")?;
                let portal = tx.bind(&stmt, &[])?;

                let rows1 = tx.query_portal(&portal, 1)?;
                assert_that!(rows1, len(eq(1)));

                tx.simple_query(
                    "SET otel.traceparent = '00-11111111111111111111111111111111-2222222222222222-01'",
                )?;
                tx.simple_query("SELECT 99")?;

                let rows2 = tx.query_portal(&portal, 0)?;
                assert_that!(rows2, len(eq(2)));

                drop(portal);
                tx.commit()?;
            }

            let spans = harness.collect_spans();
            let xact = spans.last().or_fail()?;
            verify_that!(
                spans,
                elements_are![
                    // Interleaved SELECT 99 finishes first as a Server sibling under TRANSACTION
                    // using the SET otel.traceparent override + link to TRANSACTION.
                    matches_pattern!(Span {
                        name: eq("SELECT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&vec![0x11u8; 16]),
                        parent_span_id: eq(&vec![0x22u8; 8]),
                        links: elements_are![matches_pattern!(Link {
                            trace_id: eq(&xact.trace_id),
                            span_id: eq(&xact.span_id),
                            ..
                        })],
                        ..
                    }),
                    // Portal closes and exports as a Server span under TRANSACTION.
                    matches_pattern!(Span {
                        name: eq("SELECT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&xact.trace_id),
                        parent_span_id: eq(&xact.span_id),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("COMMIT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: eq(&xact.trace_id),
                        parent_span_id: eq(&xact.span_id),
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

        // Case 2: Planning error while a portal is suspended emits the error span without marking
        // the idle suspended portal as error.
        {
            let mut tx = harness.client.transaction()?;
            let stmt = tx.prepare("SELECT i FROM generate_series(1, 3) AS i")?;
            let portal = tx.bind(&stmt, &[])?;

            let rows1 = tx.query_portal(&portal, 1)?;
            assert_that!(rows1, len(eq(1)));

            verify_that!(tx.simple_query("SELECT 1/0"), err(anything()))?;
            drop(portal);
            tx.rollback()?;
        }

        let abort_spans = harness.collect_spans();
        let abort_xact = abort_spans.last().or_fail()?;
        verify_that!(
            abort_spans,
            unordered_elements_are![
                matches_pattern!(Span {
                    name: eq("postgresql"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: some(eq(&SpanStatus::error(""))),
                    trace_id: eq(&abort_xact.trace_id),
                    parent_span_id: eq(&abort_xact.span_id),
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
                    trace_id: eq(&abort_xact.trace_id),
                    parent_span_id: eq(&abort_xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("ROLLBACK"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    trace_id: eq(&abort_xact.trace_id),
                    parent_span_id: eq(&abort_xact.span_id),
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
        )
    }

    #[pgrx::pg_test]
    fn detached_portal_error_does_not_taint_suspended_portal_or_emit_unstarted_span() -> Result<()>
    {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;

        // Case 1: Interleaved Bind(P1) -> Bind(P2) -> Execute(P1) fails in ExecutorRun -> ROLLBACK.
        // P2 must be detached before P1 runs so P2 is not marked failed and no unstarted
        // "postgresql" error span is emitted.
        {
            let mut tx = harness.client.transaction()?;
            let s1 = tx.prepare("SELECT 1/x FROM generate_series(0, 1) AS g(x)")?;
            let p1 = tx.bind(&s1, &[])?;
            let s2 = tx.prepare("SELECT 2")?;
            let p2 = tx.bind(&s2, &[])?;

            verify_that!(tx.query_portal(&p1, 1), err(anything()))?;
            drop(p2);
            drop(p1);
            tx.rollback()?;
        }

        let interleaved_spans = harness.collect_spans();
        let interleaved_xact = interleaved_spans.last().or_fail()?;
        verify_that!(
            interleaved_spans,
            unordered_elements_are![
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: some(eq(&SpanStatus::error(""))),
                    trace_id: eq(&interleaved_xact.trace_id),
                    parent_span_id: eq(&interleaved_xact.span_id),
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
                    trace_id: eq(&interleaved_xact.trace_id),
                    parent_span_id: eq(&interleaved_xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("ROLLBACK"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    trace_id: eq(&interleaved_xact.trace_id),
                    parent_span_id: eq(&interleaved_xact.span_id),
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

        // Case 2: Detached portal resumes and fails inside SAVEPOINT while STATEMENT_STACK is
        // empty, then recovers with ROLLBACK TO SAVEPOINT -> COMMIT without emitting a bogus
        // unstarted "postgresql" error span.
        {
            let mut tx = harness.client.transaction()?;
            let s1 = tx.prepare("SELECT 1/x FROM generate_series(1, -1, -1) AS g(x)")?;
            let p1 = tx.bind(&s1, &[])?;

            assert_that!(tx.query_portal(&p1, 1)?, len(eq(1)));
            tx.simple_query("SELECT 99")?;
            tx.simple_query("SAVEPOINT s1")?;
            verify_that!(tx.query_portal(&p1, 0), err(anything()))?;
            tx.simple_query("ROLLBACK TO SAVEPOINT s1")?;
            drop(p1);
            tx.commit()?;
        }

        let sp_spans = harness.collect_spans();
        let sp_xact = sp_spans.last().or_fail()?;
        verify_that!(
            sp_spans,
            unordered_elements_are![
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    trace_id: eq(&sp_xact.trace_id),
                    parent_span_id: eq(&sp_xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SAVEPOINT"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    trace_id: eq(&sp_xact.trace_id),
                    parent_span_id: eq(&sp_xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: some(eq(&SpanStatus::error(""))),
                    trace_id: eq(&sp_xact.trace_id),
                    parent_span_id: eq(&sp_xact.span_id),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "22012"
                    ))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("COMMIT"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    trace_id: eq(&sp_xact.trace_id),
                    parent_span_id: eq(&sp_xact.span_id),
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

        // Case 3: Immediate AFTER INSERT trigger error unwinding inside ExecutorFinish_hook.
        harness.simple_query(
            "SET otel.export_traces = off;
             CREATE TEMP TABLE t_aft_err (id int);
             CREATE OR REPLACE FUNCTION fn_aft_err_trig() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 IF NEW.id = 0 THEN
                     RAISE EXCEPTION 'after boom';
                 END IF;
                 RETURN NULL;
             END;
             $$;
             CREATE TRIGGER tr_aft_err AFTER INSERT ON t_aft_err
                 FOR EACH ROW EXECUTE FUNCTION fn_aft_err_trig();",
        )?;
        harness.enable_tracing()?;
        verify_that!(
            harness.simple_query("INSERT INTO t_aft_err VALUES (0)"),
            err(anything())
        )?;

        let aft_spans = harness.collect_spans();
        verify_that!(
            aft_spans,
            elements_are![matches_pattern!(Span {
                name: eq("INSERT"),
                kind: eq(&(SpanKind::Server as i32)),
                status: some(eq(&SpanStatus::error(""))),
                parent_span_id: is_empty(),
                attributes: contains(eq(&KeyValue::new_string(
                    "db.response.status_code",
                    "P0001"
                ))),
                ..
            })]
        )
    }

    #[pgrx::pg_test]
    fn resumed_suspended_portal_preserves_nested_parenting_and_log_correlation() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        harness.simple_query(
            "CREATE OR REPLACE FUNCTION fn_portal_nested(i int) RETURNS int LANGUAGE plpgsql AS $$
             BEGIN
                 PERFORM i;
                 RAISE NOTICE 'portal row %', i;
                 RETURN i;
             END;
             $$;
             SET log_statement = 'none';
             SET log_min_messages = 'notice';",
        )?;

        harness.enable_telemetry("traces,logs")?;
        harness.simple_query("SET otel.trace_nested_statements = 5")?;

        {
            let mut tx = harness.client.transaction()?;
            let stmt = tx.prepare("SELECT fn_portal_nested(i) FROM generate_series(1, 2) AS i")?;
            let portal = tx.bind(&stmt, &[])?;

            assert_that!(tx.query_portal(&portal, 1)?, len(eq(1)));
            tx.simple_query(
                "SELECT 99 /* traceparent='00-11111111111111111111111111111111-2222222222222222-01' */",
            )?;
            assert_that!(tx.query_portal(&portal, 1)?, len(eq(1)));
            assert_that!(tx.query_portal(&portal, 0)?, is_empty());

            drop(portal);
            tx.commit()?;
        }

        let spans = harness.collect_spans();
        let xact = spans.last().or_fail()?;
        let portal_span = spans
            .iter()
            .find(|s| {
                s.kind == SpanKind::Server as i32
                    && s.name == "SELECT"
                    && s.trace_id == xact.trace_id
            })
            .or_fail()?;

        // Nested PERFORM calls from both the initial and resumed Execute runs parent under the
        // portal span (`Internal`), while interleaved `SELECT 99` is a separate `Server` sibling.
        let nested_selects: Vec<&Span> = spans
            .iter()
            .filter(|s| s.kind == SpanKind::Internal as i32 && s.name == "SELECT")
            .collect();
        verify_that!(nested_selects, len(eq(2)))?;
        for child in nested_selects {
            verify_that!(child.trace_id, eq(&portal_span.trace_id))?;
            verify_that!(child.parent_span_id, eq(&portal_span.span_id))?;
        }
        verify_that!(
            spans
                .iter()
                .filter(|s| s.kind == SpanKind::Server as i32 && s.name == "SELECT")
                .count(),
            eq(2)
        )?;
        verify_that!(portal_span.parent_span_id, eq(&xact.span_id))?;

        let logs = harness.collect_logs();
        let notices: Vec<&LogRecord> = logs
            .iter()
            .filter(|l| l.severity_text == "NOTICE")
            .collect();
        verify_that!(notices, len(eq(2)))?;
        for notice in notices {
            verify_that!(notice.trace_id, eq(&portal_span.trace_id))?;
            verify_that!(notice.span_id, eq(&portal_span.span_id))?;
        }

        Ok(())
    }

    #[pgrx::pg_test]
    fn parallel_portal_sets_trace_guc_only_during_executor_run() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        harness.simple_query(cfg_select! {
            any(feature = "pg15") => {
                "SET force_parallel_mode = regress; SET max_parallel_workers_per_gather = 1"
            }
            _ => {
                "SET debug_parallel_query = regress; SET max_parallel_workers_per_gather = 1"
            }
        })?;
        harness.simple_query(
            "CREATE TABLE t_par_portal AS SELECT generate_series(1, 1000) AS id;
             SET otel.trace_parallel_workers = on;",
        )?;
        harness.enable_tracing()?;

        let show_guc = |tx: &mut postgres::Transaction<'_>| -> Result<String> {
            for msg in tx.simple_query("SHOW otel.traceparent")? {
                if let SimpleQueryMessage::Row(row) = msg {
                    return Ok(row.get(0).unwrap_or_default().to_owned());
                }
            }
            Ok(String::new())
        };

        {
            let mut tx = harness.client.transaction()?;
            let stmt = tx.prepare("SELECT count(*) FROM t_par_portal")?;
            let portal = tx.bind(&stmt, &[])?;

            // Binding (`ExecutorStart`) must not populate `otel.traceparent` while idle.
            verify_that!(show_guc(&mut tx)?, eq(""))?;

            assert_that!(tx.query_portal(&portal, 0)?, len(eq(1)));

            // After `ExecutorRun` returns, `otel.traceparent` is clear again.
            verify_that!(show_guc(&mut tx)?, eq(""))?;

            drop(portal);
            tx.commit()?;
        }

        let spans = harness.collect_spans();
        let xact = spans.last().or_fail()?;
        let leader = spans
            .iter()
            .find(|s| s.name == "SELECT" && s.kind == SpanKind::Server as i32)
            .or_fail()?;

        verify_that!(
            spans,
            unordered_elements_are![
                matches_pattern!(Span {
                    name: eq("SHOW"),
                    kind: eq(&(SpanKind::Server as i32)),
                    parent_span_id: eq(&xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SHOW"),
                    kind: eq(&(SpanKind::Server as i32)),
                    parent_span_id: eq(&xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    trace_id: eq(&xact.trace_id),
                    parent_span_id: eq(&xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    status: is_empty(),
                    trace_id: eq(&xact.trace_id),
                    parent_span_id: eq(&leader.span_id),
                    span_id: not(eq(&leader.span_id)),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("COMMIT"),
                    kind: eq(&(SpanKind::Server as i32)),
                    parent_span_id: eq(&xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    kind: eq(&(SpanKind::Server as i32)),
                    parent_span_id: is_empty(),
                    ..
                }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn trace_context_gucs_require_top_level_set() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        let tp = "00-11111111111111111111111111111111-2222222222222222-01";
        harness.simple_query(
            "CREATE FUNCTION fn_set_tp(v text) RETURNS void LANGUAGE plpgsql AS $$ \
             BEGIN EXECUTE format('SET otel.traceparent = %L', v); END $$",
        )?;

        for tracing_on in [false, true] {
            scoped_trace!("tracing_on={tracing_on}");
            if tracing_on {
                harness.enable_tracing()?;
            } else {
                harness.simple_query("SET otel.export_traces = off; SET otel.export_logs = off")?;
            }

            // Top-level SET / RESET work regardless of export flags.
            harness.simple_query(&format!("SET otel.traceparent = '{tp}'"))?;
            harness.simple_query("SET otel.tracestate = 'congo=t61rcWkgMzE'")?;
            harness.simple_query("RESET otel.traceparent")?;
            harness.simple_query("RESET otel.tracestate")?;

            // `SELECT set_config(...)` and `SET` inside `DO` are rejected in both modes.
            for sql in [
                format!("SELECT set_config('otel.traceparent', '{tp}', false)"),
                "SELECT set_config('otel.tracestate', 'congo=t61rcWkgMzE', false)".to_owned(),
                format!("DO $$ BEGIN SET otel.traceparent = '{tp}'; END $$"),
            ] {
                scoped_trace!("{sql}");
                verify_that!(
                    harness.simple_query(&sql),
                    err(predicate(|e: &postgres::Error| {
                        e.as_db_error().and_then(|d| d.detail())
                            == Some("must be set via a top-level SET statement")
                    }))
                )?;
            }

            if tracing_on {
                verify_that!(
                    harness.simple_query(&format!("SELECT fn_set_tp('{tp}')")),
                    err(predicate(|e: &postgres::Error| {
                        e.as_db_error().and_then(|d| d.detail())
                            == Some("must be set via a top-level SET statement")
                    }))
                )?;
                let _ = harness.collect_spans();
            }
        }

        Ok(())
    }

    #[pgrx::pg_test]
    fn startup_trace_context_options_rejected() -> Result<()> {
        let tp = "00-11111111111111111111111111111111-2222222222222222-01";
        for option in [
            format!("-c otel.traceparent={tp}"),
            "-c otel.tracestate=congo=t61rcWkgMzE".to_owned(),
        ] {
            scoped_trace!("option={option}");
            let conn_str: String = pgrx::Spi::get_one_with_args(
                "SELECT format('host=%L port=%L user=%L dbname=%L options=%L', \
                        split_part(current_setting('unix_socket_directories'), ',', 1), \
                        current_setting('port'), current_user, current_database(), $1)",
                &[option.as_str().into()],
            )?
            .expect("connection string");

            verify_that!(
                postgres::Client::connect(&conn_str, postgres::NoTls).map(|_| ()),
                err(predicate(|e: &postgres::Error| {
                    e.as_db_error().and_then(|d| d.detail())
                        == Some("must be set via a top-level SET statement")
                }))
            )?;
        }

        Ok(())
    }
}
