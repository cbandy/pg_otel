// SPDX-License-Identifier: MIT

use super::*;

#[pgrx::pg_schema]
mod tests {
    use googletest::prelude::*;

    /// Formats `(IsTransactionState, IsTransactionBlock, IsAbortedTransactionBlockState, IsSubTransaction)`
    /// trace columns into a space-separated label.
    #[rustfmt::skip]
    fn tx_flags(state: &str, block: &str, aborted: &str, sub: &str) -> &'static str {
        match (state, block, aborted, sub) {
            ("false", "false", "false", "false") => "",
            ("true",  "false", "false", "false") => "state",
            ("false", "true",  "false", "false") => "block",
            ("false", "false", "true",  "false") => "aborted",
            ("false", "false", "false", "true" ) => "sub",

            ("true",  "true",  "false", "false") => "state block",
            ("true",  "false", "true",  "false") => "state aborted",
            ("true",  "false", "false", "true" ) => "state sub",
            ("false", "true",  "true",  "false") => "block aborted",
            ("false", "true",  "false", "true" ) => "block sub",
            ("false", "false", "true",  "true" ) => "aborted sub",

            ("true",  "true",  "true",  "false") => "state block aborted",
            ("true",  "true",  "false", "true" ) => "state block sub",
            ("true",  "false", "true",  "true" ) => "state aborted sub",
            ("false", "true",  "true",  "true" ) => "block aborted sub",

            ("true",  "true",  "true",  "true" ) => "state block aborted sub",

            _ => unreachable!("unexpected boolean columns: {state}/{block}/{aborted}/{sub}"),
        }
    }

    /// Filters trace lines to hooks relevant to `pg_otel` and projects
    /// `(hook, phase, tx_flags)` from `IsTransactionState()`, `IsTransactionBlock()`,
    /// `IsAbortedTransactionBlockState()`, and `IsSubTransaction()`.
    fn tx_lifecycle(filename: &str) -> Vec<(&'static str, &'static str, &'static str)> {
        super::read_trace_rows(filename)
            .into_iter()
            .filter_map(|row| {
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
                .then(|| {
                    (
                        row.hook,
                        row.phase,
                        tx_flags(row.tx_state, row.tx_block, row.tx_aborted, row.tx_sub),
                    )
                })
            })
            .collect()
    }

    #[pgrx::pg_test]
    fn autocommit_is_not_transaction_block() -> Result<()> {
        let filename = "tx_state_autocommit_is_not_transaction_block";
        let mut client = super::setup_test(filename);
        super::clear_trace(filename);

        client.simple_query("SELECT 1")?;

        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ExecutorStart_hook", "start", "state")),
                eq(&("ExecutorStart_hook", "end", "state")),
                eq(&("ExecutorRun_hook", "start", "state")),
                eq(&("ExecutorRun_hook", "end", "state")),
                eq(&("ExecutorFinish_hook", "start", "state")),
                eq(&("ExecutorFinish_hook", "end", "state")),
                eq(&("ExecutorEnd_hook", "start", "state")),
                eq(&("ExecutorEnd_hook", "end", "state")),
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn explicit_transaction_commit() -> Result<()> {
        let filename = "tx_state_explicit_transaction_commit";
        let mut client = super::setup_test(filename);
        super::clear_trace(filename);

        client.simple_query("BEGIN")?;
        client.simple_query("SELECT 1")?;
        client.simple_query("COMMIT")?;

        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                // BEGIN flips IsTransactionBlock() from false to true during ProcessUtility.
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ProcessUtility_hook", "start", "state")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                // SELECT 1 executes inside the explicit transaction block.
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ExecutorStart_hook", "start", "state block")),
                eq(&("ExecutorStart_hook", "end", "state block")),
                eq(&("ExecutorRun_hook", "start", "state block")),
                eq(&("ExecutorRun_hook", "end", "state block")),
                eq(&("ExecutorFinish_hook", "start", "state block")),
                eq(&("ExecutorFinish_hook", "end", "state block")),
                eq(&("ExecutorEnd_hook", "start", "state block")),
                eq(&("ExecutorEnd_hook", "end", "state block")),
                // COMMIT runs xact_callback while TBLOCK_END keeps IsTransactionBlock() true.
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                eq(&("xact_callback", "PRE_COMMIT", "state block")),
                eq(&("xact_callback", "COMMIT", "block")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn explicit_transaction_rollback() -> Result<()> {
        let filename = "tx_state_explicit_transaction_rollback";
        let mut client = super::setup_test(filename);
        super::clear_trace(filename);

        client.simple_query("BEGIN")?;
        client.simple_query("SELECT 1")?;
        client.simple_query("ROLLBACK")?;

        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                // BEGIN
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ProcessUtility_hook", "start", "state")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                // SELECT 1
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ExecutorStart_hook", "start", "state block")),
                eq(&("ExecutorStart_hook", "end", "state block")),
                eq(&("ExecutorRun_hook", "start", "state block")),
                eq(&("ExecutorRun_hook", "end", "state block")),
                eq(&("ExecutorFinish_hook", "start", "state block")),
                eq(&("ExecutorFinish_hook", "end", "state block")),
                eq(&("ExecutorEnd_hook", "start", "state block")),
                eq(&("ExecutorEnd_hook", "end", "state block")),
                // ROLLBACK sets TBLOCK_ABORT_PENDING; xact_callback(ABORT) still sees block=true.
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                eq(&("xact_callback", "ABORT", "block")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn batch_has_implicit_transaction_block() -> Result<()> {
        let filename = "tx_state_batch_has_implicit_transaction_block";
        let mut client = super::setup_test(filename);
        super::clear_trace(filename);

        client.simple_query("SELECT 1; SELECT 2")?;

        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                // LOG: statement runs before BeginImplicitTransactionBlock().
                eq(&("emit_log_hook", "entry", "state")),
                // Both statements run under TBLOCK_IMPLICIT_INPROGRESS.
                eq(&("ExecutorStart_hook", "start", "state block")),
                eq(&("ExecutorStart_hook", "end", "state block")),
                eq(&("ExecutorRun_hook", "start", "state block")),
                eq(&("ExecutorRun_hook", "end", "state block")),
                eq(&("ExecutorFinish_hook", "start", "state block")),
                eq(&("ExecutorFinish_hook", "end", "state block")),
                eq(&("ExecutorEnd_hook", "start", "state block")),
                eq(&("ExecutorEnd_hook", "end", "state block")),
                eq(&("ExecutorStart_hook", "start", "state block")),
                eq(&("ExecutorStart_hook", "end", "state block")),
                eq(&("ExecutorRun_hook", "start", "state block")),
                eq(&("ExecutorRun_hook", "end", "state block")),
                eq(&("ExecutorFinish_hook", "start", "state block")),
                eq(&("ExecutorFinish_hook", "end", "state block")),
                eq(&("ExecutorEnd_hook", "start", "state block")),
                eq(&("ExecutorEnd_hook", "end", "state block")),
                // EndImplicitTransactionBlock() transitions TBLOCK_IMPLICIT_INPROGRESS -> TBLOCK_STARTED
                // before finish_xact_command(), unlike abort where block=true remains set.
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn batch_with_begin_and_commit() -> Result<()> {
        let filename = "tx_state_batch_with_begin_and_commit";
        let mut client = super::setup_test(filename);
        super::clear_trace(filename);

        client.simple_query("BEGIN; SELECT 1; COMMIT")?;

        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "state")),
                // BEGIN inside a batch already enters with TBLOCK_IMPLICIT_INPROGRESS (block=true).
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                eq(&("ExecutorStart_hook", "start", "state block")),
                eq(&("ExecutorStart_hook", "end", "state block")),
                eq(&("ExecutorRun_hook", "start", "state block")),
                eq(&("ExecutorRun_hook", "end", "state block")),
                eq(&("ExecutorFinish_hook", "start", "state block")),
                eq(&("ExecutorFinish_hook", "end", "state block")),
                eq(&("ExecutorEnd_hook", "start", "state block")),
                eq(&("ExecutorEnd_hook", "end", "state block")),
                // Explicit COMMIT uses EndTransactionBlock() -> TBLOCK_END (block=true).
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                eq(&("xact_callback", "PRE_COMMIT", "state block")),
                eq(&("xact_callback", "COMMIT", "block")),
            ]
        )?;

        super::clear_trace(filename);
        client.simple_query("SELECT 1; COMMIT; SELECT 2")?;

        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "state")),
                // SELECT 1 runs inside implicit transaction block.
                eq(&("ExecutorStart_hook", "start", "state block")),
                eq(&("ExecutorStart_hook", "end", "state block")),
                eq(&("ExecutorRun_hook", "start", "state block")),
                eq(&("ExecutorRun_hook", "end", "state block")),
                eq(&("ExecutorFinish_hook", "start", "state block")),
                eq(&("ExecutorFinish_hook", "end", "state block")),
                eq(&("ExecutorEnd_hook", "start", "state block")),
                eq(&("ExecutorEnd_hook", "end", "state block")),
                // Mid-batch COMMIT warns and commits via EndTransactionBlock() (TBLOCK_END).
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("emit_log_hook", "entry", "state block")), // WARNING: no transaction in progress
                eq(&("ProcessUtility_hook", "end", "state block")),
                eq(&("xact_callback", "PRE_COMMIT", "state block")),
                eq(&("xact_callback", "COMMIT", "block")),
                // Trailing SELECT 2 re-enters TBLOCK_IMPLICIT_INPROGRESS and ends via EndImplicitTransactionBlock().
                eq(&("ExecutorStart_hook", "start", "state block")),
                eq(&("ExecutorStart_hook", "end", "state block")),
                eq(&("ExecutorRun_hook", "start", "state block")),
                eq(&("ExecutorRun_hook", "end", "state block")),
                eq(&("ExecutorFinish_hook", "start", "state block")),
                eq(&("ExecutorFinish_hook", "end", "state block")),
                eq(&("ExecutorEnd_hook", "start", "state block")),
                eq(&("ExecutorEnd_hook", "end", "state block")),
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn error_abort_states() -> Result<()> {
        let filename = "tx_state_error_abort_states";
        let mut client = super::setup_test(filename);

        // Autocommit planning error: block=false throughout.
        super::clear_trace(filename);
        assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
        client.check_connection()?;
        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("emit_log_hook", "entry", "state")), // ERROR: division by zero
                eq(&("xact_callback", "ABORT", "")),
            ]
        )?;

        // Batch syntax error: fails before BeginImplicitTransactionBlock().
        super::clear_trace(filename);
        assert_that!(
            client.simple_query("SELECT 1; blah; SELECT 2"),
            err(anything())
        );
        client.check_connection()?;
        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "state")), // ERROR: syntax error
                eq(&("xact_callback", "ABORT", "")),
            ]
        )?;

        // Batch parse-analysis error first: fails after BeginImplicitTransactionBlock(),
        // before any execution hook runs.
        super::clear_trace(filename);
        assert_that!(
            client.simple_query("SELECT * FROM non_existent_table; SELECT 2"),
            err(anything())
        );
        client.check_connection()?;
        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "state")), // LOG: statement
                eq(&("emit_log_hook", "entry", "state block")), // ERROR: relation does not exist
                eq(&("xact_callback", "ABORT", "block")),
            ]
        )?;

        // Batch planning error first: fails after BeginImplicitTransactionBlock(),
        // before any execution hook runs.
        super::clear_trace(filename);
        assert_that!(
            client.simple_query("SELECT 1 / 0; SELECT 2"),
            err(anything())
        );
        client.check_connection()?;
        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "state")), // LOG: statement
                eq(&("emit_log_hook", "entry", "state block")), // ERROR: division by zero
                eq(&("xact_callback", "ABORT", "block")),
            ]
        )?;

        // Batch with leading SET then planning error: SET runs ProcessUtility_hook under
        // TBLOCK_IMPLICIT_INPROGRESS, then SELECT 1 / 0 fails in planning without ExecutorStart_hook.
        super::clear_trace(filename);
        assert_that!(
            client.simple_query("SET work_mem = '16MB'; SELECT 1 / 0"),
            err(anything())
        );
        client.check_connection()?;
        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "state")), // LOG: statement
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                eq(&("emit_log_hook", "entry", "state block")), // ERROR: division by zero
                eq(&("xact_callback", "ABORT", "block")),
            ]
        )?;

        // Batch planning error second: EndImplicitTransactionBlock() is skipped, so ABORT sees block=true.
        super::clear_trace(filename);
        assert_that!(
            client.simple_query("SELECT 1; SELECT 1 / 0; SELECT 2"),
            err(anything())
        );
        client.check_connection()?;
        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ExecutorStart_hook", "start", "state block")),
                eq(&("ExecutorStart_hook", "end", "state block")),
                eq(&("ExecutorRun_hook", "start", "state block")),
                eq(&("ExecutorRun_hook", "end", "state block")),
                eq(&("ExecutorFinish_hook", "start", "state block")),
                eq(&("ExecutorFinish_hook", "end", "state block")),
                eq(&("ExecutorEnd_hook", "start", "state block")),
                eq(&("ExecutorEnd_hook", "end", "state block")),
                eq(&("emit_log_hook", "entry", "state block")), // ERROR: division by zero
                eq(&("xact_callback", "ABORT", "block")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn aborted_explicit_transaction() -> Result<()> {
        let filename = "tx_state_aborted_explicit_transaction";
        let mut client = super::setup_test(filename);

        for end_cmd in ["ROLLBACK", "COMMIT"] {
            scoped_trace!("{end_cmd}");
            super::clear_trace(filename);

            client.simple_query("BEGIN")?;
            assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
            client.check_connection()?;
            assert_that!(
                client.simple_query("SELECT 1"),
                err(predicate(|e: &postgres::Error| {
                    e.code() == Some(&postgres::error::SqlState::IN_FAILED_SQL_TRANSACTION)
                }))
            );
            client.check_connection()?;
            client.simple_query(end_cmd)?;

            verify_that!(
                tx_lifecycle(filename),
                elements_are![
                    // BEGIN
                    eq(&("emit_log_hook", "entry", "state")),
                    eq(&("ProcessUtility_hook", "start", "state")),
                    eq(&("ProcessUtility_hook", "end", "state block")),
                    // SELECT 1 / 0: EmitErrorReport() runs before AbortCurrentTransaction(), so aborted=false.
                    eq(&("emit_log_hook", "entry", "state block")),
                    eq(&("emit_log_hook", "entry", "state block")), // ERROR: division by zero
                    eq(&("xact_callback", "ABORT", "block")),
                    // Subsequent rejected command sees TBLOCK_ABORT (aborted=true) with no xact_callback.
                    eq(&("emit_log_hook", "entry", "block aborted")),
                    eq(&("emit_log_hook", "entry", "block aborted")), // ERROR: 25P02
                    // ROLLBACK and COMMIT transition TBLOCK_ABORT -> TBLOCK_ABORT_END during ProcessUtility
                    // while IsTransactionState() stays false and no xact_callback fires.
                    eq(&("emit_log_hook", "entry", "block aborted")),
                    eq(&("ProcessUtility_hook", "start", "block aborted")),
                    eq(&("ProcessUtility_hook", "end", "block")),
                ]
            )?;
        }

        Ok(())
    }

    #[pgrx::pg_test]
    fn deferred_commit_failure() -> Result<()> {
        let filename = "tx_state_deferred_commit_failure";
        let mut client = super::setup_test(filename);

        client.simple_query(
            "CREATE TEMP TABLE p_tx_state (id int PRIMARY KEY); \
             CREATE TEMP TABLE c_tx_state (p_id int REFERENCES p_tx_state(id) DEFERRABLE INITIALLY DEFERRED)",
        )?;
        super::clear_trace(filename);

        client.simple_query("BEGIN")?;
        client.simple_query("INSERT INTO c_tx_state VALUES (999)")?;
        assert_that!(client.simple_query("COMMIT"), err(anything()));
        client.check_connection()?;

        let mut expected = vec![
            // BEGIN
            ("emit_log_hook", "entry", "state"),
            ("ProcessUtility_hook", "start", "state"),
            ("ProcessUtility_hook", "end", "state block"),
            // INSERT
            ("emit_log_hook", "entry", "state block"),
            ("ExecutorStart_hook", "start", "state block"),
            ("ExecutorStart_hook", "end", "state block"),
            ("ExecutorRun_hook", "start", "state block"),
            ("ExecutorRun_hook", "end", "state block"),
            ("ExecutorFinish_hook", "start", "state block"),
            ("ExecutorFinish_hook", "end", "state block"),
            ("ExecutorEnd_hook", "start", "state block"),
            ("ExecutorEnd_hook", "end", "state block"),
            // COMMIT triggers deferred FK check before CommitTransaction() raises 23503 while
            // TBLOCK_END keeps block=true.
            ("emit_log_hook", "entry", "state block"),
            ("ProcessUtility_hook", "start", "state block"),
            ("ProcessUtility_hook", "end", "state block"),
        ];

        // PG13-18 check the deferred FK via an internal SPI query; PG19+ uses ri_FastPathCheck()
        // and bypasses the executor.
        std::cfg_select! {
            any(
                feature = "pg13",
                feature = "pg14",
                feature = "pg15",
                feature = "pg16",
                feature = "pg17",
                feature = "pg18",
            ) => {
                expected.extend([
                    ("ExecutorStart_hook", "start", "state block"),
                    ("ExecutorStart_hook", "end", "state block"),
                    ("ExecutorRun_hook", "start", "state block"),
                    ("ExecutorRun_hook", "end", "state block"),
                    ("ExecutorFinish_hook", "start", "state block"),
                    ("ExecutorFinish_hook", "end", "state block"),
                    ("ExecutorEnd_hook", "start", "state block"),
                    ("ExecutorEnd_hook", "end", "state block"),
                ]);
            }
            _ => {}
        }

        expected.extend([
            ("emit_log_hook", "entry", "state block"), // ERROR: 23503
            ("xact_callback", "ABORT", "block"),
        ]);

        verify_that!(tx_lifecycle(filename), container_eq(expected))?;

        // Commit-time failure ends the transaction block completely (TBLOCK_DEFAULT),
        // so the next statement executes normally rather than raising 25P02.
        super::clear_trace(filename);
        client.simple_query("SELECT 1")?;
        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ExecutorStart_hook", "start", "state")),
                eq(&("ExecutorStart_hook", "end", "state")),
                eq(&("ExecutorRun_hook", "start", "state")),
                eq(&("ExecutorRun_hook", "end", "state")),
                eq(&("ExecutorFinish_hook", "start", "state")),
                eq(&("ExecutorFinish_hook", "end", "state")),
                eq(&("ExecutorEnd_hook", "start", "state")),
                eq(&("ExecutorEnd_hook", "end", "state")),
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn commit_and_rollback_with_savepoint_abort() -> Result<()> {
        let filename = "tx_state_commit_and_rollback_with_savepoint_abort";
        let mut client = super::setup_test(filename);

        // Savepoint error recovery via ROLLBACK TO, followed by COMMIT or ROLLBACK from the
        // recovered subtransaction.
        for (end_cmd, end_callbacks) in [
            (
                "COMMIT",
                &[
                    ("subxact_callback", "OTHER_SUB", "state block sub"),
                    ("subxact_callback", "COMMIT_SUB", "block sub"),
                    ("xact_callback", "PRE_COMMIT", "state block"),
                    ("xact_callback", "COMMIT", "block"),
                ][..],
            ),
            (
                "ROLLBACK",
                &[
                    ("subxact_callback", "ABORT_SUB", "block sub"),
                    ("xact_callback", "ABORT", "block"),
                ][..],
            ),
        ] {
            scoped_trace!("{end_cmd}");
            super::clear_trace(filename);

            client.simple_query("BEGIN")?;
            client.simple_query("SAVEPOINT s1")?;
            assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
            client.check_connection()?;
            assert_that!(
                client.simple_query("SELECT 1"),
                err(predicate(|e: &postgres::Error| {
                    e.code() == Some(&postgres::error::SqlState::IN_FAILED_SQL_TRANSACTION)
                }))
            );
            client.check_connection()?;
            client.simple_query("ROLLBACK TO s1")?;
            client.simple_query(end_cmd)?;

            let mut expected = vec![
                // BEGIN
                ("emit_log_hook", "entry", "state"),
                ("ProcessUtility_hook", "start", "state"),
                ("ProcessUtility_hook", "end", "state block"),
                // SAVEPOINT s1: DefineSavepoint() pushes a TRANS_DEFAULT/TBLOCK_SUBBEGIN node before
                // StartSubTransaction() runs, so ProcessUtility(end) sees state=false, block=true, sub=true.
                ("emit_log_hook", "entry", "state block"),
                ("ProcessUtility_hook", "start", "state block"),
                ("ProcessUtility_hook", "end", "block sub"),
                ("subxact_callback", "START_SUB", "state block sub"),
                // SELECT 1 / 0 -> subxact abort (TBLOCK_SUBINPROGRESS -> TBLOCK_SUBABORT)
                ("emit_log_hook", "entry", "state block sub"),
                ("emit_log_hook", "entry", "state block sub"), // ERROR: division by zero
                ("subxact_callback", "ABORT_SUB", "block sub"),
                // Rejected command in TBLOCK_SUBABORT
                ("emit_log_hook", "entry", "block aborted sub"),
                ("emit_log_hook", "entry", "block aborted sub"), // ERROR: 25P02
                // ROLLBACK TO s1 flips aborted true -> false across ProcessUtility, then restarts subxact.
                ("emit_log_hook", "entry", "block aborted sub"),
                ("ProcessUtility_hook", "start", "block aborted sub"),
                ("ProcessUtility_hook", "end", "block sub"),
                ("subxact_callback", "START_SUB", "state block sub"),
                // COMMIT / ROLLBACK from TBLOCK_SUBINPROGRESS exits ProcessUtility with state=true, block=true, sub=true.
                ("emit_log_hook", "entry", "state block sub"),
                ("ProcessUtility_hook", "start", "state block sub"),
                ("ProcessUtility_hook", "end", "state block sub"),
            ];
            expected.extend_from_slice(end_callbacks);

            verify_that!(tx_lifecycle(filename), container_eq(expected))?;
        }

        // Error after savepoint followed by COMMIT or ROLLBACK of the entire transaction.
        // Unlike TBLOCK_ABORT_END (where sub=false and xact_callback does not fire),
        // TBLOCK_SUBABORT_END exits ProcessUtility with !IsTransactionState() && IsSubTransaction()
        // and still fires xact_callback(ABORT).
        for end_cmd in ["ROLLBACK", "COMMIT"] {
            scoped_trace!("{end_cmd}");
            super::clear_trace(filename);

            client.simple_query("BEGIN")?;
            client.simple_query("SAVEPOINT s1")?;
            assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
            client.check_connection()?;
            client.simple_query(end_cmd)?;

            verify_that!(
                tx_lifecycle(filename),
                elements_are![
                    // BEGIN
                    eq(&("emit_log_hook", "entry", "state")),
                    eq(&("ProcessUtility_hook", "start", "state")),
                    eq(&("ProcessUtility_hook", "end", "state block")),
                    // SAVEPOINT s1
                    eq(&("emit_log_hook", "entry", "state block")),
                    eq(&("ProcessUtility_hook", "start", "state block")),
                    eq(&("ProcessUtility_hook", "end", "block sub")),
                    eq(&("subxact_callback", "START_SUB", "state block sub")),
                    // SELECT 1 / 0
                    eq(&("emit_log_hook", "entry", "state block sub")),
                    eq(&("emit_log_hook", "entry", "state block sub")), // ERROR: division by zero
                    eq(&("subxact_callback", "ABORT_SUB", "block sub")),
                    // Outer ROLLBACK / COMMIT
                    eq(&("emit_log_hook", "entry", "block aborted sub")),
                    eq(&("ProcessUtility_hook", "start", "block aborted sub")),
                    eq(&("ProcessUtility_hook", "end", "block sub")),
                    eq(&("xact_callback", "ABORT", "block")),
                ]
            )?;
        }

        Ok(())
    }

    #[pgrx::pg_test]
    fn nested_savepoint_abort_and_release() -> Result<()> {
        let filename = "tx_state_nested_savepoint_abort_and_release";
        let mut client = super::setup_test(filename);

        // Nested savepoints: error inside s2 followed by outer ROLLBACK / COMMIT.
        // At ProcessUtility_hook(end), IsSubTransaction() is true while IsTransactionState() is false,
        // then s1 aborts via subxact_callback(ABORT_SUB) before xact_callback(ABORT).
        for end_cmd in ["ROLLBACK", "COMMIT"] {
            scoped_trace!("{end_cmd}");
            super::clear_trace(filename);

            client.simple_query("BEGIN")?;
            client.simple_query("SAVEPOINT s1")?;
            client.simple_query("SAVEPOINT s2")?;
            assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
            client.check_connection()?;
            client.simple_query(end_cmd)?;

            verify_that!(
                tx_lifecycle(filename),
                elements_are![
                    // BEGIN
                    eq(&("emit_log_hook", "entry", "state")),
                    eq(&("ProcessUtility_hook", "start", "state")),
                    eq(&("ProcessUtility_hook", "end", "state block")),
                    // SAVEPOINT s1
                    eq(&("emit_log_hook", "entry", "state block")),
                    eq(&("ProcessUtility_hook", "start", "state block")),
                    eq(&("ProcessUtility_hook", "end", "block sub")),
                    eq(&("subxact_callback", "START_SUB", "state block sub")),
                    // SAVEPOINT s2
                    eq(&("emit_log_hook", "entry", "state block sub")),
                    eq(&("ProcessUtility_hook", "start", "state block sub")),
                    eq(&("ProcessUtility_hook", "end", "block sub")),
                    eq(&("subxact_callback", "START_SUB", "state block sub")),
                    // SELECT 1 / 0 -> s2 aborts
                    eq(&("emit_log_hook", "entry", "state block sub")),
                    eq(&("emit_log_hook", "entry", "state block sub")), // ERROR: division by zero
                    eq(&("subxact_callback", "ABORT_SUB", "block sub")),
                    // Outer ROLLBACK / COMMIT unwinds s1 then top-level xact
                    eq(&("emit_log_hook", "entry", "block aborted sub")),
                    eq(&("ProcessUtility_hook", "start", "block aborted sub")),
                    eq(&("ProcessUtility_hook", "end", "block sub")),
                    eq(&("subxact_callback", "ABORT_SUB", "block sub")),
                    eq(&("xact_callback", "ABORT", "block")),
                ]
            )?;
        }

        // RELEASE SAVEPOINT commits the subtransaction and clears IsSubTransaction().
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query("SAVEPOINT s1")?;
        client.simple_query("RELEASE SAVEPOINT s1")?;
        client.simple_query("COMMIT")?;

        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                // BEGIN
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ProcessUtility_hook", "start", "state")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                // SAVEPOINT s1
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("ProcessUtility_hook", "end", "block sub")),
                eq(&("subxact_callback", "START_SUB", "state block sub")),
                // RELEASE SAVEPOINT s1
                eq(&("emit_log_hook", "entry", "state block sub")),
                eq(&("ProcessUtility_hook", "start", "state block sub")),
                eq(&("ProcessUtility_hook", "end", "state block sub")),
                eq(&("subxact_callback", "OTHER_SUB", "state block sub")),
                eq(&("subxact_callback", "COMMIT_SUB", "block sub")),
                // COMMIT runs back at top level (sub=false)
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                eq(&("xact_callback", "PRE_COMMIT", "state block")),
                eq(&("xact_callback", "COMMIT", "block")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn deferred_constraint_trigger_runs_after_commit_process_utility() -> Result<()> {
        let filename = "tx_state_deferred_constraint_trigger";
        let mut client = super::setup_test(filename);

        client.simple_query(
            "CREATE TEMP TABLE t_def_src (id int); \
             CREATE TEMP TABLE t_def_log (id int); \
             CREATE FUNCTION fn_def_trig() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN \
                 IF NEW.id = 0 THEN \
                     PERFORM 1 / NEW.id; \
                 END IF; \
                 INSERT INTO t_def_log VALUES (NEW.id); \
                 RETURN NEW; \
             END; $$; \
             CREATE CONSTRAINT TRIGGER tr_def AFTER INSERT ON t_def_src \
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION fn_def_trig();",
        )?;

        // Successful COMMIT: deferred trigger runs its inner query after ProcessUtility_hook(end)
        // and before xact_callback(PRE_COMMIT) across all PostgreSQL versions.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query("INSERT INTO t_def_src VALUES (1)")?;
        client.simple_query("COMMIT")?;

        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                // BEGIN
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ProcessUtility_hook", "start", "state")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                // INSERT
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ExecutorStart_hook", "start", "state block")),
                eq(&("ExecutorStart_hook", "end", "state block")),
                eq(&("ExecutorRun_hook", "start", "state block")),
                eq(&("ExecutorRun_hook", "end", "state block")),
                eq(&("ExecutorFinish_hook", "start", "state block")),
                eq(&("ExecutorFinish_hook", "end", "state block")),
                eq(&("ExecutorEnd_hook", "start", "state block")),
                eq(&("ExecutorEnd_hook", "end", "state block")),
                // COMMIT -> ProcessUtility exits, then deferred trigger executes, then commit callbacks.
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                eq(&("ExecutorStart_hook", "start", "state block")),
                eq(&("ExecutorStart_hook", "end", "state block")),
                eq(&("ExecutorRun_hook", "start", "state block")),
                eq(&("ExecutorRun_hook", "end", "state block")),
                eq(&("ExecutorFinish_hook", "start", "state block")),
                eq(&("ExecutorFinish_hook", "end", "state block")),
                eq(&("ExecutorEnd_hook", "start", "state block")),
                eq(&("ExecutorEnd_hook", "end", "state block")),
                eq(&("xact_callback", "PRE_COMMIT", "state block")),
                eq(&("xact_callback", "COMMIT", "block")),
            ]
        )?;

        // Failing deferred trigger during COMMIT: aborts after ProcessUtility_hook(end) while
        // IsTransactionBlock() is true, then exits the transaction block (next SELECT runs normally).
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query("INSERT INTO t_def_src VALUES (0)")?;
        assert_that!(client.simple_query("COMMIT"), err(anything()));
        client.check_connection()?;

        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                // BEGIN
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ProcessUtility_hook", "start", "state")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                // INSERT
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ExecutorStart_hook", "start", "state block")),
                eq(&("ExecutorStart_hook", "end", "state block")),
                eq(&("ExecutorRun_hook", "start", "state block")),
                eq(&("ExecutorRun_hook", "end", "state block")),
                eq(&("ExecutorFinish_hook", "start", "state block")),
                eq(&("ExecutorFinish_hook", "end", "state block")),
                eq(&("ExecutorEnd_hook", "start", "state block")),
                eq(&("ExecutorEnd_hook", "end", "state block")),
                // COMMIT -> trigger fails during planning of 1 / NEW.id (no ExecutorStart for it)
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                eq(&("emit_log_hook", "entry", "state block")), // ERROR: division by zero
                eq(&("xact_callback", "ABORT", "block")),
            ]
        )?;

        super::clear_trace(filename);
        client.simple_query("SELECT 1")?;
        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ExecutorStart_hook", "start", "state")),
                eq(&("ExecutorStart_hook", "end", "state")),
                eq(&("ExecutorRun_hook", "start", "state")),
                eq(&("ExecutorRun_hook", "end", "state")),
                eq(&("ExecutorFinish_hook", "start", "state")),
                eq(&("ExecutorFinish_hook", "end", "state")),
                eq(&("ExecutorEnd_hook", "start", "state")),
                eq(&("ExecutorEnd_hook", "end", "state")),
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn batch_set_then_commit_or_rollback() -> Result<()> {
        let filename = "tx_state_batch_set_then_commit_or_rollback";
        let mut client = super::setup_test(filename);

        super::clear_trace(filename);
        client.simple_query("SET work_mem = '16MB'; COMMIT")?;
        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "state")),
                // SET runs under implicit transaction block.
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                // COMMIT warns and ends via TBLOCK_END.
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("emit_log_hook", "entry", "state block")), // WARNING: no transaction in progress
                eq(&("ProcessUtility_hook", "end", "state block")),
                eq(&("xact_callback", "PRE_COMMIT", "state block")),
                eq(&("xact_callback", "COMMIT", "block")),
            ]
        )?;

        super::clear_trace(filename);
        client.simple_query("SET work_mem = '16MB'; ROLLBACK")?;
        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "state")),
                // SET runs under implicit transaction block.
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                // ROLLBACK warns and aborts via TBLOCK_ABORT_PENDING.
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("emit_log_hook", "entry", "state block")), // WARNING: no transaction in progress
                eq(&("ProcessUtility_hook", "end", "state block")),
                eq(&("xact_callback", "ABORT", "block")),
            ]
        )
    }

    /// Projects `emit_log_hook`, `xact_callback`, and `subxact_callback` events into
    /// `(hook, phase, tx_flags, is_error_elevel, sqlstate)`.
    fn emit_log_events(
        filename: &str,
    ) -> Vec<(&'static str, &'static str, &'static str, bool, &'static str)> {
        super::read_trace_rows(filename)
            .into_iter()
            .filter_map(|row| {
                let flags = tx_flags(row.tx_state, row.tx_block, row.tx_aborted, row.tx_sub);

                match row.hook {
                    "emit_log_hook" => {
                        let elevel: i32 = row
                            .details
                            .strip_prefix("elevel=")?
                            .split_once(' ')?
                            .0
                            .parse()
                            .ok()?;
                        let sqlstate = row.details.split_once("sqlstate=")?.1.split_once(' ')?.0;
                        Some((
                            row.hook,
                            row.phase,
                            flags,
                            elevel >= pgrx::pg_sys::PGERROR as i32,
                            sqlstate,
                        ))
                    }
                    "xact_callback" | "subxact_callback" => {
                        Some((row.hook, row.phase, flags, false, ""))
                    }
                    _ => None,
                }
            })
            .collect()
    }

    #[pgrx::pg_test]
    fn emit_log_sqlstate_and_aborted_block_isolation() -> Result<()> {
        let filename = "tx_state_emit_log_sqlstate_and_aborted_block_isolation";
        let mut client = super::setup_test(filename);

        // Non-error log and warning records carry elevel < PGERROR and specific SQLSTATEs.
        super::clear_trace(filename);
        client.simple_query("COMMIT")?;
        verify_that!(
            emit_log_events(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "state", false, "00000")), // LOG: statement
                eq(&("emit_log_hook", "entry", "state", false, "25P01")), // WARNING: no transaction in progress
                eq(&("xact_callback", "PRE_COMMIT", "state", false, "")),
                eq(&("xact_callback", "COMMIT", "", false, "")),
            ]
        )?;

        // An error in an active transaction emits ERROR before xact_callback(ABORT),
        // then subsequent rejected commands (DML, syntax error, utility, extended query)
        // observe aborted=true and trigger no abort callbacks.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
        client.check_connection()?;
        assert_that!(client.simple_query("SELECT 1"), err(anything()));
        client.check_connection()?;
        assert_that!(client.simple_query("blah"), err(anything()));
        client.check_connection()?;
        assert_that!(client.simple_query("SAVEPOINT s1"), err(anything()));
        client.check_connection()?;
        assert_that!(client.execute("SELECT 1", &[]), err(anything()));
        client.check_connection()?;
        client.simple_query("ROLLBACK")?;

        verify_that!(
            emit_log_events(filename),
            elements_are![
                // BEGIN
                eq(&("emit_log_hook", "entry", "state", false, "00000")),
                // SELECT 1 / 0 -> WillAbort
                eq(&("emit_log_hook", "entry", "state block", false, "00000")),
                eq(&("emit_log_hook", "entry", "state block", true, "22012")),
                eq(&("xact_callback", "ABORT", "block", false, "")),
                // Rejected simple query DML -> AlreadyAborted (25P02)
                eq(&("emit_log_hook", "entry", "block aborted", false, "00000")),
                eq(&("emit_log_hook", "entry", "block aborted", true, "25P02")),
                // Rejected syntax error -> AlreadyAborted (42601, no abort callback)
                eq(&("emit_log_hook", "entry", "block aborted", true, "42601")),
                // Rejected utility command -> AlreadyAborted (25P02)
                eq(&("emit_log_hook", "entry", "block aborted", false, "00000")),
                eq(&("emit_log_hook", "entry", "block aborted", true, "25P02")),
                // Rejected extended query -> fails in Parse before log_statement (25P02)
                eq(&("emit_log_hook", "entry", "block aborted", true, "25P02")),
                // ROLLBACK
                eq(&("emit_log_hook", "entry", "block aborted", false, "00000")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn commit_and_rollback_without_transaction() -> Result<()> {
        let filename = "tx_state_commit_and_rollback_without_transaction";
        let mut client = super::setup_test(filename);

        super::clear_trace(filename);
        client.simple_query("COMMIT")?;
        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ProcessUtility_hook", "start", "state")),
                eq(&("emit_log_hook", "entry", "state")), // WARNING: there is no transaction in progress
                eq(&("ProcessUtility_hook", "end", "state")),
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
            ]
        )?;

        super::clear_trace(filename);
        client.simple_query("ROLLBACK")?;
        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ProcessUtility_hook", "start", "state")),
                eq(&("emit_log_hook", "entry", "state")), // WARNING: there is no transaction in progress
                eq(&("ProcessUtility_hook", "end", "state block")),
                eq(&("xact_callback", "ABORT", "block")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn procedure_and_do_block_commit_and_rollback() -> Result<()> {
        let filename = "tx_state_procedure_and_do_block_commit_and_rollback";
        let mut client = super::setup_test(filename);

        client.simple_query(
            "CREATE OR REPLACE PROCEDURE behavior_tx_ctrl_proc()
             LANGUAGE plpgsql
             AS $$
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
             $$",
        )?;

        // Subcase A: CALL in autocommit (non-atomic) fires xact_callback mid-procedure via SPI_commit/SPI_rollback
        // without nested ProcessUtility_hook calls.
        super::clear_trace(filename);
        client.simple_query("CALL behavior_tx_ctrl_proc()")?;
        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ProcessUtility_hook", "start", "state")),
                // PERFORM 1
                eq(&("ExecutorStart_hook", "start", "state")),
                eq(&("ExecutorStart_hook", "end", "state")),
                eq(&("ExecutorRun_hook", "start", "state")),
                eq(&("ExecutorRun_hook", "end", "state")),
                eq(&("ExecutorFinish_hook", "start", "state")),
                eq(&("ExecutorFinish_hook", "end", "state")),
                eq(&("ExecutorEnd_hook", "start", "state")),
                eq(&("ExecutorEnd_hook", "end", "state")),
                // COMMIT
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
                // PERFORM 2
                eq(&("ExecutorStart_hook", "start", "state")),
                eq(&("ExecutorStart_hook", "end", "state")),
                eq(&("ExecutorRun_hook", "start", "state")),
                eq(&("ExecutorRun_hook", "end", "state")),
                eq(&("ExecutorFinish_hook", "start", "state")),
                eq(&("ExecutorFinish_hook", "end", "state")),
                eq(&("ExecutorEnd_hook", "start", "state")),
                eq(&("ExecutorEnd_hook", "end", "state")),
                // ROLLBACK
                eq(&("xact_callback", "ABORT", "")),
                // PERFORM 3
                eq(&("ExecutorStart_hook", "start", "state")),
                eq(&("ExecutorStart_hook", "end", "state")),
                eq(&("ExecutorRun_hook", "start", "state")),
                eq(&("ExecutorRun_hook", "end", "state")),
                eq(&("ExecutorFinish_hook", "start", "state")),
                eq(&("ExecutorFinish_hook", "end", "state")),
                eq(&("ExecutorEnd_hook", "start", "state")),
                eq(&("ExecutorEnd_hook", "end", "state")),
                // COMMIT AND CHAIN
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
                // PERFORM 4
                eq(&("ExecutorStart_hook", "start", "state")),
                eq(&("ExecutorStart_hook", "end", "state")),
                eq(&("ExecutorRun_hook", "start", "state")),
                eq(&("ExecutorRun_hook", "end", "state")),
                eq(&("ExecutorFinish_hook", "start", "state")),
                eq(&("ExecutorFinish_hook", "end", "state")),
                eq(&("ExecutorEnd_hook", "start", "state")),
                eq(&("ExecutorEnd_hook", "end", "state")),
                // ROLLBACK AND CHAIN
                eq(&("xact_callback", "ABORT", "")),
                // PERFORM 5
                eq(&("ExecutorStart_hook", "start", "state")),
                eq(&("ExecutorStart_hook", "end", "state")),
                eq(&("ExecutorRun_hook", "start", "state")),
                eq(&("ExecutorRun_hook", "end", "state")),
                eq(&("ExecutorFinish_hook", "start", "state")),
                eq(&("ExecutorFinish_hook", "end", "state")),
                eq(&("ExecutorEnd_hook", "start", "state")),
                eq(&("ExecutorEnd_hook", "end", "state")),
                // Outer CALL completes and commits
                eq(&("ProcessUtility_hook", "end", "state")),
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
            ]
        )?;

        // Subcase B: DO block in autocommit follows the same pattern.
        super::clear_trace(filename);
        client.simple_query(
            "DO $$
             BEGIN
                 PERFORM 1;
                 COMMIT;
                 PERFORM 2;
                 ROLLBACK;
                 PERFORM 3;
             END;
             $$",
        )?;
        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ProcessUtility_hook", "start", "state")),
                // PERFORM 1
                eq(&("ExecutorStart_hook", "start", "state")),
                eq(&("ExecutorStart_hook", "end", "state")),
                eq(&("ExecutorRun_hook", "start", "state")),
                eq(&("ExecutorRun_hook", "end", "state")),
                eq(&("ExecutorFinish_hook", "start", "state")),
                eq(&("ExecutorFinish_hook", "end", "state")),
                eq(&("ExecutorEnd_hook", "start", "state")),
                eq(&("ExecutorEnd_hook", "end", "state")),
                // COMMIT
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
                // PERFORM 2
                eq(&("ExecutorStart_hook", "start", "state")),
                eq(&("ExecutorStart_hook", "end", "state")),
                eq(&("ExecutorRun_hook", "start", "state")),
                eq(&("ExecutorRun_hook", "end", "state")),
                eq(&("ExecutorFinish_hook", "start", "state")),
                eq(&("ExecutorFinish_hook", "end", "state")),
                eq(&("ExecutorEnd_hook", "start", "state")),
                eq(&("ExecutorEnd_hook", "end", "state")),
                // ROLLBACK
                eq(&("xact_callback", "ABORT", "")),
                // PERFORM 3
                eq(&("ExecutorStart_hook", "start", "state")),
                eq(&("ExecutorStart_hook", "end", "state")),
                eq(&("ExecutorRun_hook", "start", "state")),
                eq(&("ExecutorRun_hook", "end", "state")),
                eq(&("ExecutorFinish_hook", "start", "state")),
                eq(&("ExecutorFinish_hook", "end", "state")),
                eq(&("ExecutorEnd_hook", "start", "state")),
                eq(&("ExecutorEnd_hook", "end", "state")),
                // Outer DO completes and commits
                eq(&("ProcessUtility_hook", "end", "state")),
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
            ]
        )?;

        // Subcase C: CALL inside an explicit BEGIN block fails with 2D000 (invalid transaction termination).
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        assert_that!(
            client.simple_query("CALL behavior_tx_ctrl_proc()"),
            err(anything())
        );
        client.check_connection()?;
        client.simple_query("ROLLBACK")?;
        verify_that!(
            emit_log_events(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "state", false, "00000")),
                eq(&("emit_log_hook", "entry", "state block", false, "00000")),
                eq(&("emit_log_hook", "entry", "state block", true, "2D000")),
                eq(&("xact_callback", "ABORT", "block", false, "")),
                eq(&("emit_log_hook", "entry", "block aborted", false, "00000")),
            ]
        )?;

        client.simple_query("DROP PROCEDURE IF EXISTS behavior_tx_ctrl_proc()")?;
        Ok(())
    }

    #[pgrx::pg_test]
    fn commit_and_rollback_and_chain() -> Result<()> {
        let filename = "tx_state_commit_and_rollback_and_chain";
        let mut client = super::setup_test(filename);

        // Subcase A: Active block chaining via COMMIT AND CHAIN and ROLLBACK AND CHAIN.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query("SELECT 1")?;
        client.simple_query("COMMIT AND CHAIN")?;
        client.simple_query("SELECT 2")?;
        client.simple_query("ROLLBACK AND CHAIN")?;
        client.simple_query("SELECT 3")?;
        client.simple_query("COMMIT")?;
        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                // BEGIN
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ProcessUtility_hook", "start", "state")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                // SELECT 1
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ExecutorStart_hook", "start", "state block")),
                eq(&("ExecutorStart_hook", "end", "state block")),
                eq(&("ExecutorRun_hook", "start", "state block")),
                eq(&("ExecutorRun_hook", "end", "state block")),
                eq(&("ExecutorFinish_hook", "start", "state block")),
                eq(&("ExecutorFinish_hook", "end", "state block")),
                eq(&("ExecutorEnd_hook", "start", "state block")),
                eq(&("ExecutorEnd_hook", "end", "state block")),
                // COMMIT AND CHAIN
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                eq(&("xact_callback", "PRE_COMMIT", "state block")),
                eq(&("xact_callback", "COMMIT", "block")),
                // SELECT 2 immediately runs inside explicit transaction block without BEGIN
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ExecutorStart_hook", "start", "state block")),
                eq(&("ExecutorStart_hook", "end", "state block")),
                eq(&("ExecutorRun_hook", "start", "state block")),
                eq(&("ExecutorRun_hook", "end", "state block")),
                eq(&("ExecutorFinish_hook", "start", "state block")),
                eq(&("ExecutorFinish_hook", "end", "state block")),
                eq(&("ExecutorEnd_hook", "start", "state block")),
                eq(&("ExecutorEnd_hook", "end", "state block")),
                // ROLLBACK AND CHAIN
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                eq(&("xact_callback", "ABORT", "block")),
                // SELECT 3 immediately runs inside explicit transaction block without BEGIN
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ExecutorStart_hook", "start", "state block")),
                eq(&("ExecutorStart_hook", "end", "state block")),
                eq(&("ExecutorRun_hook", "start", "state block")),
                eq(&("ExecutorRun_hook", "end", "state block")),
                eq(&("ExecutorFinish_hook", "start", "state block")),
                eq(&("ExecutorFinish_hook", "end", "state block")),
                eq(&("ExecutorEnd_hook", "start", "state block")),
                eq(&("ExecutorEnd_hook", "end", "state block")),
                // COMMIT
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                eq(&("xact_callback", "PRE_COMMIT", "state block")),
                eq(&("xact_callback", "COMMIT", "block")),
            ]
        )?;

        // Subcase B: Aborted block chaining via ROLLBACK AND CHAIN and COMMIT AND CHAIN from TBLOCK_ABORT.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
        client.check_connection()?;
        client.simple_query("ROLLBACK AND CHAIN")?;
        client.simple_query("SELECT 1")?;
        assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
        client.check_connection()?;
        client.simple_query("COMMIT AND CHAIN")?;
        client.simple_query("SELECT 2")?;
        client.simple_query("COMMIT")?;
        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                // BEGIN
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ProcessUtility_hook", "start", "state")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                // First SELECT 1 / 0 (constant-folded in planner before ExecutorStart)
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("xact_callback", "ABORT", "block")),
                // ROLLBACK AND CHAIN cleans up TBLOCK_ABORT_END without xact_callback and starts TBLOCK_INPROGRESS
                eq(&("emit_log_hook", "entry", "block aborted")),
                eq(&("ProcessUtility_hook", "start", "block aborted")),
                eq(&("ProcessUtility_hook", "end", "block")),
                // SELECT 1
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ExecutorStart_hook", "start", "state block")),
                eq(&("ExecutorStart_hook", "end", "state block")),
                eq(&("ExecutorRun_hook", "start", "state block")),
                eq(&("ExecutorRun_hook", "end", "state block")),
                eq(&("ExecutorFinish_hook", "start", "state block")),
                eq(&("ExecutorFinish_hook", "end", "state block")),
                eq(&("ExecutorEnd_hook", "start", "state block")),
                eq(&("ExecutorEnd_hook", "end", "state block")),
                // Second SELECT 1 / 0 (constant-folded in planner before ExecutorStart)
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("xact_callback", "ABORT", "block")),
                // COMMIT AND CHAIN cleans up TBLOCK_ABORT_END without xact_callback and starts TBLOCK_INPROGRESS
                eq(&("emit_log_hook", "entry", "block aborted")),
                eq(&("ProcessUtility_hook", "start", "block aborted")),
                eq(&("ProcessUtility_hook", "end", "block")),
                // SELECT 2
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ExecutorStart_hook", "start", "state block")),
                eq(&("ExecutorStart_hook", "end", "state block")),
                eq(&("ExecutorRun_hook", "start", "state block")),
                eq(&("ExecutorRun_hook", "end", "state block")),
                eq(&("ExecutorFinish_hook", "start", "state block")),
                eq(&("ExecutorFinish_hook", "end", "state block")),
                eq(&("ExecutorEnd_hook", "start", "state block")),
                eq(&("ExecutorEnd_hook", "end", "state block")),
                // Final COMMIT
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                eq(&("xact_callback", "PRE_COMMIT", "state block")),
                eq(&("xact_callback", "COMMIT", "block")),
            ]
        )?;

        // Subcase C: COMMIT AND CHAIN / ROLLBACK AND CHAIN outside a transaction block error with 25P01.
        super::clear_trace(filename);
        assert_that!(client.simple_query("COMMIT AND CHAIN"), err(anything()));
        client.check_connection()?;
        assert_that!(client.simple_query("ROLLBACK AND CHAIN"), err(anything()));
        client.check_connection()?;
        verify_that!(
            emit_log_events(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "state", false, "00000")),
                eq(&("emit_log_hook", "entry", "state", true, "25P01")),
                eq(&("xact_callback", "ABORT", "", false, "")),
                eq(&("emit_log_hook", "entry", "state", false, "00000")),
                eq(&("emit_log_hook", "entry", "state", true, "25P01")),
                eq(&("xact_callback", "ABORT", "", false, "")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn two_phase_commit_prepare_commit_and_rollback_prepared() -> Result<()> {
        let filename = "tx_state_two_phase_commit_prepare_commit_and_rollback_prepared";
        let mut client = super::setup_test(filename);

        // Subcase A: PREPARE TRANSACTION + COMMIT PREPARED.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query("SELECT 1")?;
        client.simple_query("PREPARE TRANSACTION 'behavior_2pc_commit'")?;
        client.simple_query("SELECT 2")?;
        client.simple_query("COMMIT PREPARED 'behavior_2pc_commit'")?;
        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                // BEGIN
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ProcessUtility_hook", "start", "state")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                // SELECT 1
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ExecutorStart_hook", "start", "state block")),
                eq(&("ExecutorStart_hook", "end", "state block")),
                eq(&("ExecutorRun_hook", "start", "state block")),
                eq(&("ExecutorRun_hook", "end", "state block")),
                eq(&("ExecutorFinish_hook", "start", "state block")),
                eq(&("ExecutorFinish_hook", "end", "state block")),
                eq(&("ExecutorEnd_hook", "start", "state block")),
                eq(&("ExecutorEnd_hook", "end", "state block")),
                // PREPARE TRANSACTION
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                eq(&("xact_callback", "PRE_PREPARE", "state block")),
                eq(&("xact_callback", "PREPARE", "block")),
                // SELECT 2 runs at autocommit (not state block)
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ExecutorStart_hook", "start", "state")),
                eq(&("ExecutorStart_hook", "end", "state")),
                eq(&("ExecutorRun_hook", "start", "state")),
                eq(&("ExecutorRun_hook", "end", "state")),
                eq(&("ExecutorFinish_hook", "start", "state")),
                eq(&("ExecutorFinish_hook", "end", "state")),
                eq(&("ExecutorEnd_hook", "start", "state")),
                eq(&("ExecutorEnd_hook", "end", "state")),
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
                // COMMIT PREPARED
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ProcessUtility_hook", "start", "state")),
                eq(&("ProcessUtility_hook", "end", "state")),
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
            ]
        )?;

        // Subcase B: PREPARE TRANSACTION + ROLLBACK PREPARED.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query("SELECT 1")?;
        client.simple_query("PREPARE TRANSACTION 'behavior_2pc_rollback'")?;
        client.simple_query("ROLLBACK PREPARED 'behavior_2pc_rollback'")?;
        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                // BEGIN
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ProcessUtility_hook", "start", "state")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                // SELECT 1
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ExecutorStart_hook", "start", "state block")),
                eq(&("ExecutorStart_hook", "end", "state block")),
                eq(&("ExecutorRun_hook", "start", "state block")),
                eq(&("ExecutorRun_hook", "end", "state block")),
                eq(&("ExecutorFinish_hook", "start", "state block")),
                eq(&("ExecutorFinish_hook", "end", "state block")),
                eq(&("ExecutorEnd_hook", "start", "state block")),
                eq(&("ExecutorEnd_hook", "end", "state block")),
                // PREPARE TRANSACTION
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                eq(&("xact_callback", "PRE_PREPARE", "state block")),
                eq(&("xact_callback", "PREPARE", "block")),
                // ROLLBACK PREPARED
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ProcessUtility_hook", "start", "state")),
                eq(&("ProcessUtility_hook", "end", "state")),
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
            ]
        )?;

        // Subcase C: PREPARE TRANSACTION in an aborted transaction block (TBLOCK_ABORT).
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
        client.check_connection()?;
        client.simple_query("PREPARE TRANSACTION 'behavior_2pc_aborted'")?;
        client.simple_query("SELECT 1")?;
        let aborted_events = tx_lifecycle(filename);
        let aborted_prepared_count: i64 = client
            .query_one(
                "SELECT count(*)::bigint FROM pg_prepared_xacts WHERE gid = 'behavior_2pc_aborted'",
                &[],
            )?
            .get(0);
        verify_that!(aborted_prepared_count, eq(0))?;
        verify_that!(
            aborted_events,
            elements_are![
                // BEGIN
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ProcessUtility_hook", "start", "state")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                // SELECT 1 / 0 (constant-folded in planner before ExecutorStart)
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("xact_callback", "ABORT", "block")),
                // PREPARE TRANSACTION ends aborted block cleanly (TBLOCK_ABORT_END) without PREPARE callbacks
                eq(&("emit_log_hook", "entry", "block aborted")),
                eq(&("ProcessUtility_hook", "start", "block aborted")),
                eq(&("ProcessUtility_hook", "end", "block")),
                // SELECT 1 runs at autocommit
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ExecutorStart_hook", "start", "state")),
                eq(&("ExecutorStart_hook", "end", "state")),
                eq(&("ExecutorRun_hook", "start", "state")),
                eq(&("ExecutorRun_hook", "end", "state")),
                eq(&("ExecutorFinish_hook", "start", "state")),
                eq(&("ExecutorFinish_hook", "end", "state")),
                eq(&("ExecutorEnd_hook", "start", "state")),
                eq(&("ExecutorEnd_hook", "end", "state")),
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
            ]
        )?;

        // Subcase D: PREPARE TRANSACTION outside a transaction block (TBLOCK_STARTED).
        super::clear_trace(filename);
        client.simple_query("PREPARE TRANSACTION 'behavior_2pc_no_tx'")?;
        let no_tx_events = emit_log_events(filename);
        let no_tx_prepared_count: i64 = client
            .query_one(
                "SELECT count(*)::bigint FROM pg_prepared_xacts WHERE gid = 'behavior_2pc_no_tx'",
                &[],
            )?
            .get(0);
        verify_that!(no_tx_prepared_count, eq(0))?;
        verify_that!(
            no_tx_events,
            elements_are![
                eq(&("emit_log_hook", "entry", "state", false, "00000")),
                eq(&("emit_log_hook", "entry", "state", false, "25P01")),
                eq(&("xact_callback", "PRE_COMMIT", "state", false, "")),
                eq(&("xact_callback", "COMMIT", "", false, "")),
            ]
        )?;

        // Subcase E: PREPARE TRANSACTION in a subtransaction-aborted block (TBLOCK_SUBABORT).
        // Unlike TBLOCK_ABORT (TBLOCK_ABORT_END), TBLOCK_SUBABORT_END exits ProcessUtility with
        // `!IsTransactionState() && IsSubTransaction()` and still fires `xact_callback(ABORT)`.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query("SAVEPOINT s1")?;
        assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
        client.check_connection()?;
        client.simple_query("PREPARE TRANSACTION 'behavior_2pc_subaborted'")?;
        client.simple_query("SELECT 1")?;
        let subaborted_events = tx_lifecycle(filename);
        let subaborted_prepared_count: i64 = client
            .query_one(
                "SELECT count(*)::bigint FROM pg_prepared_xacts WHERE gid = 'behavior_2pc_subaborted'",
                &[],
            )?
            .get(0);
        verify_that!(subaborted_prepared_count, eq(0))?;
        verify_that!(
            subaborted_events,
            elements_are![
                // BEGIN
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ProcessUtility_hook", "start", "state")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                // SAVEPOINT s1
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("ProcessUtility_hook", "end", "block sub")),
                eq(&("subxact_callback", "START_SUB", "state block sub")),
                // SELECT 1 / 0 -> subxact abort (TBLOCK_SUBINPROGRESS -> TBLOCK_SUBABORT)
                eq(&("emit_log_hook", "entry", "state block sub")),
                eq(&("emit_log_hook", "entry", "state block sub")),
                eq(&("subxact_callback", "ABORT_SUB", "block sub")),
                // PREPARE TRANSACTION in TBLOCK_SUBABORT -> TBLOCK_SUBABORT_END -> xact_callback(ABORT)
                eq(&("emit_log_hook", "entry", "block aborted sub")),
                eq(&("ProcessUtility_hook", "start", "block aborted sub")),
                eq(&("ProcessUtility_hook", "end", "block sub")),
                eq(&("xact_callback", "ABORT", "block")),
                // SELECT 1 runs at autocommit
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ExecutorStart_hook", "start", "state")),
                eq(&("ExecutorStart_hook", "end", "state")),
                eq(&("ExecutorRun_hook", "start", "state")),
                eq(&("ExecutorRun_hook", "end", "state")),
                eq(&("ExecutorFinish_hook", "start", "state")),
                eq(&("ExecutorFinish_hook", "end", "state")),
                eq(&("ExecutorEnd_hook", "start", "state")),
                eq(&("ExecutorEnd_hook", "end", "state")),
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn redundant_begin_in_active_transaction_warns_and_stays_in_block() -> Result<()> {
        let filename = "tx_state_redundant_begin_in_active_transaction_warns_and_stays_in_block";
        let mut client = super::setup_test(filename);

        // Subcase A: BEGIN; BEGIN; SELECT 1; COMMIT; warns (25001) and preserves state block.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query("BEGIN")?;
        client.simple_query("SELECT 1")?;
        client.simple_query("COMMIT")?;
        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                // First BEGIN
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ProcessUtility_hook", "start", "state")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                // Second BEGIN emits warning while keeping state block
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                // SELECT 1
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ExecutorStart_hook", "start", "state block")),
                eq(&("ExecutorStart_hook", "end", "state block")),
                eq(&("ExecutorRun_hook", "start", "state block")),
                eq(&("ExecutorRun_hook", "end", "state block")),
                eq(&("ExecutorFinish_hook", "start", "state block")),
                eq(&("ExecutorFinish_hook", "end", "state block")),
                eq(&("ExecutorEnd_hook", "start", "state block")),
                eq(&("ExecutorEnd_hook", "end", "state block")),
                // COMMIT
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                eq(&("xact_callback", "PRE_COMMIT", "state block")),
                eq(&("xact_callback", "COMMIT", "block")),
            ]
        )?;
        verify_that!(
            emit_log_events(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "state", false, "00000")),
                eq(&("emit_log_hook", "entry", "state block", false, "00000")),
                eq(&("emit_log_hook", "entry", "state block", false, "25001")),
                eq(&("emit_log_hook", "entry", "state block", false, "00000")),
                eq(&("emit_log_hook", "entry", "state block", false, "00000")),
                eq(&("xact_callback", "PRE_COMMIT", "state block", false, "")),
                eq(&("xact_callback", "COMMIT", "block", false, "")),
            ]
        )?;

        // Subcase B: Aborted block BEGIN; SELECT 1 / 0; BEGIN; ROLLBACK; rejects BEGIN with 25P02 without ProcessUtility_hook.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
        client.check_connection()?;
        assert_that!(client.simple_query("BEGIN"), err(anything()));
        client.check_connection()?;
        client.simple_query("ROLLBACK")?;
        verify_that!(
            emit_log_events(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", "state", false, "00000")),
                eq(&("emit_log_hook", "entry", "state block", false, "00000")),
                eq(&("emit_log_hook", "entry", "state block", true, "22012")),
                eq(&("xact_callback", "ABORT", "block", false, "")),
                eq(&("emit_log_hook", "entry", "block aborted", false, "00000")),
                eq(&("emit_log_hook", "entry", "block aborted", true, "25P02")),
                eq(&("emit_log_hook", "entry", "block aborted", false, "00000")),
            ]
        )?;
        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                // BEGIN
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ProcessUtility_hook", "start", "state")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                // SELECT 1 / 0 (constant-folded in planner before ExecutorStart)
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("xact_callback", "ABORT", "block")),
                // Rejected BEGIN never enters ProcessUtility_hook
                eq(&("emit_log_hook", "entry", "block aborted")),
                eq(&("emit_log_hook", "entry", "block aborted")),
                // ROLLBACK transitions TBLOCK_ABORT -> TBLOCK_ABORT_END
                eq(&("emit_log_hook", "entry", "block aborted")),
                eq(&("ProcessUtility_hook", "start", "block aborted")),
                eq(&("ProcessUtility_hook", "end", "block")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn failed_begin_aborts_with_block_true_then_returns_to_default() -> Result<()> {
        let filename = "tx_state_failed_begin_aborts_with_block_true_then_returns_to_default";
        let mut client = super::setup_test(filename);
        super::clear_trace(filename);

        // `SELECT 1` starts TBLOCK_IMPLICIT_INPROGRESS; then `BEGIN ISOLATION LEVEL SERIALIZABLE`
        // calls `BeginTransactionBlock()` (moving to TBLOCK_BEGIN, IsTransactionBlock() == true)
        // before throwing 25001 (ACTIVE_SQL_TRANSACTION). `AbortCurrentTransactionInternal()` fires
        // `xact_callback(ABORT)` while `IsTransactionBlock()` is still true, then resets to
        // `TBLOCK_DEFAULT` rather than `TBLOCK_ABORT`.
        assert_that!(
            client.simple_query("SELECT 1; BEGIN ISOLATION LEVEL SERIALIZABLE;"),
            err(predicate(|e: &postgres::Error| {
                e.code() == Some(&postgres::error::SqlState::ACTIVE_SQL_TRANSACTION)
            }))
        );
        client.check_connection()?;
        client.simple_query("SELECT 42")?;

        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                // Batch entry + SELECT 1 (TBLOCK_IMPLICIT_INPROGRESS makes IsTransactionBlock() == true)
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ExecutorStart_hook", "start", "state block")),
                eq(&("ExecutorStart_hook", "end", "state block")),
                eq(&("ExecutorRun_hook", "start", "state block")),
                eq(&("ExecutorRun_hook", "end", "state block")),
                eq(&("ExecutorFinish_hook", "start", "state block")),
                eq(&("ExecutorFinish_hook", "end", "state block")),
                eq(&("ExecutorEnd_hook", "start", "state block")),
                eq(&("ExecutorEnd_hook", "end", "state block")),
                // BEGIN enters ProcessUtility_hook in implicit block, calls BeginTransactionBlock(),
                // and throws 25001 while TBLOCK_BEGIN keeps IsTransactionBlock() == true.
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("xact_callback", "ABORT", "block")),
                // Next query runs in TBLOCK_DEFAULT (not TBLOCK_ABORT, not explicit block).
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ExecutorStart_hook", "start", "state")),
                eq(&("ExecutorStart_hook", "end", "state")),
                eq(&("ExecutorRun_hook", "start", "state")),
                eq(&("ExecutorRun_hook", "end", "state")),
                eq(&("ExecutorFinish_hook", "start", "state")),
                eq(&("ExecutorFinish_hook", "end", "state")),
                eq(&("ExecutorEnd_hook", "start", "state")),
                eq(&("ExecutorEnd_hook", "end", "state")),
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn commit_and_chain_deferred_constraint_failure_does_not_chain() -> Result<()> {
        let filename = "tx_state_commit_and_chain_deferred_constraint_failure_does_not_chain";
        let mut client = super::setup_test(filename);
        client.simple_query(
            "CREATE TEMP TABLE t_chain_def (id int PRIMARY KEY DEFERRABLE INITIALLY DEFERRED)",
        )?;
        client.simple_query("BEGIN; INSERT INTO t_chain_def VALUES (1), (1);")?;
        super::clear_trace(filename);

        assert_that!(client.simple_query("COMMIT AND CHAIN"), err(anything()));
        client.check_connection()?;
        client.simple_query("SELECT 1")?;

        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                // COMMIT AND CHAIN sets TBLOCK_END and s->chain = true inside ProcessUtility.
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                // Deferred constraint check fails inside CommitTransaction() before PRE_COMMIT.
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("xact_callback", "ABORT", "block")),
                // AbortCurrentTransactionInternal(TBLOCK_END) returns to TBLOCK_DEFAULT without chaining.
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ExecutorStart_hook", "start", "state")),
                eq(&("ExecutorStart_hook", "end", "state")),
                eq(&("ExecutorRun_hook", "start", "state")),
                eq(&("ExecutorRun_hook", "end", "state")),
                eq(&("ExecutorFinish_hook", "start", "state")),
                eq(&("ExecutorFinish_hook", "end", "state")),
                eq(&("ExecutorEnd_hook", "start", "state")),
                eq(&("ExecutorEnd_hook", "end", "state")),
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn internal_transaction_utility_commands_commit_inside_process_utility() -> Result<()> {
        let filename = "tx_state_internal_transaction_utility_commands";
        let mut client = super::setup_test(filename);
        client.simple_query("CREATE TABLE t_internal_tx (id int)")?;

        let utility_and_xact = |file: &str| -> Vec<(&'static str, &'static str, &'static str)> {
            tx_lifecycle(file)
                .into_iter()
                .filter(|(hook, _, _)| matches!(*hook, "ProcessUtility_hook" | "xact_callback"))
                .collect()
        };

        // 1. VACUUM commits internal transactions before ProcessUtility_hook("end") returns.
        super::clear_trace(filename);
        client.simple_query("VACUUM t_internal_tx")?;
        let vacuum_events = utility_and_xact(filename);

        // 2. VACUUM ANALYZE commits an additional internal transaction for analyze_rel.
        super::clear_trace(filename);
        client.simple_query("VACUUM ANALYZE t_internal_tx")?;
        let vac_analyze_events = utility_and_xact(filename);

        client.simple_query("DROP TABLE t_internal_tx")?;

        verify_that!(
            vacuum_events,
            elements_are![
                eq(&("ProcessUtility_hook", "start", "state")),
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
                eq(&("ProcessUtility_hook", "end", "state")),
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
            ]
        )?;
        verify_that!(
            vac_analyze_events,
            elements_are![
                eq(&("ProcessUtility_hook", "start", "state")),
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
                eq(&("ProcessUtility_hook", "end", "state")),
                eq(&("xact_callback", "PRE_COMMIT", "state")),
                eq(&("xact_callback", "COMMIT", "")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn rollback_to_missing_savepoint_in_aborted_block_skips_utility_end_and_callbacks() -> Result<()>
    {
        let filename = "tx_state_rollback_to_missing_savepoint_in_aborted_block_skips_utility_end_and_callbacks";
        let mut client = super::setup_test(filename);

        // Subcase A: `ROLLBACK TO missing` (3B001) inside TBLOCK_ABORT enters ProcessUtility_hook,
        // longjmps out before ProcessUtility_hook(end), emits ERROR 3B001 while aborted=true, and
        // fires neither xact_callback nor subxact_callback before the subsequent ROLLBACK.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
        client.check_connection()?;
        assert_that!(
            client.simple_query("ROLLBACK TO missing"),
            err(predicate(|e: &postgres::Error| {
                e.code().is_some_and(|c| c.code() == "3B001")
            }))
        );
        client.check_connection()?;
        client.simple_query("ROLLBACK")?;

        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                // BEGIN
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ProcessUtility_hook", "start", "state")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                // SELECT 1 / 0
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("xact_callback", "ABORT", "block")),
                // ROLLBACK TO missing -> ProcessUtility_hook(start), then ERROR 3B001 without end/callbacks
                eq(&("emit_log_hook", "entry", "block aborted")),
                eq(&("ProcessUtility_hook", "start", "block aborted")),
                eq(&("emit_log_hook", "entry", "block aborted")),
                // ROLLBACK ends TBLOCK_ABORT_END
                eq(&("emit_log_hook", "entry", "block aborted")),
                eq(&("ProcessUtility_hook", "start", "block aborted")),
                eq(&("ProcessUtility_hook", "end", "block")),
            ]
        )?;
        verify_that!(
            emit_log_events(filename),
            contains(eq(&(
                "emit_log_hook",
                "entry",
                "block aborted",
                true,
                "3B001"
            )))
        )?;

        // Subcase B: `ROLLBACK TO missing` (3B001) inside TBLOCK_SUBABORT likewise skips
        // ProcessUtility_hook(end) and abort callbacks, leaving the block in TBLOCK_SUBABORT
        // until `ROLLBACK TO s1` recovers it.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query("SAVEPOINT s1")?;
        assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
        client.check_connection()?;
        assert_that!(
            client.simple_query("ROLLBACK TO missing"),
            err(predicate(|e: &postgres::Error| {
                e.code().is_some_and(|c| c.code() == "3B001")
            }))
        );
        client.check_connection()?;
        client.simple_query("ROLLBACK TO s1")?;
        client.simple_query("COMMIT")?;

        verify_that!(
            tx_lifecycle(filename),
            elements_are![
                // BEGIN
                eq(&("emit_log_hook", "entry", "state")),
                eq(&("ProcessUtility_hook", "start", "state")),
                eq(&("ProcessUtility_hook", "end", "state block")),
                // SAVEPOINT s1
                eq(&("emit_log_hook", "entry", "state block")),
                eq(&("ProcessUtility_hook", "start", "state block")),
                eq(&("ProcessUtility_hook", "end", "block sub")),
                eq(&("subxact_callback", "START_SUB", "state block sub")),
                // SELECT 1 / 0 -> TBLOCK_SUBABORT
                eq(&("emit_log_hook", "entry", "state block sub")),
                eq(&("emit_log_hook", "entry", "state block sub")),
                eq(&("subxact_callback", "ABORT_SUB", "block sub")),
                // ROLLBACK TO missing -> ProcessUtility_hook(start), then ERROR 3B001 without end/callbacks
                eq(&("emit_log_hook", "entry", "block aborted sub")),
                eq(&("ProcessUtility_hook", "start", "block aborted sub")),
                eq(&("emit_log_hook", "entry", "block aborted sub")),
                // ROLLBACK TO s1 recovers TBLOCK_SUBABORT -> TBLOCK_SUBINPROGRESS
                eq(&("emit_log_hook", "entry", "block aborted sub")),
                eq(&("ProcessUtility_hook", "start", "block aborted sub")),
                eq(&("ProcessUtility_hook", "end", "block sub")),
                eq(&("subxact_callback", "START_SUB", "state block sub")),
                // COMMIT
                eq(&("emit_log_hook", "entry", "state block sub")),
                eq(&("ProcessUtility_hook", "start", "state block sub")),
                eq(&("ProcessUtility_hook", "end", "state block sub")),
                eq(&("subxact_callback", "OTHER_SUB", "state block sub")),
                eq(&("subxact_callback", "COMMIT_SUB", "block sub")),
                eq(&("xact_callback", "PRE_COMMIT", "state block")),
                eq(&("xact_callback", "COMMIT", "block")),
            ]
        )?;
        verify_that!(
            emit_log_events(filename),
            contains(eq(&(
                "emit_log_hook",
                "entry",
                "block aborted sub",
                true,
                "3B001"
            )))
        )
    }
}
