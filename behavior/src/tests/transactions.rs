// SPDX-License-Identifier: MIT

use super::*;

#[pgrx::pg_schema]
mod tests {
    use googletest::prelude::*;

    #[pgrx::pg_test]
    fn explicit_transaction_runs_xact_callback_at_commit() -> Result<()> {
        super::setup_test!(mut client, trace);
        trace.clear();

        client.simple_query("BEGIN; SELECT 42; COMMIT")?;

        verify_that!(
            trace.read(),
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement; BEGIN + SELECT + COMMIT
                // BEGIN
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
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
                eq(&("ExecutorRun_hook", "end")),
                eq(&("ExecutorFinish_hook", "start")),
                eq(&("ExecutorFinish_hook", "end")),
                eq(&("ExecutorEnd_hook", "start")),
                eq(&("ExecutorEnd_hook", "end")),
                // COMMIT
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
                eq(&("xact_callback", "PRE_COMMIT")),
                eq(&("xact_callback", "COMMIT")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn explicit_rollback_runs_xact_callback_with_abort() -> Result<()> {
        super::setup_test!(mut client, trace);
        trace.clear();

        client.simple_query("BEGIN; SELECT 42; ROLLBACK")?;

        verify_that!(
            trace.read(),
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement; BEGIN + SELECT + ROLLBACK
                // BEGIN
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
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
                eq(&("ExecutorRun_hook", "end")),
                eq(&("ExecutorFinish_hook", "start")),
                eq(&("ExecutorFinish_hook", "end")),
                eq(&("ExecutorEnd_hook", "start")),
                eq(&("ExecutorEnd_hook", "end")),
                // ROLLBACK
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
                eq(&("xact_callback", "ABORT")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn extended_query_transaction_error_ends_transaction() -> Result<()> {
        super::setup_test!(mut client, trace);
        trace.clear();

        client.execute("BEGIN", &[])?;
        assert_that!(client.execute("SELECT 1 / 0", &[]), err(anything()));
        assert_that!(
            client.execute("SELECT 1", &[]),
            err(predicate(|e: &postgres::Error| {
                e.code() == Some(&postgres::error::SqlState::IN_FAILED_SQL_TRANSACTION)
            }))
        );
        client.execute("ROLLBACK", &[])?;
        client.execute("SELECT 1", &[])?;

        verify_that!(
            trace.read(),
            elements_are![
                // BEGIN
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("xact_callback", "PRE_COMMIT")),
                eq(&("xact_callback", "COMMIT")),
                eq(&("emit_log_hook", "entry")), // LOG: statement: BEGIN
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
                // SELECT
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("emit_log_hook", "entry")), // ERROR: division by zero
                eq(&("xact_callback", "ABORT")),
                // SELECT; fails
                eq(&("emit_log_hook", "entry")), // LOG: statement: SELECT
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("emit_log_hook", "entry")), // ERROR: current transaction is aborted
                // ROLLBACK
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
                // SELECT; succeeds (after ROLLBACK)
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("xact_callback", "PRE_COMMIT")),
                eq(&("xact_callback", "COMMIT")),
                eq(&("planner_hook", "start")),
                eq(&("planner_hook", "end")),
                eq(&("ExecutorStart_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "end")),
                eq(&("ExecutorStart_hook", "end")),
                eq(&("emit_log_hook", "entry")), // LOG: statement: SELECT
                eq(&("ExecutorRun_hook", "start")),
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
    fn simple_query_transaction_error_exits_early() -> Result<()> {
        super::setup_test!(mut client, trace);
        trace.clear();

        // Postgres ignores any statements that follow an error during Simple Query ('Q')
        assert_that!(
            client.simple_query("BEGIN; SELECT 1/0; ROLLBACK"), // ROLLBACK does *not* run here
            err(anything())
        );
        assert_that!(
            client.execute("SELECT 1", &[]),
            err(predicate(|e: &postgres::Error| {
                e.code() == Some(&postgres::error::SqlState::IN_FAILED_SQL_TRANSACTION)
            }))
        );
        client.execute("ROLLBACK", &[])?;
        client.execute("SELECT 1", &[])?;

        verify_that!(
            trace.read(),
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement; BEGIN + SELECT 1/0 + ROLLBACK
                // BEGIN
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
                // SELECT
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("emit_log_hook", "entry")), // ERROR: division by zero
                eq(&("xact_callback", "ABORT")),
                // SELECT; fails
                eq(&("emit_log_hook", "entry")), // LOG: statement: SELECT
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("emit_log_hook", "entry")), // ERROR: current transaction is aborted
                // ROLLBACK
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
                // SELECT; succeeds (after ROLLBACK)
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("xact_callback", "PRE_COMMIT")),
                eq(&("xact_callback", "COMMIT")),
                eq(&("planner_hook", "start")),
                eq(&("planner_hook", "end")),
                eq(&("ExecutorStart_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "end")),
                eq(&("ExecutorStart_hook", "end")),
                eq(&("emit_log_hook", "entry")), // LOG: statement: SELECT
                eq(&("ExecutorRun_hook", "start")),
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
    fn extended_query_savepoint_rollback_recovers_transaction() -> Result<()> {
        super::setup_test!(mut client, trace);
        trace.clear();

        client.execute("BEGIN", &[])?;
        client.execute("SAVEPOINT s1", &[])?;
        assert_that!(client.execute("SELECT 1 / 0", &[]), err(anything()));
        assert_that!(
            client.execute("SELECT 1", &[]),
            err(predicate(|e: &postgres::Error| {
                e.code() == Some(&postgres::error::SqlState::IN_FAILED_SQL_TRANSACTION)
            }))
        );
        client.execute("ROLLBACK TO s1", &[])?;
        client.execute("COMMIT", &[])?;

        verify_that!(
            trace.read(),
            elements_are![
                // BEGIN
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("xact_callback", "PRE_COMMIT")),
                eq(&("xact_callback", "COMMIT")),
                eq(&("emit_log_hook", "entry")), // LOG: statement: BEGIN
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
                // SAVEPOINT
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("emit_log_hook", "entry")), // LOG: statement: SAVEPOINT
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
                eq(&("subxact_callback", "START_SUB")),
                // SELECT
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("emit_log_hook", "entry")), // ERROR: division by zero
                eq(&("subxact_callback", "ABORT_SUB")),
                // SELECT; fails
                eq(&("emit_log_hook", "entry")), // LOG: statement: SELECT
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("emit_log_hook", "entry")), // ERROR: current transaction is aborted
                // ROLLBACK
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
                eq(&("subxact_callback", "START_SUB")),
                // COMMIT
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("emit_log_hook", "entry")), // LOG: statement: COMMIT
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
                eq(&("subxact_callback", "OTHER_SUB")),
                eq(&("subxact_callback", "COMMIT_SUB")),
                eq(&("xact_callback", "PRE_COMMIT")),
                eq(&("xact_callback", "COMMIT")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn simple_query_savepoint_error_exits_early() -> Result<()> {
        super::setup_test!(mut client, trace);
        trace.clear();

        // Postgres ignores any statements that follow an error during Simple Query ('Q')
        assert_that!(
            client.simple_query("BEGIN; SAVEPOINT s1; SELECT 1 / 0; ROLLBACK TO s1; COMMIT"), // ROLLBACK does *not* run here
            err(anything())
        );
        assert_that!(
            client.execute("SELECT 1", &[]),
            err(predicate(|e: &postgres::Error| {
                e.code() == Some(&postgres::error::SqlState::IN_FAILED_SQL_TRANSACTION)
            }))
        );
        client.execute("ROLLBACK TO s1", &[])?;
        client.execute("COMMIT", &[])?;

        verify_that!(
            trace.read(),
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement; BEGIN + SAVEPOINT + SELECT + ROLLBACK + COMMIT
                // BEGIN
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
                // SAVEPOINT
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
                eq(&("subxact_callback", "START_SUB")),
                // SELECT
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("emit_log_hook", "entry")), // ERROR: division by zero
                eq(&("subxact_callback", "ABORT_SUB")),
                // SELECT; fails
                eq(&("emit_log_hook", "entry")), // LOG: statement: SELECT
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("emit_log_hook", "entry")), // ERROR: current transaction is aborted
                // ROLLBACK
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
                eq(&("subxact_callback", "START_SUB")),
                // COMMIT
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("emit_log_hook", "entry")), // LOG: statement: COMMIT
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
                eq(&("subxact_callback", "OTHER_SUB")),
                eq(&("subxact_callback", "COMMIT_SUB")),
                eq(&("xact_callback", "PRE_COMMIT")),
                eq(&("xact_callback", "COMMIT")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn rollback_over_savepoints() -> Result<()> {
        super::setup_test!(mut client, trace);
        trace.clear();

        client.simple_query("BEGIN; SAVEPOINT s1; SAVEPOINT s2; ROLLBACK")?;

        verify_that!(
            trace.read(),
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement; BEGIN + SAVEPOINT + SAVEPOINT + ROLLBACK
                // BEGIN
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
                // SAVEPOINT
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
                eq(&("subxact_callback", "START_SUB")),
                // SAVEPOINT
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
                eq(&("subxact_callback", "START_SUB")),
                // ROLLBACK
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
                eq(&("subxact_callback", "ABORT_SUB")), // s2
                eq(&("subxact_callback", "ABORT_SUB")), // s1
                eq(&("xact_callback", "ABORT")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn savepoint_outside_transaction_errors() -> Result<()> {
        super::setup_test!(mut client, trace);
        trace.clear();

        assert_that!(
            client.simple_query("SAVEPOINT s1"),
            err(predicate(|e: &postgres::Error| {
                e.code() == Some(&postgres::error::SqlState::NO_ACTIVE_SQL_TRANSACTION)
            }))
        );

        // wait for backend error handling
        client.check_connection()?;

        verify_that!(
            trace.read(),
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement: SAVEPOINT s1
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("ProcessUtility_hook", "start")),
                eq(&("emit_log_hook", "entry")), // ERROR: SAVEPOINT can only be used in transaction blocks
                eq(&("xact_callback", "ABORT")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn pre_execution_lock_timeout_aborts_without_executor() -> Result<()> {
        super::setup_test!(mut client, trace);
        let mut holder = trace.derived("holder").connect();

        client.simple_query("CREATE TABLE IF NOT EXISTS t_lock_test (id int)")?;

        let mut xact = holder.transaction()?;
        xact.simple_query("LOCK TABLE t_lock_test IN ACCESS EXCLUSIVE MODE")?;

        client.simple_query("SET lock_timeout = '50ms'")?;
        trace.clear();

        assert_that!(
            client.simple_query("SELECT * FROM t_lock_test"),
            err(anything())
        );

        client.check_connection()?;
        xact.rollback()?;

        verify_that!(
            trace.read(),
            elements_are![
                eq(&("emit_log_hook", "entry")), // LOG: statement
                eq(&("emit_log_hook", "entry")), // ERROR: canceling statement due to lock timeout
                eq(&("xact_callback", "ABORT")),
            ]
        )
    }
}
