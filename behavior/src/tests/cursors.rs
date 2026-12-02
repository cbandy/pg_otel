// SPDX-License-Identifier: MIT

use super::*;

#[pgrx::pg_schema]
mod tests {
    use googletest::prelude::*;

    #[pgrx::pg_test]
    fn extended_query_cursor_fetch_executes_incrementally() -> Result<()> {
        let filename = "extended_query_cursor_fetch_executes_incrementally";
        let mut client = super::setup_test(filename);
        super::clear_trace(filename);

        client.execute("BEGIN", &[])?;
        client.execute("DECLARE c CURSOR FOR SELECT 1", &[])?;
        client.execute("FETCH 1 FROM c", &[])?;
        client.execute("CLOSE c", &[])?;
        client.execute("COMMIT", &[])?;

        let mut expected = vec![
            // BEGIN
            ("post_parse_analyze_hook", "start"),
            ("post_parse_analyze_hook", "end"),
            ("xact_callback", "PRE_COMMIT"),
            ("xact_callback", "COMMIT"),
            ("emit_log_hook", "entry"), // LOG: statement: BEGIN
            ("ProcessUtility_hook", "start"),
            ("ProcessUtility_hook", "end"),
            // DECLARE
            ("post_parse_analyze_hook", "start"),
            ("post_parse_analyze_hook", "end"),
            ("emit_log_hook", "entry"), // LOG: statement: DECLARE
            ("ProcessUtility_hook", "start"),
        ];

        // PG18+ parses the cursor target subquery inside ProcessUtility_hook
        if !cfg!(any(
            feature = "pg13",
            feature = "pg14",
            feature = "pg15",
            feature = "pg16",
            feature = "pg17",
        )) {
            expected.push(("post_parse_analyze_hook", "start"));
            expected.push(("post_parse_analyze_hook", "end"));
        }

        expected.extend([
            ("planner_hook", "start"),
            ("planner_hook", "end"),
            ("ExecutorStart_hook", "start"),
            ("ExecutorCheckPerms_hook", "start"),
            ("ExecutorCheckPerms_hook", "end"),
            ("ExecutorStart_hook", "end"),
            ("ProcessUtility_hook", "end"),
            // FETCH
            ("post_parse_analyze_hook", "start"),
            ("post_parse_analyze_hook", "end"),
            ("emit_log_hook", "entry"), // LOG: statement: FETCH
            ("ProcessUtility_hook", "start"),
            ("ExecutorRun_hook", "start"),
            ("ExecutorRun_hook", "end"),
            ("ProcessUtility_hook", "end"),
            // CLOSE
            ("post_parse_analyze_hook", "start"),
            ("post_parse_analyze_hook", "end"),
            ("emit_log_hook", "entry"), // LOG: statement: CLOSE
            ("ProcessUtility_hook", "start"),
            ("ExecutorFinish_hook", "start"),
            ("ExecutorFinish_hook", "end"),
            ("ExecutorEnd_hook", "start"),
            ("ExecutorEnd_hook", "end"),
            ("ProcessUtility_hook", "end"),
            // COMMIT
            ("post_parse_analyze_hook", "start"),
            ("post_parse_analyze_hook", "end"),
            ("emit_log_hook", "entry"), // LOG: statement: COMMIT
            ("ProcessUtility_hook", "start"),
            ("ProcessUtility_hook", "end"),
            ("xact_callback", "PRE_COMMIT"),
            ("xact_callback", "COMMIT"),
        ]);

        verify_that!(super::read_trace(filename), container_eq(expected))
    }

    #[pgrx::pg_test]
    fn simple_query_cursor_fetch_executes_incrementally() -> Result<()> {
        let filename = "simple_query_cursor_fetch_executes_incrementally";
        let mut client = super::setup_test(filename);
        super::clear_trace(filename);

        client.simple_query(
            "BEGIN; DECLARE c CURSOR FOR SELECT 1; FETCH 1 FROM c; CLOSE c; COMMIT",
        )?;

        let mut expected = vec![
            ("emit_log_hook", "entry"), // LOG: statement: BEGIN + DECLARE + FETCH + CLOSE + COMMIT
            // BEGIN
            ("post_parse_analyze_hook", "start"),
            ("post_parse_analyze_hook", "end"),
            ("ProcessUtility_hook", "start"),
            ("ProcessUtility_hook", "end"),
            // DECLARE
            ("post_parse_analyze_hook", "start"),
            ("post_parse_analyze_hook", "end"),
            ("ProcessUtility_hook", "start"),
        ];

        // PG18+ parses the cursor target subquery inside ProcessUtility_hook
        if !cfg!(any(
            feature = "pg13",
            feature = "pg14",
            feature = "pg15",
            feature = "pg16",
            feature = "pg17",
        )) {
            expected.push(("post_parse_analyze_hook", "start"));
            expected.push(("post_parse_analyze_hook", "end"));
        }

        expected.extend([
            ("planner_hook", "start"),
            ("planner_hook", "end"),
            ("ExecutorStart_hook", "start"),
            ("ExecutorCheckPerms_hook", "start"),
            ("ExecutorCheckPerms_hook", "end"),
            ("ExecutorStart_hook", "end"),
            ("ProcessUtility_hook", "end"),
            // FETCH
            ("post_parse_analyze_hook", "start"),
            ("post_parse_analyze_hook", "end"),
            ("ProcessUtility_hook", "start"),
            ("ExecutorRun_hook", "start"),
            ("ExecutorRun_hook", "end"),
            ("ProcessUtility_hook", "end"),
            // CLOSE
            ("post_parse_analyze_hook", "start"),
            ("post_parse_analyze_hook", "end"),
            ("ProcessUtility_hook", "start"),
            ("ExecutorFinish_hook", "start"),
            ("ExecutorFinish_hook", "end"),
            ("ExecutorEnd_hook", "start"),
            ("ExecutorEnd_hook", "end"),
            ("ProcessUtility_hook", "end"),
            // COMMIT
            ("post_parse_analyze_hook", "start"),
            ("post_parse_analyze_hook", "end"),
            ("ProcessUtility_hook", "start"),
            ("ProcessUtility_hook", "end"),
            ("xact_callback", "PRE_COMMIT"),
            ("xact_callback", "COMMIT"),
        ]);

        verify_that!(super::read_trace(filename), container_eq(expected))
    }

    fn executor_qd_events(filename: &str) -> Vec<(&'static str, &'static str, &'static str)> {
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
            .collect()
    }

    #[pgrx::pg_test]
    fn interleaved_cursors_use_distinct_query_descs_and_close_non_lifo() -> Result<()> {
        let filename = "interleaved_cursors_use_distinct_query_descs_and_close_non_lifo";
        let mut client = super::setup_test(filename);
        super::clear_trace(filename);

        client.execute("BEGIN", &[])?;
        client.execute("DECLARE c1 CURSOR FOR SELECT 1", &[])?;
        client.execute("DECLARE c2 CURSOR FOR SELECT 2", &[])?;
        client.execute("FETCH 1 FROM c1", &[])?;
        client.execute("FETCH 1 FROM c2", &[])?;
        client.execute("CLOSE c1", &[])?;
        client.execute("CLOSE c2", &[])?;
        client.execute("COMMIT", &[])?;

        let events = executor_qd_events(filename);
        assert_that!(events, len(eq(12)));
        let qd1 = events[0].2;
        let qd2 = events[1].2;
        assert_that!(qd1, not(eq(qd2)));

        verify_that!(
            events,
            elements_are![
                eq(&("ExecutorStart_hook", "start", qd1)),
                eq(&("ExecutorStart_hook", "start", qd2)),
                eq(&("ExecutorRun_hook", "start", qd1)),
                eq(&("ExecutorRun_hook", "end", qd1)),
                eq(&("ExecutorRun_hook", "start", qd2)),
                eq(&("ExecutorRun_hook", "end", qd2)),
                eq(&("ExecutorFinish_hook", "start", qd1)),
                eq(&("ExecutorFinish_hook", "end", qd1)),
                eq(&("ExecutorEnd_hook", "start", qd1)),
                eq(&("ExecutorFinish_hook", "start", qd2)),
                eq(&("ExecutorFinish_hook", "end", qd2)),
                eq(&("ExecutorEnd_hook", "start", qd2)),
            ]
        )
    }

    #[pgrx::pg_test]
    fn aborted_transaction_with_open_cursor_skips_executor_end() -> Result<()> {
        let filename = "aborted_transaction_with_open_cursor_skips_executor_end";
        let mut client = super::setup_test(filename);
        super::clear_trace(filename);

        client.simple_query("BEGIN")?;
        client.simple_query("DECLARE c CURSOR FOR SELECT 1")?;
        assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
        client.check_connection()?;
        client.simple_query("ROLLBACK")?;

        let trace = super::read_trace(filename);
        verify_that!(
            trace,
            all!(
                contains(eq(&("ExecutorStart_hook", "start"))),
                contains(eq(&("xact_callback", "ABORT"))),
                not(contains(eq(&("ExecutorEnd_hook", "start")))),
            )
        )
    }

    #[derive(Debug, PartialEq, Eq)]
    enum CursorLifecycleEvent {
        ProcessUtility {
            phase: &'static str,
            subxid: u32,
        },
        Executor {
            hook: &'static str,
            phase: &'static str,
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

    fn cursor_lifecycle(filename: &str) -> Vec<CursorLifecycleEvent> {
        super::read_trace_rows(filename)
            .into_iter()
            .filter_map(|row| {
                let subxid: u32 = row.tx_subxid.parse().ok()?;

                match (row.hook, row.phase) {
                    ("ProcessUtility_hook", "start" | "end") => {
                        Some(CursorLifecycleEvent::ProcessUtility {
                            phase: row.phase,
                            subxid,
                        })
                    }
                    ("ExecutorStart_hook" | "ExecutorEnd_hook", "start")
                    | ("ExecutorRun_hook" | "ExecutorFinish_hook", "start" | "end") => {
                        Some(CursorLifecycleEvent::Executor {
                            hook: row.hook,
                            phase: row.phase,
                            subxid,
                            qd: parse_qd(row.details)?,
                        })
                    }
                    ("subxact_callback", _) => {
                        let (sub_id, parent_sub_id) = parse_subxact_ids(row.details)?;
                        Some(CursorLifecycleEvent::Subxact {
                            phase: row.phase,
                            tx_subxid: subxid,
                            sub_id,
                            parent_sub_id,
                        })
                    }
                    ("xact_callback", _) => Some(CursorLifecycleEvent::Xact { phase: row.phase }),
                    _ => None,
                }
            })
            .collect()
    }

    #[pgrx::pg_test]
    fn unclosed_cursor_closes_on_commit_and_skips_executor_end_on_rollback() -> Result<()> {
        let filename = "unclosed_cursor_closes_on_commit_and_skips_executor_end_on_rollback";
        let mut client = super::setup_test(filename);

        // 1. Unclosed cursor at COMMIT is closed by PreCommit_Portals before xact_callback(PRE_COMMIT).
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query("DECLARE c_unclosed_commit CURSOR FOR SELECT 1")?;
        client.simple_query("FETCH 1 FROM c_unclosed_commit")?;
        client.simple_query("COMMIT")?;

        let commit_events = cursor_lifecycle(filename);
        let commit_qd = commit_events
            .iter()
            .find_map(|e| match e {
                CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    qd,
                    ..
                } => Some(*qd),
                _ => None,
            })
            .expect("expected ExecutorStart_hook");

        verify_that!(
            commit_events,
            elements_are![
                // BEGIN
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // DECLARE
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    phase: "start",
                    subxid: 1,
                    qd: commit_qd,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // FETCH
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "start",
                    subxid: 1,
                    qd: commit_qd,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "end",
                    subxid: 1,
                    qd: commit_qd,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // COMMIT -> PreCommit_Portals closes the unclosed cursor before PRE_COMMIT
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorFinish_hook",
                    phase: "start",
                    subxid: 1,
                    qd: commit_qd,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorFinish_hook",
                    phase: "end",
                    subxid: 1,
                    qd: commit_qd,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorEnd_hook",
                    phase: "start",
                    subxid: 1,
                    qd: commit_qd,
                }),
                eq(&CursorLifecycleEvent::Xact {
                    phase: "PRE_COMMIT",
                }),
                eq(&CursorLifecycleEvent::Xact { phase: "COMMIT" }),
            ]
        )?;

        // 2. Unclosed cursor at explicit ROLLBACK skips ExecutorFinish/ExecutorEnd via AtAbort_Portals.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query("DECLARE c_unclosed_rb CURSOR FOR SELECT 1")?;
        client.simple_query("FETCH 1 FROM c_unclosed_rb")?;
        client.simple_query("ROLLBACK")?;

        let rb_events = cursor_lifecycle(filename);
        let rb_qd = rb_events
            .iter()
            .find_map(|e| match e {
                CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    qd,
                    ..
                } => Some(*qd),
                _ => None,
            })
            .expect("expected ExecutorStart_hook");

        verify_that!(
            rb_events,
            elements_are![
                // BEGIN
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // DECLARE
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    phase: "start",
                    subxid: 1,
                    qd: rb_qd,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // FETCH
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "start",
                    subxid: 1,
                    qd: rb_qd,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "end",
                    subxid: 1,
                    qd: rb_qd,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // ROLLBACK
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Xact { phase: "ABORT" }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn with_hold_cursor_materializes_on_commit_and_post_commit_ops_skip_executor() -> Result<()> {
        let filename = "with_hold_cursor_materializes_on_commit_and_post_commit_ops_skip_executor";
        let mut client = super::setup_test(filename);
        super::clear_trace(filename);

        client.simple_query("BEGIN")?;
        client.simple_query("DECLARE c_hold CURSOR WITH HOLD FOR SELECT 1")?;
        client.simple_query("COMMIT")?;
        client.simple_query("FETCH 1 FROM c_hold")?;
        client.simple_query("CLOSE c_hold")?;

        let events = cursor_lifecycle(filename);
        let qd = events
            .iter()
            .find_map(|e| match e {
                CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    qd,
                    ..
                } => Some(*qd),
                _ => None,
            })
            .expect("expected ExecutorStart_hook");

        verify_that!(
            events,
            elements_are![
                // BEGIN
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // DECLARE ... WITH HOLD
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    phase: "start",
                    subxid: 1,
                    qd,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // COMMIT -> PersistHoldablePortal runs, finishes, and ends the executor before PRE_COMMIT
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "start",
                    subxid: 1,
                    qd,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "end",
                    subxid: 1,
                    qd,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorFinish_hook",
                    phase: "start",
                    subxid: 1,
                    qd,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorFinish_hook",
                    phase: "end",
                    subxid: 1,
                    qd,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorEnd_hook",
                    phase: "start",
                    subxid: 1,
                    qd,
                }),
                eq(&CursorLifecycleEvent::Xact {
                    phase: "PRE_COMMIT",
                }),
                eq(&CursorLifecycleEvent::Xact { phase: "COMMIT" }),
                // Post-commit FETCH reads from the materialized tuplestore (no ExecutorRun)
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Xact {
                    phase: "PRE_COMMIT",
                }),
                eq(&CursorLifecycleEvent::Xact { phase: "COMMIT" }),
                // Post-commit CLOSE drops the static portal (no ExecutorFinish/ExecutorEnd)
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Xact {
                    phase: "PRE_COMMIT",
                }),
                eq(&CursorLifecycleEvent::Xact { phase: "COMMIT" }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn savepoint_abort_and_rollback_to_drop_inner_cursor_but_preserve_outer_cursor() -> Result<()> {
        let filename =
            "savepoint_abort_and_rollback_to_drop_inner_cursor_but_preserve_outer_cursor";
        let mut client = super::setup_test(filename);

        // 1. Error inside savepoint drops inner cursor without ExecutorEnd while keeping outer cursor.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query("DECLARE c_outer CURSOR FOR SELECT 1")?;
        client.simple_query("SAVEPOINT s1")?;
        client.simple_query("DECLARE c_inner CURSOR FOR SELECT 2")?;
        assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
        client.check_connection()?;
        client.simple_query("ROLLBACK TO s1")?;
        client.simple_query("FETCH 1 FROM c_outer")?;
        client.simple_query("CLOSE c_outer")?;
        client.simple_query("COMMIT")?;

        let err_events = cursor_lifecycle(filename);
        let err_qds: Vec<&'static str> = err_events
            .iter()
            .filter_map(|e| match e {
                CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    qd,
                    ..
                } => Some(*qd),
                _ => None,
            })
            .collect();
        assert_that!(err_qds, len(eq(2)));
        let (qd_outer, qd_inner) = (err_qds[0], err_qds[1]);
        assert_that!(qd_outer, not(eq(qd_inner)));

        verify_that!(
            err_events,
            elements_are![
                // BEGIN
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // DECLARE c_outer
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_outer,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // SAVEPOINT s1
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 2,
                }),
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "START_SUB",
                    tx_subxid: 2,
                    sub_id: 2,
                    parent_sub_id: 1,
                }),
                // DECLARE c_inner
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 2,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    phase: "start",
                    subxid: 2,
                    qd: qd_inner,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 2,
                }),
                // SELECT 1 / 0 -> subxact 2 aborts (c_inner skips ExecutorEnd)
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "ABORT_SUB",
                    tx_subxid: 2,
                    sub_id: 2,
                    parent_sub_id: 1,
                }),
                // ROLLBACK TO s1 -> restarts savepoint as subxid 3
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 2,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 2,
                }),
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "START_SUB",
                    tx_subxid: 3,
                    sub_id: 3,
                    parent_sub_id: 1,
                }),
                // FETCH 1 FROM c_outer
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 3,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "start",
                    subxid: 3,
                    qd: qd_outer,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "end",
                    subxid: 3,
                    qd: qd_outer,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 3,
                }),
                // CLOSE c_outer
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 3,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorFinish_hook",
                    phase: "start",
                    subxid: 3,
                    qd: qd_outer,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorFinish_hook",
                    phase: "end",
                    subxid: 3,
                    qd: qd_outer,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorEnd_hook",
                    phase: "start",
                    subxid: 3,
                    qd: qd_outer,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 3,
                }),
                // COMMIT
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 3,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 3,
                }),
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "OTHER_SUB",
                    tx_subxid: 3,
                    sub_id: 3,
                    parent_sub_id: 1,
                }),
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "COMMIT_SUB",
                    tx_subxid: 3,
                    sub_id: 3,
                    parent_sub_id: 1,
                }),
                eq(&CursorLifecycleEvent::Xact {
                    phase: "PRE_COMMIT",
                }),
                eq(&CursorLifecycleEvent::Xact { phase: "COMMIT" }),
            ]
        )?;

        // 2. Explicit ROLLBACK TO s1 with no error also drops c_inner without ExecutorEnd while keeping c_outer.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query("DECLARE c_outer CURSOR FOR SELECT 1")?;
        client.simple_query("SAVEPOINT s1")?;
        client.simple_query("DECLARE c_inner CURSOR FOR SELECT 2")?;
        client.simple_query("ROLLBACK TO s1")?;
        client.simple_query("FETCH 1 FROM c_outer")?;
        client.simple_query("CLOSE c_outer")?;
        client.simple_query("COMMIT")?;

        let rb_events = cursor_lifecycle(filename);
        let rb_qds: Vec<&'static str> = rb_events
            .iter()
            .filter_map(|e| match e {
                CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    qd,
                    ..
                } => Some(*qd),
                _ => None,
            })
            .collect();
        assert_that!(rb_qds, len(eq(2)));
        let (qd_outer_rb, qd_inner_rb) = (rb_qds[0], rb_qds[1]);
        assert_that!(qd_outer_rb, not(eq(qd_inner_rb)));

        verify_that!(
            rb_events,
            elements_are![
                // BEGIN
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // DECLARE c_outer
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_outer_rb,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // SAVEPOINT s1
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 2,
                }),
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "START_SUB",
                    tx_subxid: 2,
                    sub_id: 2,
                    parent_sub_id: 1,
                }),
                // DECLARE c_inner
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 2,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    phase: "start",
                    subxid: 2,
                    qd: qd_inner_rb,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 2,
                }),
                // ROLLBACK TO s1 -> aborts subxid 2 (dropping c_inner) and restarts as subxid 3
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 2,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 2,
                }),
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "ABORT_SUB",
                    tx_subxid: 2,
                    sub_id: 2,
                    parent_sub_id: 1,
                }),
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "START_SUB",
                    tx_subxid: 3,
                    sub_id: 3,
                    parent_sub_id: 1,
                }),
                // FETCH 1 FROM c_outer
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 3,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "start",
                    subxid: 3,
                    qd: qd_outer_rb,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "end",
                    subxid: 3,
                    qd: qd_outer_rb,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 3,
                }),
                // CLOSE c_outer
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 3,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorFinish_hook",
                    phase: "start",
                    subxid: 3,
                    qd: qd_outer_rb,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorFinish_hook",
                    phase: "end",
                    subxid: 3,
                    qd: qd_outer_rb,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorEnd_hook",
                    phase: "start",
                    subxid: 3,
                    qd: qd_outer_rb,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 3,
                }),
                // COMMIT
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 3,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 3,
                }),
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "OTHER_SUB",
                    tx_subxid: 3,
                    sub_id: 3,
                    parent_sub_id: 1,
                }),
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "COMMIT_SUB",
                    tx_subxid: 3,
                    sub_id: 3,
                    parent_sub_id: 1,
                }),
                eq(&CursorLifecycleEvent::Xact {
                    phase: "PRE_COMMIT",
                }),
                eq(&CursorLifecycleEvent::Xact { phase: "COMMIT" }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn release_savepoint_transfers_cursor_ownership_to_parent_subtransaction() -> Result<()> {
        let filename = "release_savepoint_transfers_cursor_ownership_to_parent_subtransaction";
        let mut client = super::setup_test(filename);

        // 1. Cursor created in s2 transfers to s1 on RELEASE SAVEPOINT s2, then drops on ROLLBACK TO s1.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query("SAVEPOINT s1")?;
        client.simple_query("SAVEPOINT s2")?;
        client.simple_query("DECLARE c_rel CURSOR FOR SELECT 1")?;
        client.simple_query("RELEASE SAVEPOINT s2")?;
        client.simple_query("ROLLBACK TO s1")?;

        let events = cursor_lifecycle(filename);
        let qd_rel = events
            .iter()
            .find_map(|e| match e {
                CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    qd,
                    ..
                } => Some(*qd),
                _ => None,
            })
            .expect("expected ExecutorStart_hook");

        verify_that!(
            events,
            elements_are![
                // BEGIN
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // SAVEPOINT s1
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 2,
                }),
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "START_SUB",
                    tx_subxid: 2,
                    sub_id: 2,
                    parent_sub_id: 1,
                }),
                // SAVEPOINT s2
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 2,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 3,
                }),
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "START_SUB",
                    tx_subxid: 3,
                    sub_id: 3,
                    parent_sub_id: 2,
                }),
                // DECLARE c_rel
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 3,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    phase: "start",
                    subxid: 3,
                    qd: qd_rel,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 3,
                }),
                // RELEASE SAVEPOINT s2 -> AtSubCommit_Portals reassigns c_rel from 3 to 2
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 3,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 3,
                }),
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "OTHER_SUB",
                    tx_subxid: 3,
                    sub_id: 3,
                    parent_sub_id: 2,
                }),
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "COMMIT_SUB",
                    tx_subxid: 3,
                    sub_id: 3,
                    parent_sub_id: 2,
                }),
                // ROLLBACK TO s1 -> aborts s1 (2), dropping c_rel without ExecutorEnd, and starts 4
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 2,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 2,
                }),
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "ABORT_SUB",
                    tx_subxid: 2,
                    sub_id: 2,
                    parent_sub_id: 1,
                }),
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "START_SUB",
                    tx_subxid: 4,
                    sub_id: 4,
                    parent_sub_id: 1,
                }),
            ]
        )?;

        assert_that!(
            client.simple_query("CLOSE c_rel"),
            err(predicate(|e: &postgres::Error| {
                e.code() == Some(&postgres::error::SqlState::UNDEFINED_CURSOR)
            }))
        );
        client.check_connection()?;
        client.simple_query("ROLLBACK")?;

        // 2. Cursor created in s1 transfers to top-level xact on RELEASE SAVEPOINT s1 and closes normally.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query("SAVEPOINT s1")?;
        client.simple_query("DECLARE c_rel_ok CURSOR FOR SELECT 1")?;
        client.simple_query("RELEASE SAVEPOINT s1")?;
        client.simple_query("FETCH 1 FROM c_rel_ok")?;
        client.simple_query("CLOSE c_rel_ok")?;
        client.simple_query("COMMIT")?;

        let ok_events = cursor_lifecycle(filename);
        let qd_ok = ok_events
            .iter()
            .find_map(|e| match e {
                CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    qd,
                    ..
                } => Some(*qd),
                _ => None,
            })
            .expect("expected ExecutorStart_hook");

        verify_that!(
            ok_events,
            elements_are![
                // BEGIN
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // SAVEPOINT s1
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 2,
                }),
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "START_SUB",
                    tx_subxid: 2,
                    sub_id: 2,
                    parent_sub_id: 1,
                }),
                // DECLARE c_rel_ok
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 2,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    phase: "start",
                    subxid: 2,
                    qd: qd_ok,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 2,
                }),
                // RELEASE SAVEPOINT s1
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 2,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 2,
                }),
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "OTHER_SUB",
                    tx_subxid: 2,
                    sub_id: 2,
                    parent_sub_id: 1,
                }),
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "COMMIT_SUB",
                    tx_subxid: 2,
                    sub_id: 2,
                    parent_sub_id: 1,
                }),
                // FETCH 1 FROM c_rel_ok (now at top-level subxid 1)
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_ok,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "end",
                    subxid: 1,
                    qd: qd_ok,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // CLOSE c_rel_ok
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorFinish_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_ok,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorFinish_hook",
                    phase: "end",
                    subxid: 1,
                    qd: qd_ok,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorEnd_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_ok,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // COMMIT
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Xact {
                    phase: "PRE_COMMIT",
                }),
                eq(&CursorLifecycleEvent::Xact { phase: "COMMIT" }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn outer_executor_and_do_block_finish_before_returned_or_nested_cursor() -> Result<()> {
        let filename = "outer_executor_and_do_block_finish_before_returned_or_nested_cursor";
        let mut client = super::setup_test(filename);

        client.simple_query(
            "CREATE FUNCTION fn_cursor_open_ref() RETURNS refcursor LANGUAGE plpgsql AS $$ \
             DECLARE c refcursor := 'rc_behavior'; \
             BEGIN \
                 OPEN c FOR SELECT 1; \
                 RETURN c; \
             END; $$;",
        )?;

        // 1. PL/pgSQL function returning an open refcursor finishes its outer SELECT ExecutorEnd
        // before the returned cursor's ExecutorRun/ExecutorFinish/ExecutorEnd.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query("SELECT fn_cursor_open_ref()")?;
        client.simple_query("FETCH 1 FROM rc_behavior")?;
        client.simple_query("CLOSE rc_behavior")?;
        client.simple_query("COMMIT")?;

        let ref_events = cursor_lifecycle(filename);
        let ref_qds: Vec<&'static str> = ref_events
            .iter()
            .filter_map(|e| match e {
                CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    qd,
                    ..
                } => Some(*qd),
                _ => None,
            })
            .collect();
        assert_that!(ref_qds, len(eq(2)));
        let (qd_outer, qd_cursor) = (ref_qds[0], ref_qds[1]);
        assert_that!(qd_outer, not(eq(qd_cursor)));

        verify_that!(
            ref_events,
            elements_are![
                // BEGIN
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // SELECT fn_cursor_open_ref()
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_outer,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_outer,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_cursor,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "end",
                    subxid: 1,
                    qd: qd_outer,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorFinish_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_outer,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorFinish_hook",
                    phase: "end",
                    subxid: 1,
                    qd: qd_outer,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorEnd_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_outer,
                }),
                // FETCH 1 FROM rc_behavior
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_cursor,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "end",
                    subxid: 1,
                    qd: qd_cursor,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // CLOSE rc_behavior
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorFinish_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_cursor,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorFinish_hook",
                    phase: "end",
                    subxid: 1,
                    qd: qd_cursor,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorEnd_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_cursor,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // COMMIT
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Xact {
                    phase: "PRE_COMMIT",
                }),
                eq(&CursorLifecycleEvent::Xact { phase: "COMMIT" }),
            ]
        )?;

        // 2. Nested DECLARE via EXECUTE inside DO finishes both DECLARE and DO before FETCH/CLOSE.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query("DO $$ BEGIN EXECUTE 'DECLARE c_do CURSOR FOR SELECT 1'; END $$")?;
        client.simple_query("FETCH 1 FROM c_do")?;
        client.simple_query("CLOSE c_do")?;
        client.simple_query("COMMIT")?;

        let do_events = cursor_lifecycle(filename);
        let qd_do = do_events
            .iter()
            .find_map(|e| match e {
                CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    qd,
                    ..
                } => Some(*qd),
                _ => None,
            })
            .expect("expected ExecutorStart_hook");

        verify_that!(
            do_events,
            elements_are![
                // BEGIN
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // DO -> EXECUTE 'DECLARE c_do ...'
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_do,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // FETCH 1 FROM c_do
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_do,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "end",
                    subxid: 1,
                    qd: qd_do,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // CLOSE c_do
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorFinish_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_do,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorFinish_hook",
                    phase: "end",
                    subxid: 1,
                    qd: qd_do,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorEnd_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_do,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // COMMIT
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Xact {
                    phase: "PRE_COMMIT",
                }),
                eq(&CursorLifecycleEvent::Xact { phase: "COMMIT" }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn extended_query_portal_suspension_interleaves_and_aborts_without_declare() -> Result<()> {
        let filename = "extended_query_portal_suspension_interleaves_and_aborts_without_declare";
        let mut client = super::setup_test(filename);

        // Subcase A: Extended-query Execute with max_rows > 0 suspends a portal without DECLARE CURSOR,
        // interleaves cleanly with another query, and closes on portal close/commit.
        {
            let mut tx = client.transaction()?;
            let stmt = tx.prepare("SELECT i FROM generate_series(1, 3) AS i")?;
            super::clear_trace(filename);

            let portal = tx.bind(&stmt, &[])?;
            let rows1 = tx.query_portal(&portal, 1)?;
            assert_that!(rows1, len(eq(1)));

            tx.simple_query("SELECT 99")?;

            let rows2 = tx.query_portal(&portal, 0)?;
            assert_that!(rows2, len(eq(2)));

            drop(portal);
            tx.commit()?;
        }

        let events = executor_qd_events(filename);
        assert_that!(events, len(eq(14)));
        let qd_portal = events[0].2;
        let qd_other = events[3].2;
        assert_that!(qd_portal, not(eq(qd_other)));
        verify_that!(
            events,
            elements_are![
                // Bind + first Execute (max_rows = 1)
                eq(&("ExecutorStart_hook", "start", qd_portal)),
                eq(&("ExecutorRun_hook", "start", qd_portal)),
                eq(&("ExecutorRun_hook", "end", qd_portal)),
                // Interleaved SELECT 99
                eq(&("ExecutorStart_hook", "start", qd_other)),
                eq(&("ExecutorRun_hook", "start", qd_other)),
                eq(&("ExecutorRun_hook", "end", qd_other)),
                eq(&("ExecutorFinish_hook", "start", qd_other)),
                eq(&("ExecutorFinish_hook", "end", qd_other)),
                eq(&("ExecutorEnd_hook", "start", qd_other)),
                // Second Execute (max_rows = 0) drains remaining rows and closes portal
                eq(&("ExecutorRun_hook", "start", qd_portal)),
                eq(&("ExecutorRun_hook", "end", qd_portal)),
                eq(&("ExecutorFinish_hook", "start", qd_portal)),
                eq(&("ExecutorFinish_hook", "end", qd_portal)),
                eq(&("ExecutorEnd_hook", "start", qd_portal)),
            ]
        )?;
        verify_that!(
            super::read_trace(filename)
                .into_iter()
                .filter(|(h, _)| matches!(*h, "ProcessUtility_hook" | "ExecutorStart_hook"))
                .collect::<Vec<_>>(),
            elements_are![
                // No ProcessUtility_hook before portal ExecutorStart_hook or SELECT 99; only COMMIT at end
                eq(&("ExecutorStart_hook", "start")),
                eq(&("ExecutorStart_hook", "end")),
                eq(&("ExecutorStart_hook", "start")),
                eq(&("ExecutorStart_hook", "end")),
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
            ]
        )?;

        // Subcase B: Suspended portal aborted by an error skips ExecutorFinish_hook and ExecutorEnd_hook.
        {
            let mut tx = client.transaction()?;
            let stmt = tx.prepare("SELECT i FROM generate_series(1, 3) AS i")?;
            super::clear_trace(filename);

            let portal = tx.bind(&stmt, &[])?;
            let rows1 = tx.query_portal(&portal, 1)?;
            assert_that!(rows1, len(eq(1)));

            assert_that!(tx.simple_query("SELECT 1 / 0"), err(anything()));
            drop(portal);
            tx.rollback()?;
        }

        let abort_events = executor_qd_events(filename);
        assert_that!(abort_events, len(eq(3)));
        let qd_abort = abort_events[0].2;
        verify_that!(
            abort_events,
            elements_are![
                eq(&("ExecutorStart_hook", "start", qd_abort)),
                eq(&("ExecutorRun_hook", "start", qd_abort)),
                eq(&("ExecutorRun_hook", "end", qd_abort)),
            ]
        )?;
        verify_that!(
            super::read_trace(filename),
            contains(eq(&("xact_callback", "ABORT")))
        )
    }

    #[pgrx::pg_test]
    fn cursor_fetch_and_with_hold_errors_unwind_active_executor_run_only() -> Result<()> {
        let filename = "cursor_fetch_and_with_hold_errors_unwind_active_executor_run_only";
        let mut client = super::setup_test(filename);

        // 1. FETCH failing inside a transaction unwinds from ExecutorRun_hook(start) directly to
        //    xact_callback(ABORT), leaving sibling idle cursor unmarked and skipping ExecutorEnd_hook.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query(
            "DECLARE c_bad CURSOR FOR SELECT 1/x FROM generate_series(0, 1) AS g(x)",
        )?;
        client.simple_query("DECLARE c_idle CURSOR FOR SELECT 2")?;
        assert_that!(client.simple_query("FETCH 1 FROM c_bad"), err(anything()));
        client.check_connection()?;
        client.simple_query("ROLLBACK")?;

        let tx_events = cursor_lifecycle(filename);
        let tx_qds: Vec<&'static str> = tx_events
            .iter()
            .filter_map(|e| match e {
                CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    qd,
                    ..
                } => Some(*qd),
                _ => None,
            })
            .collect();
        assert_that!(tx_qds, len(eq(2)));
        let (qd_bad, qd_idle) = (tx_qds[0], tx_qds[1]);
        assert_that!(qd_bad, not(eq(qd_idle)));

        verify_that!(
            tx_events,
            elements_are![
                // BEGIN
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // DECLARE c_bad
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_bad,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // DECLARE c_idle
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_idle,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // FETCH 1 FROM c_bad -> unwinds from ExecutorRun_hook(start) to ABORT
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_bad,
                }),
                eq(&CursorLifecycleEvent::Xact { phase: "ABORT" }),
                // ROLLBACK from TBLOCK_ABORT
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
            ]
        )?;

        // 2. FETCH failing inside SAVEPOINT on an outer cursor marks that active outer cursor
        //    PORTAL_FAILED on ABORT_SUB (skipping ExecutorFinish/ExecutorEnd even at COMMIT),
        //    while preserving the idle outer cursor for FETCH, CLOSE, and COMMIT.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query(
            "DECLARE c_bad CURSOR FOR SELECT 1/x FROM generate_series(0, 1) AS g(x)",
        )?;
        client.simple_query("DECLARE c_idle CURSOR FOR SELECT 2")?;
        client.simple_query("SAVEPOINT s1")?;
        assert_that!(client.simple_query("FETCH 1 FROM c_bad"), err(anything()));
        client.check_connection()?;
        client.simple_query("ROLLBACK TO s1")?;
        client.simple_query("FETCH 1 FROM c_idle")?;
        client.simple_query("CLOSE c_idle")?;
        client.simple_query("COMMIT")?;

        let sp_events = cursor_lifecycle(filename);
        let sp_qds: Vec<&'static str> = sp_events
            .iter()
            .filter_map(|e| match e {
                CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    qd,
                    ..
                } => Some(*qd),
                _ => None,
            })
            .collect();
        assert_that!(sp_qds, len(eq(2)));
        let (sp_bad, sp_idle) = (sp_qds[0], sp_qds[1]);
        assert_that!(sp_bad, not(eq(sp_idle)));

        verify_that!(
            sp_events,
            elements_are![
                // BEGIN
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // DECLARE c_bad
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    phase: "start",
                    subxid: 1,
                    qd: sp_bad,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // DECLARE c_idle
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    phase: "start",
                    subxid: 1,
                    qd: sp_idle,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // SAVEPOINT s1
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 2,
                }),
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "START_SUB",
                    tx_subxid: 2,
                    sub_id: 2,
                    parent_sub_id: 1,
                }),
                // FETCH 1 FROM c_bad -> active outer portal unwinds to ABORT_SUB
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 2,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "start",
                    subxid: 2,
                    qd: sp_bad,
                }),
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "ABORT_SUB",
                    tx_subxid: 2,
                    sub_id: 2,
                    parent_sub_id: 1,
                }),
                // ROLLBACK TO s1 -> restarts as subxid 3
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 2,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 2,
                }),
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "START_SUB",
                    tx_subxid: 3,
                    sub_id: 3,
                    parent_sub_id: 1,
                }),
                // FETCH 1 FROM c_idle
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 3,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "start",
                    subxid: 3,
                    qd: sp_idle,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "end",
                    subxid: 3,
                    qd: sp_idle,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 3,
                }),
                // CLOSE c_idle
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 3,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorFinish_hook",
                    phase: "start",
                    subxid: 3,
                    qd: sp_idle,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorFinish_hook",
                    phase: "end",
                    subxid: 3,
                    qd: sp_idle,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorEnd_hook",
                    phase: "start",
                    subxid: 3,
                    qd: sp_idle,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 3,
                }),
                // COMMIT -> c_bad was already marked PORTAL_FAILED so it skips ExecutorFinish/ExecutorEnd
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 3,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 3,
                }),
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "OTHER_SUB",
                    tx_subxid: 3,
                    sub_id: 3,
                    parent_sub_id: 1,
                }),
                eq(&CursorLifecycleEvent::Subxact {
                    phase: "COMMIT_SUB",
                    tx_subxid: 3,
                    sub_id: 3,
                    parent_sub_id: 1,
                }),
                eq(&CursorLifecycleEvent::Xact {
                    phase: "PRE_COMMIT",
                }),
                eq(&CursorLifecycleEvent::Xact { phase: "COMMIT" }),
            ]
        )?;

        // 3. WITH HOLD cursor failing during COMMIT materialization runs ExecutorRun_hook(start)
        //    after COMMIT's ProcessUtility_hook(end) and unwinds directly to ABORT.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query(
            "DECLARE c_hold_err CURSOR WITH HOLD FOR SELECT 1/x FROM generate_series(0, 1) AS g(x)",
        )?;
        assert_that!(client.simple_query("COMMIT"), err(anything()));
        client.check_connection()?;

        let hold_events = cursor_lifecycle(filename);
        let qd_hold = hold_events
            .iter()
            .find_map(|e| match e {
                CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    qd,
                    ..
                } => Some(*qd),
                _ => None,
            })
            .expect("expected ExecutorStart_hook");

        verify_that!(
            hold_events,
            elements_are![
                // BEGIN
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // DECLARE ... WITH HOLD
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_hold,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                // COMMIT -> PersistHoldablePortal enters ExecutorRun_hook(start) then unwinds to ABORT
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_hold,
                }),
                eq(&CursorLifecycleEvent::Xact { phase: "ABORT" }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn open_cursor_across_procedure_spi_commit_and_rollback() -> Result<()> {
        let filename = "open_cursor_across_procedure_spi_commit_and_rollback";
        let mut client = super::setup_test(filename);
        client.simple_query(
            "CREATE TABLE t_proc_cur (id int); \
             INSERT INTO t_proc_cur VALUES (1), (2), (3); \
             CREATE TABLE t_proc_cur_pk (id int PRIMARY KEY DEFERRABLE INITIALLY DEFERRED);",
        )?;

        // Case 1: SPI_rollback with an open cursor inside DO aborts and closes the portal
        // without running ExecutorEnd_hook for the cursor, while DO itself completes.
        super::clear_trace(filename);
        client.simple_query(
            "DO $$ DECLARE c REFCURSOR; r int; BEGIN \
             OPEN c FOR SELECT id FROM t_proc_cur; \
             FETCH c INTO r; \
             ROLLBACK; \
             END $$;",
        )?;
        let rollback_events = cursor_lifecycle(filename);
        let qd_rb = rollback_events
            .iter()
            .find_map(|e| match e {
                CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    qd,
                    ..
                } => Some(*qd),
                _ => None,
            })
            .expect("expected cursor ExecutorStart_hook in Case 1");

        // Case 2: SPI_commit with an open non-holdable cursor inside DO.
        super::clear_trace(filename);
        client.simple_query(
            "DO $$ DECLARE c REFCURSOR; r int; BEGIN \
             OPEN c FOR SELECT id FROM t_proc_cur; \
             FETCH c INTO r; \
             COMMIT; \
             END $$;",
        )?;
        let commit_events = cursor_lifecycle(filename);
        let qd_commit = commit_events
            .iter()
            .find_map(|e| match e {
                CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    qd,
                    ..
                } => Some(*qd),
                _ => None,
            })
            .expect("expected cursor ExecutorStart_hook in Case 2");

        // Case 3: Failed SPI_commit (deferred PK violation) with an open cursor inside DO.
        super::clear_trace(filename);
        assert_that!(
            client.simple_query(
                "DO $$ DECLARE c REFCURSOR; r int; BEGIN \
                 INSERT INTO t_proc_cur_pk VALUES (1), (1); \
                 OPEN c FOR SELECT id FROM t_proc_cur; \
                 FETCH c INTO r; \
                 COMMIT; \
                 END $$;",
            ),
            err(anything())
        );
        client.check_connection()?;
        let failed_commit_events = cursor_lifecycle(filename);

        client.simple_query("DROP TABLE t_proc_cur_pk, t_proc_cur")?;

        verify_that!(
            rollback_events,
            elements_are![
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_rb,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_rb,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "end",
                    subxid: 1,
                    qd: qd_rb,
                }),
                eq(&CursorLifecycleEvent::Xact { phase: "ABORT" }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Xact {
                    phase: "PRE_COMMIT",
                }),
                eq(&CursorLifecycleEvent::Xact { phase: "COMMIT" }),
            ]
        )?;

        verify_that!(
            commit_events,
            elements_are![
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_commit,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_commit,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "end",
                    subxid: 1,
                    qd: qd_commit,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorFinish_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_commit,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorFinish_hook",
                    phase: "end",
                    subxid: 1,
                    qd: qd_commit,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorEnd_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_commit,
                }),
                eq(&CursorLifecycleEvent::Xact {
                    phase: "PRE_COMMIT",
                }),
                eq(&CursorLifecycleEvent::Xact { phase: "COMMIT" }),
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "end",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Xact {
                    phase: "PRE_COMMIT",
                }),
                eq(&CursorLifecycleEvent::Xact { phase: "COMMIT" }),
            ]
        )?;

        let exec_starts: Vec<&'static str> = failed_commit_events
            .iter()
            .filter_map(|e| match e {
                CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    qd,
                    ..
                } => Some(*qd),
                _ => None,
            })
            .collect();
        verify_that!(exec_starts, len(eq(2)))?;
        let qd_ins = exec_starts[0];
        let qd_fail_cur = exec_starts[1];

        verify_that!(
            failed_commit_events,
            elements_are![
                eq(&CursorLifecycleEvent::ProcessUtility {
                    phase: "start",
                    subxid: 1,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_ins,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_ins,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "end",
                    subxid: 1,
                    qd: qd_ins,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorFinish_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_ins,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorFinish_hook",
                    phase: "end",
                    subxid: 1,
                    qd: qd_ins,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorEnd_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_ins,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorStart_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_fail_cur,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "start",
                    subxid: 1,
                    qd: qd_fail_cur,
                }),
                eq(&CursorLifecycleEvent::Executor {
                    hook: "ExecutorRun_hook",
                    phase: "end",
                    subxid: 1,
                    qd: qd_fail_cur,
                }),
                // _SPI_commit() PG_CATCH aborts the failed xact (#1), starts a new xact, and
                // ReThrowError() unwinds DO so PostgresMain aborts the restarted xact (#2).
                eq(&CursorLifecycleEvent::Xact { phase: "ABORT" }),
                eq(&CursorLifecycleEvent::Xact { phase: "ABORT" }),
            ]
        )
    }
}
