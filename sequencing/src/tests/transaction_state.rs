// SPDX-License-Identifier: MIT

use super::*;

#[pgrx::pg_schema]
mod tests {
    use googletest::prelude::*;

    /// Formats `(IsTransactionState, IsTransactionBlock, IsAbortedTransactionBlockState)`
    /// trace columns into a space-separated label.
    #[rustfmt::skip]
    fn tx_flags(state: &str, block: &str, aborted: &str) -> &'static str {
        match (state, block, aborted) {
            ("false", "false", "false") => "",
            ("true",  "true",  "true" ) => "state block aborted",

            ("true",  "false", "false") => "state",
            ("false", "true",  "false") => "block",
            ("false", "false", "true" ) => "aborted",

            ("true",  "true",  "false") => "state block",
            ("true",  "false", "true" ) => "state aborted",
            ("false", "true",  "true" ) => "block aborted",

            _ => unreachable!("unexpected boolean columns: {state}/{block}/{aborted}"),
        }
    }

    /// Filters trace lines to hooks relevant to `pg_otel` and projects
    /// `(hook, phase, tx_flags)` from `IsTransactionState()`, `IsTransactionBlock()`,
    /// and `IsAbortedTransactionBlockState()`.
    fn tx_lifecycle(filename: &str) -> Vec<(&'static str, &'static str, &'static str)> {
        super::read_trace_rows(filename)
            .into_iter()
            .filter_map(|row| {
                matches!(
                    row.hook,
                    "emit_log_hook"
                        | "ExecutorStart_hook"
                        | "ExecutorEnd_hook"
                        | "ProcessUtility_hook"
                        | "subxact_callback"
                        | "xact_callback"
                )
                .then(|| {
                    (
                        row.hook,
                        row.phase,
                        tx_flags(row.tx_state, row.tx_block, row.tx_aborted),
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
                eq(&("ExecutorEnd_hook", "start", "state block")),
                eq(&("ExecutorEnd_hook", "end", "state block")),
                eq(&("ExecutorStart_hook", "start", "state block")),
                eq(&("ExecutorStart_hook", "end", "state block")),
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

        verify_that!(tx_lifecycle(filename), container_eq(expected))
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
                    ("subxact_callback", "OTHER_SUB", "state block"),
                    ("subxact_callback", "COMMIT_SUB", "block"),
                    ("xact_callback", "PRE_COMMIT", "state block"),
                    ("xact_callback", "COMMIT", "block"),
                ][..],
            ),
            (
                "ROLLBACK",
                &[
                    ("subxact_callback", "ABORT_SUB", "block"),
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
                // StartSubTransaction() runs, so ProcessUtility(end) sees state=false, block=true.
                ("emit_log_hook", "entry", "state block"),
                ("ProcessUtility_hook", "start", "state block"),
                ("ProcessUtility_hook", "end", "block"),
                ("subxact_callback", "START_SUB", "state block"),
                // SELECT 1 / 0 -> subxact abort (TBLOCK_SUBINPROGRESS -> TBLOCK_SUBABORT)
                ("emit_log_hook", "entry", "state block"),
                ("emit_log_hook", "entry", "state block"), // ERROR: division by zero
                ("subxact_callback", "ABORT_SUB", "block"),
                // Rejected command in TBLOCK_SUBABORT
                ("emit_log_hook", "entry", "block aborted"),
                ("emit_log_hook", "entry", "block aborted"), // ERROR: 25P02
                // ROLLBACK TO s1 flips aborted true -> false across ProcessUtility, then restarts subxact.
                ("emit_log_hook", "entry", "block aborted"),
                ("ProcessUtility_hook", "start", "block aborted"),
                ("ProcessUtility_hook", "end", "block"),
                ("subxact_callback", "START_SUB", "state block"),
                // COMMIT / ROLLBACK from TBLOCK_SUBINPROGRESS exits ProcessUtility with state=true, block=true.
                ("emit_log_hook", "entry", "state block"),
                ("ProcessUtility_hook", "start", "state block"),
                ("ProcessUtility_hook", "end", "state block"),
            ];
            expected.extend_from_slice(end_callbacks);

            verify_that!(tx_lifecycle(filename), container_eq(expected))?;
        }

        // Error after savepoint followed by COMMIT or ROLLBACK of the entire transaction.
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
                    eq(&("ProcessUtility_hook", "end", "block")),
                    eq(&("subxact_callback", "START_SUB", "state block")),
                    // SELECT 1 / 0
                    eq(&("emit_log_hook", "entry", "state block")),
                    eq(&("emit_log_hook", "entry", "state block")), // ERROR: division by zero
                    eq(&("subxact_callback", "ABORT_SUB", "block")),
                    // Outer ROLLBACK / COMMIT
                    eq(&("emit_log_hook", "entry", "block aborted")),
                    eq(&("ProcessUtility_hook", "start", "block aborted")),
                    eq(&("ProcessUtility_hook", "end", "block")),
                    eq(&("xact_callback", "ABORT", "block")),
                ]
            )?;
        }

        Ok(())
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
}
