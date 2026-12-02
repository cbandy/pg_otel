// SPDX-License-Identifier: MIT

use super::*;

#[pgrx::pg_schema]
mod tests {
    use googletest::prelude::*;

    /// Filters trace log lines to events related to `debug_query_string`.
    fn dqs_lifecycle(filename: &str) -> Vec<(&'static str, &'static str, Option<&'static str>)> {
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
                .then_some((
                    row.hook,
                    row.phase,
                    (!row.dqs.is_empty()).then_some(row.dqs),
                ))
            })
            .collect()
    }

    #[pgrx::pg_test]
    fn omnipresent_for_autocommit_and_explicit_rollback() -> Result<()> {
        let filename = "dqs_omnipresent_for_autocommit_and_explicit_rollback";
        let mut client = super::setup_test(filename);

        super::clear_trace(filename);
        client.simple_query("SELECT 1")?;
        verify_that!(
            dqs_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", Some("\"SELECT 1\""))),
                eq(&("ExecutorStart_hook", "start", Some("\"SELECT 1\""))),
                eq(&("ExecutorStart_hook", "end", Some("\"SELECT 1\""))),
                eq(&("ExecutorRun_hook", "start", Some("\"SELECT 1\""))),
                eq(&("ExecutorRun_hook", "end", Some("\"SELECT 1\""))),
                eq(&("ExecutorFinish_hook", "start", Some("\"SELECT 1\""))),
                eq(&("ExecutorFinish_hook", "end", Some("\"SELECT 1\""))),
                eq(&("ExecutorEnd_hook", "start", Some("\"SELECT 1\""))),
                eq(&("ExecutorEnd_hook", "end", Some("\"SELECT 1\""))),
                eq(&("xact_callback", "PRE_COMMIT", Some("\"SELECT 1\""))),
                eq(&("xact_callback", "COMMIT", Some("\"SELECT 1\""))),
            ]
        )?;

        super::clear_trace(filename);
        client.simple_query("BEGIN; SELECT 1; ROLLBACK")?;
        verify_that!(
            dqs_lifecycle(filename),
            elements_are![
                eq(&(
                    "emit_log_hook",
                    "entry",
                    Some("\"BEGIN; SELECT 1; ROLLBACK\"")
                )),
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    Some("\"BEGIN; SELECT 1; ROLLBACK\"")
                )),
                eq(&(
                    "ProcessUtility_hook",
                    "end",
                    Some("\"BEGIN; SELECT 1; ROLLBACK\"")
                )),
                eq(&(
                    "ExecutorStart_hook",
                    "start",
                    Some("\"BEGIN; SELECT 1; ROLLBACK\"")
                )),
                eq(&(
                    "ExecutorStart_hook",
                    "end",
                    Some("\"BEGIN; SELECT 1; ROLLBACK\"")
                )),
                eq(&(
                    "ExecutorRun_hook",
                    "start",
                    Some("\"BEGIN; SELECT 1; ROLLBACK\"")
                )),
                eq(&(
                    "ExecutorRun_hook",
                    "end",
                    Some("\"BEGIN; SELECT 1; ROLLBACK\"")
                )),
                eq(&(
                    "ExecutorFinish_hook",
                    "start",
                    Some("\"BEGIN; SELECT 1; ROLLBACK\"")
                )),
                eq(&(
                    "ExecutorFinish_hook",
                    "end",
                    Some("\"BEGIN; SELECT 1; ROLLBACK\"")
                )),
                eq(&(
                    "ExecutorEnd_hook",
                    "start",
                    Some("\"BEGIN; SELECT 1; ROLLBACK\"")
                )),
                eq(&(
                    "ExecutorEnd_hook",
                    "end",
                    Some("\"BEGIN; SELECT 1; ROLLBACK\"")
                )),
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    Some("\"BEGIN; SELECT 1; ROLLBACK\"")
                )),
                eq(&(
                    "ProcessUtility_hook",
                    "end",
                    Some("\"BEGIN; SELECT 1; ROLLBACK\"")
                )),
                eq(&(
                    "xact_callback",
                    "ABORT",
                    Some("\"BEGIN; SELECT 1; ROLLBACK\"")
                )),
            ]
        )
    }

    #[pgrx::pg_test]
    fn cleared_before_abort_callback() -> Result<()> {
        let filename = "dqs_cleared_before_abort_callback";
        let mut client = super::setup_test(filename);

        client.simple_query("CREATE TEMP TABLE t_dqs_err (value) AS VALUES (0)")?;

        // Syntax error
        super::clear_trace(filename);
        assert_that!(client.simple_query("blah"), err(anything()));
        client.check_connection()?;
        verify_that!(
            dqs_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", Some("\"blah\""))),
                eq(&("xact_callback", "ABORT", None)), // None
            ]
        )?;

        // Parse error
        super::clear_trace(filename);
        assert_that!(
            client.simple_query("SELECT * FROM non_existent_table"),
            err(anything())
        );
        client.check_connection()?;
        verify_that!(
            dqs_lifecycle(filename),
            elements_are![
                eq(&(
                    "emit_log_hook",
                    "entry",
                    Some("\"SELECT * FROM non_existent_table\"")
                )),
                eq(&(
                    "emit_log_hook",
                    "entry",
                    Some("\"SELECT * FROM non_existent_table\"")
                )),
                eq(&("xact_callback", "ABORT", None)), // None
            ]
        )?;

        // Planning error
        super::clear_trace(filename);
        assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
        client.check_connection()?;
        verify_that!(
            dqs_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", Some("\"SELECT 1 / 0\""))),
                eq(&("emit_log_hook", "entry", Some("\"SELECT 1 / 0\""))),
                eq(&("xact_callback", "ABORT", None)), // None
            ]
        )?;

        // Runtime error
        super::clear_trace(filename);
        assert_that!(
            client.simple_query("SELECT 1 / value FROM t_dqs_err"),
            err(anything())
        );
        client.check_connection()?;
        verify_that!(
            dqs_lifecycle(filename),
            elements_are![
                eq(&(
                    "emit_log_hook",
                    "entry",
                    Some("\"SELECT 1 / value FROM t_dqs_err\"")
                )),
                eq(&(
                    "ExecutorStart_hook",
                    "start",
                    Some("\"SELECT 1 / value FROM t_dqs_err\"")
                )),
                eq(&(
                    "ExecutorStart_hook",
                    "end",
                    Some("\"SELECT 1 / value FROM t_dqs_err\"")
                )),
                eq(&(
                    "ExecutorRun_hook",
                    "start",
                    Some("\"SELECT 1 / value FROM t_dqs_err\"")
                )),
                eq(&(
                    "emit_log_hook",
                    "entry",
                    Some("\"SELECT 1 / value FROM t_dqs_err\"")
                )),
                eq(&("xact_callback", "ABORT", None)), // None
            ]
        )?;

        // Multi-statement batch planning error
        super::clear_trace(filename);
        assert_that!(
            client.simple_query("SELECT 1; SELECT 1 / 0; SELECT 2"),
            err(anything())
        );
        client.check_connection()?;
        verify_that!(
            dqs_lifecycle(filename),
            elements_are![
                eq(&(
                    "emit_log_hook",
                    "entry",
                    Some("\"SELECT 1; SELECT 1 / 0; SELECT 2\"")
                )),
                eq(&(
                    "ExecutorStart_hook",
                    "start",
                    Some("\"SELECT 1; SELECT 1 / 0; SELECT 2\"")
                )),
                eq(&(
                    "ExecutorStart_hook",
                    "end",
                    Some("\"SELECT 1; SELECT 1 / 0; SELECT 2\"")
                )),
                eq(&(
                    "ExecutorRun_hook",
                    "start",
                    Some("\"SELECT 1; SELECT 1 / 0; SELECT 2\"")
                )),
                eq(&(
                    "ExecutorRun_hook",
                    "end",
                    Some("\"SELECT 1; SELECT 1 / 0; SELECT 2\"")
                )),
                eq(&(
                    "ExecutorFinish_hook",
                    "start",
                    Some("\"SELECT 1; SELECT 1 / 0; SELECT 2\"")
                )),
                eq(&(
                    "ExecutorFinish_hook",
                    "end",
                    Some("\"SELECT 1; SELECT 1 / 0; SELECT 2\"")
                )),
                eq(&(
                    "ExecutorEnd_hook",
                    "start",
                    Some("\"SELECT 1; SELECT 1 / 0; SELECT 2\"")
                )),
                eq(&(
                    "ExecutorEnd_hook",
                    "end",
                    Some("\"SELECT 1; SELECT 1 / 0; SELECT 2\"")
                )),
                eq(&(
                    "emit_log_hook",
                    "entry",
                    Some("\"SELECT 1; SELECT 1 / 0; SELECT 2\"")
                )),
                eq(&("xact_callback", "ABORT", None)), // None
            ]
        )
    }

    #[pgrx::pg_test]
    fn cleared_before_abort_callbacks_not_exception() -> Result<()> {
        let filename = "dqs_cleared_before_abort_callbacks_not_exception";
        let mut client = super::setup_test(filename);

        // Uncaught error inside an explicit transaction clears debug_query_string before ABORT.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
        client.check_connection()?;
        client.simple_query("ROLLBACK")?;
        verify_that!(
            dqs_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", Some("\"BEGIN\""))),
                eq(&("ProcessUtility_hook", "start", Some("\"BEGIN\""))),
                eq(&("ProcessUtility_hook", "end", Some("\"BEGIN\""))),
                eq(&("emit_log_hook", "entry", Some("\"SELECT 1 / 0\""))),
                eq(&("emit_log_hook", "entry", Some("\"SELECT 1 / 0\""))),
                eq(&("xact_callback", "ABORT", None)), // None
                eq(&("emit_log_hook", "entry", Some("\"ROLLBACK\""))),
                eq(&("ProcessUtility_hook", "start", Some("\"ROLLBACK\""))),
                eq(&("ProcessUtility_hook", "end", Some("\"ROLLBACK\""))),
            ]
        )?;

        // Uncaught error inside a savepoint clears debug_query_string before ABORT_SUB.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query("SAVEPOINT s1")?;
        assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
        client.check_connection()?;
        client.simple_query("ROLLBACK")?;
        verify_that!(
            dqs_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", Some("\"BEGIN\""))),
                eq(&("ProcessUtility_hook", "start", Some("\"BEGIN\""))),
                eq(&("ProcessUtility_hook", "end", Some("\"BEGIN\""))),
                eq(&("emit_log_hook", "entry", Some("\"SAVEPOINT s1\""))),
                eq(&("ProcessUtility_hook", "start", Some("\"SAVEPOINT s1\""))),
                eq(&("ProcessUtility_hook", "end", Some("\"SAVEPOINT s1\""))),
                eq(&("subxact_callback", "START_SUB", Some("\"SAVEPOINT s1\""))),
                eq(&("emit_log_hook", "entry", Some("\"SELECT 1 / 0\""))),
                eq(&("emit_log_hook", "entry", Some("\"SELECT 1 / 0\""))),
                eq(&("subxact_callback", "ABORT_SUB", None)), // None
                eq(&("emit_log_hook", "entry", Some("\"ROLLBACK\""))),
                eq(&("ProcessUtility_hook", "start", Some("\"ROLLBACK\""))),
                eq(&("ProcessUtility_hook", "end", Some("\"ROLLBACK\""))),
                eq(&("xact_callback", "ABORT", Some("\"ROLLBACK\""))),
            ]
        )?;

        // Caught PL/pgSQL EXCEPTION aborts its internal subtransaction retaining outer
        // debug_query_string.
        super::clear_trace(filename);
        let do_sql = "DO $$ BEGIN PERFORM 1 / 0; EXCEPTION WHEN division_by_zero THEN END $$";
        let do_dqs = "\"DO $$ BEGIN PERFORM 1 / 0; EXCEPTION WHEN division_by_zero THEN END $$\"";
        client.simple_query(do_sql)?;
        verify_that!(
            dqs_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", Some(do_dqs))),
                eq(&("ProcessUtility_hook", "start", Some(do_dqs))),
                eq(&("subxact_callback", "START_SUB", Some(do_dqs))),
                eq(&("subxact_callback", "ABORT_SUB", Some(do_dqs))),
                eq(&("ProcessUtility_hook", "end", Some(do_dqs))),
                eq(&("xact_callback", "PRE_COMMIT", Some(do_dqs))),
                eq(&("xact_callback", "COMMIT", Some(do_dqs))),
            ]
        )
    }

    #[derive(Debug)]
    struct InvalidInt4;

    impl postgres::types::ToSql for InvalidInt4 {
        fn accepts(_ty: &postgres::types::Type) -> bool {
            true
        }

        fn encode_format(&self, _ty: &postgres::types::Type) -> postgres::types::Format {
            postgres::types::Format::Text
        }

        fn to_sql(
            &self,
            _ty: &postgres::types::Type,
            out: &mut postgres::types::private::BytesMut,
        ) -> std::result::Result<postgres::types::IsNull, Box<dyn std::error::Error + Sync + Send>>
        {
            out.extend_from_slice(b"not_an_int");
            Ok(postgres::types::IsNull::No)
        }

        postgres::types::to_sql_checked!();
    }

    #[pgrx::pg_test]
    fn extended_query() -> Result<()> {
        let filename = "dqs_extended_query";
        let mut client = super::setup_test(filename);

        // Non-transaction query: Bind runs ExecutorStart_hook with debug_query_string set,
        // Execute logs and runs ExecutorRun_hook with debug_query_string set and then clears it
        // to NULL, and Sync runs ExecutorFinish_hook and ExecutorEnd_hook (via PreCommit_Portals)
        // and finish_xact_command() with None.
        super::clear_trace(filename);
        client.execute("SELECT 1", &[])?;
        verify_that!(
            dqs_lifecycle(filename),
            elements_are![
                eq(&("xact_callback", "PRE_COMMIT", None)),
                eq(&("xact_callback", "COMMIT", None)),
                eq(&("ExecutorStart_hook", "start", Some("\"SELECT 1\""))),
                eq(&("ExecutorStart_hook", "end", Some("\"SELECT 1\""))),
                eq(&("emit_log_hook", "entry", Some("\"SELECT 1\""))),
                eq(&("ExecutorRun_hook", "start", Some("\"SELECT 1\""))),
                eq(&("ExecutorRun_hook", "end", Some("\"SELECT 1\""))),
                eq(&("ExecutorFinish_hook", "start", None)),
                eq(&("ExecutorFinish_hook", "end", None)),
                eq(&("ExecutorEnd_hook", "start", None)),
                eq(&("ExecutorEnd_hook", "end", None)),
                eq(&("xact_callback", "PRE_COMMIT", None)),
                eq(&("xact_callback", "COMMIT", None)),
            ]
        )?;

        // Transaction control statements (IsTransactionStmtList) run finish_xact_command() inside
        // exec_execute_message before debug_query_string = NULL, so ABORT still sees "ROLLBACK".
        super::clear_trace(filename);
        client.execute("BEGIN", &[])?;
        client.execute("ROLLBACK", &[])?;
        verify_that!(
            dqs_lifecycle(filename),
            elements_are![
                eq(&("xact_callback", "PRE_COMMIT", None)),
                eq(&("xact_callback", "COMMIT", None)),
                eq(&("emit_log_hook", "entry", Some("\"BEGIN\""))),
                eq(&("ProcessUtility_hook", "start", Some("\"BEGIN\""))),
                eq(&("ProcessUtility_hook", "end", Some("\"BEGIN\""))),
                eq(&("emit_log_hook", "entry", Some("\"ROLLBACK\""))),
                eq(&("ProcessUtility_hook", "start", Some("\"ROLLBACK\""))),
                eq(&("ProcessUtility_hook", "end", Some("\"ROLLBACK\""))),
                eq(&("xact_callback", "ABORT", Some("\"ROLLBACK\""))),
            ]
        )?;

        // Extended query Bind error sees debug_query_string in emit_log_hook, then clears before ABORT.
        let stmt = client.prepare("SELECT $1::int")?;
        super::clear_trace(filename);
        assert_that!(client.query(&stmt, &[&InvalidInt4]), err(anything()));
        client.check_connection()?;
        verify_that!(
            dqs_lifecycle(filename),
            elements_are![
                eq(&("emit_log_hook", "entry", Some("\"SELECT $1::int\""))),
                eq(&("xact_callback", "ABORT", None)),
            ]
        )
    }

    #[pgrx::pg_test]
    fn dqs_ptr_identity_within_batch_round_trips_and_mid_batch_commit_error() -> Result<()> {
        let filename = "dqs_ptr_identity_within_batch_round_trips_and_mid_batch_commit_error";
        let mut client = super::setup_test(filename);

        let dqs_ptr_rows =
            |file: &str| -> Vec<(&'static str, &'static str, &'static str, &'static str)> {
                super::read_trace_rows(file)
                    .into_iter()
                    .filter(|row| {
                        matches!(
                            row.hook,
                            "emit_log_hook"
                                | "ProcessUtility_hook"
                                | "ExecutorStart_hook"
                                | "ExecutorRun_hook"
                                | "ExecutorFinish_hook"
                                | "ExecutorEnd_hook"
                                | "xact_callback"
                        )
                    })
                    .map(|row| (row.hook, row.phase, row.dqs, row.dqs_ptr))
                    .collect()
            };

        // Part A: All hooks within a single SimpleQuery batch share one debug_query_string pointer.
        super::clear_trace(filename);
        client.simple_query("BEGIN; SELECT 1; SELECT 2; COMMIT;")?;
        let batch_rows = dqs_ptr_rows(filename);
        let first_ptr = batch_rows[0].3;
        assert!(!first_ptr.is_empty());
        assert!(batch_rows.iter().all(|(_, _, _, ptr)| *ptr == first_ptr));

        // Part B: Consecutive SimpleQuery round-trips inside BEGIN allocate `input_message` from
        // `MessageContext` (reset every main-loop iteration), reusing the keeper-block buffer
        // address (`dqs_ptr` is identical across separate round-trips!).
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query("SELECT 1; -- note")?;
        client.simple_query("SELECT 2; -- note")?;
        client.simple_query("COMMIT")?;
        let rt_rows = dqs_ptr_rows(filename);
        let rt1_ptr = rt_rows
            .iter()
            .find(|(hook, phase, dqs, _)| {
                *hook == "ExecutorStart_hook"
                    && *phase == "start"
                    && *dqs == "\"SELECT 1; -- note\""
            })
            .expect("round-trip 1 ExecutorStart_hook")
            .3;
        let rt2_ptr = rt_rows
            .iter()
            .find(|(hook, phase, dqs, _)| {
                *hook == "ExecutorStart_hook"
                    && *phase == "start"
                    && *dqs == "\"SELECT 2; -- note\""
            })
            .expect("round-trip 2 ExecutorStart_hook")
            .3;
        assert!(!rt1_ptr.is_empty());
        assert_eq!(rt1_ptr, rt2_ptr);

        // Part C: Mid-batch `COMMIT;` followed by a parse error keeps the same `debug_query_string`
        // buffer pointer across `xact_callback(COMMIT)` into the error `emit_log_hook`, then
        // clears `debug_query_string` to NULL before `xact_callback(ABORT)`.
        client.simple_query("BEGIN")?;
        super::clear_trace(filename);
        assert_that!(
            client.simple_query("/* tp=1 */ COMMIT; SELECT * FROM no_such_table;"),
            err(anything())
        );
        client.check_connection()?;

        let err_rows = dqs_ptr_rows(filename);
        let expected_sql = "\"/* tp=1 */ COMMIT; SELECT * FROM no_such_table;\"";
        let commit_err_ptr = err_rows[0].3;
        assert!(!commit_err_ptr.is_empty());
        verify_that!(
            err_rows,
            elements_are![
                eq(&("emit_log_hook", "entry", expected_sql, commit_err_ptr)),
                eq(&("ProcessUtility_hook", "start", expected_sql, commit_err_ptr)),
                eq(&("ProcessUtility_hook", "end", expected_sql, commit_err_ptr)),
                eq(&("xact_callback", "PRE_COMMIT", expected_sql, commit_err_ptr)),
                eq(&("xact_callback", "COMMIT", expected_sql, commit_err_ptr)),
                eq(&("emit_log_hook", "entry", expected_sql, commit_err_ptr)),
                eq(&("xact_callback", "ABORT", "", "")),
            ]
        )
    }
}
