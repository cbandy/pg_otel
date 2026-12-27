// SPDX-License-Identifier: MIT

use super::*;

#[pgrx::pg_schema]
mod tests {
    use googletest::prelude::*;

    fn guc_events(
        filename: &str,
        hooks: &[&str],
    ) -> Vec<(&'static str, &'static str, &'static str)> {
        super::read_trace_rows(filename)
            .into_iter()
            .filter(|row| hooks.contains(&row.hook))
            .filter_map(|row| {
                let details = match (row.hook, row.phase) {
                    ("guc_check_hook", _)
                    | ("guc_assign_hook", _)
                    | ("xact_callback", _)
                    | ("subxact_callback", _) => row.details,
                    ("ProcessUtility_hook", "start") => row
                        .details
                        .split_once(" loc=")
                        .map_or(row.details, |(h, _)| h),
                    ("ExecutorStart_hook", "start") => {
                        let without_qd =
                            row.details.split_once(' ').map_or(row.details, |(_, r)| r);
                        without_qd
                            .split_once(" loc=")
                            .map_or(without_qd, |(h, _)| h)
                    }
                    ("emit_log_hook", "entry") => {
                        let head = row
                            .details
                            .split_once(" message=")
                            .map_or(row.details, |(h, _)| h);
                        let (elevel, rest) = head.strip_prefix("elevel=")?.split_once(' ')?;
                        if elevel.parse::<u32>().ok()? < pgrx::pg_sys::PGERROR {
                            return None;
                        }
                        rest
                    }
                    _ => return None,
                };
                Some((row.hook, row.phase, details))
            })
            .collect()
    }

    #[pgrx::pg_test]
    fn guc_check_hook_sources_across_runtime_and_persistence_commands() -> Result<()> {
        let filename = "guc_check_hook_sources_across_runtime_and_persistence_commands";
        let mut client = super::setup_test(filename);
        let db: String = client.query_one("SELECT current_database()", &[])?.get(0);

        // 1. Runtime and persistence commands in session.
        client.simple_query(
            "CREATE FUNCTION fn_guc_set_rt() RETURNS int LANGUAGE plpgsql \
             SET behavior.guc_param = 'fn_set' AS $$ BEGIN RETURN 1; END; $$; \
             CREATE FUNCTION fn_guc_alt() RETURNS int LANGUAGE sql AS $$ SELECT 1 $$; \
             CREATE PROCEDURE proc_guc_alt() LANGUAGE sql AS $$ SELECT 1 $$;",
        )?;
        super::clear_trace(filename);

        client.simple_query("SET behavior.guc_param = 's1'")?;
        client.simple_query("BEGIN; SET LOCAL behavior.guc_param = 's2'; COMMIT")?;
        client.simple_query("SELECT set_config('behavior.guc_param', 's3', false)")?;
        client.simple_query("SELECT fn_guc_set_rt()")?;
        client.simple_query(
            "BEGIN; CREATE ROLE r_guc_src; ALTER ROLE r_guc_src SET behavior.guc_param = 'role_val'; ROLLBACK",
        )?;
        assert_that!(
            client.simple_query(&format!(
                "ALTER DATABASE \"{db}\" SET behavior.guc_param = 'reject'"
            )),
            err(predicate(|e: &postgres::Error| {
                e.code() == Some(&postgres::error::SqlState::INVALID_PARAMETER_VALUE)
            }))
        );
        client.check_connection()?;
        client.simple_query(
            "BEGIN; \
             ALTER FUNCTION fn_guc_alt() SET behavior.guc_param = 'fn_val'; \
             ALTER PROCEDURE proc_guc_alt() SET behavior.guc_param = 'proc_val'; \
             ROLLBACK",
        )?;
        assert_that!(
            client.simple_query("ALTER SYSTEM SET behavior.guc_param = 'reject'"),
            err(predicate(|e: &postgres::Error| {
                e.code() == Some(&postgres::error::SqlState::INVALID_PARAMETER_VALUE)
            }))
        );
        client.check_connection()?;

        let checks = guc_events(filename, &["guc_check_hook"]);
        client.simple_query(
            "DROP PROCEDURE proc_guc_alt(); \
             DROP FUNCTION fn_guc_alt(); \
             DROP FUNCTION fn_guc_set_rt();",
        )?;

        verify_that!(
            checks,
            elements_are![
                // SET
                eq(&("guc_check_hook", "PGC_S_SESSION", r#"value="s1""#)),
                // SET LOCAL
                eq(&("guc_check_hook", "PGC_S_SESSION", r#"value="s2""#)),
                // set_config(...)
                eq(&("guc_check_hook", "PGC_S_SESSION", r#"value="s3""#)),
                // fn_guc_set_rt() entry (AtEOXact_GUC restore on exit skips check_hook)
                eq(&("guc_check_hook", "PGC_S_SESSION", r#"value="fn_set""#)),
                // ALTER ROLE ... SET
                eq(&("guc_check_hook", "PGC_S_TEST", r#"value="role_val""#)),
                // ALTER DATABASE ... SET (rejected before catalog write)
                eq(&("guc_check_hook", "PGC_S_TEST", r#"value="reject""#)),
                // ALTER FUNCTION ... SET / ALTER PROCEDURE ... SET
                eq(&("guc_check_hook", "PGC_S_TEST", r#"value="fn_val""#)),
                eq(&("guc_check_hook", "PGC_S_TEST", r#"value="proc_val""#)),
                // ALTER SYSTEM ... SET validates with PGC_S_FILE (not PGC_S_TEST)
                eq(&("guc_check_hook", "PGC_S_FILE", r#"value="reject""#)),
            ]
        )?;

        // 2. Startup option (-c behavior.guc_param=...) arrives with PGC_S_CLIENT.
        let startup_file = "guc_check_hook_startup_client_source";
        super::clear_trace(startup_file);
        let conn_str: String = pgrx::Spi::get_one_with_args(
            "SELECT format('host=%L port=%L user=%L dbname=%L options=%L', \
                    split_part(current_setting('unix_socket_directories'), ',', 1), \
                    current_setting('port'), current_user, current_database(), \
                    format('-c behavior.trace_file=%s.tsv -c behavior.guc_param=from_client', $1))",
            &[startup_file.into()],
        )
        .expect("connection string query")
        .expect("connection string");
        let _startup_client = postgres::Client::connect(&conn_str, postgres::NoTls).unwrap();

        verify_that!(
            guc_events(startup_file, &["guc_check_hook"]),
            contains(eq(&(
                "guc_check_hook",
                "PGC_S_CLIENT",
                r#"value="from_client""#
            )))
        )
    }

    #[pgrx::pg_test]
    fn variable_set_stmt_classification_in_process_utility() -> Result<()> {
        let filename = "variable_set_stmt_classification_in_process_utility";
        let mut client = super::setup_test(filename);
        super::clear_trace(filename);

        client.simple_query("SET behavior.guc_param = 'v1'")?;
        client.simple_query("BEGIN")?;
        client.simple_query("SET LOCAL behavior.guc_param = 'v2'")?;
        client.simple_query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")?;
        client.simple_query("RESET behavior.guc_param")?;
        client.simple_query("SET TIME ZONE 'UTC'")?;
        client.simple_query("SHOW behavior.guc_param")?;
        client.simple_query("COMMIT")?;
        client.simple_query("SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE")?;
        client.simple_query("SELECT set_config('behavior.guc_param', 'v3', false)")?;
        client.simple_query("RESET ALL")?;

        verify_that!(
            guc_events(filename, &["ProcessUtility_hook", "guc_check_hook"]),
            elements_are![
                // SET behavior.guc_param = 'v1'
                eq(&("ProcessUtility_hook", "start", "var_set=true")),
                eq(&("guc_check_hook", "PGC_S_SESSION", r#"value="v1""#)),
                // BEGIN
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=false guc_param="v1""#
                )),
                // SET LOCAL behavior.guc_param = 'v2'
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=true guc_param="v1""#
                )),
                eq(&("guc_check_hook", "PGC_S_SESSION", r#"value="v2""#)),
                // SET TRANSACTION ISOLATION LEVEL READ COMMITTED
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=true guc_param="v2""#
                )),
                // RESET behavior.guc_param (restores reset_val without calling check_hook)
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=true guc_param="v2""#
                )),
                // SET TIME ZONE 'UTC'
                eq(&("ProcessUtility_hook", "start", "var_set=true")),
                // SHOW behavior.guc_param
                eq(&("ProcessUtility_hook", "start", "var_set=false")),
                // COMMIT
                eq(&("ProcessUtility_hook", "start", "var_set=false")),
                // SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE
                eq(&("ProcessUtility_hook", "start", "var_set=true")),
                // SELECT set_config(...) -> no ProcessUtility_hook, only guc_check_hook
                eq(&("guc_check_hook", "PGC_S_SESSION", r#"value="v3""#)),
                // RESET ALL (restores reset_val without calling check_hook)
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=true guc_param="v3""#
                )),
            ]
        )
    }

    #[pgrx::pg_test]
    fn at_eoxact_guc_reverts_in_hook_set_config_option_on_abort() -> Result<()> {
        let filename = "at_eoxact_guc_reverts_in_hook_set_config_option_on_abort";
        let mut client = super::setup_test(filename);
        client.simple_query("CREATE TEMP TABLE t_guc_err (value) AS VALUES (0)")?;

        // 1. Planning error: emit_log_hook clears GUC_ACTION_SET, xact_callback(ABORT) sees None,
        //    then AtEOXact_GUC(false) reverts it back to 'clear_on_emit_log'.
        client.simple_query("SET behavior.guc_param = 'clear_on_emit_log'")?;
        super::clear_trace(filename);

        assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
        client.check_connection()?;

        verify_that!(
            guc_events(
                filename,
                &["emit_log_hook", "guc_check_hook", "xact_callback"]
            ),
            elements_are![
                eq(&(
                    "emit_log_hook",
                    "entry",
                    r#"sqlstate=22012 guc_param="clear_on_emit_log""#
                )),
                eq(&("guc_check_hook", "PGC_S_SESSION", "value=none")),
                eq(&("xact_callback", "ABORT", "")),
            ]
        )?;
        let after_emit_abort: String = client
            .query_one("SELECT current_setting('behavior.guc_param')", &[])?
            .get(0);
        verify_that!(after_emit_abort, eq("clear_on_emit_log"))?;

        // 2. Runtime error: ExecutorStart_hook clears GUC_ACTION_SET, xact_callback(ABORT) sees None,
        //    then AtEOXact_GUC(false) reverts it back to 'clear_on_executor_start'.
        client.simple_query("SET behavior.guc_param = 'clear_on_executor_start'")?;
        super::clear_trace(filename);

        assert_that!(
            client.simple_query("SELECT 1 / value FROM t_guc_err"),
            err(anything())
        );
        client.check_connection()?;

        verify_that!(
            guc_events(
                filename,
                &[
                    "ExecutorStart_hook",
                    "emit_log_hook",
                    "guc_check_hook",
                    "xact_callback",
                ]
            ),
            elements_are![
                eq(&(
                    "ExecutorStart_hook",
                    "start",
                    r#"parallel_mode=false guc_param="clear_on_executor_start""#
                )),
                eq(&("guc_check_hook", "PGC_S_SESSION", "value=none")),
                eq(&("emit_log_hook", "entry", "sqlstate=22012")),
                eq(&("xact_callback", "ABORT", "")),
            ]
        )?;
        let after_exec_abort: String = client.query_one("SHOW behavior.guc_param", &[])?.get(0);
        verify_that!(after_exec_abort, eq("clear_on_executor_start"))?;

        // 3. Normal commit: ExecutorStart_hook clear persists across AtEOXact_GUC(true).
        client.simple_query("SET behavior.guc_param = 'clear_on_executor_start'")?;
        super::clear_trace(filename);
        client.simple_query("SELECT 1")?;

        let after_commit: String = client.query_one("SHOW behavior.guc_param", &[])?.get(0);
        verify_that!(after_commit, eq(""))
    }

    #[pgrx::pg_test]
    fn set_local_visibility_and_set_config_option_in_commit_rollback_and_aborted_block()
    -> Result<()> {
        let filename =
            "set_local_visibility_and_set_config_option_in_commit_rollback_and_aborted_block";
        let mut client = super::setup_test(filename);

        // 1a. SET LOCAL stays visible in COMMIT ProcessUtility_hook and PRE_COMMIT/COMMIT callbacks.
        super::clear_trace(filename);
        client.simple_query("BEGIN; SET LOCAL behavior.guc_param = 'local_commit'; COMMIT")?;

        verify_that!(
            guc_events(filename, &["ProcessUtility_hook", "xact_callback"]),
            elements_are![
                eq(&("ProcessUtility_hook", "start", "var_set=false")),
                eq(&("ProcessUtility_hook", "start", "var_set=true")),
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=false guc_param="local_commit""#
                )),
                eq(&("xact_callback", "PRE_COMMIT", r#"guc_param="local_commit""#)),
                eq(&("xact_callback", "COMMIT", r#"guc_param="local_commit""#)),
            ]
        )?;
        let after_local_commit: String = client
            .query_one("SELECT current_setting('behavior.guc_param')", &[])?
            .get(0);
        verify_that!(after_local_commit, eq(""))?;

        // 1b. ProcessUtility_hook(ROLLBACK) sees SET LOCAL before clearing it via set_config_option.
        super::clear_trace(filename);
        client
            .simple_query("BEGIN; SET LOCAL behavior.guc_param = 'clear_on_utility'; ROLLBACK")?;

        verify_that!(
            guc_events(
                filename,
                &["ProcessUtility_hook", "guc_check_hook", "xact_callback"]
            ),
            elements_are![
                eq(&("ProcessUtility_hook", "start", "var_set=false")),
                eq(&("ProcessUtility_hook", "start", "var_set=true")),
                eq(&(
                    "guc_check_hook",
                    "PGC_S_SESSION",
                    r#"value="clear_on_utility""#
                )),
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=false guc_param="clear_on_utility""#
                )),
                eq(&("guc_check_hook", "PGC_S_SESSION", "value=none")),
                eq(&("xact_callback", "ABORT", "")),
            ]
        )?;
        let after_local_rb: String = client
            .query_one("SELECT current_setting('behavior.guc_param')", &[])?
            .get(0);
        verify_that!(after_local_rb, eq(""))?;

        // 2. set_config_option inside ProcessUtility_hook(ROLLBACK) while in TBLOCK_ABORT.
        client.simple_query("SET behavior.guc_param = 'clear_on_utility'")?;
        super::clear_trace(filename);

        client.simple_query("BEGIN")?;
        assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
        client.check_connection()?;
        client.simple_query("ROLLBACK")?;

        // TBLOCK_ABORT_END calls CleanupTransaction() without AtEOXact_GUC(false), so the
        // set_config_option clear from ROLLBACK's ProcessUtility_hook remains active.
        verify_that!(
            guc_events(
                filename,
                &["ProcessUtility_hook", "guc_check_hook", "xact_callback"]
            ),
            elements_are![
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=false guc_param="clear_on_utility""#
                )),
                eq(&("xact_callback", "ABORT", r#"guc_param="clear_on_utility""#)),
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=false guc_param="clear_on_utility""#
                )),
                eq(&("guc_check_hook", "PGC_S_SESSION", "value=none")),
            ]
        )?;
        let after_aborted_rb: String = client
            .query_one("SELECT current_setting('behavior.guc_param')", &[])?
            .get(0);
        verify_that!(after_aborted_rb, eq(""))?;

        // 3. SET LOCAL inside SAVEPOINT is visible in ABORT_SUB before AtEOXact_GUC restores outer_tx.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query("SET LOCAL behavior.guc_param = 'outer_tx'")?;
        client.simple_query("SAVEPOINT s1")?;
        client.simple_query("SET LOCAL behavior.guc_param = 'inner_sp'")?;
        assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
        client.check_connection()?;
        client.simple_query("ROLLBACK TO s1")?;
        let after_sp_rb: String = client
            .query_one("SELECT current_setting('behavior.guc_param')", &[])?
            .get(0);
        client.simple_query("COMMIT")?;

        verify_that!(after_sp_rb, eq("outer_tx"))?;
        verify_that!(
            guc_events(filename, &["subxact_callback"]),
            elements_are![
                eq(&(
                    "subxact_callback",
                    "START_SUB",
                    r#"sub_id=2 parent_sub_id=1 guc_param="outer_tx""#
                )),
                eq(&(
                    "subxact_callback",
                    "ABORT_SUB",
                    r#"sub_id=2 parent_sub_id=1 guc_param="inner_sp""#
                )),
                eq(&(
                    "subxact_callback",
                    "START_SUB",
                    r#"sub_id=3 parent_sub_id=1 guc_param="outer_tx""#
                )),
                eq(&(
                    "subxact_callback",
                    "OTHER_SUB",
                    r#"sub_id=3 parent_sub_id=1 guc_param="outer_tx""#
                )),
                eq(&(
                    "subxact_callback",
                    "COMMIT_SUB",
                    r#"sub_id=3 parent_sub_id=1 guc_param="outer_tx""#
                )),
            ]
        )
    }

    #[pgrx::pg_test]
    fn guc_assign_hook_vs_check_hook_across_stack_restoration() -> Result<()> {
        let filename = "guc_assign_hook_vs_check_hook_across_stack_restoration";
        let mut client = super::setup_test(filename);
        client.simple_query(
            "CREATE FUNCTION fn_guc_proconfig() RETURNS int LANGUAGE sql \
             SET behavior.guc_param = 'proconfig_val' AS $$ SELECT 1 $$",
        )?;
        super::clear_trace(filename);

        // 1. Session SET calls check_hook then assign_hook.
        client.simple_query("SET behavior.guc_param = 's1'")?;

        // 2. Non-empty -> empty inside savepoint, then ROLLBACK TO SAVEPOINT:
        //    restoration calls assign_hook ONLY (never check_hook).
        client.simple_query(
            "BEGIN; \
             SET LOCAL behavior.guc_param = 'outer'; \
             SAVEPOINT s1; \
             SET LOCAL behavior.guc_param = ''; \
             ROLLBACK TO SAVEPOINT s1;",
        )?;

        // 3. Reverse direction (empty -> non-empty -> ROLLBACK TO SAVEPOINT) and COMMIT revert
        //    of SET LOCAL: both call assign_hook ONLY.
        client.simple_query(
            "SAVEPOINT s2; \
             SET LOCAL behavior.guc_param = 'inner'; \
             ROLLBACK TO SAVEPOINT s2; \
             COMMIT;",
        )?;

        // 4. Error abort inside BEGIN with non-LOCAL SET reverts to 's1' via assign_hook ONLY.
        client.simple_query("BEGIN; SET behavior.guc_param = 'aborted_set';")?;
        assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
        client.check_connection()?;
        client.simple_query("ROLLBACK")?;

        // 5. RESET and RESET ALL restore reset_val via assign_hook ONLY.
        client.simple_query("RESET behavior.guc_param")?;
        client.simple_query("SET behavior.guc_param = 'before_reset_all'; RESET ALL;")?;

        // 6. Routine SET (proconfig / GUC_ACTION_SAVE) checks+assigns on entry, assigns on exit.
        client.simple_query("SELECT fn_guc_proconfig()")?;

        let events = guc_events(filename, &["guc_check_hook", "guc_assign_hook"]);
        client.simple_query("DROP FUNCTION fn_guc_proconfig()")?;

        verify_that!(
            events,
            elements_are![
                // SET behavior.guc_param = 's1'
                eq(&("guc_check_hook", "PGC_S_SESSION", r#"value="s1""#)),
                eq(&("guc_assign_hook", "entry", r#"value="s1""#)),
                // SET LOCAL 'outer' -> SET LOCAL '' -> ROLLBACK TO SAVEPOINT s1
                eq(&("guc_check_hook", "PGC_S_SESSION", r#"value="outer""#)),
                eq(&("guc_assign_hook", "entry", r#"value="outer""#)),
                eq(&("guc_check_hook", "PGC_S_SESSION", "value=none")),
                eq(&("guc_assign_hook", "entry", "value=none")),
                eq(&("guc_assign_hook", "entry", r#"value="outer""#)),
                // SET LOCAL 'inner' -> ROLLBACK TO SAVEPOINT s2 -> COMMIT
                eq(&("guc_check_hook", "PGC_S_SESSION", r#"value="inner""#)),
                eq(&("guc_assign_hook", "entry", r#"value="inner""#)),
                eq(&("guc_assign_hook", "entry", r#"value="outer""#)),
                eq(&("guc_assign_hook", "entry", r#"value="s1""#)),
                // BEGIN; SET 'aborted_set'; SELECT 1 / 0; ROLLBACK
                eq(&("guc_check_hook", "PGC_S_SESSION", r#"value="aborted_set""#)),
                eq(&("guc_assign_hook", "entry", r#"value="aborted_set""#)),
                eq(&("guc_assign_hook", "entry", r#"value="s1""#)),
                // RESET -> SET 'before_reset_all' -> RESET ALL
                eq(&("guc_assign_hook", "entry", "value=none")),
                eq(&(
                    "guc_check_hook",
                    "PGC_S_SESSION",
                    r#"value="before_reset_all""#
                )),
                eq(&("guc_assign_hook", "entry", r#"value="before_reset_all""#)),
                eq(&("guc_assign_hook", "entry", "value=none")),
                // fn_guc_proconfig() entry + exit
                eq(&(
                    "guc_check_hook",
                    "PGC_S_SESSION",
                    r#"value="proconfig_val""#
                )),
                eq(&("guc_assign_hook", "entry", r#"value="proconfig_val""#)),
                eq(&("guc_assign_hook", "entry", "value=none")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn at_eoxact_guc_resets_after_xact_callback_during_chained_transactions() -> Result<()> {
        let filename = "at_eoxact_guc_resets_after_xact_callback_during_chained_transactions";
        let mut client = super::setup_test(filename);

        let chained_events = |file: &str| -> Vec<(&'static str, &'static str, &'static str)> {
            super::read_trace_rows(file)
                .into_iter()
                .filter_map(|row| {
                    let details = match (row.hook, row.phase) {
                        ("ProcessUtility_hook", "start") => row
                            .details
                            .split_once(" loc=")
                            .map_or(row.details, |(h, _)| h),
                        ("ProcessUtility_hook", "end")
                        | ("xact_callback", _)
                        | ("guc_assign_hook", _) => row.details,
                        ("ExecutorStart_hook", "start") => {
                            let without_qd =
                                row.details.split_once(' ').map_or(row.details, |(_, r)| r);
                            without_qd
                                .split_once(" loc=")
                                .map_or(without_qd, |(h, _)| h)
                        }
                        _ => return None,
                    };
                    Some((row.hook, row.phase, details))
                })
                .collect()
        };

        client.simple_query("SET behavior.guc_param = 'session_val'")?;

        // Case 1: COMMIT AND CHAIN fires xact_callback(PRE_COMMIT/COMMIT) BEFORE AtEOXact_GUC
        // reverts SET LOCAL back to 'session_val'.
        super::clear_trace(filename);
        client.simple_query(
            "BEGIN; SET LOCAL behavior.guc_param = 'local_val'; COMMIT AND CHAIN; SELECT 1; ROLLBACK",
        )?;
        verify_that!(
            chained_events(filename),
            elements_are![
                // BEGIN
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=false guc_param="session_val""#
                )),
                eq(&("ProcessUtility_hook", "end", r#"guc_param="session_val""#)),
                // SET LOCAL behavior.guc_param = 'local_val'
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=true guc_param="session_val""#
                )),
                eq(&("guc_assign_hook", "entry", r#"value="local_val""#)),
                eq(&("ProcessUtility_hook", "end", r#"guc_param="local_val""#)),
                // COMMIT AND CHAIN -> EndTransactionBlock -> CommitTransaction (xact_callback before AtEOXact_GUC)
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=false guc_param="local_val""#
                )),
                eq(&("ProcessUtility_hook", "end", r#"guc_param="local_val""#)),
                eq(&("xact_callback", "PRE_COMMIT", r#"guc_param="local_val""#)),
                eq(&("xact_callback", "COMMIT", r#"guc_param="local_val""#)),
                eq(&("guc_assign_hook", "entry", r#"value="session_val""#)),
                // Chained SELECT 1 sees restored session_val
                eq(&(
                    "ExecutorStart_hook",
                    "start",
                    r#"parallel_mode=false guc_param="session_val""#
                )),
                // ROLLBACK
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=false guc_param="session_val""#
                )),
                eq(&("ProcessUtility_hook", "end", r#"guc_param="session_val""#)),
                eq(&("xact_callback", "ABORT", r#"guc_param="session_val""#)),
            ]
        )?;

        // Case 2: ROLLBACK AND CHAIN fires xact_callback(ABORT) BEFORE AtEOXact_GUC reverts in-tx SET.
        super::clear_trace(filename);
        client.simple_query(
            "BEGIN; SET behavior.guc_param = 'tx_set'; ROLLBACK AND CHAIN; SELECT 1; ROLLBACK",
        )?;
        verify_that!(
            chained_events(filename),
            elements_are![
                // BEGIN
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=false guc_param="session_val""#
                )),
                eq(&("ProcessUtility_hook", "end", r#"guc_param="session_val""#)),
                // SET behavior.guc_param = 'tx_set'
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=true guc_param="session_val""#
                )),
                eq(&("guc_assign_hook", "entry", r#"value="tx_set""#)),
                eq(&("ProcessUtility_hook", "end", r#"guc_param="tx_set""#)),
                // ROLLBACK AND CHAIN -> UserAbortTransactionBlock -> AbortTransaction -> AtEOXact_GUC
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=false guc_param="tx_set""#
                )),
                eq(&("ProcessUtility_hook", "end", r#"guc_param="tx_set""#)),
                eq(&("xact_callback", "ABORT", r#"guc_param="tx_set""#)),
                eq(&("guc_assign_hook", "entry", r#"value="session_val""#)),
                // Chained SELECT 1 sees restored session_val
                eq(&(
                    "ExecutorStart_hook",
                    "start",
                    r#"parallel_mode=false guc_param="session_val""#
                )),
                // ROLLBACK
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=false guc_param="session_val""#
                )),
                eq(&("ProcessUtility_hook", "end", r#"guc_param="session_val""#)),
                eq(&("xact_callback", "ABORT", r#"guc_param="session_val""#)),
            ]
        )?;

        // Case 3: TBLOCK_ABORT_END chaining — error abort already ran xact_callback(ABORT) + AtEOXact_GUC,
        // so COMMIT AND CHAIN starts the chained transaction with session_val already restored.
        super::clear_trace(filename);
        client.simple_query("BEGIN; SET LOCAL behavior.guc_param = 'local_aborted';")?;
        assert_that!(client.simple_query("SELECT 1 / 0"), err(anything()));
        client.check_connection()?;
        client.simple_query("COMMIT AND CHAIN")?;
        client.simple_query("SELECT 1; ROLLBACK")?;

        verify_that!(
            chained_events(filename),
            elements_are![
                // BEGIN
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=false guc_param="session_val""#
                )),
                eq(&("ProcessUtility_hook", "end", r#"guc_param="session_val""#)),
                // SET LOCAL behavior.guc_param = 'local_aborted'
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=true guc_param="session_val""#
                )),
                eq(&("guc_assign_hook", "entry", r#"value="local_aborted""#)),
                eq(&("ProcessUtility_hook", "end", r#"guc_param="local_aborted""#)),
                // SELECT 1 / 0 -> AbortTransaction -> AtEOXact_GUC restores session_val
                eq(&("xact_callback", "ABORT", r#"guc_param="local_aborted""#)),
                eq(&("guc_assign_hook", "entry", r#"value="session_val""#)),
                // COMMIT AND CHAIN (TBLOCK_ABORT_END -> CleanupTransaction): no xact_callback or GUC reset
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=false guc_param="session_val""#
                )),
                eq(&("ProcessUtility_hook", "end", r#"guc_param="session_val""#)),
                // Chained SELECT 1 sees session_val
                eq(&(
                    "ExecutorStart_hook",
                    "start",
                    r#"parallel_mode=false guc_param="session_val""#
                )),
                // ROLLBACK
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=false guc_param="session_val""#
                )),
                eq(&("ProcessUtility_hook", "end", r#"guc_param="session_val""#)),
                eq(&("xact_callback", "ABORT", r#"guc_param="session_val""#)),
            ]
        )
    }

    /// Characterizes hook nesting around GUC checks/assignments for top-level vs nested `SET` and
    /// `set_config(...)` calls.
    #[pgrx::pg_test]
    fn set_config_and_nested_set_hook_sequencing() -> Result<()> {
        let filename = "set_config_and_nested_set_hook_sequencing";
        let mut client = super::setup_test(filename);
        let events = || -> Vec<(&'static str, &'static str, &'static str)> {
            super::read_trace_rows(filename)
                .into_iter()
                .filter(|row| {
                    matches!(
                        row.hook,
                        "ProcessUtility_hook"
                            | "ExecutorStart_hook"
                            | "ExecutorEnd_hook"
                            | "guc_check_hook"
                            | "guc_assign_hook"
                    )
                })
                .map(|row| {
                    let details = match (row.hook, row.phase) {
                        ("guc_check_hook", _) | ("guc_assign_hook", _) => row.details,
                        ("ProcessUtility_hook", "start") => row
                            .details
                            .split_once(" loc=")
                            .map_or(row.details, |(h, _)| h),
                        ("ProcessUtility_hook", "end") => row.details,
                        ("ExecutorStart_hook", "start") => {
                            let without_qd =
                                row.details.split_once(' ').map_or(row.details, |(_, r)| r);
                            without_qd
                                .split_once(" loc=")
                                .map_or(without_qd, |(h, _)| h)
                        }
                        _ => "",
                    };
                    (row.hook, row.phase, details)
                })
                .collect()
        };

        // 1. Top-level SET: ProcessUtility(var_set=true) only (no executor frame).
        super::clear_trace(filename);
        client.simple_query("SET behavior.guc_param = 'top_set'")?;
        verify_that!(
            events(),
            elements_are![
                eq(&("ProcessUtility_hook", "start", "var_set=true")),
                eq(&("guc_check_hook", "PGC_S_SESSION", r#"value="top_set""#)),
                eq(&("guc_assign_hook", "entry", r#"value="top_set""#)),
                eq(&("ProcessUtility_hook", "end", r#"guc_param="top_set""#)),
            ]
        )?;

        // 2. Top-level SELECT set_config(...): Executor frame only (no ProcessUtility_hook).
        super::clear_trace(filename);
        client.simple_query("SELECT set_config('behavior.guc_param', 'top_sc', false)")?;
        verify_that!(
            events(),
            elements_are![
                eq(&(
                    "ExecutorStart_hook",
                    "start",
                    r#"parallel_mode=false guc_param="top_set""#
                )),
                eq(&("ExecutorStart_hook", "end", "")),
                eq(&("guc_check_hook", "PGC_S_SESSION", r#"value="top_sc""#)),
                eq(&("guc_assign_hook", "entry", r#"value="top_sc""#)),
                eq(&("ExecutorEnd_hook", "start", "")),
                eq(&("ExecutorEnd_hook", "end", "")),
            ]
        )?;

        // 3. SET inside DO: nested ProcessUtility(var_set=true) inside ProcessUtility(var_set=false).
        super::clear_trace(filename);
        client.simple_query("DO $$ BEGIN SET behavior.guc_param = 'do_set'; END $$")?;
        verify_that!(
            events(),
            elements_are![
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=false guc_param="top_sc""#
                )),
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=true guc_param="top_sc""#
                )),
                eq(&("guc_check_hook", "PGC_S_SESSION", r#"value="do_set""#)),
                eq(&("guc_assign_hook", "entry", r#"value="do_set""#)),
                eq(&("ProcessUtility_hook", "end", r#"guc_param="do_set""#)),
                eq(&("ProcessUtility_hook", "end", r#"guc_param="do_set""#)),
            ]
        )?;

        // 4. set_config inside DO: Executor frame inside ProcessUtility(var_set=false).
        super::clear_trace(filename);
        client.simple_query(
            "DO $$ BEGIN PERFORM set_config('behavior.guc_param', 'do_sc', false); END $$",
        )?;
        verify_that!(
            events(),
            elements_are![
                eq(&(
                    "ProcessUtility_hook",
                    "start",
                    r#"var_set=false guc_param="do_set""#
                )),
                eq(&(
                    "ExecutorStart_hook",
                    "start",
                    r#"parallel_mode=false guc_param="do_set""#
                )),
                eq(&("ExecutorStart_hook", "end", "")),
                eq(&("guc_check_hook", "PGC_S_SESSION", r#"value="do_sc""#)),
                eq(&("guc_assign_hook", "entry", r#"value="do_sc""#)),
                eq(&("ExecutorEnd_hook", "start", "")),
                eq(&("ExecutorEnd_hook", "end", "")),
                eq(&("ProcessUtility_hook", "end", r#"guc_param="do_sc""#)),
            ]
        )?;

        // 5. set_config inside PL/pgSQL function: inner Executor frame inside outer Executor frame.
        client.simple_query(
            "CREATE OR REPLACE FUNCTION fn_guc_sc() RETURNS void LANGUAGE plpgsql AS $$ \
             BEGIN PERFORM set_config('behavior.guc_param', 'fn_sc', false); END $$",
        )?;
        super::clear_trace(filename);
        client.simple_query("SELECT fn_guc_sc()")?;
        verify_that!(
            events(),
            elements_are![
                eq(&(
                    "ExecutorStart_hook",
                    "start",
                    r#"parallel_mode=false guc_param="do_sc""#
                )),
                eq(&("ExecutorStart_hook", "end", "")),
                eq(&(
                    "ExecutorStart_hook",
                    "start",
                    r#"parallel_mode=false guc_param="do_sc""#
                )),
                eq(&("ExecutorStart_hook", "end", "")),
                eq(&("guc_check_hook", "PGC_S_SESSION", r#"value="fn_sc""#)),
                eq(&("guc_assign_hook", "entry", r#"value="fn_sc""#)),
                eq(&("ExecutorEnd_hook", "start", "")),
                eq(&("ExecutorEnd_hook", "end", "")),
                eq(&("ExecutorEnd_hook", "start", "")),
                eq(&("ExecutorEnd_hook", "end", "")),
            ]
        )
    }
}
