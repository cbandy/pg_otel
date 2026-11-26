// SPDX-License-Identifier: MIT

use super::*;

#[pgrx::pg_schema]
mod tests {
    use googletest::prelude::*;

    #[derive(Debug, PartialEq, Eq)]
    enum ParallelEvent {
        Executor {
            hook: &'static str,
            worker: i32,
            parallel_mode: bool,
            param: Option<&'static str>,
        },
        Xact {
            phase: &'static str,
            worker: i32,
        },
    }

    fn parse_executor_details(details: &'static str) -> (Option<bool>, Option<&'static str>) {
        let head = details.split_once(" loc=").map_or(details, |(h, _)| h);
        let mut parallel_mode = None;
        let mut param = None;

        for token in head.split(' ') {
            if let Some(v) = token.strip_prefix("parallel_mode=") {
                parallel_mode = v.parse().ok();
            } else if let Some(v) = token.strip_prefix("guc_param=") {
                param = Some(v.trim_matches('"'));
            }
        }

        (parallel_mode, param)
    }

    fn parallel_events(filename: &str) -> Vec<ParallelEvent> {
        super::read_trace_rows(filename)
            .into_iter()
            .filter_map(|row| {
                let worker: i32 = row.worker.parse().ok()?;

                match (row.hook, row.phase) {
                    ("ExecutorStart_hook" | "ExecutorEnd_hook", "start") => {
                        let (parallel_mode, param) = parse_executor_details(row.details);
                        Some(ParallelEvent::Executor {
                            hook: row.hook,
                            worker,
                            parallel_mode: parallel_mode?,
                            param,
                        })
                    }
                    ("xact_callback", _) => Some(ParallelEvent::Xact {
                        phase: row.phase,
                        worker,
                    }),
                    _ => None,
                }
            })
            .collect()
    }

    fn partition_leader_worker(
        events: Vec<ParallelEvent>,
    ) -> (Vec<ParallelEvent>, Vec<ParallelEvent>) {
        let mut leader = Vec::new();
        let mut worker = Vec::new();
        for ev in events {
            let is_leader = match &ev {
                ParallelEvent::Executor { worker, .. } | ParallelEvent::Xact { worker, .. } => {
                    *worker < 0
                }
            };
            if is_leader {
                leader.push(ev);
            } else {
                worker.push(ev);
            }
        }
        (leader, worker)
    }

    fn enable_parallel_regress(client: &mut postgres::Client) -> Result<()> {
        client.simple_query(cfg_select! {
            any(feature = "pg13", feature = "pg14", feature = "pg15") => {
                "SET force_parallel_mode = regress; SET max_parallel_workers_per_gather = 1"
            }
            _ => {
                "SET debug_parallel_query = regress; SET max_parallel_workers_per_gather = 1"
            }
        })?;
        Ok(())
    }

    type HookPhase = (&'static str, &'static str);

    fn partition_events_by_pid(filename: &str) -> (Vec<HookPhase>, Vec<HookPhase>) {
        let rows = super::read_trace_rows(filename);
        let leader_pid = rows
            .iter()
            .find(|row| row.hook == "emit_log_hook")
            .map(|row| row.pid)
            .expect("leader emit_log_hook row");

        let mut leader_events = Vec::new();
        let mut worker_events = Vec::new();
        for row in rows {
            if row.pid == leader_pid {
                leader_events.push((row.hook, row.phase));
            } else {
                worker_events.push((row.hook, row.phase));
            }
        }
        (leader_events, worker_events)
    }

    #[pgrx::pg_test]
    fn parallel_query_executes_parallel_commit_callback() -> Result<()> {
        let filename = "parallel_query_executes_parallel_commit_callback";
        let mut client = super::setup_test(filename);
        enable_parallel_regress(&mut client)?;

        client.simple_query("CREATE TABLE t_par AS SELECT generate_series(1, 1000) AS id")?;
        super::clear_trace(filename);

        client.simple_query("SELECT count(*) FROM t_par")?;

        let (leader_events, worker_events) = partition_events_by_pid(filename);
        client.simple_query("DROP TABLE t_par")?;

        verify_that!(
            leader_events,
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
                eq(&("ExecutorRun_hook", "end")),
                eq(&("ExecutorFinish_hook", "start")),
                eq(&("ExecutorFinish_hook", "end")),
                eq(&("ExecutorEnd_hook", "start")),
                eq(&("ExecutorEnd_hook", "end")),
                eq(&("xact_callback", "PRE_COMMIT")),
                eq(&("xact_callback", "COMMIT")),
            ]
        )?;

        // Parallel workers spawn and run to completion inside leader's ExecutorRun (fan out)
        // https://postgr.es/m/18545-feba138862f19aaa@postgresql.org
        let mut expected_worker = Vec::new();
        #[cfg(any(
            feature = "pg13",
            feature = "pg14",
            feature = "pg15",
            feature = "pg16",
            feature = "pg17"
        ))]
        expected_worker.extend([("xact_callback", "PRE_COMMIT"), ("xact_callback", "COMMIT")]);
        expected_worker.extend([
            ("ExecutorStart_hook", "start"),
            ("ExecutorCheckPerms_hook", "start"),
            ("ExecutorCheckPerms_hook", "end"),
            ("ExecutorStart_hook", "end"),
            ("ExecutorRun_hook", "start"),
            ("ExecutorRun_hook", "end"),
            ("ExecutorFinish_hook", "start"),
            ("ExecutorFinish_hook", "end"),
            ("ExecutorEnd_hook", "start"),
            ("ExecutorEnd_hook", "end"),
            ("xact_callback", "PARALLEL_PRE_COMMIT"),
            ("xact_callback", "PARALLEL_COMMIT"),
        ]);

        verify_that!(worker_events, container_eq(expected_worker))
    }

    #[pgrx::pg_test]
    fn parallel_query_error_runs_parallel_abort_callback() -> Result<()> {
        let filename = "parallel_query_error_runs_parallel_abort_callback";
        let mut client = super::setup_test(filename);
        enable_parallel_regress(&mut client)?;

        client.simple_query("CREATE TABLE t_par_err AS SELECT 0 AS value")?;
        super::clear_trace(filename);

        assert_that!(
            client.simple_query("SELECT 1 / value FROM t_par_err"),
            err(anything())
        );
        client.check_connection()?;

        let (leader_events, worker_events) = partition_events_by_pid(filename);
        client.simple_query("DROP TABLE t_par_err")?;

        verify_that!(
            leader_events,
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
        )?;

        let mut expected_worker = Vec::new();
        #[cfg(any(
            feature = "pg13",
            feature = "pg14",
            feature = "pg15",
            feature = "pg16",
            feature = "pg17"
        ))]
        expected_worker.extend([("xact_callback", "PRE_COMMIT"), ("xact_callback", "COMMIT")]);
        expected_worker.extend([
            ("ExecutorStart_hook", "start"),
            ("ExecutorCheckPerms_hook", "start"),
            ("ExecutorCheckPerms_hook", "end"),
            ("ExecutorStart_hook", "end"),
            ("ExecutorRun_hook", "start"),
            ("emit_log_hook", "entry"), // ERROR: division by zero in worker
            ("xact_callback", "PARALLEL_ABORT"),
        ]);

        verify_that!(worker_events, container_eq(expected_worker))
    }

    #[pgrx::pg_test]
    fn parallel_worker_number_parallel_mode_and_guc_propagation() -> Result<()> {
        let filename = "parallel_worker_number_parallel_mode_and_guc_propagation";
        let mut client = super::setup_test(filename);
        enable_parallel_regress(&mut client)?;

        client.simple_query("CREATE TABLE t_par_state AS SELECT generate_series(1, 1000) AS id")?;
        client.simple_query("SET behavior.guc_param = 'propagate_on_executor_start'")?;
        super::clear_trace(filename);

        client.simple_query("SELECT count(*) FROM t_par_state")?;
        let (leader, worker) = partition_leader_worker(parallel_events(filename));
        let remaining: String = client
            .query_one("SELECT current_setting('behavior.guc_param')", &[])?
            .get(0);
        client.simple_query("DROP TABLE t_par_state")?;

        verify_that!(remaining, eq(""))?;
        verify_that!(
            leader,
            elements_are![
                eq(&ParallelEvent::Executor {
                    hook: "ExecutorStart_hook",
                    worker: -1,
                    parallel_mode: true,
                    param: Some("propagated_by_executor_start"),
                }),
                eq(&ParallelEvent::Executor {
                    hook: "ExecutorEnd_hook",
                    worker: -1,
                    parallel_mode: true,
                    param: Some("propagated_by_executor_start"),
                }),
                eq(&ParallelEvent::Xact {
                    phase: "PRE_COMMIT",
                    worker: -1,
                }),
                eq(&ParallelEvent::Xact {
                    phase: "COMMIT",
                    worker: -1,
                }),
            ]
        )?;

        let mut expected_worker = Vec::new();
        #[cfg(any(
            feature = "pg13",
            feature = "pg14",
            feature = "pg15",
            feature = "pg16",
            feature = "pg17"
        ))]
        expected_worker.extend([
            ParallelEvent::Xact {
                phase: "PRE_COMMIT",
                worker: 0,
            },
            ParallelEvent::Xact {
                phase: "COMMIT",
                worker: 0,
            },
        ]);
        expected_worker.extend([
            ParallelEvent::Executor {
                hook: "ExecutorStart_hook",
                worker: 0,
                parallel_mode: false,
                param: Some("propagated_by_executor_start"),
            },
            ParallelEvent::Executor {
                hook: "ExecutorEnd_hook",
                worker: 0,
                parallel_mode: false,
                param: Some("propagated_by_executor_start"),
            },
            ParallelEvent::Xact {
                phase: "PARALLEL_PRE_COMMIT",
                worker: 0,
            },
            ParallelEvent::Xact {
                phase: "PARALLEL_COMMIT",
                worker: 0,
            },
        ]);
        verify_that!(worker, container_eq(expected_worker))
    }

    #[pgrx::pg_test]
    fn nested_parallel_query_in_do_and_cursor_guc_serialization_timing() -> Result<()> {
        let filename = "nested_parallel_query_in_do_and_cursor_guc_serialization_timing";
        let mut client = super::setup_test(filename);
        enable_parallel_regress(&mut client)?;

        client.simple_query(
            "CREATE TABLE t_par_nested_state AS SELECT generate_series(1, 1000) AS id",
        )?;

        // 1. Nested parallel query inside DO propagates GUC to worker.
        client.simple_query("SET behavior.guc_param = 'propagate_on_executor_start'")?;
        super::clear_trace(filename);
        client.simple_query("DO $$ BEGIN PERFORM count(*) FROM t_par_nested_state; END $$")?;
        let (do_leader, do_worker) = partition_leader_worker(parallel_events(filename));

        verify_that!(
            do_leader,
            elements_are![
                eq(&ParallelEvent::Executor {
                    hook: "ExecutorStart_hook",
                    worker: -1,
                    parallel_mode: true,
                    param: Some("propagated_by_executor_start"),
                }),
                eq(&ParallelEvent::Executor {
                    hook: "ExecutorEnd_hook",
                    worker: -1,
                    parallel_mode: true,
                    param: Some("propagated_by_executor_start"),
                }),
                eq(&ParallelEvent::Xact {
                    phase: "PRE_COMMIT",
                    worker: -1,
                }),
                eq(&ParallelEvent::Xact {
                    phase: "COMMIT",
                    worker: -1,
                }),
            ]
        )?;
        verify_that!(
            do_worker,
            all!(
                contains(eq(&ParallelEvent::Executor {
                    hook: "ExecutorStart_hook",
                    worker: 0,
                    parallel_mode: false,
                    param: Some("propagated_by_executor_start"),
                })),
                contains(eq(&ParallelEvent::Executor {
                    hook: "ExecutorEnd_hook",
                    worker: 0,
                    parallel_mode: false,
                    param: Some("propagated_by_executor_start"),
                })),
            )
        )?;

        // 2. Parallel cursor: DECLARE CURSOR omits CURSOR_OPT_PARALLEL_OK, so parallelModeNeeded
        //    is false and the cursor runs sequentially without launching parallel workers.
        client.simple_query("SET behavior.guc_param = 'propagate_on_executor_start'")?;
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query("DECLARE c_par CURSOR FOR SELECT count(*) FROM t_par_nested_state")?;
        client.simple_query("SET behavior.guc_param = 'changed_before_fetch'")?;
        client.simple_query("FETCH 1 FROM c_par")?;
        client.simple_query("CLOSE c_par")?;
        client.simple_query("COMMIT")?;

        let (cur_leader, cur_worker) = partition_leader_worker(parallel_events(filename));
        client.simple_query("DROP TABLE t_par_nested_state")?;

        verify_that!(
            cur_leader,
            elements_are![
                eq(&ParallelEvent::Executor {
                    hook: "ExecutorStart_hook",
                    worker: -1,
                    parallel_mode: false,
                    param: Some("propagate_on_executor_start"),
                }),
                eq(&ParallelEvent::Executor {
                    hook: "ExecutorEnd_hook",
                    worker: -1,
                    parallel_mode: false,
                    param: Some("changed_before_fetch"),
                }),
                eq(&ParallelEvent::Xact {
                    phase: "PRE_COMMIT",
                    worker: -1,
                }),
                eq(&ParallelEvent::Xact {
                    phase: "COMMIT",
                    worker: -1,
                }),
            ]
        )?;
        verify_that!(cur_worker, is_empty())
    }

    #[pgrx::pg_test]
    fn nested_sql_inside_parallel_worker_runs_paired_executor_hooks() -> Result<()> {
        let filename = "nested_sql_inside_parallel_worker_runs_paired_executor_hooks";
        let mut client = super::setup_test(filename);
        enable_parallel_regress(&mut client)?;

        client.simple_query(
            "CREATE TABLE t_par_fn AS SELECT 1 AS id; \
             CREATE FUNCTION fn_par_nested_sql(x int) RETURNS int \
             LANGUAGE plpgsql PARALLEL SAFE AS $$ \
             BEGIN \
                 PERFORM 1; \
                 RETURN x; \
             END; $$;",
        )?;
        client.simple_query("SET behavior.guc_param = 'propagate_on_executor_start'")?;
        super::clear_trace(filename);

        client.simple_query("SELECT fn_par_nested_sql(id) FROM t_par_fn")?;
        let (_leader, worker) = partition_leader_worker(parallel_events(filename));
        client.simple_query("DROP FUNCTION fn_par_nested_sql(int); DROP TABLE t_par_fn")?;

        let mut expected_worker = Vec::new();
        #[cfg(any(
            feature = "pg13",
            feature = "pg14",
            feature = "pg15",
            feature = "pg16",
            feature = "pg17"
        ))]
        expected_worker.extend([
            ParallelEvent::Xact {
                phase: "PRE_COMMIT",
                worker: 0,
            },
            ParallelEvent::Xact {
                phase: "COMMIT",
                worker: 0,
            },
        ]);
        expected_worker.extend([
            ParallelEvent::Executor {
                hook: "ExecutorStart_hook",
                worker: 0,
                parallel_mode: false,
                param: Some("propagated_by_executor_start"),
            },
            ParallelEvent::Executor {
                hook: "ExecutorStart_hook",
                worker: 0,
                parallel_mode: false,
                param: Some("propagated_by_executor_start"),
            },
            ParallelEvent::Executor {
                hook: "ExecutorEnd_hook",
                worker: 0,
                parallel_mode: false,
                param: Some("propagated_by_executor_start"),
            },
            ParallelEvent::Executor {
                hook: "ExecutorEnd_hook",
                worker: 0,
                parallel_mode: false,
                param: Some("propagated_by_executor_start"),
            },
            ParallelEvent::Xact {
                phase: "PARALLEL_PRE_COMMIT",
                worker: 0,
            },
            ParallelEvent::Xact {
                phase: "PARALLEL_COMMIT",
                worker: 0,
            },
        ]);

        verify_that!(worker, container_eq(expected_worker))
    }
}
