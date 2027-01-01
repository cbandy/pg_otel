// SPDX-License-Identifier: MIT

use super::*;

#[pgrx::pg_schema]
mod tests {
    use googletest::prelude::*;

    #[pgrx::pg_test]
    fn syntax_error_bypasses_all_analyze_and_plan_hooks() -> Result<()> {
        super::setup_test!(mut client, trace);
        trace.clear();

        assert_that!(client.simple_query("blah"), err(anything()));

        // wait for backend error handling
        client.check_connection()?;

        verify_that!(
            trace.read(),
            elements_are![
                eq(&("emit_log_hook", "entry")), // ERROR: syntax error at or near "blah"
                eq(&("xact_callback", "ABORT")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn analysis_error_skips_post_parse_analyze() -> Result<()> {
        super::setup_test!(mut client, trace);
        trace.clear();

        assert_that!(
            client.simple_query("SELECT * FROM non_existent_table"),
            err(anything())
        );

        // wait for backend error handling
        client.check_connection()?;

        // post_parse_analyze is skipped because error happens during analysis (transformation).
        verify_that!(
            trace.read(),
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement
                eq(&("emit_log_hook", "entry")), // ERROR: relation does not exist
                eq(&("xact_callback", "ABORT")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn planning_error_aborts_without_executor() -> Result<()> {
        super::setup_test!(mut client, trace);
        trace.clear();

        assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));

        // wait for backend error handling
        client.check_connection()?;

        verify_that!(
            trace.read(),
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("emit_log_hook", "entry")), // ERROR: division by zero
                eq(&("xact_callback", "ABORT")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn runtime_error_aborts_without_executor_finish() -> Result<()> {
        super::setup_test!(mut client, trace);

        // Create table with data so division by zero occurs at execution time rather than planning time
        client.simple_query("CREATE TEMP TABLE t_err (value) AS VALUES (0)")?;

        // Clear trace file before running error query
        trace.clear();
        assert_that!(
            client.simple_query("SELECT 1 / value FROM t_err"),
            err(anything())
        );

        // wait for backend error handling
        client.check_connection()?;

        verify_that!(
            trace.read(),
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("planner_hook", "end")),
                eq(&("ExecutorStart_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "end")),
                eq(&("ExecutorStart_hook", "end")),
                eq(&("ExecutorRun_hook", "start")),
                eq(&("emit_log_hook", "entry")), // ERROR: division by zero
                eq(&("xact_callback", "ABORT")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn empty_query_skips_execution_pipeline() -> Result<()> {
        super::setup_test!(mut client, trace);

        for sql in [
            "",
            "; ; ;",
            "/* traceparent='00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01' */",
        ] {
            scoped_trace!("{sql:?}");

            trace.clear();
            let _ = client.simple_query(sql)?;

            verify_that!(
                trace.read(),
                elements_are![
                    eq(&("emit_log_hook", "entry")), // LOG: statement
                    eq(&("xact_callback", "PRE_COMMIT")),
                    eq(&("xact_callback", "COMMIT")),
                ]
            )?;
        }

        Ok(())
    }

    #[pgrx::pg_test]
    fn simple_query_batch_planning_error_on_second_statement() -> Result<()> {
        super::setup_test!(mut client, trace);
        trace.clear();

        assert_that!(
            client.simple_query("SELECT 1; SELECT 1 / 0; SELECT 2"),
            err(anything())
        );

        client.check_connection()?;

        verify_that!(
            trace.read(),
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement
                // Statement 1: SELECT 1 executes fully and commits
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
                // Statement 2: SELECT 1 / 0 enters planner_hook then aborts in constant folding
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("emit_log_hook", "entry")), // ERROR: division by zero
                eq(&("xact_callback", "ABORT")),
                // Statement 3: never executed
            ]
        )
    }

    #[pgrx::pg_test]
    fn simple_query_batch_syntax_error_aborts_entire_batch() -> Result<()> {
        super::setup_test!(mut client, trace);
        trace.clear();

        assert_that!(
            client.simple_query("SELECT 1; blah; SELECT 2"),
            err(anything())
        );

        client.check_connection()?;

        // raw_parser parses the entire batch upfront; syntax error aborts before statement 1 starts
        verify_that!(
            trace.read(),
            elements_are![
                eq(&("emit_log_hook", "entry")), // ERROR: syntax error at or near "blah"
                eq(&("xact_callback", "ABORT")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn simple_query_batch_analysis_error_on_second_statement() -> Result<()> {
        super::setup_test!(mut client, trace);
        trace.clear();

        assert_that!(
            client.simple_query("SELECT 1; SELECT * FROM non_existent_table; SELECT 2"),
            err(anything())
        );

        client.check_connection()?;

        verify_that!(
            trace.read(),
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement
                // Statement 1 executes fully and commits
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
                // Statement 2: fails during analysis (transformStmt), skipping post_parse_analyze & planner
                eq(&("emit_log_hook", "entry")), // ERROR: relation does not exist
                eq(&("xact_callback", "ABORT")),
                // Statement 3 never executed
            ]
        )
    }

    #[pgrx::pg_test]
    fn simple_query_batch_runtime_error_on_second_statement() -> Result<()> {
        super::setup_test!(mut client, trace);

        client.simple_query("CREATE TEMP TABLE t_err_batch (value) AS VALUES (0)")?;
        trace.clear();

        assert_that!(
            client.simple_query("SELECT 1; SELECT 1 / value FROM t_err_batch; SELECT 2"),
            err(anything())
        );

        client.check_connection()?;

        verify_that!(
            trace.read(),
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement
                // Statement 1 executes fully and commits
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
                // Statement 2: plans, starts execution, and fails in ExecutorRun
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("planner_hook", "end")),
                eq(&("ExecutorStart_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "end")),
                eq(&("ExecutorStart_hook", "end")),
                eq(&("ExecutorRun_hook", "start")),
                eq(&("emit_log_hook", "entry")), // ERROR: division by zero
                eq(&("xact_callback", "ABORT")),
                // Statement 3 never executed
            ]
        )
    }

    #[pgrx::pg_test]
    fn executor_start_permission_error_skips_executor_end() -> Result<()> {
        super::setup_test!(mut client, trace);

        client.simple_query("BEGIN")?;
        client.simple_query("CREATE ROLE r_no_perm NOSUPERUSER")?;
        client.simple_query("CREATE TEMP TABLE t_no_perm (id int)")?;
        client.simple_query("SET LOCAL ROLE r_no_perm")?;
        trace.clear();

        assert_that!(
            client.simple_query("SELECT * FROM t_no_perm"),
            err(predicate(|e: &postgres::Error| {
                e.code() == Some(&postgres::error::SqlState::INSUFFICIENT_PRIVILEGE)
            }))
        );
        client.check_connection()?;

        let events = trace.read();
        client.simple_query("ROLLBACK")?;

        verify_that!(
            events,
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("planner_hook", "end")),
                eq(&("ExecutorStart_hook", "start")),
                eq(&("emit_log_hook", "entry")), // ERROR: permission denied (before ExecutorCheckPerms_hook)
                eq(&("xact_callback", "ABORT")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn plpgsql_exception_skips_inner_executor_end_then_finishes_outer_utility() -> Result<()> {
        super::setup_test!(mut client, trace);

        client.simple_query("CREATE TEMP TABLE t_exc_err (value) AS VALUES (0)")?;
        trace.clear();

        client.simple_query(
            "DO $$ BEGIN PERFORM 1 / value FROM t_exc_err; EXCEPTION WHEN division_by_zero THEN END $$",
        )?;

        verify_that!(
            trace.read(),
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement
                // DO
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("ProcessUtility_hook", "start")),
                eq(&("subxact_callback", "START_SUB")),
                // PERFORM 1 / value FROM t_exc_err -> fails in ExecutorRun, skipping ExecutorEnd
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("planner_hook", "end")),
                eq(&("ExecutorStart_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "end")),
                eq(&("ExecutorStart_hook", "end")),
                eq(&("ExecutorRun_hook", "start")),
                eq(&("subxact_callback", "ABORT_SUB")),
                // Outer DO completes normally after EXCEPTION catches the error
                eq(&("ProcessUtility_hook", "end")),
                eq(&("xact_callback", "PRE_COMMIT")),
                eq(&("xact_callback", "COMMIT")),
            ]
        )
    }

    #[derive(Debug, PartialEq, Eq)]
    enum SubxactLifecycleEvent {
        ProcessUtility {
            phase: &'static str,
            subxid: u32,
        },
        ExecutorStart {
            subxid: u32,
            qd: &'static str,
        },
        ExecutorRun {
            phase: &'static str,
            subxid: u32,
            qd: &'static str,
        },
        ExecutorFinish {
            phase: &'static str,
            subxid: u32,
            qd: &'static str,
        },
        ExecutorEnd {
            subxid: u32,
            qd: &'static str,
        },
        Subxact {
            phase: &'static str,
            tx_subxid: u32,
            sub_id: u32,
            parent_sub_id: u32,
        },
        Xact {
            phase: &'static str,
        },
        EmitLogError {
            sqlstate: &'static str,
        },
    }

    fn parse_qd(details: &'static str) -> Option<&'static str> {
        let rest = details.strip_prefix("qd=")?;
        Some(rest.split_once(' ').map_or(rest, |(p, _)| p))
    }

    fn parse_subxact_ids(details: &'static str) -> Option<(u32, u32)> {
        let mut sub_id = None;
        let mut parent_sub_id = None;
        for token in details.split(' ') {
            if let Some(v) = token.strip_prefix("sub_id=") {
                sub_id = v.parse().ok();
            } else if let Some(v) = token.strip_prefix("parent_sub_id=") {
                parent_sub_id = v.parse().ok();
            }
        }
        Some((sub_id?, parent_sub_id?))
    }

    fn subxact_lifecycle(trace: &super::Trace) -> Vec<SubxactLifecycleEvent> {
        trace
            .read_rows()
            .into_iter()
            .filter_map(|row| {
                let subxid: u32 = row.tx_subxid.parse().ok()?;

                match (row.hook, row.phase) {
                    ("ProcessUtility_hook", "start" | "end") => {
                        Some(SubxactLifecycleEvent::ProcessUtility {
                            phase: row.phase,
                            subxid,
                        })
                    }
                    ("ExecutorStart_hook", "start") => Some(SubxactLifecycleEvent::ExecutorStart {
                        subxid,
                        qd: parse_qd(row.details)?,
                    }),
                    ("ExecutorRun_hook", "start" | "end") => {
                        Some(SubxactLifecycleEvent::ExecutorRun {
                            phase: row.phase,
                            subxid,
                            qd: parse_qd(row.details)?,
                        })
                    }
                    ("ExecutorFinish_hook", "start" | "end") => {
                        Some(SubxactLifecycleEvent::ExecutorFinish {
                            phase: row.phase,
                            subxid,
                            qd: parse_qd(row.details)?,
                        })
                    }
                    ("ExecutorEnd_hook", "start") => Some(SubxactLifecycleEvent::ExecutorEnd {
                        subxid,
                        qd: parse_qd(row.details)?,
                    }),
                    ("subxact_callback", _) => {
                        let (sub_id, parent_sub_id) = parse_subxact_ids(row.details)?;
                        Some(SubxactLifecycleEvent::Subxact {
                            phase: row.phase,
                            tx_subxid: subxid,
                            sub_id,
                            parent_sub_id,
                        })
                    }
                    ("xact_callback", _) => Some(SubxactLifecycleEvent::Xact { phase: row.phase }),
                    ("emit_log_hook", _) => {
                        let elevel: i32 = row
                            .details
                            .strip_prefix("elevel=")?
                            .split_once(' ')?
                            .0
                            .parse()
                            .ok()?;
                        if elevel >= pgrx::pg_sys::PGERROR as i32 {
                            let sqlstate =
                                row.details.split_once("sqlstate=")?.1.split_once(' ')?.0;
                            Some(SubxactLifecycleEvent::EmitLogError { sqlstate })
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            })
            .collect()
    }

    #[pgrx::pg_test]
    fn plpgsql_exception_inside_outer_select_preserves_outer_executor_and_subxid() -> Result<()> {
        super::setup_test!(mut client, trace);

        client.simple_query(
            "CREATE TEMP TABLE t_exc_fn (value) AS VALUES (0); \
             CREATE FUNCTION fn_exc_catch() RETURNS int LANGUAGE plpgsql AS $$ \
             BEGIN \
                 PERFORM 1 / value FROM t_exc_fn; \
                 RETURN 0; \
             EXCEPTION WHEN division_by_zero THEN \
                 PERFORM 1; \
                 RETURN 99; \
             END; $$;",
        )?;
        trace.clear();

        client.simple_query("SELECT fn_exc_catch()")?;

        let events = subxact_lifecycle(&trace);
        let qds: Vec<&'static str> = events
            .iter()
            .filter_map(|e| match e {
                SubxactLifecycleEvent::ExecutorStart { qd, .. } => Some(*qd),
                _ => None,
            })
            .collect();
        assert_that!(qds, len(eq(3)));
        let qd_outer = qds[0];
        let qd_fail = qds[1];
        let qd_recovery = qds[2];
        assert_that!(qd_fail, not(eq(qd_outer)));
        assert_that!(qd_recovery, not(eq(qd_outer)));

        verify_that!(
            events,
            elements_are![
                eq(&SubxactLifecycleEvent::ExecutorStart {
                    subxid: 1,
                    qd: qd_outer,
                }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "start",
                    subxid: 1,
                    qd: qd_outer,
                }),
                eq(&SubxactLifecycleEvent::Subxact {
                    phase: "START_SUB",
                    tx_subxid: 2,
                    sub_id: 2,
                    parent_sub_id: 1,
                }),
                eq(&SubxactLifecycleEvent::ExecutorStart {
                    subxid: 2,
                    qd: qd_fail,
                }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "start",
                    subxid: 2,
                    qd: qd_fail,
                }),
                eq(&SubxactLifecycleEvent::Subxact {
                    phase: "ABORT_SUB",
                    tx_subxid: 2,
                    sub_id: 2,
                    parent_sub_id: 1,
                }),
                eq(&SubxactLifecycleEvent::ExecutorStart {
                    subxid: 1,
                    qd: qd_recovery,
                }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "start",
                    subxid: 1,
                    qd: qd_recovery,
                }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "end",
                    subxid: 1,
                    qd: qd_recovery,
                }),
                eq(&SubxactLifecycleEvent::ExecutorFinish {
                    phase: "start",
                    subxid: 1,
                    qd: qd_recovery,
                }),
                eq(&SubxactLifecycleEvent::ExecutorFinish {
                    phase: "end",
                    subxid: 1,
                    qd: qd_recovery,
                }),
                eq(&SubxactLifecycleEvent::ExecutorEnd {
                    subxid: 1,
                    qd: qd_recovery,
                }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "end",
                    subxid: 1,
                    qd: qd_outer,
                }),
                eq(&SubxactLifecycleEvent::ExecutorFinish {
                    phase: "start",
                    subxid: 1,
                    qd: qd_outer,
                }),
                eq(&SubxactLifecycleEvent::ExecutorFinish {
                    phase: "end",
                    subxid: 1,
                    qd: qd_outer,
                }),
                eq(&SubxactLifecycleEvent::ExecutorEnd {
                    subxid: 1,
                    qd: qd_outer,
                }),
                eq(&SubxactLifecycleEvent::Xact {
                    phase: "PRE_COMMIT",
                }),
                eq(&SubxactLifecycleEvent::Xact { phase: "COMMIT" }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn plpgsql_exception_inside_do_runs_post_exception_queries_before_utility_end() -> Result<()> {
        super::setup_test!(mut client, trace);

        client.simple_query("CREATE TEMP TABLE t_exc_do (value) AS VALUES (0)")?;
        trace.clear();

        client.simple_query(
            "DO $$ \
             BEGIN \
                 PERFORM 1; \
                 BEGIN \
                     PERFORM 1 / value FROM t_exc_do; \
                 EXCEPTION WHEN division_by_zero THEN \
                     PERFORM 2; \
                 END; \
                 PERFORM 3; \
             END $$",
        )?;

        let events = subxact_lifecycle(&trace);
        let qds: Vec<&'static str> = events
            .iter()
            .filter_map(|e| match e {
                SubxactLifecycleEvent::ExecutorStart { qd, .. } => Some(*qd),
                _ => None,
            })
            .collect();
        assert_that!(qds, len(eq(4)));
        let (qd1, qd_fail, qd2, qd3) = (qds[0], qds[1], qds[2], qds[3]);

        verify_that!(
            events,
            elements_are![
                eq(&SubxactLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&SubxactLifecycleEvent::ExecutorStart { subxid: 1, qd: qd1 }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "start",
                    subxid: 1,
                    qd: qd1,
                }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "end",
                    subxid: 1,
                    qd: qd1,
                }),
                eq(&SubxactLifecycleEvent::ExecutorFinish {
                    phase: "start",
                    subxid: 1,
                    qd: qd1,
                }),
                eq(&SubxactLifecycleEvent::ExecutorFinish {
                    phase: "end",
                    subxid: 1,
                    qd: qd1,
                }),
                eq(&SubxactLifecycleEvent::ExecutorEnd { subxid: 1, qd: qd1 }),
                eq(&SubxactLifecycleEvent::Subxact {
                    phase: "START_SUB",
                    tx_subxid: 2,
                    sub_id: 2,
                    parent_sub_id: 1,
                }),
                eq(&SubxactLifecycleEvent::ExecutorStart {
                    subxid: 2,
                    qd: qd_fail,
                }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "start",
                    subxid: 2,
                    qd: qd_fail,
                }),
                eq(&SubxactLifecycleEvent::Subxact {
                    phase: "ABORT_SUB",
                    tx_subxid: 2,
                    sub_id: 2,
                    parent_sub_id: 1,
                }),
                eq(&SubxactLifecycleEvent::ExecutorStart { subxid: 1, qd: qd2 }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "start",
                    subxid: 1,
                    qd: qd2,
                }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "end",
                    subxid: 1,
                    qd: qd2,
                }),
                eq(&SubxactLifecycleEvent::ExecutorFinish {
                    phase: "start",
                    subxid: 1,
                    qd: qd2,
                }),
                eq(&SubxactLifecycleEvent::ExecutorFinish {
                    phase: "end",
                    subxid: 1,
                    qd: qd2,
                }),
                eq(&SubxactLifecycleEvent::ExecutorEnd { subxid: 1, qd: qd2 }),
                eq(&SubxactLifecycleEvent::ExecutorStart { subxid: 1, qd: qd3 }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "start",
                    subxid: 1,
                    qd: qd3,
                }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "end",
                    subxid: 1,
                    qd: qd3,
                }),
                eq(&SubxactLifecycleEvent::ExecutorFinish {
                    phase: "start",
                    subxid: 1,
                    qd: qd3,
                }),
                eq(&SubxactLifecycleEvent::ExecutorFinish {
                    phase: "end",
                    subxid: 1,
                    qd: qd3,
                }),
                eq(&SubxactLifecycleEvent::ExecutorEnd { subxid: 1, qd: qd3 }),
                eq(&SubxactLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                eq(&SubxactLifecycleEvent::Xact {
                    phase: "PRE_COMMIT",
                }),
                eq(&SubxactLifecycleEvent::Xact { phase: "COMMIT" }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn nested_plpgsql_exceptions_inside_outer_select_unwind_only_inner_subxid() -> Result<()> {
        super::setup_test!(mut client, trace);

        client.simple_query(
            "CREATE TEMP TABLE t_exc_nested (value) AS VALUES (0); \
             CREATE FUNCTION fn_exc_inner_fail() RETURNS int LANGUAGE plpgsql AS $$ \
             BEGIN \
                 PERFORM 1 / value FROM t_exc_nested; \
                 RETURN 0; \
             END; $$; \
             CREATE FUNCTION fn_exc_nested() RETURNS int LANGUAGE plpgsql AS $$ \
             BEGIN \
                 BEGIN \
                     PERFORM 1; \
                     BEGIN \
                         PERFORM fn_exc_inner_fail(); \
                     EXCEPTION WHEN division_by_zero THEN \
                         PERFORM 2; \
                     END; \
                 EXCEPTION WHEN others THEN \
                     PERFORM 3; \
                 END; \
                 RETURN 1; \
             END; $$;",
        )?;
        trace.clear();

        client.simple_query("SELECT fn_exc_nested()")?;

        let events = subxact_lifecycle(&trace);
        let qds: Vec<&'static str> = events
            .iter()
            .filter_map(|e| match e {
                SubxactLifecycleEvent::ExecutorStart { qd, .. } => Some(*qd),
                _ => None,
            })
            .collect();
        assert_that!(qds, len(eq(5)));
        let (qd_outer, qd_pre, qd_mid, qd_leaf, qd_handler) =
            (qds[0], qds[1], qds[2], qds[3], qds[4]);
        assert_that!(qd_pre, not(eq(qd_outer)));
        assert_that!(qd_mid, not(eq(qd_outer)));
        assert_that!(qd_leaf, not(eq(qd_outer)));
        assert_that!(qd_leaf, not(eq(qd_mid)));
        assert_that!(qd_handler, not(eq(qd_outer)));

        verify_that!(
            events,
            elements_are![
                eq(&SubxactLifecycleEvent::ExecutorStart {
                    subxid: 1,
                    qd: qd_outer,
                }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "start",
                    subxid: 1,
                    qd: qd_outer,
                }),
                eq(&SubxactLifecycleEvent::Subxact {
                    phase: "START_SUB",
                    tx_subxid: 2,
                    sub_id: 2,
                    parent_sub_id: 1,
                }),
                eq(&SubxactLifecycleEvent::ExecutorStart {
                    subxid: 2,
                    qd: qd_pre,
                }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "start",
                    subxid: 2,
                    qd: qd_pre,
                }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "end",
                    subxid: 2,
                    qd: qd_pre,
                }),
                eq(&SubxactLifecycleEvent::ExecutorFinish {
                    phase: "start",
                    subxid: 2,
                    qd: qd_pre,
                }),
                eq(&SubxactLifecycleEvent::ExecutorFinish {
                    phase: "end",
                    subxid: 2,
                    qd: qd_pre,
                }),
                eq(&SubxactLifecycleEvent::ExecutorEnd {
                    subxid: 2,
                    qd: qd_pre,
                }),
                eq(&SubxactLifecycleEvent::Subxact {
                    phase: "START_SUB",
                    tx_subxid: 3,
                    sub_id: 3,
                    parent_sub_id: 2,
                }),
                eq(&SubxactLifecycleEvent::ExecutorStart {
                    subxid: 3,
                    qd: qd_mid,
                }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "start",
                    subxid: 3,
                    qd: qd_mid,
                }),
                eq(&SubxactLifecycleEvent::ExecutorStart {
                    subxid: 3,
                    qd: qd_leaf,
                }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "start",
                    subxid: 3,
                    qd: qd_leaf,
                }),
                eq(&SubxactLifecycleEvent::Subxact {
                    phase: "ABORT_SUB",
                    tx_subxid: 3,
                    sub_id: 3,
                    parent_sub_id: 2,
                }),
                eq(&SubxactLifecycleEvent::ExecutorStart {
                    subxid: 2,
                    qd: qd_handler,
                }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "start",
                    subxid: 2,
                    qd: qd_handler,
                }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "end",
                    subxid: 2,
                    qd: qd_handler,
                }),
                eq(&SubxactLifecycleEvent::ExecutorFinish {
                    phase: "start",
                    subxid: 2,
                    qd: qd_handler,
                }),
                eq(&SubxactLifecycleEvent::ExecutorFinish {
                    phase: "end",
                    subxid: 2,
                    qd: qd_handler,
                }),
                eq(&SubxactLifecycleEvent::ExecutorEnd {
                    subxid: 2,
                    qd: qd_handler,
                }),
                eq(&SubxactLifecycleEvent::Subxact {
                    phase: "OTHER_SUB",
                    tx_subxid: 2,
                    sub_id: 2,
                    parent_sub_id: 1,
                }),
                eq(&SubxactLifecycleEvent::Subxact {
                    phase: "COMMIT_SUB",
                    tx_subxid: 2,
                    sub_id: 2,
                    parent_sub_id: 1,
                }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "end",
                    subxid: 1,
                    qd: qd_outer,
                }),
                eq(&SubxactLifecycleEvent::ExecutorFinish {
                    phase: "start",
                    subxid: 1,
                    qd: qd_outer,
                }),
                eq(&SubxactLifecycleEvent::ExecutorFinish {
                    phase: "end",
                    subxid: 1,
                    qd: qd_outer,
                }),
                eq(&SubxactLifecycleEvent::ExecutorEnd {
                    subxid: 1,
                    qd: qd_outer,
                }),
                eq(&SubxactLifecycleEvent::Xact {
                    phase: "PRE_COMMIT",
                }),
                eq(&SubxactLifecycleEvent::Xact { phase: "COMMIT" }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn plpgsql_exception_inside_savepoint_preserves_savepoint_and_outer_select() -> Result<()> {
        super::setup_test!(mut client, trace);

        client.simple_query(
            "CREATE TEMP TABLE t_exc_sp (value) AS VALUES (0); \
             CREATE FUNCTION fn_exc_sp_catch() RETURNS int LANGUAGE plpgsql AS $$ \
             BEGIN \
                 PERFORM 1 / value FROM t_exc_sp; \
                 RETURN 0; \
             EXCEPTION WHEN division_by_zero THEN \
                 PERFORM 1; \
                 RETURN 99; \
             END; $$;",
        )?;
        trace.clear();

        client.simple_query("BEGIN")?;
        client.simple_query("SAVEPOINT s1")?;
        client.simple_query("SELECT fn_exc_sp_catch()")?;
        client.simple_query("COMMIT")?;

        let events = subxact_lifecycle(&trace);
        let qds: Vec<&'static str> = events
            .iter()
            .filter_map(|e| match e {
                SubxactLifecycleEvent::ExecutorStart { qd, .. } => Some(*qd),
                _ => None,
            })
            .collect();
        assert_that!(qds, len(eq(3)));
        let (qd_outer, qd_fail, qd_recovery) = (qds[0], qds[1], qds[2]);
        assert_that!(qd_fail, not(eq(qd_outer)));
        assert_that!(qd_recovery, not(eq(qd_outer)));

        verify_that!(
            events,
            elements_are![
                // BEGIN
                eq(&SubxactLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&SubxactLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // SAVEPOINT s1
                eq(&SubxactLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&SubxactLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 2,
                }),
                eq(&SubxactLifecycleEvent::Subxact {
                    phase: "START_SUB",
                    tx_subxid: 2,
                    sub_id: 2,
                    parent_sub_id: 1,
                }),
                // SELECT fn_exc_sp_catch()
                eq(&SubxactLifecycleEvent::ExecutorStart {
                    subxid: 2,
                    qd: qd_outer,
                }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "start",
                    subxid: 2,
                    qd: qd_outer,
                }),
                eq(&SubxactLifecycleEvent::Subxact {
                    phase: "START_SUB",
                    tx_subxid: 3,
                    sub_id: 3,
                    parent_sub_id: 2,
                }),
                eq(&SubxactLifecycleEvent::ExecutorStart {
                    subxid: 3,
                    qd: qd_fail,
                }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "start",
                    subxid: 3,
                    qd: qd_fail,
                }),
                eq(&SubxactLifecycleEvent::Subxact {
                    phase: "ABORT_SUB",
                    tx_subxid: 3,
                    sub_id: 3,
                    parent_sub_id: 2,
                }),
                eq(&SubxactLifecycleEvent::ExecutorStart {
                    subxid: 2,
                    qd: qd_recovery,
                }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "start",
                    subxid: 2,
                    qd: qd_recovery,
                }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "end",
                    subxid: 2,
                    qd: qd_recovery,
                }),
                eq(&SubxactLifecycleEvent::ExecutorFinish {
                    phase: "start",
                    subxid: 2,
                    qd: qd_recovery,
                }),
                eq(&SubxactLifecycleEvent::ExecutorFinish {
                    phase: "end",
                    subxid: 2,
                    qd: qd_recovery,
                }),
                eq(&SubxactLifecycleEvent::ExecutorEnd {
                    subxid: 2,
                    qd: qd_recovery,
                }),
                eq(&SubxactLifecycleEvent::ExecutorRun {
                    phase: "end",
                    subxid: 2,
                    qd: qd_outer,
                }),
                eq(&SubxactLifecycleEvent::ExecutorFinish {
                    phase: "start",
                    subxid: 2,
                    qd: qd_outer,
                }),
                eq(&SubxactLifecycleEvent::ExecutorFinish {
                    phase: "end",
                    subxid: 2,
                    qd: qd_outer,
                }),
                eq(&SubxactLifecycleEvent::ExecutorEnd {
                    subxid: 2,
                    qd: qd_outer,
                }),
                // COMMIT
                eq(&SubxactLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 2,
                }),
                eq(&SubxactLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 2,
                }),
                eq(&SubxactLifecycleEvent::Subxact {
                    phase: "OTHER_SUB",
                    tx_subxid: 2,
                    sub_id: 2,
                    parent_sub_id: 1,
                }),
                eq(&SubxactLifecycleEvent::Subxact {
                    phase: "COMMIT_SUB",
                    tx_subxid: 2,
                    sub_id: 2,
                    parent_sub_id: 1,
                }),
                eq(&SubxactLifecycleEvent::Xact {
                    phase: "PRE_COMMIT",
                }),
                eq(&SubxactLifecycleEvent::Xact { phase: "COMMIT" }),
            ]
        )
    }

    fn emit_log_and_xact_events(
        trace: &super::Trace,
    ) -> Vec<(&'static str, &'static str, &'static str)> {
        trace
            .read_rows()
            .into_iter()
            .filter_map(|row| match row.hook {
                "emit_log_hook" => {
                    let elevel = row.details.strip_prefix("elevel=")?.split_once(' ')?.0;
                    let sqlstate = row.details.split_once("sqlstate=")?.1.split_once(' ')?.0;
                    Some((row.hook, elevel, sqlstate))
                }
                "xact_callback" => Some((row.hook, row.phase, "")),
                _ => None,
            })
            .collect()
    }

    #[pgrx::pg_test]
    fn emit_log_hook_respects_log_min_messages() -> Result<()> {
        use pgrx::pg_sys;

        super::setup_test!(mut client, trace);

        let raise_block = "DO $$
             BEGIN
                 RAISE NOTICE 'test notice';
                 RAISE WARNING 'test warning';
                 RAISE EXCEPTION 'test error';
             END;
             $$";

        // Case 1: log_min_messages = 'notice' passes LOG, NOTICE, WARNING, and ERROR to emit_log_hook.
        client.simple_query("SET log_min_messages = 'notice'")?;
        trace.clear();
        assert_that!(client.simple_query(raise_block), err(anything()));
        client.check_connection()?;
        verify_that!(
            emit_log_and_xact_events(&trace),
            elements_are![
                eq(&("emit_log_hook", &*pg_sys::LOG.to_string(), "00000")),
                eq(&("emit_log_hook", &*pg_sys::NOTICE.to_string(), "00000")),
                eq(&("emit_log_hook", &*pg_sys::WARNING.to_string(), "01000")),
                eq(&("emit_log_hook", &*pg_sys::PGERROR.to_string(), "P0001")),
                eq(&("xact_callback", "ABORT", "")),
            ]
        )?;

        // Case 2: log_min_messages = 'warning' (default) suppresses NOTICE.
        client.simple_query("SET log_min_messages = 'warning'")?;
        trace.clear();
        assert_that!(client.simple_query(raise_block), err(anything()));
        client.check_connection()?;
        verify_that!(
            emit_log_and_xact_events(&trace),
            elements_are![
                eq(&("emit_log_hook", &*pg_sys::LOG.to_string(), "00000")),
                eq(&("emit_log_hook", &*pg_sys::WARNING.to_string(), "01000")),
                eq(&("emit_log_hook", &*pg_sys::PGERROR.to_string(), "P0001")),
                eq(&("xact_callback", "ABORT", "")),
            ]
        )?;

        // Case 3: log_min_messages = 'error' suppresses NOTICE and WARNING.
        client.simple_query("SET log_min_messages = 'error'")?;
        trace.clear();
        assert_that!(client.simple_query(raise_block), err(anything()));
        client.check_connection()?;
        verify_that!(
            emit_log_and_xact_events(&trace),
            elements_are![
                eq(&("emit_log_hook", &*pg_sys::LOG.to_string(), "00000")),
                eq(&("emit_log_hook", &*pg_sys::PGERROR.to_string(), "P0001")),
                eq(&("xact_callback", "ABORT", "")),
            ]
        )?;

        // Case 4: log_min_messages = 'log' keeps LOG (ranks above ERROR) while suppressing ERROR!
        client.simple_query("SET log_min_messages = 'log'")?;
        trace.clear();
        assert_that!(client.simple_query(raise_block), err(anything()));
        client.check_connection()?;
        verify_that!(
            emit_log_and_xact_events(&trace),
            elements_are![
                eq(&("emit_log_hook", &*pg_sys::LOG.to_string(), "00000")),
                eq(&("xact_callback", "ABORT", "")),
            ]
        )?;

        // Pre-executor syntax errors under 'log' run start_xact_command() before pg_parse_query(),
        // and fail before log_statement runs, so only xact_callback(ABORT) fires with no emit_log_hook.
        trace.clear();
        assert_that!(client.simple_query("SELECT FROM"), err(anything()));
        client.check_connection()?;
        verify_that!(
            emit_log_and_xact_events(&trace),
            elements_are![eq(&("xact_callback", "ABORT", ""))]
        )?;

        // Case 5: log_min_messages = 'fatal' suppresses both LOG and ERROR from emit_log_hook.
        client.simple_query("SET log_min_messages = 'fatal'")?;
        trace.clear();
        assert_that!(client.simple_query(raise_block), err(anything()));
        client.check_connection()?;
        verify_that!(
            emit_log_and_xact_events(&trace),
            elements_are![eq(&("xact_callback", "ABORT", ""))]
        )?;

        trace.clear();
        assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
        client.check_connection()?;
        verify_that!(
            emit_log_and_xact_events(&trace),
            elements_are![eq(&("xact_callback", "ABORT", ""))]
        )?;

        trace.clear();
        assert_that!(client.simple_query("SELECT FROM"), err(anything()));
        client.check_connection()?;
        verify_that!(
            emit_log_and_xact_events(&trace),
            elements_are![eq(&("xact_callback", "ABORT", ""))]
        )
    }

    #[pgrx::pg_test]
    fn do_block_syntax_analysis_and_planning_errors() -> Result<()> {
        super::setup_test!(mut client, trace);

        // Outer syntax error: fails in raw_parser before ProcessUtility_hook runs.
        trace.clear();
        assert_that!(client.simple_query("DO $$"), err(anything()));
        client.check_connection()?;
        verify_that!(
            trace.read(),
            elements_are![
                eq(&("emit_log_hook", "entry")), // ERROR: unterminated dollar-quoted string
                eq(&("xact_callback", "ABORT")),
            ]
        )?;

        // PL/pgSQL compile-time syntax error: inside ProcessUtility_hook(DO), skips inner pipeline hooks.
        trace.clear();
        assert_that!(
            client.simple_query("DO $$ BEGIN blah; END $$"),
            err(anything())
        );
        client.check_connection()?;
        verify_that!(
            trace.read(),
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("ProcessUtility_hook", "start")),
                eq(&("emit_log_hook", "entry")), // ERROR: syntax error
                eq(&("xact_callback", "ABORT")),
            ]
        )?;

        // Dynamic SQL syntax error: inside ProcessUtility_hook(DO). PL/pgSQL analyzes and plans
        // the `'blah'` expression first (evaluated via simple-expression path without ExecutorStart),
        // then raw_parser fails on `'blah'`.
        trace.clear();
        assert_that!(
            client.simple_query("DO $$ BEGIN EXECUTE 'blah'; END $$"),
            err(anything())
        );
        client.check_connection()?;
        verify_that!(
            trace.read(),
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("ProcessUtility_hook", "start")),
                eq(&("post_parse_analyze_hook", "start")), // `'blah'` expression
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("planner_hook", "end")),
                eq(&("emit_log_hook", "entry")), // ERROR: syntax error
                eq(&("xact_callback", "ABORT")),
            ]
        )?;

        // Analysis error (direct): inside ProcessUtility_hook(DO), skips inner pipeline hooks.
        trace.clear();
        assert_that!(
            client.simple_query("DO $$ BEGIN PERFORM * FROM non_existent_table; END $$"),
            err(anything())
        );
        client.check_connection()?;
        verify_that!(
            trace.read(),
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("ProcessUtility_hook", "start")),
                eq(&("emit_log_hook", "entry")), // ERROR: relation does not exist
                eq(&("xact_callback", "ABORT")),
            ]
        )?;

        // Analysis error (dynamic): analyzes/plans the string expression first, then fails
        // during analysis of the dynamic query.
        trace.clear();
        assert_that!(
            client.simple_query("DO $$ BEGIN EXECUTE 'SELECT * FROM non_existent_table'; END $$"),
            err(anything())
        );
        client.check_connection()?;
        verify_that!(
            trace.read(),
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("ProcessUtility_hook", "start")),
                eq(&("post_parse_analyze_hook", "start")), // SQL string expression
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("planner_hook", "end")),
                eq(&("emit_log_hook", "entry")), // ERROR: relation does not exist
                eq(&("xact_callback", "ABORT")),
            ]
        )?;

        // Planning error (direct): enters inner post_parse_analyze_hook and planner_hook inside
        // ProcessUtility_hook(DO), then fails before ExecutorStart_hook.
        trace.clear();
        assert_that!(
            client.simple_query("DO $$ BEGIN PERFORM 1 / 0; END $$"),
            err(anything())
        );
        client.check_connection()?;
        verify_that!(
            trace.read(),
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("ProcessUtility_hook", "start")),
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("emit_log_hook", "entry")), // ERROR: division by zero
                eq(&("xact_callback", "ABORT")),
            ]
        )?;

        // Planning error (dynamic): analyzes/plans the string expression first, then enters
        // post_parse_analyze_hook and planner_hook for the dynamic query before failing.
        trace.clear();
        assert_that!(
            client.simple_query("DO $$ BEGIN EXECUTE 'SELECT 1 / 0'; END $$"),
            err(anything())
        );
        client.check_connection()?;
        verify_that!(
            trace.read(),
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("ProcessUtility_hook", "start")),
                eq(&("post_parse_analyze_hook", "start")), // SQL string expression
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("planner_hook", "end")),
                eq(&("post_parse_analyze_hook", "start")), // dynamic SELECT 1 / 0
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("emit_log_hook", "entry")), // ERROR: division by zero
                eq(&("xact_callback", "ABORT")),
            ]
        )?;

        Ok(())
    }
}
