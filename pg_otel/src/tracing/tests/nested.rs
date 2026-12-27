// SPDX-License-Identifier: MIT

use super::*;

#[pgrx::pg_schema]
mod tests {
    use super::*;
    use googletest::prelude::*;

    #[pgrx::pg_test]
    fn nested_default_budget_emits_only_top_level_span() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        harness.simple_query(
            "CREATE OR REPLACE PROCEDURE test_proc_default() LANGUAGE plpgsql AS $$
            BEGIN
                PERFORM 1;
                PERFORM 2;
            END;
            $$;",
        )?;

        harness.enable_tracing()?;
        harness.simple_query("CALL test_proc_default();")?;

        let all_spans = harness.collect_spans();

        verify_that!(all_spans, len(eq(1)))?;
        verify_that!(all_spans[0].name, eq("CALL"))?;
        verify_that!(all_spans[0].kind, eq(SpanKind::Server as i32))?;
        verify_that!(all_spans[0].parent_span_id, is_empty())
    }

    #[pgrx::pg_test]
    fn nested_opt_in_emits_internal_child_spans() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        harness.simple_query(
            "CREATE TEMP TABLE test_items (id int);
            CREATE OR REPLACE PROCEDURE test_proc_opt_in() LANGUAGE plpgsql AS $$
            BEGIN
                INSERT INTO test_items VALUES (1);
                PERFORM count(*) FROM test_items;
            END;
            $$;",
        )?;

        harness.enable_tracing()?;
        harness.simple_query("SET otel.trace_nested_statements = 10")?;
        harness.simple_query("CALL test_proc_opt_in()")?;

        let all_spans = harness.collect_spans();

        verify_that!(all_spans, len(eq(3)))?;

        // Root span is CALL
        let root = all_spans.iter().find(|s| s.name == "CALL").or_fail()?;
        verify_that!(root.kind, eq(SpanKind::Server as i32))?;
        verify_that!(root.parent_span_id, is_empty())?;

        // Child spans are INSERT and SELECT
        let children: Vec<&Span> = all_spans.iter().filter(|s| s.name != "CALL").collect();
        verify_that!(children, len(eq(2)))?;

        for child in children {
            verify_that!(child.kind, eq(SpanKind::Internal as i32))?;
            verify_that!(child.trace_id, eq(&root.trace_id))?;
            verify_that!(child.parent_span_id, eq(&root.span_id))?;
        }

        Ok(())
    }

    #[pgrx::pg_test]
    fn caller_governance_prevents_callee_self_activation() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        harness.simple_query(
            "CREATE OR REPLACE PROCEDURE test_proc_governed() LANGUAGE plpgsql AS $$
            BEGIN
                PERFORM 1;
                PERFORM 2;
            END;
            $$;
            ALTER PROCEDURE test_proc_governed() SET otel.trace_nested_statements = 10;",
        )?;

        harness.enable_tracing()?;
        // Caller has default otel.trace_nested_statements = 0
        harness.simple_query("CALL test_proc_governed();")?;

        let all_spans = harness.collect_spans();

        verify_that!(all_spans, len(eq(1)))?;
        verify_that!(all_spans[0].name, eq("CALL"))?;
        verify_that!(all_spans[0].kind, eq(SpanKind::Server as i32))?;
        verify_that!(all_spans[0].parent_span_id, is_empty())
    }

    #[pgrx::pg_test]
    fn dba_kill_switch_suppresses_all_nested_spans() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        harness.simple_query(
            "CREATE OR REPLACE PROCEDURE test_proc_kill_switch() LANGUAGE plpgsql AS $$
            BEGIN
                PERFORM 1;
                PERFORM 2;
            END;
            $$;",
        )?;

        harness.enable_tracing()?;
        harness.simple_query("SET otel.max_nested_statements = 0")?;
        harness.simple_query("SET otel.trace_nested_statements = 10")?;
        harness.simple_query("CALL test_proc_kill_switch()")?;
        harness.simple_query("SET otel.max_nested_statements = 50")?;

        let all_spans = harness.collect_spans();

        verify_that!(all_spans, len(eq(1)))?;
        verify_that!(all_spans[0].name, eq("CALL"))?;
        verify_that!(all_spans[0].kind, eq(SpanKind::Server as i32))
    }

    #[pgrx::pg_test]
    fn loop_bounding_and_dropped_counter() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;

        // Allocate budget of 3 nested statements, but loop 10 times
        harness.simple_query("SET otel.trace_nested_statements = 3;")?;
        harness.simple_query(
            "DO $$
            BEGIN
                FOR i IN 1..10 LOOP
                    PERFORM 1;
                END LOOP;
            END;
            $$;",
        )?;

        let all_spans = harness.collect_spans();

        verify_that!(all_spans, len(eq(4)))?;

        let root = all_spans.iter().find(|s| s.name == "DO").or_fail()?;
        verify_that!(root.kind, eq(SpanKind::Server as i32))?;
        verify_that!(
            root.attributes,
            contains(eq(&KeyValue::new_int("otel.dropped_child_spans", 7i64)))
        )?;

        let children: Vec<&Span> = all_spans.iter().filter(|s| s.name != "DO").collect();
        verify_that!(children, len(eq(3)))?;
        for child in children {
            verify_that!(child.kind, eq(SpanKind::Internal as i32))?;
            verify_that!(child.parent_span_id, eq(&root.span_id))?;
        }

        Ok(())
    }

    #[pgrx::pg_test]
    fn callee_silencing_preserves_caller_budget() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        harness.simple_query(
            "CREATE OR REPLACE PROCEDURE inner_silenced() LANGUAGE plpgsql AS $$
            BEGIN
                PERFORM 1;
                PERFORM 2;
                PERFORM 3;
            END;
            $$;
            ALTER PROCEDURE inner_silenced() SET otel.trace_nested_statements = 0;

            CREATE OR REPLACE PROCEDURE outer_proc() LANGUAGE plpgsql AS $$
            BEGIN
                PERFORM 100;
                CALL inner_silenced();
                PERFORM 200;
            END;
            $$;",
        )?;

        harness.enable_tracing()?;
        harness.simple_query("SET otel.trace_nested_statements = 10")?;
        harness.simple_query("CALL outer_proc()")?;

        let all_spans = harness.collect_spans();

        // Expected spans:
        // 1. CALL outer_proc() [Server]
        // 2. SELECT 100 [Internal]
        // 3. CALL inner_silenced() [Internal]
        // (statements inside inner_silenced are silenced, 0 spans)
        // 4. SELECT 200 [Internal]
        verify_that!(all_spans, len(eq(4)))?;

        let outer = all_spans
            .iter()
            .find(|s| s.name == "CALL" && s.kind == SpanKind::Server as i32)
            .or_fail()?;
        let inner_call = all_spans
            .iter()
            .find(|s| s.name == "CALL" && s.kind == SpanKind::Internal as i32)
            .or_fail()?;
        verify_that!(inner_call.parent_span_id, eq(&outer.span_id))?;

        let selects: Vec<&Span> = all_spans.iter().filter(|s| s.name == "SELECT").collect();
        verify_that!(selects, len(eq(2)))?;
        for s in selects {
            verify_that!(s.parent_span_id, eq(&outer.span_id))?;
        }

        Ok(())
    }

    #[pgrx::pg_test]
    fn callee_sub_budget_preserves_caller_budget() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        harness.simple_query(
            "CREATE OR REPLACE PROCEDURE inner_capped() LANGUAGE plpgsql AS $$
            BEGIN
                PERFORM 1;
                PERFORM 2;
                PERFORM 3;
                PERFORM 4;
            END;
            $$;
            ALTER PROCEDURE inner_capped() SET otel.trace_nested_statements = 2;

            CREATE OR REPLACE PROCEDURE outer_with_capped() LANGUAGE plpgsql AS $$
            BEGIN
                PERFORM 100;
                CALL inner_capped();
                PERFORM 200;
            END;
            $$;",
        )?;

        harness.enable_tracing()?;

        // Case 1: Top-level CALL to a procedure that narrows the session budget (10 -> 2).
        // Expected spans:
        // 1. CALL inner_capped() [Server]
        // 2. SELECT 1 [Internal]
        // 3. SELECT 2 [Internal]
        // (SELECT 3 and SELECT 4 are dropped)
        harness.simple_query("SET otel.trace_nested_statements = 10")?;
        harness.simple_query("CALL inner_capped()")?;

        let top_spans = harness.collect_spans();
        verify_that!(top_spans, len(eq(3)))?;

        // Case 2: Nested CALL to inner_capped() inside outer_with_capped() with caller budget = 5.
        // Expected spans (6 total: 1 root + 5 nested):
        // 1. CALL outer_with_capped() [Server]
        // 2. SELECT 100 [Internal, parent = outer]
        // 3. CALL inner_capped() [Internal, parent = outer]
        // 4. SELECT 1 [Internal, parent = inner]
        // 5. SELECT 2 [Internal, parent = inner]
        // (SELECT 3 and SELECT 4 inside inner_capped are dropped by inner_capped's cap of 2,
        //  preserving 1 remaining budget for outer_with_capped)
        // 6. SELECT 200 [Internal, parent = outer]
        harness.simple_query("SET otel.trace_nested_statements = 5")?;
        harness.simple_query("CALL outer_with_capped()")?;

        let all_spans = harness.collect_spans();
        verify_that!(all_spans, len(eq(6)))?;

        let outer = all_spans
            .iter()
            .find(|s| s.name == "CALL" && s.kind == SpanKind::Server as i32)
            .or_fail()?;
        let inner_call = all_spans
            .iter()
            .find(|s| s.name == "CALL" && s.kind == SpanKind::Internal as i32)
            .or_fail()?;
        verify_that!(inner_call.parent_span_id, eq(&outer.span_id))?;

        let outer_selects: Vec<&Span> = all_spans
            .iter()
            .filter(|s| s.name == "SELECT" && s.parent_span_id == outer.span_id)
            .collect();
        verify_that!(outer_selects, len(eq(2)))?;

        let inner_selects: Vec<&Span> = all_spans
            .iter()
            .filter(|s| s.name == "SELECT" && s.parent_span_id == inner_call.span_id)
            .collect();
        verify_that!(inner_selects, len(eq(2)))?;

        Ok(())
    }

    #[pgrx::pg_test]
    fn trigger_execution_detects_trigger_attribute() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        harness.simple_query(
            "CREATE TEMP TABLE audit_log (msg text);
            CREATE TEMP TABLE main_table (id int);

            CREATE OR REPLACE FUNCTION trig_func() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN
                INSERT INTO audit_log VALUES ('inserted ' || NEW.id);
                RETURN NEW;
            END;
            $$;

            CREATE TRIGGER after_insert_trig
            AFTER INSERT ON main_table
            FOR EACH ROW EXECUTE FUNCTION trig_func();",
        )?;

        harness.enable_tracing()?;
        harness.simple_query("SET otel.trace_nested_statements = 5")?;
        harness.simple_query("INSERT INTO main_table VALUES (42)")?;

        let all_spans = harness.collect_spans();

        verify_that!(all_spans, len(eq(2)))?;

        let root = all_spans
            .iter()
            .find(|s| s.kind == SpanKind::Server as i32)
            .or_fail()?;
        verify_that!(root.name, eq("INSERT"))?;

        let trigger_span = all_spans
            .iter()
            .find(|s| s.kind == SpanKind::Internal as i32)
            .or_fail()?;
        verify_that!(trigger_span.name, eq("INSERT"))?;
        verify_that!(trigger_span.parent_span_id, eq(&root.span_id))?;
        verify_that!(
            trigger_span.attributes,
            contains(eq(&KeyValue::new_bool("db.postgresql.trigger", true)))
        )
    }

    #[pgrx::pg_test]
    fn nested_notice_correlates_with_active_span() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        harness.simple_query(
            "CREATE OR REPLACE PROCEDURE proc_with_notice() LANGUAGE plpgsql AS $$
            BEGIN
                RAISE NOTICE 'notice from nested procedure';
            END;
            $$;
            SET log_statement = 'none';
            SET log_min_messages = 'notice';",
        )?;

        harness.enable_telemetry("traces,logs")?;
        harness.simple_query("SET otel.trace_nested_statements = 5")?;
        harness.simple_query("CALL proc_with_notice()")?;

        let all_spans = harness.collect_spans();
        verify_that!(all_spans, len(eq(1)))?;
        let proc_span = &all_spans[0];
        verify_that!(proc_span.name, eq("CALL"))?;

        let logs = harness.collect_logs();
        verify_that!(logs, len(eq(1)))?;
        let notice_log = &logs[0];

        verify_that!(
            notice_log.body,
            eq(&Some(AnyValue::new_string("notice from nested procedure")))
        )?;
        verify_that!(notice_log.trace_id, eq(&proc_span.trace_id))?;
        verify_that!(notice_log.span_id, eq(&proc_span.span_id))?;

        Ok(())
    }

    #[pgrx::pg_test]
    fn nested_parallel_query_child_spans() -> Result<()> {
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
            "CREATE TABLE t_par_nested AS SELECT generate_series(1, 1000) AS id;
            CREATE OR REPLACE PROCEDURE proc_parallel() LANGUAGE plpgsql AS $$
            BEGIN
                PERFORM count(*) FROM t_par_nested;
            END;
            $$;",
        )?;

        harness.simple_query("SET otel.trace_parallel_workers = on")?;
        harness.enable_tracing()?;

        // Case 1: With nested statement budget enabled (CALL -> nested SELECT -> parallel worker SELECT)
        harness.simple_query("SET otel.trace_nested_statements = 10")?;
        harness.simple_query(
            "CALL proc_parallel() /* traceparent='00-11111111111111111111111111111111-2222222222222222-01',tracestate='rojo=1' */",
        )?;

        let all_spans = harness.collect_spans();
        verify_that!(all_spans, len(eq(3)))?;

        let call_span = all_spans.iter().find(|s| s.name == "CALL").or_fail()?;
        let nested_select_span = all_spans
            .iter()
            .find(|s| s.name == "SELECT" && s.parent_span_id == call_span.span_id)
            .or_fail()?;

        verify_that!(
            all_spans,
            unordered_elements_are![
                matches_pattern!(Span {
                    name: eq("CALL"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    trace_id: eq(&vec![0x11u8; 16]),
                    parent_span_id: eq(&vec![0x22u8; 8]),
                    trace_state: eq("rojo=1"),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    status: is_empty(),
                    trace_id: eq(&vec![0x11u8; 16]),
                    span_id: eq(&nested_select_span.span_id),
                    parent_span_id: eq(&call_span.span_id),
                    trace_state: eq("rojo=1"),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    status: is_empty(),
                    trace_id: eq(&vec![0x11u8; 16]),
                    span_id: not(eq(&nested_select_span.span_id)),
                    parent_span_id: eq(&nested_select_span.span_id),
                    trace_state: eq("rojo=1"),
                    ..
                }),
            ]
        )?;

        // Case 2: With nested statement budget = 0 (CALL -> parallel worker SELECT)
        harness.simple_query("SET otel.trace_nested_statements = 0")?;
        harness.simple_query(
            "CALL proc_parallel() /* traceparent='00-33333333333333333333333333333333-4444444444444444-01',tracestate='congo=2' */",
        )?;

        let all_spans = harness.collect_spans();
        verify_that!(all_spans, len(eq(2)))?;

        let call_span = all_spans.iter().find(|s| s.name == "CALL").or_fail()?;

        verify_that!(
            all_spans,
            unordered_elements_are![
                matches_pattern!(Span {
                    name: eq("CALL"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    trace_id: eq(&vec![0x33u8; 16]),
                    parent_span_id: eq(&vec![0x44u8; 8]),
                    trace_state: eq("congo=2"),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    status: is_empty(),
                    trace_id: eq(&vec![0x33u8; 16]),
                    span_id: not(eq(&call_span.span_id)),
                    parent_span_id: eq(&call_span.span_id),
                    trace_state: eq("congo=2"),
                    ..
                }),
            ]
        )?;

        Ok(())
    }

    #[pgrx::pg_test]
    fn nested_context_is_immutable() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        harness.simple_query(
            "CREATE OR REPLACE PROCEDURE proc_set_traceparent() LANGUAGE plpgsql AS $$
            BEGIN
                SET otel.traceparent = '00-33333333333333333333333333333333-4444444444444444-01';
            END;
            $$;
            CREATE OR REPLACE PROCEDURE proc_set_tracestate() LANGUAGE plpgsql AS $$
            BEGIN
                SET otel.tracestate = 'congo=2';
            END;
            $$;
            CREATE OR REPLACE PROCEDURE proc_comment_override() LANGUAGE plpgsql AS $$
            BEGIN
                PERFORM 1 /* traceparent='00-33333333333333333333333333333333-4444444444444444-01',tracestate='congo=2' */;
            END;
            $$;",
        )?;

        harness.enable_tracing()?;

        // Persisting otel.traceparent or otel.tracestate via ALTER PROCEDURE or ALTER SYSTEM must error
        for alter_sql in [
            "ALTER PROCEDURE proc_comment_override() SET otel.traceparent = '00-33333333333333333333333333333333-4444444444444444-01'",
            "ALTER PROCEDURE proc_comment_override() SET otel.tracestate = 'congo=2'",
            "ALTER SYSTEM SET otel.traceparent = '00-33333333333333333333333333333333-4444444444444444-01'",
            "ALTER SYSTEM SET otel.tracestate = 'congo=2'",
        ] {
            verify_that!(
                harness.simple_query(alter_sql),
                err(predicate(|e: &postgres::Error| {
                    e.code() == Some(&postgres::error::SqlState::INVALID_PARAMETER_VALUE)
                }))
            )?;
            let name = if alter_sql.starts_with("ALTER SYSTEM") {
                "ALTER SYSTEM"
            } else {
                "ALTER PROCEDURE"
            };
            let spans = harness.collect_spans();
            verify_that!(
                spans,
                elements_are![matches_pattern!(Span {
                    name: eq(name),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: some(eq(&SpanStatus::error(""))),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "22023"
                    ))),
                    ..
                })]
            )?;
        }

        // Mutating otel.traceparent or otel.tracestate inside a procedure must error
        // without leaking context to subsequent top-level queries
        for call_sql in [
            "CALL proc_set_traceparent() /* traceparent='00-11111111111111111111111111111111-2222222222222222-01',tracestate='rojo=1' */",
            "CALL proc_set_tracestate() /* traceparent='00-11111111111111111111111111111111-2222222222222222-01',tracestate='rojo=1' */",
        ] {
            verify_that!(harness.simple_query(call_sql), err(anything()))?;
            harness.simple_query("SELECT 1")?;

            let spans = harness.collect_spans();
            verify_that!(
                spans,
                elements_are![
                    matches_pattern!(Span {
                        name: eq("CALL"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: some(eq(&SpanStatus::error(""))),
                        trace_id: eq(&vec![0x11u8; 16]),
                        parent_span_id: eq(&vec![0x22u8; 8]),
                        trace_state: eq("rojo=1"),
                        attributes: contains(eq(&KeyValue::new_string(
                            "db.response.status_code",
                            "22023"
                        ))),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("SELECT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        status: is_empty(),
                        trace_id: not(eq(&vec![0x33u8; 16])),
                        parent_span_id: is_empty(),
                        trace_state: eq(""),
                        ..
                    }),
                ]
            )?;
        }

        // SQLCommenter headers on nested statements are ignored and keep the caller's context
        harness.simple_query("SET otel.trace_nested_statements = 10")?;
        harness.simple_query(
            "CALL proc_comment_override() /* traceparent='00-11111111111111111111111111111111-2222222222222222-01',tracestate='rojo=1' */",
        )?;

        let spans = harness.collect_spans();
        let call_span = spans.iter().find(|s| s.name == "CALL").or_fail()?;
        verify_that!(
            spans,
            unordered_elements_are![
                matches_pattern!(Span {
                    name: eq("CALL"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    trace_id: eq(&vec![0x11u8; 16]),
                    parent_span_id: eq(&vec![0x22u8; 8]),
                    trace_state: eq("rojo=1"),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    status: is_empty(),
                    trace_id: eq(&vec![0x11u8; 16]),
                    parent_span_id: eq(&call_span.span_id),
                    trace_state: eq("rojo=1"),
                    links: is_empty(),
                    ..
                }),
            ]
        )?;

        Ok(())
    }

    #[pgrx::pg_test]
    fn function_silencing_preserves_enclosing_select_budget() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        harness.simple_query(
            "CREATE OR REPLACE FUNCTION inner_silenced_fn() RETURNS int LANGUAGE plpgsql
            SET otel.trace_nested_statements = 0
            AS $$
            BEGIN
                PERFORM 1;
                PERFORM 2;
                RETURN 1;
            END;
            $$;

            CREATE OR REPLACE FUNCTION inner_normal_fn() RETURNS int LANGUAGE plpgsql AS $$
            BEGIN
                PERFORM 10;
                RETURN 2;
            END;
            $$;",
        )?;

        harness.enable_tracing()?;
        harness.simple_query("SET otel.trace_nested_statements = 10")?;

        // Case 1: Top-level SELECT calls a silenced function before a normal sibling function.
        harness.simple_query("SELECT inner_silenced_fn(), inner_normal_fn()")?;

        let all_spans = harness.collect_spans();
        verify_that!(all_spans, len(eq(2)))?;

        let root = all_spans
            .iter()
            .find(|s| s.kind == SpanKind::Server as i32)
            .or_fail()?;
        verify_that!(root.name, eq("SELECT"))?;

        let child = all_spans
            .iter()
            .find(|s| s.kind == SpanKind::Internal as i32)
            .or_fail()?;
        verify_that!(child.name, eq("SELECT"))?;
        verify_that!(child.parent_span_id, eq(&root.span_id))?;

        // Case 2: Nested PERFORM (depth 2) calls a silenced function before a normal sibling.
        harness
            .simple_query("DO $$ BEGIN PERFORM inner_silenced_fn(), inner_normal_fn(); END $$;")?;

        let do_spans = harness.collect_spans();
        verify_that!(do_spans, len(eq(3)))?;

        let do_root = do_spans.iter().find(|s| s.name == "DO").or_fail()?;
        let do_perform = do_spans
            .iter()
            .find(|s| s.name == "SELECT" && s.parent_span_id == do_root.span_id)
            .or_fail()?;
        let normal_child = do_spans
            .iter()
            .find(|s| s.name == "SELECT" && s.parent_span_id == do_perform.span_id)
            .or_fail()?;
        verify_that!(normal_child.kind, eq(SpanKind::Internal as i32))?;

        Ok(())
    }

    #[pgrx::pg_test]
    fn function_sub_budget_preserves_enclosing_select_budget() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        harness.simple_query(
            "CREATE OR REPLACE FUNCTION inner_capped_fn() RETURNS int LANGUAGE plpgsql
            SET otel.trace_nested_statements = 2
            AS $$
            BEGIN
                PERFORM 1;
                PERFORM 2;
                PERFORM 3;
                RETURN 1;
            END;
            $$;

            CREATE OR REPLACE FUNCTION inner_capped_one_fn() RETURNS int LANGUAGE plpgsql
            SET otel.trace_nested_statements = 2
            AS $$
            BEGIN
                PERFORM 1;
                RETURN 1;
            END;
            $$;

            CREATE OR REPLACE FUNCTION inner_normal_for_capped_fn() RETURNS int LANGUAGE plpgsql AS $$
            BEGIN
                PERFORM 10;
                RETURN 2;
            END;
            $$;",
        )?;

        harness.enable_tracing()?;

        // Case 1: Sub-budgeted function uses 2 of session budget 10, leaving room for sibling.
        harness.simple_query("SET otel.trace_nested_statements = 10")?;
        harness.simple_query("SELECT inner_capped_fn(), inner_normal_for_capped_fn()")?;

        let all_spans = harness.collect_spans();
        verify_that!(all_spans, len(eq(4)))?;

        let root = all_spans
            .iter()
            .find(|s| s.kind == SpanKind::Server as i32)
            .or_fail()?;
        let children: Vec<&Span> = all_spans
            .iter()
            .filter(|s| s.kind == SpanKind::Internal as i32)
            .collect();
        verify_that!(children, len(eq(3)))?;
        for child in children {
            verify_that!(child.parent_span_id, eq(&root.span_id))?;
        }

        // Case 2: Session budget (2) matches the callee's local SET value (2); each call
        // restores its unspent caller budget on exit rather than reusing the exhausted cap.
        harness.simple_query("SET otel.trace_nested_statements = 2")?;
        harness.simple_query("SELECT inner_capped_one_fn(), inner_capped_fn()")?;

        let matched_spans = harness.collect_spans();
        verify_that!(matched_spans, len(eq(3)))?;

        let matched_root = matched_spans
            .iter()
            .find(|s| s.kind == SpanKind::Server as i32)
            .or_fail()?;
        let matched_children: Vec<&Span> = matched_spans
            .iter()
            .filter(|s| s.kind == SpanKind::Internal as i32)
            .collect();
        verify_that!(matched_children, len(eq(2)))?;
        for child in matched_children {
            verify_that!(child.parent_span_id, eq(&matched_root.span_id))?;
        }

        Ok(())
    }

    #[pgrx::pg_test]
    fn cursor_lifecycle_pairs_declare_and_executor_spans() -> Result<()> {
        let mut harness = TracingHarness::new()?;

        for sqls in [
            &[
                "BEGIN",
                "DECLARE c CURSOR FOR SELECT 1",
                "FETCH 1 FROM c",
                "CLOSE c",
                "COMMIT",
            ][..],
            &["BEGIN; DECLARE c CURSOR FOR SELECT 1; FETCH 1 FROM c; CLOSE c; COMMIT"][..],
        ] {
            scoped_trace!("{sqls:?}");

            harness.enable_tracing()?;
            harness.simple_query("SET otel.trace_nested_statements = 5")?;
            for sql in sqls {
                harness.client.batch_execute(sql)?;
            }

            let spans = harness.collect_spans();
            let xact_span = spans.last().or_fail()?;
            let declare_span = spans
                .iter()
                .find(|s| s.name == "DECLARE CURSOR")
                .or_fail()?;

            verify_that!(
                spans,
                elements_are![
                    matches_pattern!(Span {
                        name: eq("DECLARE CURSOR"),
                        kind: eq(&(SpanKind::Server as i32)),
                        trace_id: eq(&xact_span.trace_id),
                        parent_span_id: eq(&xact_span.span_id),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("FETCH"),
                        kind: eq(&(SpanKind::Server as i32)),
                        trace_id: eq(&xact_span.trace_id),
                        parent_span_id: eq(&xact_span.span_id),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("SELECT"),
                        kind: eq(&(SpanKind::Internal as i32)),
                        trace_id: eq(&xact_span.trace_id),
                        parent_span_id: eq(&declare_span.span_id),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("CLOSE CURSOR"),
                        kind: eq(&(SpanKind::Server as i32)),
                        trace_id: eq(&xact_span.trace_id),
                        parent_span_id: eq(&xact_span.span_id),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("COMMIT"),
                        kind: eq(&(SpanKind::Server as i32)),
                        trace_id: eq(&xact_span.trace_id),
                        parent_span_id: eq(&xact_span.span_id),
                        ..
                    }),
                    matches_pattern!(Span {
                        name: eq("TRANSACTION"),
                        kind: eq(&(SpanKind::Server as i32)),
                        parent_span_id: is_empty(),
                        ..
                    }),
                ]
            )?;
        }

        // Without nested budget, DECLARE finishes promptly and records the dropped cursor SELECT.
        harness.enable_tracing()?;
        harness.simple_query("SET otel.trace_nested_statements = 0")?;
        harness.simple_query(
            "BEGIN; DECLARE c CURSOR FOR SELECT 1; FETCH 1 FROM c; CLOSE c; COMMIT",
        )?;

        let spans = harness.collect_spans();
        let xact_span = spans.last().or_fail()?;
        verify_that!(
            spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("DECLARE CURSOR"),
                    kind: eq(&(SpanKind::Server as i32)),
                    trace_id: eq(&xact_span.trace_id),
                    parent_span_id: eq(&xact_span.span_id),
                    attributes: contains(eq(&KeyValue::new_int("otel.dropped_child_spans", 1i64))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("FETCH"),
                    kind: eq(&(SpanKind::Server as i32)),
                    trace_id: eq(&xact_span.trace_id),
                    parent_span_id: eq(&xact_span.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("CLOSE CURSOR"),
                    kind: eq(&(SpanKind::Server as i32)),
                    trace_id: eq(&xact_span.trace_id),
                    parent_span_id: eq(&xact_span.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("COMMIT"),
                    kind: eq(&(SpanKind::Server as i32)),
                    trace_id: eq(&xact_span.trace_id),
                    parent_span_id: eq(&xact_span.span_id),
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
    fn interleaved_cursors_close_non_lifo() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;
        harness.simple_query("SET otel.trace_nested_statements = 5")?;

        harness.simple_query("BEGIN")?;
        harness.simple_query("DECLARE c1 CURSOR FOR SELECT 1")?;
        harness.simple_query("DECLARE c2 CURSOR FOR SELECT 2")?;
        harness.simple_query("FETCH 1 FROM c1")?;
        harness.simple_query("FETCH 1 FROM c2")?;
        harness.simple_query("CLOSE c1")?;
        harness.simple_query("CLOSE c2")?;
        harness.simple_query("COMMIT")?;

        let spans = harness.collect_spans();
        let xact_span = spans.last().or_fail()?;
        let declares: Vec<&Span> = spans
            .iter()
            .filter(|s| s.name == "DECLARE CURSOR")
            .collect();
        verify_that!(declares, len(eq(2)))?;
        let d1 = declares[0];
        let d2 = declares[1];

        verify_that!(
            spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("DECLARE CURSOR"),
                    kind: eq(&(SpanKind::Server as i32)),
                    trace_id: eq(&xact_span.trace_id),
                    parent_span_id: eq(&xact_span.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("DECLARE CURSOR"),
                    kind: eq(&(SpanKind::Server as i32)),
                    trace_id: eq(&xact_span.trace_id),
                    parent_span_id: eq(&xact_span.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("FETCH"),
                    kind: eq(&(SpanKind::Server as i32)),
                    trace_id: eq(&xact_span.trace_id),
                    parent_span_id: eq(&xact_span.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("FETCH"),
                    kind: eq(&(SpanKind::Server as i32)),
                    trace_id: eq(&xact_span.trace_id),
                    parent_span_id: eq(&xact_span.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    trace_id: eq(&xact_span.trace_id),
                    parent_span_id: eq(&d1.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("CLOSE CURSOR"),
                    kind: eq(&(SpanKind::Server as i32)),
                    trace_id: eq(&xact_span.trace_id),
                    parent_span_id: eq(&xact_span.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    trace_id: eq(&xact_span.trace_id),
                    parent_span_id: eq(&d2.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("CLOSE CURSOR"),
                    kind: eq(&(SpanKind::Server as i32)),
                    trace_id: eq(&xact_span.trace_id),
                    parent_span_id: eq(&xact_span.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("COMMIT"),
                    kind: eq(&(SpanKind::Server as i32)),
                    trace_id: eq(&xact_span.trace_id),
                    parent_span_id: eq(&xact_span.span_id),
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
    fn open_cursor_cleanup_on_transaction_and_savepoint_abort() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;
        harness.simple_query("SET otel.trace_nested_statements = 5")?;

        // Case 1: Open cursor on top-level transaction abort cleans up without ExecutorEnd and
        // does not suppress `emit_unstarted_error` for subsequent planning errors.
        harness.simple_query("BEGIN")?;
        harness.simple_query("DECLARE c CURSOR FOR SELECT 1")?;
        verify_that!(harness.simple_query("SELECT 1/0"), err(anything()))?;
        harness.simple_query("ROLLBACK")?;

        let abort_spans = harness.collect_spans();
        let xact_span = abort_spans.last().or_fail()?;
        let declare_span = abort_spans
            .iter()
            .find(|s| s.name == "DECLARE CURSOR")
            .or_fail()?;

        verify_that!(
            abort_spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("DECLARE CURSOR"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    trace_id: eq(&xact_span.trace_id),
                    parent_span_id: eq(&xact_span.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    status: is_empty(),
                    trace_id: eq(&xact_span.trace_id),
                    parent_span_id: eq(&declare_span.span_id),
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
                    parent_span_id: is_empty(),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "22012"
                    ))),
                    ..
                }),
            ]
        )?;

        harness.simple_query("SELECT 1")?;
        let next_spans = harness.collect_spans();
        verify_that!(
            next_spans,
            elements_are![matches_pattern!(Span {
                name: eq("SELECT"),
                kind: eq(&(SpanKind::Server as i32)),
                parent_span_id: is_empty(),
                ..
            })]
        )?;

        // Case 2: Savepoint abort closes the cursor declared inside the savepoint while
        // preserving the cursor declared in the enclosing transaction until `CLOSE`.
        harness.simple_query("BEGIN")?;
        harness.simple_query("DECLARE c CURSOR FOR SELECT 1")?;
        harness.simple_query("SAVEPOINT s1")?;
        harness.simple_query("DECLARE c2 CURSOR FOR SELECT 2")?;
        verify_that!(harness.simple_query("SELECT 1/0"), err(anything()))?;
        harness.simple_query("ROLLBACK TO s1")?;
        harness.simple_query("FETCH 1 FROM c")?;
        harness.simple_query("CLOSE c")?;
        harness.simple_query("COMMIT")?;

        let sp_spans = harness.collect_spans();
        let sp_xact = sp_spans.last().or_fail()?;
        let sp_declares: Vec<&Span> = sp_spans
            .iter()
            .filter(|s| s.name == "DECLARE CURSOR")
            .collect();
        verify_that!(sp_declares, len(eq(2)))?;
        let d_outer = sp_declares[0];
        let d_inner = sp_declares[1];

        verify_that!(
            sp_spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("DECLARE CURSOR"),
                    trace_id: eq(&sp_xact.trace_id),
                    parent_span_id: eq(&sp_xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SAVEPOINT"),
                    trace_id: eq(&sp_xact.trace_id),
                    parent_span_id: eq(&sp_xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("DECLARE CURSOR"),
                    trace_id: eq(&sp_xact.trace_id),
                    parent_span_id: eq(&sp_xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    trace_id: eq(&sp_xact.trace_id),
                    parent_span_id: eq(&d_inner.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("postgresql"),
                    status: some(eq(&SpanStatus::error(""))),
                    trace_id: eq(&sp_xact.trace_id),
                    parent_span_id: eq(&sp_xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("FETCH"),
                    trace_id: eq(&sp_xact.trace_id),
                    parent_span_id: eq(&sp_xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    trace_id: eq(&sp_xact.trace_id),
                    parent_span_id: eq(&d_outer.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("CLOSE CURSOR"),
                    trace_id: eq(&sp_xact.trace_id),
                    parent_span_id: eq(&sp_xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("COMMIT"),
                    trace_id: eq(&sp_xact.trace_id),
                    parent_span_id: eq(&sp_xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("TRANSACTION"),
                    parent_span_id: is_empty(),
                    ..
                }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn cursor_fetch_error_marks_failing_cursor_only() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.enable_tracing()?;
        harness.simple_query("SET otel.trace_nested_statements = 5")?;

        // Case 1: FETCH failing inside a transaction marks only the failing cursor, leaving the
        // unrelated idle cursor unmarked.
        harness.simple_query("BEGIN")?;
        harness.simple_query(
            "DECLARE c_bad CURSOR FOR SELECT 1/x FROM generate_series(0, 1) AS g(x)",
        )?;
        harness.simple_query("DECLARE c_idle CURSOR FOR SELECT 2")?;
        verify_that!(harness.simple_query("FETCH 1 FROM c_bad"), err(anything()))?;
        harness.simple_query("ROLLBACK")?;

        let tx_spans = harness.collect_spans();
        let tx_xact = tx_spans.last().or_fail()?;
        let tx_declares: Vec<&Span> = tx_spans
            .iter()
            .filter(|s| s.name == "DECLARE CURSOR")
            .collect();
        verify_that!(tx_declares, len(eq(2)))?;
        let d_bad = tx_declares[0];
        let d_idle = tx_declares[1];

        verify_that!(
            tx_spans,
            unordered_elements_are![
                matches_pattern!(Span {
                    name: eq("DECLARE CURSOR"),
                    status: is_empty(),
                    trace_id: eq(&tx_xact.trace_id),
                    parent_span_id: eq(&tx_xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("DECLARE CURSOR"),
                    status: is_empty(),
                    trace_id: eq(&tx_xact.trace_id),
                    parent_span_id: eq(&tx_xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("FETCH"),
                    status: some(eq(&SpanStatus::error(""))),
                    trace_id: eq(&tx_xact.trace_id),
                    parent_span_id: eq(&tx_xact.span_id),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "22012"
                    ))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    status: some(eq(&SpanStatus::error(""))),
                    trace_id: eq(&tx_xact.trace_id),
                    parent_span_id: eq(&d_bad.span_id),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "22012"
                    ))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    status: is_empty(),
                    trace_id: eq(&tx_xact.trace_id),
                    parent_span_id: eq(&d_idle.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("ROLLBACK"),
                    status: is_empty(),
                    trace_id: eq(&tx_xact.trace_id),
                    parent_span_id: eq(&tx_xact.span_id),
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

        // Case 2: FETCH failing inside SAVEPOINT on an outer cursor marks and closes that cursor
        // on savepoint abort while preserving the second outer cursor until CLOSE.
        harness.simple_query("BEGIN")?;
        harness.simple_query(
            "DECLARE c_bad CURSOR FOR SELECT 1/x FROM generate_series(0, 1) AS g(x)",
        )?;
        harness.simple_query("DECLARE c_idle CURSOR FOR SELECT 2")?;
        harness.simple_query("SAVEPOINT s1")?;
        verify_that!(harness.simple_query("FETCH 1 FROM c_bad"), err(anything()))?;
        harness.simple_query("ROLLBACK TO s1")?;
        harness.simple_query("FETCH 1 FROM c_idle")?;
        harness.simple_query("CLOSE c_idle")?;
        harness.simple_query("COMMIT")?;

        let sp_spans = harness.collect_spans();
        let sp_xact = sp_spans.last().or_fail()?;
        let sp_declares: Vec<&Span> = sp_spans
            .iter()
            .filter(|s| s.name == "DECLARE CURSOR")
            .collect();
        verify_that!(sp_declares, len(eq(2)))?;
        let sp_bad = sp_declares[0];
        let sp_idle = sp_declares[1];

        verify_that!(
            sp_spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("DECLARE CURSOR"),
                    parent_span_id: eq(&sp_xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("DECLARE CURSOR"),
                    parent_span_id: eq(&sp_xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SAVEPOINT"),
                    parent_span_id: eq(&sp_xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("FETCH"),
                    status: some(eq(&SpanStatus::error(""))),
                    parent_span_id: eq(&sp_xact.span_id),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "22012"
                    ))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    status: some(eq(&SpanStatus::error(""))),
                    parent_span_id: eq(&sp_bad.span_id),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "22012"
                    ))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("FETCH"),
                    status: is_empty(),
                    parent_span_id: eq(&sp_xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    status: is_empty(),
                    parent_span_id: eq(&sp_idle.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("CLOSE CURSOR"),
                    status: is_empty(),
                    parent_span_id: eq(&sp_xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("COMMIT"),
                    status: is_empty(),
                    parent_span_id: eq(&sp_xact.span_id),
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

        // Case 3: WITH HOLD cursor failing during COMMIT materialization marks the cursor SELECT,
        // COMMIT, and TRANSACTION with 22012.
        harness.simple_query("BEGIN")?;
        harness.simple_query(
            "DECLARE c_hold_err CURSOR WITH HOLD FOR SELECT 1/x FROM generate_series(0, 1) AS g(x)",
        )?;
        verify_that!(harness.simple_query("COMMIT"), err(anything()))?;

        let hold_spans = harness.collect_spans();
        let hold_xact = hold_spans.last().or_fail()?;
        let hold_declare = hold_spans
            .iter()
            .find(|s| s.name == "DECLARE CURSOR")
            .or_fail()?;
        verify_that!(
            hold_spans,
            unordered_elements_are![
                matches_pattern!(Span {
                    name: eq("DECLARE CURSOR"),
                    status: is_empty(),
                    parent_span_id: eq(&hold_xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("COMMIT"),
                    status: some(eq(&SpanStatus::error(""))),
                    parent_span_id: eq(&hold_xact.span_id),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "22012"
                    ))),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    status: some(eq(&SpanStatus::error(""))),
                    parent_span_id: eq(&hold_declare.span_id),
                    attributes: contains(eq(&KeyValue::new_string(
                        "db.response.status_code",
                        "22012"
                    ))),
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
        )
    }

    #[pgrx::pg_test]
    fn caught_plpgsql_exception_preserves_outer_statement_and_budget() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.simple_query(
            "CREATE TEMP TABLE t_exc (value int);
             INSERT INTO t_exc VALUES (0);
             CREATE FUNCTION fn_exc_catch() RETURNS int LANGUAGE plpgsql AS $$
             BEGIN
                 PERFORM 1 / value FROM t_exc;
                 RETURN 0;
             EXCEPTION WHEN division_by_zero THEN
                 PERFORM 1;
                 RETURN 99;
             END;
             $$;",
        )?;

        harness.enable_tracing()?;

        // Case 1: Outer SELECT survives caught exception and keeps post-exception PERFORM nested.
        harness.simple_query("SET otel.trace_nested_statements = 10")?;
        harness.simple_query("SELECT fn_exc_catch()")?;

        let spans = harness.collect_spans();
        let outer = spans
            .iter()
            .find(|s| s.kind == SpanKind::Server as i32)
            .or_fail()?;
        verify_that!(
            spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    status: some(eq(&SpanStatus::error(""))),
                    trace_id: eq(&outer.trace_id),
                    parent_span_id: eq(&outer.span_id),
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
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    parent_span_id: is_empty(),
                    ..
                }),
            ]
        )?;

        // Case 2: With nested budget = 0, post-exception PERFORM is dropped (not promoted to Server).
        harness.simple_query("SET otel.trace_nested_statements = 0")?;
        harness.simple_query("SELECT fn_exc_catch()")?;

        let zero_spans = harness.collect_spans();
        verify_that!(
            zero_spans,
            elements_are![matches_pattern!(Span {
                name: eq("SELECT"),
                kind: eq(&(SpanKind::Server as i32)),
                status: is_empty(),
                parent_span_id: is_empty(),
                attributes: contains(eq(&KeyValue::new_int("otel.dropped_child_spans", 2i64))),
                ..
            })]
        )?;

        // Case 3: DO block catching an inner EXCEPTION preserves DO across recovery and subsequent queries.
        harness.simple_query("SET otel.trace_nested_statements = 10")?;
        harness.simple_query(
            "DO $$
             BEGIN
                 BEGIN
                     PERFORM 1 / value FROM t_exc;
                 EXCEPTION WHEN division_by_zero THEN
                     PERFORM 2;
                 END;
                 PERFORM 3;
             END $$",
        )?;

        let do_spans = harness.collect_spans();
        let do_root = do_spans.iter().find(|s| s.name == "DO").or_fail()?;
        verify_that!(
            do_spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    status: some(eq(&SpanStatus::error(""))),
                    trace_id: eq(&do_root.trace_id),
                    parent_span_id: eq(&do_root.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    status: is_empty(),
                    trace_id: eq(&do_root.trace_id),
                    parent_span_id: eq(&do_root.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("SELECT"),
                    kind: eq(&(SpanKind::Internal as i32)),
                    status: is_empty(),
                    trace_id: eq(&do_root.trace_id),
                    parent_span_id: eq(&do_root.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("DO"),
                    kind: eq(&(SpanKind::Server as i32)),
                    status: is_empty(),
                    parent_span_id: is_empty(),
                    ..
                }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn procedure_and_do_internal_commit_rollback_preserve_outer_span() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.simple_query(
            "CREATE OR REPLACE PROCEDURE proc_xact_ctrl() LANGUAGE plpgsql AS $$
             BEGIN
                 PERFORM 1;
                 COMMIT;
                 PERFORM 2;
                 ROLLBACK;
                 PERFORM 3;
                 COMMIT AND CHAIN;
                 PERFORM 4;
                 ROLLBACK AND CHAIN;
                 PERFORM 5;
             END;
             $$;",
        )?;

        harness.enable_tracing()?;

        // Case 1: CALL with nested budget keeps all 5 PERFORMs as Internal children of CALL.
        harness.simple_query("SET otel.trace_nested_statements = 10")?;
        harness.simple_query("CALL proc_xact_ctrl()")?;

        let call_spans = harness.collect_spans();
        let call_root = call_spans.iter().find(|s| s.name == "CALL").or_fail()?;
        verify_that!(call_root.kind, eq(SpanKind::Server as i32))?;
        verify_that!(call_root.status, is_empty())?;
        verify_that!(call_root.parent_span_id, is_empty())?;
        let call_children: Vec<&Span> = call_spans.iter().filter(|s| s.name == "SELECT").collect();
        verify_that!(call_children, len(eq(5)))?;
        for child in call_children {
            verify_that!(child.kind, eq(SpanKind::Internal as i32))?;
            verify_that!(child.trace_id, eq(&call_root.trace_id))?;
            verify_that!(child.parent_span_id, eq(&call_root.span_id))?;
        }

        // Case 2: CALL with nested budget = 0 drops all 5 PERFORMs under CALL (no extra Server spans).
        harness.simple_query("SET otel.trace_nested_statements = 0")?;
        harness.simple_query("CALL proc_xact_ctrl()")?;

        let zero_call_spans = harness.collect_spans();
        verify_that!(
            zero_call_spans,
            elements_are![matches_pattern!(Span {
                name: eq("CALL"),
                kind: eq(&(SpanKind::Server as i32)),
                status: is_empty(),
                parent_span_id: is_empty(),
                attributes: contains(eq(&KeyValue::new_int("otel.dropped_child_spans", 5i64))),
                ..
            })]
        )?;

        // Case 3: DO block with internal COMMIT and ROLLBACK keeps DO open for all 3 PERFORMs.
        harness.simple_query("SET otel.trace_nested_statements = 10")?;
        harness.simple_query(
            "DO $$
             BEGIN
                 PERFORM 1;
                 COMMIT;
                 PERFORM 2;
                 ROLLBACK;
                 PERFORM 3;
             END $$",
        )?;

        let do_spans = harness.collect_spans();
        let do_root = do_spans.iter().find(|s| s.name == "DO").or_fail()?;
        verify_that!(do_root.kind, eq(SpanKind::Server as i32))?;
        verify_that!(do_root.status, is_empty())?;
        let do_children: Vec<&Span> = do_spans.iter().filter(|s| s.name == "SELECT").collect();
        verify_that!(do_children, len(eq(3)))?;
        for child in do_children {
            verify_that!(child.kind, eq(SpanKind::Internal as i32))?;
            verify_that!(child.trace_id, eq(&do_root.trace_id))?;
            verify_that!(child.parent_span_id, eq(&do_root.span_id))?;
        }

        // Case 4: Deferred FK violation during internal COMMIT marks CALL with 23503.
        harness.simple_query(
            "CREATE TEMP TABLE p_proc (id int PRIMARY KEY);
             CREATE TEMP TABLE c_proc (p_id int REFERENCES p_proc(id) DEFERRABLE INITIALLY DEFERRED);
             CREATE OR REPLACE PROCEDURE proc_deferred_fk_fail() LANGUAGE plpgsql AS $$
             BEGIN
                 INSERT INTO c_proc VALUES (999);
                 COMMIT;
             END;
             $$;",
        )?;
        harness.simple_query("SET otel.trace_nested_statements = 0")?;
        let _ = harness.collect_spans();
        verify_that!(
            harness.simple_query("CALL proc_deferred_fk_fail()"),
            err(anything())
        )?;

        let fk_spans = harness.collect_spans();
        verify_that!(
            fk_spans,
            elements_are![matches_pattern!(Span {
                name: eq("CALL"),
                kind: eq(&(SpanKind::Server as i32)),
                status: some(eq(&SpanStatus::error(""))),
                parent_span_id: is_empty(),
                attributes: contains(eq(&KeyValue::new_string(
                    "db.response.status_code",
                    "23503"
                ))),
                ..
            })]
        )
    }

    #[pgrx::pg_test]
    fn deferred_trigger_call_during_commit_emits_no_nested_span() -> Result<()> {
        let mut harness = TracingHarness::new()?;
        harness.simple_query(
            "CREATE TEMP TABLE t_deferred_call (id int);
             CREATE OR REPLACE PROCEDURE proc_noop() LANGUAGE plpgsql AS $$
             BEGIN
                 NULL;
             END;
             $$;
             CREATE OR REPLACE FUNCTION fn_deferred_call_trig() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 CALL proc_noop();
                 RETURN NEW;
             END;
             $$;
             CREATE CONSTRAINT TRIGGER trg_deferred_call
                 AFTER INSERT ON t_deferred_call
                 DEFERRABLE INITIALLY DEFERRED
                 FOR EACH ROW EXECUTE FUNCTION fn_deferred_call_trig();",
        )?;

        harness.enable_tracing()?;
        harness.simple_query("SET otel.trace_nested_statements = 5")?;
        let _ = harness.collect_spans();

        harness.simple_query("BEGIN")?;
        harness.simple_query("INSERT INTO t_deferred_call VALUES (1)")?;
        harness.simple_query("COMMIT")?;

        let spans = harness.collect_spans();
        let xact = spans.last().or_fail()?;
        verify_that!(
            spans,
            elements_are![
                matches_pattern!(Span {
                    name: eq("INSERT"),
                    kind: eq(&(SpanKind::Server as i32)),
                    trace_id: eq(&xact.trace_id),
                    parent_span_id: eq(&xact.span_id),
                    ..
                }),
                matches_pattern!(Span {
                    name: eq("COMMIT"),
                    kind: eq(&(SpanKind::Server as i32)),
                    trace_id: eq(&xact.trace_id),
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
}
