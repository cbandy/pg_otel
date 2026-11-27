// SPDX-License-Identifier: MIT

use super::*;

#[pgrx::pg_schema]
mod tests {
    use googletest::prelude::*;

    #[pgrx::pg_test]
    fn plpgsql_function_is_nested_pipelines() -> Result<()> {
        let filename = "plpgsql_function_is_nested_pipelines";
        let mut client = super::setup_test(filename);

        client.simple_query(
            "CREATE FUNCTION fn_seq() RETURNS int LANGUAGE plpgsql AS $$ \
             BEGIN \
                 PERFORM 1; \
                 RETURN 42; \
             END; $$;",
        )?;
        super::clear_trace(filename);

        client.simple_query("SELECT fn_seq()")?;

        // PL/pgSQL: outer ExecutorRun invokes inner pipeline (parser + executor)
        verify_that!(
            super::read_trace(filename),
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement: SELECT
                // SELECT
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("planner_hook", "end")),
                eq(&("ExecutorStart_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "end")),
                eq(&("ExecutorStart_hook", "end")),
                eq(&("ExecutorRun_hook", "start")),
                // PERFORM
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("planner_hook", "end")),
                eq(&("ExecutorStart_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "end")),
                eq(&("ExecutorStart_hook", "end")),
                eq(&("ExecutorRun_hook", "start")),
                eq(&("ExecutorRun_hook", "end")),
                eq(&("ExecutorFinish_hook", "start")),
                eq(&("ExecutorFinish_hook", "end")),
                eq(&("ExecutorEnd_hook", "start")),
                eq(&("ExecutorEnd_hook", "end")),
                // RETURN
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("planner_hook", "end")),
                //
                eq(&("ExecutorRun_hook", "end")),
                eq(&("ExecutorFinish_hook", "start")),
                eq(&("ExecutorFinish_hook", "end")),
                eq(&("ExecutorEnd_hook", "start")),
                eq(&("ExecutorEnd_hook", "end")),
                eq(&("xact_callback", "PRE_COMMIT")),
                eq(&("xact_callback", "COMMIT")),
            ]
        )
    }

    // NOTE: RLS looks very similar to this when the policy calls a function.
    #[pgrx::pg_test]
    fn triggers_are_nested_pipelines() -> Result<()> {
        let filename = "triggers_are_nested_pipelines";
        let mut client = super::setup_test(filename);

        client.simple_query(
            "CREATE TEMP TABLE t_dst (id int); \
             CREATE TEMP TABLE t_src (id int); \
             CREATE FUNCTION fn_trig() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN \
                 INSERT INTO t_dst VALUES (NEW.id); \
                 RETURN NEW; \
             END; $$; \
             CREATE TRIGGER tr_seq BEFORE INSERT ON t_src \
             FOR EACH ROW EXECUTE FUNCTION fn_trig();",
        )?;

        // Force immediate plan caching, bypassing PostgreSQL's default "auto" 5-execution threshold
        client.simple_query("SET plan_cache_mode = force_generic_plan")?;
        super::clear_trace(filename);

        client.simple_query("INSERT INTO t_src VALUES (10), (20)")?;

        verify_that!(
            super::read_trace(filename),
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement: INSERT
                // INSERT
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("planner_hook", "end")),
                eq(&("ExecutorStart_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "end")),
                eq(&("ExecutorStart_hook", "end")),
                eq(&("ExecutorRun_hook", "start")),
                // Trigger; first run includes planner
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("planner_hook", "end")),
                eq(&("ExecutorStart_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "end")),
                eq(&("ExecutorStart_hook", "end")),
                eq(&("ExecutorRun_hook", "start")),
                eq(&("ExecutorRun_hook", "end")),
                eq(&("ExecutorFinish_hook", "start")),
                eq(&("ExecutorFinish_hook", "end")),
                eq(&("ExecutorEnd_hook", "start")),
                eq(&("ExecutorEnd_hook", "end")),
                // Trigger; subsequent runs exclude planner (after generic plan)
                eq(&("ExecutorStart_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "end")),
                eq(&("ExecutorStart_hook", "end")),
                eq(&("ExecutorRun_hook", "start")),
                eq(&("ExecutorRun_hook", "end")),
                eq(&("ExecutorFinish_hook", "start")),
                eq(&("ExecutorFinish_hook", "end")),
                eq(&("ExecutorEnd_hook", "start")),
                eq(&("ExecutorEnd_hook", "end")),
                //
                eq(&("ExecutorRun_hook", "end")),
                eq(&("ExecutorFinish_hook", "start")),
                eq(&("ExecutorFinish_hook", "end")),
                eq(&("ExecutorEnd_hook", "start")),
                eq(&("ExecutorEnd_hook", "end")),
                eq(&("xact_callback", "PRE_COMMIT")),
                eq(&("xact_callback", "COMMIT")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn event_trigger_invokes_nested_pipeline_inside_process_utility() -> Result<()> {
        let filename = "event_trigger_invokes_nested_pipeline_inside_process_utility";
        let mut client = super::setup_test(filename);

        client.simple_query(
            "CREATE OR REPLACE FUNCTION fn_evt_trig() RETURNS event_trigger LANGUAGE plpgsql AS $$ \
             BEGIN \
                 PERFORM 1; \
             END; $$; \
             CREATE EVENT TRIGGER tr_evt ON ddl_command_start EXECUTE FUNCTION fn_evt_trig();",
        )?;
        super::clear_trace(filename);

        client.simple_query("CREATE TEMP TABLE t_evt (id int)")?;

        verify_that!(
            super::read_trace(filename),
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement: CREATE
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("ProcessUtility_hook", "start")),
                // Trigger; PERFORM
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("planner_hook", "end")),
                eq(&("ExecutorStart_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "end")),
                eq(&("ExecutorStart_hook", "end")),
                eq(&("ExecutorRun_hook", "start")),
                eq(&("ExecutorRun_hook", "end")),
                eq(&("ExecutorFinish_hook", "start")),
                eq(&("ExecutorFinish_hook", "end")),
                eq(&("ExecutorEnd_hook", "start")),
                eq(&("ExecutorEnd_hook", "end")),
                //
                eq(&("ProcessUtility_hook", "end")),
                eq(&("xact_callback", "PRE_COMMIT")),
                eq(&("xact_callback", "COMMIT")),
            ]
        )?;

        client.simple_query("DROP EVENT TRIGGER tr_evt; DROP FUNCTION fn_evt_trig()")?;
        Ok(())
    }

    #[pgrx::pg_test]
    fn nested_queries_have_distinct_query_descs() -> Result<()> {
        let filename = "nested_queries_have_distinct_query_descs";
        let mut client = super::setup_test(filename);

        client.simple_query(
            "CREATE FUNCTION fn_qd_nested() RETURNS int LANGUAGE plpgsql AS $$ \
             BEGIN \
                 PERFORM 1; \
                 RETURN 42; \
             END; $$;",
        )?;
        super::clear_trace(filename);

        client.simple_query("SELECT fn_qd_nested()")?;

        let qd_events: Vec<(&'static str, &'static str, &'static str)> =
            super::read_trace_rows(filename)
                .into_iter()
                .filter_map(|row| {
                    let include = matches!(
                        (row.hook, row.phase),
                        ("ExecutorStart_hook" | "ExecutorEnd_hook", "start")
                            | ("ExecutorRun_hook" | "ExecutorFinish_hook", "start" | "end")
                    );
                    if include {
                        let qd = row
                            .details
                            .strip_prefix("qd=")?
                            .split_once(' ')
                            .map_or_else(|| row.details.strip_prefix("qd=").unwrap(), |(p, _)| p);
                        Some((row.hook, row.phase, qd))
                    } else {
                        None
                    }
                })
                .collect();

        assert_that!(qd_events, len(eq(12)));
        let outer = qd_events[0].2;
        let inner = qd_events[2].2;
        assert_that!(outer, not(eq(inner)));

        verify_that!(
            qd_events,
            elements_are![
                eq(&("ExecutorStart_hook", "start", outer)),
                eq(&("ExecutorRun_hook", "start", outer)),
                eq(&("ExecutorStart_hook", "start", inner)),
                eq(&("ExecutorRun_hook", "start", inner)),
                eq(&("ExecutorRun_hook", "end", inner)),
                eq(&("ExecutorFinish_hook", "start", inner)),
                eq(&("ExecutorFinish_hook", "end", inner)),
                eq(&("ExecutorEnd_hook", "start", inner)),
                eq(&("ExecutorRun_hook", "end", outer)),
                eq(&("ExecutorFinish_hook", "start", outer)),
                eq(&("ExecutorFinish_hook", "end", outer)),
                eq(&("ExecutorEnd_hook", "start", outer)),
            ]
        )
    }

    fn trigger_depth_events(filename: &str) -> Vec<(&'static str, &'static str, i32)> {
        super::read_trace_rows(filename)
            .into_iter()
            .filter_map(|row| {
                let trigger_depth: i32 = row.trigger_depth.parse().ok()?;

                matches!(
                    row.hook,
                    "emit_log_hook"
                        | "ExecutorStart_hook"
                        | "ExecutorRun_hook"
                        | "ExecutorFinish_hook"
                        | "ExecutorEnd_hook"
                        | "ProcessUtility_hook"
                        | "subxact_callback"
                        | "xact_callback"
                )
                .then_some((row.hook, row.phase, trigger_depth))
            })
            .collect()
    }

    #[pgrx::pg_test]
    fn pg_trigger_depth_tracks_dml_cascading_utility_and_function_calls() -> Result<()> {
        let filename = "pg_trigger_depth_tracks_dml_cascading_utility_and_function_calls";
        let mut client = super::setup_test(filename);

        client.simple_query(
            "CREATE TEMP TABLE t_td_a (id int);
             CREATE TEMP TABLE t_td_b (id int);
             CREATE TEMP TABLE t_td_c (id int);
             CREATE OR REPLACE FUNCTION fn_td_helper() RETURNS void LANGUAGE plpgsql AS $$
             BEGIN
                 PERFORM 1;
             END;
             $$;
             CREATE OR REPLACE FUNCTION fn_td_b() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 INSERT INTO t_td_c VALUES (NEW.id);
                 RETURN NEW;
             END;
             $$;
             CREATE TRIGGER tr_td_b BEFORE INSERT ON t_td_b
                 FOR EACH ROW EXECUTE FUNCTION fn_td_b();
             CREATE OR REPLACE FUNCTION fn_td_a() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 SET LOCAL work_mem = '8MB';
                 PERFORM fn_td_helper();
                 INSERT INTO t_td_b VALUES (NEW.id);
                 RETURN NEW;
             END;
             $$;
             CREATE TRIGGER tr_td_a BEFORE INSERT ON t_td_a
                 FOR EACH ROW EXECUTE FUNCTION fn_td_a();",
        )?;

        // Subcase A: Plain PL/pgSQL function call leaves MyTriggerDepth at 0.
        super::clear_trace(filename);
        client.simple_query("SELECT fn_td_helper()")?;
        let plain_events = trigger_depth_events(filename);
        verify_that!(
            plain_events,
            elements_are![
                eq(&("emit_log_hook", "entry", 0)),
                eq(&("ExecutorStart_hook", "start", 0)),
                eq(&("ExecutorStart_hook", "end", 0)),
                eq(&("ExecutorRun_hook", "start", 0)),
                // Inner PERFORM 1 inside fn_td_helper
                eq(&("ExecutorStart_hook", "start", 0)),
                eq(&("ExecutorStart_hook", "end", 0)),
                eq(&("ExecutorRun_hook", "start", 0)),
                eq(&("ExecutorRun_hook", "end", 0)),
                eq(&("ExecutorFinish_hook", "start", 0)),
                eq(&("ExecutorFinish_hook", "end", 0)),
                eq(&("ExecutorEnd_hook", "start", 0)),
                eq(&("ExecutorEnd_hook", "end", 0)),
                // Outer SELECT finishes
                eq(&("ExecutorRun_hook", "end", 0)),
                eq(&("ExecutorFinish_hook", "start", 0)),
                eq(&("ExecutorFinish_hook", "end", 0)),
                eq(&("ExecutorEnd_hook", "start", 0)),
                eq(&("ExecutorEnd_hook", "end", 0)),
                eq(&("xact_callback", "PRE_COMMIT", 0)),
                eq(&("xact_callback", "COMMIT", 0)),
            ]
        )?;

        // Subcase B: Cascading DML triggers increment pg_trigger_depth(NULL) across utility, helper function, and nested triggers.
        super::clear_trace(filename);
        client.simple_query("INSERT INTO t_td_a VALUES (1)")?;
        let cascade_events = trigger_depth_events(filename);
        client.simple_query(
            "DROP FUNCTION fn_td_a() CASCADE;
             DROP FUNCTION fn_td_b() CASCADE;
             DROP FUNCTION fn_td_helper();",
        )?;

        verify_that!(
            cascade_events,
            elements_are![
                // Outer INSERT INTO t_td_a (depth = 0)
                eq(&("emit_log_hook", "entry", 0)),
                eq(&("ExecutorStart_hook", "start", 0)),
                eq(&("ExecutorStart_hook", "end", 0)),
                eq(&("ExecutorRun_hook", "start", 0)),
                // Inside tr_td_a (depth = 1): SET LOCAL work_mem
                eq(&("ProcessUtility_hook", "start", 1)),
                eq(&("ProcessUtility_hook", "end", 1)),
                // Inside tr_td_a (depth = 1): PERFORM fn_td_helper() and its inner PERFORM 1
                eq(&("ExecutorStart_hook", "start", 1)),
                eq(&("ExecutorStart_hook", "end", 1)),
                eq(&("ExecutorRun_hook", "start", 1)),
                eq(&("ExecutorStart_hook", "start", 1)),
                eq(&("ExecutorStart_hook", "end", 1)),
                eq(&("ExecutorRun_hook", "start", 1)),
                eq(&("ExecutorRun_hook", "end", 1)),
                eq(&("ExecutorFinish_hook", "start", 1)),
                eq(&("ExecutorFinish_hook", "end", 1)),
                eq(&("ExecutorEnd_hook", "start", 1)),
                eq(&("ExecutorEnd_hook", "end", 1)),
                eq(&("ExecutorRun_hook", "end", 1)),
                eq(&("ExecutorFinish_hook", "start", 1)),
                eq(&("ExecutorFinish_hook", "end", 1)),
                eq(&("ExecutorEnd_hook", "start", 1)),
                eq(&("ExecutorEnd_hook", "end", 1)),
                // Inside tr_td_a (depth = 1): INSERT INTO t_td_b starts at depth 1
                eq(&("ExecutorStart_hook", "start", 1)),
                eq(&("ExecutorStart_hook", "end", 1)),
                eq(&("ExecutorRun_hook", "start", 1)),
                // Inside cascading tr_td_b (depth = 2): INSERT INTO t_td_c
                eq(&("ExecutorStart_hook", "start", 2)),
                eq(&("ExecutorStart_hook", "end", 2)),
                eq(&("ExecutorRun_hook", "start", 2)),
                eq(&("ExecutorRun_hook", "end", 2)),
                eq(&("ExecutorFinish_hook", "start", 2)),
                eq(&("ExecutorFinish_hook", "end", 2)),
                eq(&("ExecutorEnd_hook", "start", 2)),
                eq(&("ExecutorEnd_hook", "end", 2)),
                // Back in tr_td_a (depth = 1): INSERT INTO t_td_b ends
                eq(&("ExecutorRun_hook", "end", 1)),
                eq(&("ExecutorFinish_hook", "start", 1)),
                eq(&("ExecutorFinish_hook", "end", 1)),
                eq(&("ExecutorEnd_hook", "start", 1)),
                eq(&("ExecutorEnd_hook", "end", 1)),
                // Outer INSERT INTO t_td_a ends (depth = 0)
                eq(&("ExecutorRun_hook", "end", 0)),
                eq(&("ExecutorFinish_hook", "start", 0)),
                eq(&("ExecutorFinish_hook", "end", 0)),
                eq(&("ExecutorEnd_hook", "start", 0)),
                eq(&("ExecutorEnd_hook", "end", 0)),
                eq(&("xact_callback", "PRE_COMMIT", 0)),
                eq(&("xact_callback", "COMMIT", 0)),
            ]
        )
    }

    #[pgrx::pg_test]
    fn pg_trigger_depth_unwinds_on_error_and_caught_exception() -> Result<()> {
        let filename = "pg_trigger_depth_unwinds_on_error_and_caught_exception";
        let mut client = super::setup_test(filename);

        client.simple_query(
            "CREATE TEMP TABLE t_td_err (id int);
             CREATE OR REPLACE FUNCTION fn_td_err() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 RAISE WARNING 'trigger warn';
                 RAISE EXCEPTION 'trigger boom';
             END;
             $$;
             CREATE TRIGGER tr_td_err BEFORE INSERT ON t_td_err
                 FOR EACH ROW EXECUTE FUNCTION fn_td_err();",
        )?;

        // Subcase A: Uncaught error inside DML trigger: inline WARNING sees depth 1,
        // while ERROR in PostgresMain PG_CATCH and xact_callback(ABORT) run after PG_FINALLY decrements MyTriggerDepth to 0.
        super::clear_trace(filename);
        assert_that!(
            client.simple_query("INSERT INTO t_td_err VALUES (1)"),
            err(anything())
        );
        client.check_connection()?;
        client.simple_query("SELECT 1")?;
        let uncaught_events = trigger_depth_events(filename);

        verify_that!(
            uncaught_events,
            elements_are![
                eq(&("emit_log_hook", "entry", 0)), // LOG: statement
                eq(&("ExecutorStart_hook", "start", 0)),
                eq(&("ExecutorStart_hook", "end", 0)),
                eq(&("ExecutorRun_hook", "start", 0)),
                eq(&("emit_log_hook", "entry", 1)), // WARNING inside trigger
                eq(&("emit_log_hook", "entry", 0)), // ERROR logged after PG_FINALLY unwind
                eq(&("xact_callback", "ABORT", 0)),
                // Recovery SELECT 1 stays at depth 0
                eq(&("emit_log_hook", "entry", 0)),
                eq(&("ExecutorStart_hook", "start", 0)),
                eq(&("ExecutorStart_hook", "end", 0)),
                eq(&("ExecutorRun_hook", "start", 0)),
                eq(&("ExecutorRun_hook", "end", 0)),
                eq(&("ExecutorFinish_hook", "start", 0)),
                eq(&("ExecutorFinish_hook", "end", 0)),
                eq(&("ExecutorEnd_hook", "start", 0)),
                eq(&("ExecutorEnd_hook", "end", 0)),
                eq(&("xact_callback", "PRE_COMMIT", 0)),
                eq(&("xact_callback", "COMMIT", 0)),
            ]
        )?;

        // Subcase B: Error inside DML trigger caught by outer PL/pgSQL EXCEPTION block unwinds to 0 before ABORT_SUB and handler.
        super::clear_trace(filename);
        client.simple_query(
            "DO $$
             BEGIN
                 BEGIN
                     INSERT INTO t_td_err VALUES (1);
                 EXCEPTION WHEN OTHERS THEN
                     PERFORM 1;
                 END;
             END;
             $$",
        )?;
        let caught_events = trigger_depth_events(filename);
        client.simple_query("DROP FUNCTION fn_td_err() CASCADE")?;

        verify_that!(
            caught_events,
            elements_are![
                eq(&("emit_log_hook", "entry", 0)),
                eq(&("ProcessUtility_hook", "start", 0)),
                eq(&("subxact_callback", "START_SUB", 0)),
                eq(&("ExecutorStart_hook", "start", 0)),
                eq(&("ExecutorStart_hook", "end", 0)),
                eq(&("ExecutorRun_hook", "start", 0)),
                eq(&("emit_log_hook", "entry", 1)), // WARNING inside trigger
                eq(&("subxact_callback", "ABORT_SUB", 0)),
                // EXCEPTION handler PERFORM 1 runs at depth 0
                eq(&("ExecutorStart_hook", "start", 0)),
                eq(&("ExecutorStart_hook", "end", 0)),
                eq(&("ExecutorRun_hook", "start", 0)),
                eq(&("ExecutorRun_hook", "end", 0)),
                eq(&("ExecutorFinish_hook", "start", 0)),
                eq(&("ExecutorFinish_hook", "end", 0)),
                eq(&("ExecutorEnd_hook", "start", 0)),
                eq(&("ExecutorEnd_hook", "end", 0)),
                eq(&("ProcessUtility_hook", "end", 0)),
                eq(&("xact_callback", "PRE_COMMIT", 0)),
                eq(&("xact_callback", "COMMIT", 0)),
            ]
        )
    }

    #[pgrx::pg_test]
    fn pg_trigger_depth_in_deferred_constraint_trigger_and_event_trigger() -> Result<()> {
        let filename = "pg_trigger_depth_in_deferred_constraint_trigger_and_event_trigger";
        let mut client = super::setup_test(filename);

        // Subcase A: Deferred constraint trigger executes at COMMIT after ProcessUtility(end) with depth = 1.
        client.simple_query(
            "CREATE TEMP TABLE t_td_def (id int);
             CREATE OR REPLACE FUNCTION fn_td_def() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 PERFORM 1;
                 RETURN NULL;
             END;
             $$;
             CREATE CONSTRAINT TRIGGER tr_td_def AFTER INSERT ON t_td_def
                 DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION fn_td_def();",
        )?;
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query("INSERT INTO t_td_def VALUES (1)")?;
        client.simple_query("COMMIT")?;
        let deferred_events = trigger_depth_events(filename);
        client.simple_query("DROP FUNCTION fn_td_def() CASCADE")?;

        verify_that!(
            deferred_events,
            elements_are![
                // BEGIN
                eq(&("emit_log_hook", "entry", 0)),
                eq(&("ProcessUtility_hook", "start", 0)),
                eq(&("ProcessUtility_hook", "end", 0)),
                // INSERT INTO t_td_def
                eq(&("emit_log_hook", "entry", 0)),
                eq(&("ExecutorStart_hook", "start", 0)),
                eq(&("ExecutorStart_hook", "end", 0)),
                eq(&("ExecutorRun_hook", "start", 0)),
                eq(&("ExecutorRun_hook", "end", 0)),
                eq(&("ExecutorFinish_hook", "start", 0)),
                eq(&("ExecutorFinish_hook", "end", 0)),
                eq(&("ExecutorEnd_hook", "start", 0)),
                eq(&("ExecutorEnd_hook", "end", 0)),
                // COMMIT utility finishes at depth 0, then deferred constraint trigger fires at depth 1
                eq(&("emit_log_hook", "entry", 0)),
                eq(&("ProcessUtility_hook", "start", 0)),
                eq(&("ProcessUtility_hook", "end", 0)),
                eq(&("ExecutorStart_hook", "start", 1)),
                eq(&("ExecutorStart_hook", "end", 1)),
                eq(&("ExecutorRun_hook", "start", 1)),
                eq(&("ExecutorRun_hook", "end", 1)),
                eq(&("ExecutorFinish_hook", "start", 1)),
                eq(&("ExecutorFinish_hook", "end", 1)),
                eq(&("ExecutorEnd_hook", "start", 1)),
                eq(&("ExecutorEnd_hook", "end", 1)),
                eq(&("xact_callback", "PRE_COMMIT", 0)),
                eq(&("xact_callback", "COMMIT", 0)),
            ]
        )?;

        // Subcase B: Event trigger (ddl_command_start) does not increment MyTriggerDepth.
        client.simple_query(
            "CREATE OR REPLACE FUNCTION fn_td_evt() RETURNS event_trigger LANGUAGE plpgsql AS $$
             BEGIN
                 PERFORM 1;
             END;
             $$;
             CREATE EVENT TRIGGER tr_td_evt ON ddl_command_start EXECUTE FUNCTION fn_td_evt();",
        )?;
        super::clear_trace(filename);
        client.simple_query("CREATE TEMP TABLE t_td_evt_target (id int)")?;
        let evt_events = trigger_depth_events(filename);
        client.simple_query("DROP EVENT TRIGGER tr_td_evt; DROP FUNCTION fn_td_evt();")?;

        verify_that!(
            evt_events,
            elements_are![
                eq(&("emit_log_hook", "entry", 0)),
                eq(&("ProcessUtility_hook", "start", 0)),
                // Inner PERFORM 1 inside event trigger still sees depth = 0
                eq(&("ExecutorStart_hook", "start", 0)),
                eq(&("ExecutorStart_hook", "end", 0)),
                eq(&("ExecutorRun_hook", "start", 0)),
                eq(&("ExecutorRun_hook", "end", 0)),
                eq(&("ExecutorFinish_hook", "start", 0)),
                eq(&("ExecutorFinish_hook", "end", 0)),
                eq(&("ExecutorEnd_hook", "start", 0)),
                eq(&("ExecutorEnd_hook", "end", 0)),
                eq(&("ProcessUtility_hook", "end", 0)),
                eq(&("xact_callback", "PRE_COMMIT", 0)),
                eq(&("xact_callback", "COMMIT", 0)),
            ]
        )
    }

    #[pgrx::pg_test]
    fn after_trigger_runs_inside_executor_finish_hook() -> Result<()> {
        let filename = "after_trigger_runs_inside_executor_finish_hook";
        let mut client = super::setup_test(filename);

        client.simple_query(
            "CREATE TEMP TABLE t_aft_src (id int);
             CREATE TEMP TABLE t_aft_log (id int);
             CREATE OR REPLACE FUNCTION fn_aft_trig() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 IF NEW.id = 0 THEN
                     RAISE EXCEPTION 'after boom';
                 END IF;
                 INSERT INTO t_aft_log VALUES (NEW.id);
                 RETURN NULL;
             END;
             $$;
             CREATE TRIGGER tr_aft AFTER INSERT ON t_aft_src
                 FOR EACH ROW EXECUTE FUNCTION fn_aft_trig();",
        )?;

        // Subcase A: Immediate AFTER INSERT trigger runs inside ExecutorFinish_hook at trigger depth 1.
        super::clear_trace(filename);
        client.simple_query("INSERT INTO t_aft_src VALUES (1)")?;
        let ok_events = trigger_depth_events(filename);

        verify_that!(
            ok_events,
            elements_are![
                eq(&("emit_log_hook", "entry", 0)),
                eq(&("ExecutorStart_hook", "start", 0)),
                eq(&("ExecutorStart_hook", "end", 0)),
                eq(&("ExecutorRun_hook", "start", 0)),
                eq(&("ExecutorRun_hook", "end", 0)),
                eq(&("ExecutorFinish_hook", "start", 0)),
                // Inner INSERT INTO t_aft_log inside immediate AFTER trigger runs at depth 1
                eq(&("ExecutorStart_hook", "start", 1)),
                eq(&("ExecutorStart_hook", "end", 1)),
                eq(&("ExecutorRun_hook", "start", 1)),
                eq(&("ExecutorRun_hook", "end", 1)),
                eq(&("ExecutorFinish_hook", "start", 1)),
                eq(&("ExecutorFinish_hook", "end", 1)),
                eq(&("ExecutorEnd_hook", "start", 1)),
                eq(&("ExecutorEnd_hook", "end", 1)),
                // Outer ExecutorFinish finishes and ExecutorEnd runs at depth 0
                eq(&("ExecutorFinish_hook", "end", 0)),
                eq(&("ExecutorEnd_hook", "start", 0)),
                eq(&("ExecutorEnd_hook", "end", 0)),
                eq(&("xact_callback", "PRE_COMMIT", 0)),
                eq(&("xact_callback", "COMMIT", 0)),
            ]
        )?;

        // Subcase B: Error inside immediate AFTER INSERT trigger unwinds from ExecutorFinish_hook to ABORT.
        super::clear_trace(filename);
        assert_that!(
            client.simple_query("INSERT INTO t_aft_src VALUES (0)"),
            err(anything())
        );
        client.check_connection()?;
        let err_events = trigger_depth_events(filename);
        client.simple_query("DROP FUNCTION fn_aft_trig() CASCADE")?;

        verify_that!(
            err_events,
            elements_are![
                eq(&("emit_log_hook", "entry", 0)),
                eq(&("ExecutorStart_hook", "start", 0)),
                eq(&("ExecutorStart_hook", "end", 0)),
                eq(&("ExecutorRun_hook", "start", 0)),
                eq(&("ExecutorRun_hook", "end", 0)),
                eq(&("ExecutorFinish_hook", "start", 0)),
                eq(&("emit_log_hook", "entry", 0)), // ERROR logged after PG_FINALLY unwind
                eq(&("xact_callback", "ABORT", 0)),
            ]
        )
    }
}
