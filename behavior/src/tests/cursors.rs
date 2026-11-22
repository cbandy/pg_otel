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

    fn executor_qd_events(filename: &str) -> Vec<(&'static str, &'static str)> {
        super::read_trace_rows(filename)
            .into_iter()
            .filter_map(|row| {
                if row.phase == "start"
                    && matches!(
                        row.hook,
                        "ExecutorStart_hook"
                            | "ExecutorRun_hook"
                            | "ExecutorFinish_hook"
                            | "ExecutorEnd_hook"
                    )
                {
                    let qd = row
                        .details
                        .strip_prefix("qd=")?
                        .split_once(' ')
                        .map_or_else(|| row.details.strip_prefix("qd=").unwrap(), |(p, _)| p);
                    Some((row.hook, qd))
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
        assert_that!(events, len(eq(8)));
        let qd1 = events[0].1;
        let qd2 = events[1].1;
        assert_that!(qd1, not(eq(qd2)));

        verify_that!(
            events,
            elements_are![
                eq(&("ExecutorStart_hook", qd1)),
                eq(&("ExecutorStart_hook", qd2)),
                eq(&("ExecutorRun_hook", qd1)),
                eq(&("ExecutorRun_hook", qd2)),
                eq(&("ExecutorFinish_hook", qd1)),
                eq(&("ExecutorEnd_hook", qd1)),
                eq(&("ExecutorFinish_hook", qd2)),
                eq(&("ExecutorEnd_hook", qd2)),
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
}
