// SPDX-License-Identifier: MIT

use super::*;

#[pgrx::pg_schema]
mod tests {
    use googletest::prelude::*;
    use std::{thread, time};

    fn wait_for_exit_trace(filename: &str, pid: i32) {
        let deadline = time::Instant::now() + time::Duration::from_secs(5);
        while time::Instant::now() < deadline {
            // `pg_stat_activity` is cached for the #[pg_test] transaction; clear it before reading.
            unsafe { pgrx::pg_sys::pgstat_clear_snapshot() };
            let still_active = pgrx::Spi::get_one_with_args::<bool>(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE pid = $1)",
                &[pid.into()],
            )
            .expect("pg_stat_activity query")
            .unwrap_or(false);
            let has_exit = super::read_trace_rows(filename)
                .iter()
                .any(|row| row.hook == "on_shmem_exit");
            if !still_active && has_exit {
                return;
            }
            thread::sleep(time::Duration::from_millis(10));
        }
        panic!("timed out waiting for backend pid {pid} exit trace in {filename}");
    }

    fn shutdown_events(
        filename: &str,
    ) -> Vec<(
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        &'static str,
    )> {
        super::read_trace_rows(filename)
            .into_iter()
            .map(|row| {
                let extra = match row.hook {
                    "emit_log_hook" => row
                        .details
                        .split_once("sqlstate=")
                        .and_then(|(_, rest)| rest.split_once(' '))
                        .map_or("", |(s, _)| s),
                    "before_shmem_exit" | "on_shmem_exit" => row.details,
                    _ => "",
                };
                (
                    row.hook,
                    row.phase,
                    row.proc_exit,
                    row.tx_block,
                    row.tx_aborted,
                    extra,
                )
            })
            .collect()
    }

    #[pgrx::pg_test]
    fn fatal_inside_active_utility_runs_exit_callbacks_without_utility_end() -> Result<()> {
        let filename = "shutdown_fatal_inside_active_utility";
        let mut client = super::setup_test(filename);
        let pid: i32 = client.query_one("SELECT pg_backend_pid()", &[])?.get(0);
        super::clear_trace(filename);

        assert_that!(
            client.simple_query(
                "DO $$ BEGIN PERFORM pg_terminate_backend(pg_backend_pid()); PERFORM pg_sleep(5); END $$",
            ),
            err(anything())
        );
        drop(client);
        wait_for_exit_trace(filename, pid);

        verify_that!(
            shutdown_events(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "false", "false", "false", "00000")),
                eq(&(
                    "post_parse_analyze_hook",
                    "start",
                    "false",
                    "false",
                    "false",
                    ""
                )),
                eq(&(
                    "post_parse_analyze_hook",
                    "end",
                    "false",
                    "false",
                    "false",
                    ""
                )),
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    "false",
                    "false",
                    "false",
                    ""
                )),
                // PERFORM pg_terminate_backend(pg_backend_pid())
                eq(&(
                    "post_parse_analyze_hook",
                    "start",
                    "false",
                    "false",
                    "false",
                    ""
                )),
                eq(&(
                    "post_parse_analyze_hook",
                    "end",
                    "false",
                    "false",
                    "false",
                    ""
                )),
                eq(&("planner_hook", "start", "false", "false", "false", "")),
                eq(&("planner_hook", "end", "false", "false", "false", "")),
                eq(&("ExecutorStart_hook", "start", "false", "false", "false", "")),
                eq(&(
                    "ExecutorCheckPerms_hook",
                    "start",
                    "false",
                    "false",
                    "false",
                    ""
                )),
                eq(&(
                    "ExecutorCheckPerms_hook",
                    "end",
                    "false",
                    "false",
                    "false",
                    ""
                )),
                eq(&("ExecutorStart_hook", "end", "false", "false", "false", "")),
                eq(&("ExecutorRun_hook", "start", "false", "false", "false", "")),
                eq(&("emit_log_hook", "entry", "false", "false", "false", "57P01")),
                eq(&(
                    "before_shmem_exit",
                    "entry",
                    "true",
                    "false",
                    "false",
                    "code=1"
                )),
                eq(&("xact_callback", "ABORT", "true", "false", "false", "")),
                eq(&("on_shmem_exit", "entry", "true", "false", "false", "code=1")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn disconnect_in_healthy_transaction_block_aborts_during_shutdown() -> Result<()> {
        let filename = "shutdown_disconnect_healthy_tx_block";
        let mut client = super::setup_test(filename);
        let pid: i32 = client.query_one("SELECT pg_backend_pid()", &[])?.get(0);
        super::clear_trace(filename);

        client.simple_query("BEGIN; SELECT 1;")?;
        drop(client);
        wait_for_exit_trace(filename, pid);

        verify_that!(
            shutdown_events(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "false", "false", "false", "00000")),
                // BEGIN
                eq(&(
                    "post_parse_analyze_hook",
                    "start",
                    "false",
                    "true",
                    "false",
                    ""
                )),
                eq(&(
                    "post_parse_analyze_hook",
                    "end",
                    "false",
                    "true",
                    "false",
                    ""
                )),
                eq(&("ProcessUtility_hook", "start", "false", "true", "false", "")),
                eq(&("ProcessUtility_hook", "end", "false", "true", "false", "")),
                // SELECT 1
                eq(&(
                    "post_parse_analyze_hook",
                    "start",
                    "false",
                    "true",
                    "false",
                    ""
                )),
                eq(&(
                    "post_parse_analyze_hook",
                    "end",
                    "false",
                    "true",
                    "false",
                    ""
                )),
                eq(&("planner_hook", "start", "false", "true", "false", "")),
                eq(&("planner_hook", "end", "false", "true", "false", "")),
                eq(&("ExecutorStart_hook", "start", "false", "true", "false", "")),
                eq(&(
                    "ExecutorCheckPerms_hook",
                    "start",
                    "false",
                    "true",
                    "false",
                    ""
                )),
                eq(&(
                    "ExecutorCheckPerms_hook",
                    "end",
                    "false",
                    "true",
                    "false",
                    ""
                )),
                eq(&("ExecutorStart_hook", "end", "false", "true", "false", "")),
                eq(&("ExecutorRun_hook", "start", "false", "true", "false", "")),
                eq(&("ExecutorRun_hook", "end", "false", "true", "false", "")),
                eq(&("ExecutorFinish_hook", "start", "false", "true", "false", "")),
                eq(&("ExecutorFinish_hook", "end", "false", "true", "false", "")),
                eq(&("ExecutorEnd_hook", "start", "false", "true", "false", "")),
                eq(&("ExecutorEnd_hook", "end", "false", "true", "false", "")),
                // Client disconnect triggers proc_exit(0)
                eq(&(
                    "before_shmem_exit",
                    "entry",
                    "true",
                    "true",
                    "false",
                    "code=0"
                )),
                eq(&("xact_callback", "ABORT", "true", "true", "false", "")),
                eq(&("on_shmem_exit", "entry", "true", "false", "false", "code=0")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn disconnect_in_aborted_transaction_block_skips_xact_callback() -> Result<()> {
        let filename = "shutdown_disconnect_aborted_tx_block";
        let mut client = super::setup_test(filename);
        let pid: i32 = client.query_one("SELECT pg_backend_pid()", &[])?.get(0);
        super::clear_trace(filename);

        client.simple_query("BEGIN")?;
        assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
        client.check_connection()?;
        drop(client);
        wait_for_exit_trace(filename, pid);

        verify_that!(
            shutdown_events(filename),
            elements_are![
                // BEGIN
                eq(&("emit_log_hook", "entry", "false", "false", "false", "00000")),
                eq(&(
                    "post_parse_analyze_hook",
                    "start",
                    "false",
                    "false",
                    "false",
                    ""
                )),
                eq(&(
                    "post_parse_analyze_hook",
                    "end",
                    "false",
                    "false",
                    "false",
                    ""
                )),
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    "false",
                    "false",
                    "false",
                    ""
                )),
                eq(&("ProcessUtility_hook", "end", "false", "true", "false", "")),
                // SELECT 1 / 0
                eq(&("emit_log_hook", "entry", "false", "true", "false", "00000")),
                eq(&(
                    "post_parse_analyze_hook",
                    "start",
                    "false",
                    "true",
                    "false",
                    ""
                )),
                eq(&(
                    "post_parse_analyze_hook",
                    "end",
                    "false",
                    "true",
                    "false",
                    ""
                )),
                eq(&("planner_hook", "start", "false", "true", "false", "")),
                eq(&("emit_log_hook", "entry", "false", "true", "false", "22012")),
                // Error aborts into TBLOCK_ABORT via normal xact_callback(ABORT) before shutdown.
                eq(&("xact_callback", "ABORT", "false", "true", "false", "")),
                // Disconnect in TBLOCK_ABORT runs CleanupTransaction without calling xact_callback.
                eq(&(
                    "before_shmem_exit",
                    "entry",
                    "true",
                    "true",
                    "true",
                    "code=0"
                )),
                eq(&("on_shmem_exit", "entry", "true", "false", "false", "code=0")),
            ]
        )
    }
}
