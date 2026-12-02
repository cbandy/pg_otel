// SPDX-License-Identifier: MIT

use super::*;

#[pgrx::pg_schema]
mod tests {
    use googletest::prelude::*;

    #[derive(Debug, PartialEq, Eq)]
    struct FmgrEvent {
        phase: &'static str,
        flinfo: &'static str,
        oid: &'static str,
        param: Option<&'static str>,
    }

    fn parse_fmgr_details(
        details: &'static str,
    ) -> Option<(&'static str, &'static str, Option<&'static str>)> {
        let mut flinfo = None;
        let mut oid = None;
        let mut param = None;

        for token in details.split(' ') {
            if let Some(val) = token.strip_prefix("flinfo=") {
                flinfo = Some(val);
            } else if let Some(val) = token.strip_prefix("oid=") {
                oid = Some(val);
            } else if let Some(val) = token.strip_prefix("param=") {
                param = Some(val.trim_matches('"'));
            }
        }

        Some((flinfo?, oid?, param))
    }

    fn read_fmgr_events(filename: &str) -> Vec<FmgrEvent> {
        super::read_trace_rows(filename)
            .into_iter()
            .filter_map(|row| {
                if row.hook == "fmgr_hook" {
                    let (flinfo, oid, param) = parse_fmgr_details(row.details)?;
                    Some(FmgrEvent {
                        phase: row.phase,
                        flinfo,
                        oid,
                        param,
                    })
                } else {
                    None
                }
            })
            .collect()
    }

    #[pgrx::pg_test]
    fn plain_functions_and_do_blocks_skip_fmgr_hook() -> Result<()> {
        let filename = "fmgr_plain_functions_and_do_blocks";
        let mut client = super::setup_test(filename);

        client.simple_query(
            "CREATE FUNCTION fn_fmgr_plain_plpgsql() RETURNS int LANGUAGE plpgsql AS $$ \
             BEGIN \
                 PERFORM 1; \
                 RETURN 42; \
             END; $$; \
             CREATE FUNCTION fn_fmgr_plain_sql(x int) RETURNS int LANGUAGE sql AS $$ \
             SELECT x + 1; \
             $$;",
        )?;
        super::clear_trace(filename);

        client.simple_query("SELECT fn_fmgr_plain_plpgsql(), fn_fmgr_plain_sql(1)")?;
        client.simple_query("DO $$ BEGIN PERFORM 1; END $$")?;

        let fmgr_events = read_fmgr_events(filename);
        verify_that!(fmgr_events, is_empty())
    }

    #[pgrx::pg_test]
    fn set_and_security_definer_functions_fire_fmgr_hook() -> Result<()> {
        let filename = "fmgr_set_and_security_definer";
        let mut client = super::setup_test(filename);

        client.simple_query(
            "CREATE FUNCTION fn_fmgr_set_plpgsql() RETURNS int LANGUAGE plpgsql \
             SET behavior.guc_param = 'local' AS $$ \
             BEGIN \
                 PERFORM 1; \
                 RETURN 42; \
             END; $$; \
             CREATE FUNCTION fn_fmgr_secdef() RETURNS int LANGUAGE plpgsql \
             SECURITY DEFINER AS $$ \
             BEGIN \
                 RETURN 7; \
             END; $$; \
             CREATE FUNCTION fn_fmgr_inlined_sql(x int) RETURNS int LANGUAGE sql AS $$ \
             SELECT x + 1; \
             $$; \
             CREATE FUNCTION fn_fmgr_set_sql(x int) RETURNS int LANGUAGE sql \
             SET behavior.guc_param = 'sql' AS $$ \
             SELECT x + 1; \
             $$;",
        )?;

        // 1. PL/pgSQL function with SET fires fmgr_hook around nested execution inside outer ExecutorRun.
        super::clear_trace(filename);
        client.simple_query("SELECT fn_fmgr_set_plpgsql()")?;
        verify_that!(
            super::read_trace(filename),
            elements_are![
                eq(&("emit_log_hook", "entry")),
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("planner_hook", "end")),
                eq(&("ExecutorStart_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "end")),
                eq(&("ExecutorStart_hook", "end")),
                eq(&("ExecutorRun_hook", "start")),
                // fn_fmgr_set_plpgsql()
                eq(&("guc_check_hook", "PGC_S_SESSION")),
                eq(&("guc_assign_hook", "entry")),
                eq(&("fmgr_hook", "START")),
                // PERFORM 1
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
                // RETURN 42
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("planner_hook", "end")),
                //
                eq(&("guc_assign_hook", "entry")),
                eq(&("fmgr_hook", "END")),
                eq(&("ExecutorRun_hook", "end")),
                eq(&("ExecutorFinish_hook", "start")),
                eq(&("ExecutorFinish_hook", "end")),
                eq(&("ExecutorEnd_hook", "start")),
                eq(&("ExecutorEnd_hook", "end")),
                eq(&("xact_callback", "PRE_COMMIT")),
                eq(&("xact_callback", "COMMIT")),
            ]
        )?;

        // 2. SECURITY DEFINER without SET also routes through fmgr_security_definer and fires fmgr_hook.
        super::clear_trace(filename);
        client.simple_query("SELECT fn_fmgr_secdef()")?;
        verify_that!(
            read_fmgr_events(filename),
            elements_are![
                field!(FmgrEvent.phase, eq(&"START")),
                field!(FmgrEvent.phase, eq(&"END")),
            ]
        )?;

        // 3. Plain simple SQL function is inlined (1 ExecutorStart, 0 fmgr_hook), whereas SET prevents inlining.
        super::clear_trace(filename);
        client.simple_query("SELECT fn_fmgr_inlined_sql(v) FROM generate_series(1, 2) AS v")?;
        let inlined_trace = super::read_trace(filename);
        verify_that!(
            inlined_trace
                .iter()
                .filter(|(h, p)| *h == "ExecutorStart_hook" && *p == "start")
                .count(),
            eq(1)
        )?;
        verify_that!(read_fmgr_events(filename), is_empty())?;

        super::clear_trace(filename);
        client.simple_query("SELECT fn_fmgr_set_sql(v) FROM generate_series(1, 2) AS v")?;
        let set_sql_trace = super::read_trace(filename);
        verify_that!(
            set_sql_trace
                .iter()
                .filter(|(h, p)| *h == "ExecutorStart_hook" && *p == "start")
                .count(),
            eq(3) // 1 outer + 2 non-inlined SQL function invocations
        )?;
        verify_that!(
            read_fmgr_events(filename),
            elements_are![
                field!(FmgrEvent.phase, eq(&"START")),
                field!(FmgrEvent.phase, eq(&"END")),
                field!(FmgrEvent.phase, eq(&"START")),
                field!(FmgrEvent.phase, eq(&"END")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn call_procedure_and_triggers_with_set_fire_fmgr_hook() -> Result<()> {
        let filename = "fmgr_call_and_triggers";
        let mut client = super::setup_test(filename);

        client.simple_query(
            "CREATE PROCEDURE proc_fmgr_set() LANGUAGE plpgsql \
             SET behavior.guc_param = 'proc' AS $$ \
             BEGIN \
                 PERFORM 1; \
             END; $$; \
             CREATE TEMP TABLE t_fmgr_trig (id int); \
             CREATE FUNCTION fn_fmgr_row_trig() RETURNS trigger LANGUAGE plpgsql \
             SET behavior.guc_param = 'trig' AS $$ \
             BEGIN \
                 RETURN NEW; \
             END; $$; \
             CREATE TRIGGER tr_fmgr_row BEFORE INSERT ON t_fmgr_trig \
             FOR EACH ROW EXECUTE FUNCTION fn_fmgr_row_trig();",
        )?;

        // 1. CALL procedure with SET fires fmgr_hook inside ProcessUtility_hook.
        super::clear_trace(filename);
        client.simple_query("CALL proc_fmgr_set()")?;
        verify_that!(
            super::read_trace(filename),
            elements_are![
                eq(&("emit_log_hook", "entry")),
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("ProcessUtility_hook", "start")),
                eq(&("guc_check_hook", "PGC_S_SESSION")),
                eq(&("guc_assign_hook", "entry")),
                eq(&("fmgr_hook", "START")),
                // PERFORM 1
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
                //
                eq(&("guc_assign_hook", "entry")),
                eq(&("fmgr_hook", "END")),
                eq(&("ProcessUtility_hook", "end")),
                eq(&("xact_callback", "PRE_COMMIT")),
                eq(&("xact_callback", "COMMIT")),
            ]
        )?;

        // 2. Row trigger with SET fires fmgr_hook once per row inside ExecutorRun_hook.
        super::clear_trace(filename);
        client.simple_query("INSERT INTO t_fmgr_trig VALUES (1), (2)")?;
        verify_that!(
            super::read_trace(filename),
            elements_are![
                eq(&("emit_log_hook", "entry")),
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("planner_hook", "end")),
                eq(&("ExecutorStart_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "end")),
                eq(&("ExecutorStart_hook", "end")),
                eq(&("ExecutorRun_hook", "start")),
                eq(&("guc_check_hook", "PGC_S_SESSION")),
                eq(&("guc_assign_hook", "entry")),
                eq(&("fmgr_hook", "START")),
                eq(&("guc_assign_hook", "entry")),
                eq(&("fmgr_hook", "END")),
                eq(&("guc_check_hook", "PGC_S_SESSION")),
                eq(&("guc_assign_hook", "entry")),
                eq(&("fmgr_hook", "START")),
                eq(&("guc_assign_hook", "entry")),
                eq(&("fmgr_hook", "END")),
                eq(&("ExecutorRun_hook", "end")),
                eq(&("ExecutorFinish_hook", "start")),
                eq(&("ExecutorFinish_hook", "end")),
                eq(&("ExecutorEnd_hook", "start")),
                eq(&("ExecutorEnd_hook", "end")),
                eq(&("xact_callback", "PRE_COMMIT")),
                eq(&("xact_callback", "COMMIT")),
            ]
        )?;

        // 3. Event trigger with SET fires fmgr_hook inside ProcessUtility_hook.
        client.simple_query(
            "CREATE FUNCTION fn_fmgr_evt_trig() RETURNS event_trigger LANGUAGE plpgsql \
             SET behavior.guc_param = 'evt' AS $$ \
             BEGIN \
                 PERFORM 1; \
             END; $$; \
             CREATE EVENT TRIGGER tr_fmgr_evt ON ddl_command_start \
             EXECUTE FUNCTION fn_fmgr_evt_trig();",
        )?;
        super::clear_trace(filename);
        client.simple_query("CREATE TEMP TABLE t_fmgr_evt (id int)")?;
        let evt_trace = super::read_trace(filename);
        client.simple_query("DROP EVENT TRIGGER tr_fmgr_evt; DROP FUNCTION fn_fmgr_evt_trig()")?;

        verify_that!(
            evt_trace,
            elements_are![
                eq(&("emit_log_hook", "entry")),
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("ProcessUtility_hook", "start")),
                eq(&("guc_check_hook", "PGC_S_SESSION")),
                eq(&("guc_assign_hook", "entry")),
                eq(&("fmgr_hook", "START")),
                // PERFORM 1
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
                //
                eq(&("guc_assign_hook", "entry")),
                eq(&("fmgr_hook", "END")),
                eq(&("ProcessUtility_hook", "end")),
                eq(&("xact_callback", "PRE_COMMIT")),
                eq(&("xact_callback", "COMMIT")),
            ]
        )
    }

    #[pgrx::pg_test]
    fn fmgr_hook_guc_visibility_on_start_end_and_abort() -> Result<()> {
        let filename = "fmgr_guc_visibility";
        let mut client = super::setup_test(filename);

        client.simple_query(
            "CREATE FUNCTION fn_fmgr_guc_ok() RETURNS int LANGUAGE plpgsql \
             SET behavior.guc_param = 'callee' AS $$ \
             BEGIN \
                 RETURN 1; \
             END; $$; \
             CREATE FUNCTION fn_fmgr_guc_err() RETURNS int LANGUAGE plpgsql \
             SET behavior.guc_param = 'callee_err' AS $$ \
             BEGIN \
                 RAISE EXCEPTION 'boom'; \
             END; $$; \
             CREATE FUNCTION fn_fmgr_suset_fail() RETURNS int LANGUAGE plpgsql \
             SET log_statement = 'none' AS $$ \
             BEGIN \
                 RETURN 1; \
             END; $$;",
        )?;
        client.simple_query("SET behavior.guc_param = 'caller'")?;

        // 1. Normal return: START sees 'callee', END sees restored 'caller'.
        super::clear_trace(filename);
        client.simple_query("SELECT fn_fmgr_guc_ok()")?;
        verify_that!(
            read_fmgr_events(filename),
            elements_are![
                all!(
                    field!(FmgrEvent.phase, eq(&"START")),
                    field!(FmgrEvent.param, some(eq(&"callee"))),
                ),
                all!(
                    field!(FmgrEvent.phase, eq(&"END")),
                    field!(FmgrEvent.param, some(eq(&"caller"))),
                ),
            ]
        )?;

        // 2. Error unwind: START sees 'callee_err', ABORT still sees 'callee_err' (restored on xact abort).
        super::clear_trace(filename);
        assert_that!(
            client.simple_query("SELECT fn_fmgr_guc_err()"),
            err(anything())
        );
        client.check_connection()?;
        verify_that!(
            read_fmgr_events(filename),
            elements_are![
                all!(
                    field!(FmgrEvent.phase, eq(&"START")),
                    field!(FmgrEvent.param, some(eq(&"callee_err"))),
                ),
                all!(
                    field!(FmgrEvent.phase, eq(&"ABORT")),
                    field!(FmgrEvent.param, some(eq(&"callee_err"))),
                ),
            ]
        )?;

        // 3. Error during ProcessGUCArray (disallowed SUSET GUC for unprivileged role) fires neither START nor ABORT.
        client.simple_query("BEGIN")?;
        client.simple_query("CREATE ROLE r_fmgr_noperm NOSUPERUSER")?;
        client.simple_query("SET LOCAL ROLE r_fmgr_noperm")?;
        super::clear_trace(filename);
        assert_that!(
            client.simple_query("SELECT fn_fmgr_suset_fail()"),
            err(predicate(|e: &postgres::Error| {
                e.code() == Some(&postgres::error::SqlState::INSUFFICIENT_PRIVILEGE)
            }))
        );
        client.check_connection()?;
        let events = read_fmgr_events(filename);
        client.simple_query("ROLLBACK")?;

        verify_that!(events, is_empty())
    }

    #[pgrx::pg_test]
    fn fmgr_hook_flinfo_identity_across_rows_siblings_and_recursion() -> Result<()> {
        let filename = "fmgr_flinfo_identity";
        let mut client = super::setup_test(filename);

        client.simple_query(
            "CREATE FUNCTION fn_fmgr_leaf() RETURNS int LANGUAGE plpgsql \
             SET behavior.guc_param = 'leaf' AS $$ \
             BEGIN \
                 RETURN 1; \
             END; $$; \
             CREATE FUNCTION fn_fmgr_outer() RETURNS int LANGUAGE plpgsql \
             SET behavior.guc_param = 'outer' AS $$ \
             BEGIN \
                 RETURN fn_fmgr_leaf(); \
             END; $$; \
             CREATE FUNCTION fn_fmgr_rec(n int) RETURNS int LANGUAGE plpgsql \
             SET behavior.guc_param = 'rec' AS $$ \
             BEGIN \
                 IF n <= 1 THEN \
                     RETURN 1; \
                 END IF; \
                 RETURN n + fn_fmgr_rec(n - 1); \
             END; $$;",
        )?;

        // 1. Multi-row: same flinfo pointer is reused across sequential calls at the same call site.
        super::clear_trace(filename);
        client.simple_query("SELECT fn_fmgr_leaf() FROM generate_series(1, 3)")?;
        let multi_row = read_fmgr_events(filename);
        assert_that!(multi_row, len(eq(6)));
        let p = multi_row[0].flinfo;
        let oid = multi_row[0].oid;
        verify_that!(
            multi_row,
            elements_are![
                eq(&FmgrEvent {
                    phase: "START",
                    flinfo: p,
                    oid,
                    param: Some("leaf")
                }),
                eq(&FmgrEvent {
                    phase: "END",
                    flinfo: p,
                    oid,
                    param: None
                }),
                eq(&FmgrEvent {
                    phase: "START",
                    flinfo: p,
                    oid,
                    param: Some("leaf")
                }),
                eq(&FmgrEvent {
                    phase: "END",
                    flinfo: p,
                    oid,
                    param: None
                }),
                eq(&FmgrEvent {
                    phase: "START",
                    flinfo: p,
                    oid,
                    param: Some("leaf")
                }),
                eq(&FmgrEvent {
                    phase: "END",
                    flinfo: p,
                    oid,
                    param: None
                }),
            ]
        )?;

        // 2. Sibling call sites in one SELECT receive distinct flinfo pointers.
        super::clear_trace(filename);
        client.simple_query("SELECT fn_fmgr_leaf(), fn_fmgr_leaf()")?;
        let siblings = read_fmgr_events(filename);
        assert_that!(siblings, len(eq(4)));
        let p1 = siblings[0].flinfo;
        let p2 = siblings[2].flinfo;
        assert_that!(p1, not(eq(p2)));
        verify_that!(
            siblings,
            elements_are![
                eq(&FmgrEvent {
                    phase: "START",
                    flinfo: p1,
                    oid,
                    param: Some("leaf")
                }),
                eq(&FmgrEvent {
                    phase: "END",
                    flinfo: p1,
                    oid,
                    param: None
                }),
                eq(&FmgrEvent {
                    phase: "START",
                    flinfo: p2,
                    oid,
                    param: Some("leaf")
                }),
                eq(&FmgrEvent {
                    phase: "END",
                    flinfo: p2,
                    oid,
                    param: None
                }),
            ]
        )?;

        // 3. Nested calls: distinct flinfo pointers in strict LIFO order (END sees caller's GUC).
        super::clear_trace(filename);
        client.simple_query("SELECT fn_fmgr_outer()")?;
        let nested = read_fmgr_events(filename);
        assert_that!(nested, len(eq(4)));
        let outer_ptr = nested[0].flinfo;
        let outer_oid = nested[0].oid;
        let leaf_ptr = nested[1].flinfo;
        let leaf_oid = nested[1].oid;
        assert_that!(outer_ptr, not(eq(leaf_ptr)));
        assert_that!(outer_oid, not(eq(leaf_oid)));
        verify_that!(
            nested,
            elements_are![
                eq(&FmgrEvent {
                    phase: "START",
                    flinfo: outer_ptr,
                    oid: outer_oid,
                    param: Some("outer")
                }),
                eq(&FmgrEvent {
                    phase: "START",
                    flinfo: leaf_ptr,
                    oid: leaf_oid,
                    param: Some("leaf")
                }),
                eq(&FmgrEvent {
                    phase: "END",
                    flinfo: leaf_ptr,
                    oid: leaf_oid,
                    param: Some("outer")
                }),
                eq(&FmgrEvent {
                    phase: "END",
                    flinfo: outer_ptr,
                    oid: outer_oid,
                    param: None
                }),
            ]
        )?;

        // 4. Direct recursion: each PL/pgSQL recursive invocation compiles/evaluates its own expression state,
        // yielding distinct flinfo pointers per recursion depth in strict LIFO order.
        super::clear_trace(filename);
        client.simple_query("SELECT fn_fmgr_rec(3)")?;
        let rec = read_fmgr_events(filename);
        assert_that!(rec, len(eq(6)));
        let r0 = rec[0].flinfo;
        let r1 = rec[1].flinfo;
        let r2 = rec[2].flinfo;
        let rec_oid = rec[0].oid;
        assert_that!(r0, not(eq(r1)));
        assert_that!(r1, not(eq(r2)));
        assert_that!(r0, not(eq(r2)));
        verify_that!(
            rec,
            elements_are![
                eq(&FmgrEvent {
                    phase: "START",
                    flinfo: r0,
                    oid: rec_oid,
                    param: Some("rec")
                }),
                eq(&FmgrEvent {
                    phase: "START",
                    flinfo: r1,
                    oid: rec_oid,
                    param: Some("rec")
                }),
                eq(&FmgrEvent {
                    phase: "START",
                    flinfo: r2,
                    oid: rec_oid,
                    param: Some("rec")
                }),
                eq(&FmgrEvent {
                    phase: "END",
                    flinfo: r2,
                    oid: rec_oid,
                    param: Some("rec")
                }),
                eq(&FmgrEvent {
                    phase: "END",
                    flinfo: r1,
                    oid: rec_oid,
                    param: Some("rec")
                }),
                eq(&FmgrEvent {
                    phase: "END",
                    flinfo: r0,
                    oid: rec_oid,
                    param: None
                }),
            ]
        )?;

        // 5. Direct recursion in LANGUAGE sql with SET: also produces distinct flinfo pointers in LIFO order.
        client.simple_query(
            "CREATE FUNCTION fn_fmgr_sql_rec(n int) RETURNS int LANGUAGE sql \
             SET behavior.guc_param = 'sql_rec' AS $$ \
             SELECT CASE WHEN n <= 1 THEN 1 ELSE fn_fmgr_sql_rec(n - 1) + 1 END; $$;",
        )?;
        super::clear_trace(filename);
        client.simple_query("SELECT fn_fmgr_sql_rec(3)")?;
        let sql_rec = read_fmgr_events(filename);
        assert_that!(sql_rec, len(eq(6)));
        let s0 = sql_rec[0].flinfo;
        let s1 = sql_rec[1].flinfo;
        let s2 = sql_rec[2].flinfo;
        let sql_rec_oid = sql_rec[0].oid;
        assert_that!(s0, not(eq(s1)));
        assert_that!(s1, not(eq(s2)));
        assert_that!(s0, not(eq(s2)));
        verify_that!(
            sql_rec,
            elements_are![
                eq(&FmgrEvent {
                    phase: "START",
                    flinfo: s0,
                    oid: sql_rec_oid,
                    param: Some("sql_rec")
                }),
                eq(&FmgrEvent {
                    phase: "START",
                    flinfo: s1,
                    oid: sql_rec_oid,
                    param: Some("sql_rec")
                }),
                eq(&FmgrEvent {
                    phase: "START",
                    flinfo: s2,
                    oid: sql_rec_oid,
                    param: Some("sql_rec")
                }),
                eq(&FmgrEvent {
                    phase: "END",
                    flinfo: s2,
                    oid: sql_rec_oid,
                    param: Some("sql_rec")
                }),
                eq(&FmgrEvent {
                    phase: "END",
                    flinfo: s1,
                    oid: sql_rec_oid,
                    param: Some("sql_rec")
                }),
                eq(&FmgrEvent {
                    phase: "END",
                    flinfo: s0,
                    oid: sql_rec_oid,
                    param: None
                }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn fmgr_hook_abort_and_subtransaction_exception_ordering() -> Result<()> {
        let filename = "fmgr_abort_and_subxact";
        let mut client = super::setup_test(filename);

        client.simple_query(
            "CREATE TEMP TABLE t_fmgr_err (value) AS VALUES (0); \
             CREATE FUNCTION fn_fmgr_runtime_err() RETURNS int LANGUAGE plpgsql \
             SET behavior.guc_param = 'err' AS $$ \
             DECLARE x int; \
             BEGIN \
                 SELECT 1 / value INTO x FROM t_fmgr_err; \
                 RETURN x; \
             END; $$; \
             CREATE FUNCTION fn_fmgr_catches_inner() RETURNS int LANGUAGE plpgsql \
             SET behavior.guc_param = 'catch' AS $$ \
             BEGIN \
                 PERFORM 1 / value FROM t_fmgr_err; \
                 RETURN 0; \
             EXCEPTION WHEN division_by_zero THEN \
                 RETURN 99; \
             END; $$;",
        )?;

        // 1. Unhandled runtime error: fmgr_hook(ABORT) runs during PG_CATCH unwinding before emit_log_hook(ERROR) and xact_callback(ABORT).
        super::clear_trace(filename);
        assert_that!(
            client.simple_query("SELECT fn_fmgr_runtime_err()"),
            err(anything())
        );
        client.check_connection()?;
        verify_that!(
            super::read_trace(filename),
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
                eq(&("guc_check_hook", "PGC_S_SESSION")),
                eq(&("guc_assign_hook", "entry")),
                eq(&("fmgr_hook", "START")),
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("planner_hook", "end")),
                eq(&("ExecutorStart_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "start")),
                eq(&("ExecutorCheckPerms_hook", "end")),
                eq(&("ExecutorStart_hook", "end")),
                eq(&("ExecutorRun_hook", "start")),
                eq(&("fmgr_hook", "ABORT")),
                eq(&("emit_log_hook", "entry")), // ERROR: division by zero
                eq(&("xact_callback", "ABORT")),
                eq(&("guc_assign_hook", "entry")),
            ]
        )?;

        // 2. Caller catches error from SET callee: fmgr_hook(ABORT) precedes subxact_callback(ABORT_SUB).
        super::clear_trace(filename);
        client.simple_query(
            "DO $$ BEGIN PERFORM fn_fmgr_runtime_err(); EXCEPTION WHEN division_by_zero THEN PERFORM 1; END $$",
        )?;
        let caller_catches: Vec<_> = super::read_trace(filename)
            .into_iter()
            .filter(|(h, _)| matches!(*h, "ProcessUtility_hook" | "subxact_callback" | "fmgr_hook"))
            .collect();
        verify_that!(
            caller_catches,
            elements_are![
                eq(&("ProcessUtility_hook", "start")),
                eq(&("subxact_callback", "START_SUB")),
                eq(&("fmgr_hook", "START")),
                eq(&("fmgr_hook", "ABORT")),
                eq(&("subxact_callback", "ABORT_SUB")),
                eq(&("ProcessUtility_hook", "end")),
            ]
        )?;

        // 3. SET function catches its own inner error: subxact_callback(ABORT_SUB) fires while fmgr_hook is still active, followed by fmgr_hook(END).
        super::clear_trace(filename);
        client.simple_query("SELECT fn_fmgr_catches_inner()")?;
        let self_catches: Vec<_> = super::read_trace(filename)
            .into_iter()
            .filter(|(h, _)| matches!(*h, "ExecutorRun_hook" | "subxact_callback" | "fmgr_hook"))
            .collect();
        verify_that!(
            self_catches,
            elements_are![
                eq(&("ExecutorRun_hook", "start")), // outer SELECT
                eq(&("fmgr_hook", "START")),
                eq(&("subxact_callback", "START_SUB")),
                eq(&("ExecutorRun_hook", "start")), // inner PERFORM 1 / value
                eq(&("subxact_callback", "ABORT_SUB")),
                eq(&("fmgr_hook", "END")),
                eq(&("ExecutorRun_hook", "end")), // outer SELECT
            ]
        )?;

        // 4. Nested fmgr_hook(ABORT) ordering: outer SET function calling inner SET function unwinds LIFO.
        // PG_CATCH invokes FHET_ABORT before PG_RE_THROW without calling AtEOXact_GUC, so both ABORT
        // callbacks still observe the inner callee's GUC value ("err") until transaction abort.
        client.simple_query(
            "CREATE FUNCTION fn_fmgr_outer_err() RETURNS int LANGUAGE plpgsql \
             SET behavior.guc_param = 'outer_err' AS $$ \
             BEGIN \
                 RETURN fn_fmgr_runtime_err(); \
             END; $$;",
        )?;
        super::clear_trace(filename);
        assert_that!(
            client.simple_query("SELECT fn_fmgr_outer_err()"),
            err(anything())
        );
        client.check_connection()?;
        let nested_aborts = read_fmgr_events(filename);
        assert_that!(nested_aborts, len(eq(4)));
        let outer_ptr = nested_aborts[0].flinfo;
        let outer_oid = nested_aborts[0].oid;
        let inner_ptr = nested_aborts[1].flinfo;
        let inner_oid = nested_aborts[1].oid;
        assert_that!(outer_ptr, not(eq(inner_ptr)));
        assert_that!(outer_oid, not(eq(inner_oid)));
        verify_that!(
            nested_aborts,
            elements_are![
                eq(&FmgrEvent {
                    phase: "START",
                    flinfo: outer_ptr,
                    oid: outer_oid,
                    param: Some("outer_err"),
                }),
                eq(&FmgrEvent {
                    phase: "START",
                    flinfo: inner_ptr,
                    oid: inner_oid,
                    param: Some("err"),
                }),
                eq(&FmgrEvent {
                    phase: "ABORT",
                    flinfo: inner_ptr,
                    oid: inner_oid,
                    param: Some("err"),
                }),
                eq(&FmgrEvent {
                    phase: "ABORT",
                    flinfo: outer_ptr,
                    oid: outer_oid,
                    param: Some("err"),
                }),
            ]
        )
    }

    #[pgrx::pg_test]
    fn immutable_set_function_fires_fmgr_hook_during_planning() -> Result<()> {
        let filename = "fmgr_immutable_planning";
        let mut client = super::setup_test(filename);

        client.simple_query(
            "CREATE FUNCTION fn_fmgr_imm_set(x int) RETURNS int LANGUAGE plpgsql IMMUTABLE \
             SET behavior.guc_param = 'imm' AS $$ \
             BEGIN \
                 RETURN x + 1; \
             END; $$;",
        )?;
        super::clear_trace(filename);

        client.simple_query("SELECT fn_fmgr_imm_set(1)")?;

        // Constant folding evaluates IMMUTABLE functions during planner_hook before ExecutorStart_hook.
        verify_that!(
            super::read_trace(filename),
            elements_are![
                eq(&("emit_log_hook", "entry")),
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("guc_check_hook", "PGC_S_SESSION")),
                eq(&("guc_assign_hook", "entry")),
                eq(&("fmgr_hook", "START")),
                eq(&("post_parse_analyze_hook", "start")),
                eq(&("post_parse_analyze_hook", "end")),
                eq(&("planner_hook", "start")),
                eq(&("planner_hook", "end")),
                eq(&("guc_assign_hook", "entry")),
                eq(&("fmgr_hook", "END")),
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
        )
    }

    fn read_executor_end_and_start_qds(
        filename: &str,
    ) -> Vec<(&'static str, &'static str, Option<&'static str>)> {
        super::read_trace_rows(filename)
            .into_iter()
            .filter_map(|row| match (row.hook, row.phase) {
                ("ExecutorStart_hook" | "ExecutorEnd_hook", "start") => {
                    let rest = row.details.strip_prefix("qd=")?;
                    let qd = rest.split_once(' ').map_or(rest, |(p, _)| p);
                    Some((row.hook, row.phase, Some(qd)))
                }
                ("ExecutorEnd_hook", "end") => Some((row.hook, row.phase, None)),
                _ => None,
            })
            .collect()
    }

    #[pgrx::pg_test]
    fn sql_vs_plpgsql_set_returning_functions_fmgr_hook_behavior() -> Result<()> {
        let filename = "fmgr_srf_behavior";
        let mut client = super::setup_test(filename);

        client.simple_query(
            "CREATE FUNCTION fn_fmgr_sql_srf() RETURNS SETOF int LANGUAGE sql \
             SET behavior.guc_param = 'sql_srf' AS $$ \
             SELECT i FROM generate_series(1, 3) AS i; \
             $$; \
             CREATE FUNCTION fn_fmgr_plpgsql_srf() RETURNS SETOF int LANGUAGE plpgsql \
             SET behavior.guc_param = 'plpgsql_srf' AS $$ \
             BEGIN \
                 RETURN NEXT 1; \
                 RETURN NEXT 2; \
                 RETURN NEXT 3; \
             END; $$;",
        )?;

        // 1. SQL SRF in targetlist runs in value-per-call mode: 3 row calls + 1 final end-of-set call.
        super::clear_trace(filename);
        client.simple_query("SELECT fn_fmgr_sql_srf()")?;
        let full_srf = read_fmgr_events(filename);
        assert_that!(full_srf, len(eq(8)));
        let srf_ptr = full_srf[0].flinfo;
        verify_that!(
            full_srf
                .iter()
                .map(|e| (e.phase, e.flinfo))
                .collect::<Vec<_>>(),
            elements_are![
                eq(&("START", srf_ptr)),
                eq(&("END", srf_ptr)),
                eq(&("START", srf_ptr)),
                eq(&("END", srf_ptr)),
                eq(&("START", srf_ptr)),
                eq(&("END", srf_ptr)),
                eq(&("START", srf_ptr)),
                eq(&("END", srf_ptr)),
            ]
        )?;

        // 2. SQL SRF with LIMIT 1: lazy-eval starts inner ExecutorStart inside fmgr_hook(START),
        // returns before postquel_end, and closes inner ExecutorEnd during outer ExecutorEnd outside fmgr_hook.
        super::clear_trace(filename);
        client.simple_query("SELECT fn_fmgr_sql_srf() LIMIT 1")?;

        let mut expected = vec![
            ("emit_log_hook", "entry"),
            ("post_parse_analyze_hook", "start"),
            ("post_parse_analyze_hook", "end"),
            ("planner_hook", "start"),
            ("planner_hook", "end"),
            ("ExecutorStart_hook", "start"),
            ("ExecutorCheckPerms_hook", "start"),
            ("ExecutorCheckPerms_hook", "end"),
            ("ExecutorStart_hook", "end"),
            ("ExecutorRun_hook", "start"),
            // Row 1 from SQL SRF (lazy eval leaves inner query open across fmgr_hook(END))
            ("guc_check_hook", "PGC_S_SESSION"),
            ("guc_assign_hook", "entry"),
            ("fmgr_hook", "START"),
        ];

        // PG18+ caches SQL function plans across queries via GetCachedPlan, so the second call
        // skips parse analysis and planning inside fmgr_hook(START).
        std::cfg_select! {
            any(
                feature = "pg13",
                feature = "pg14",
                feature = "pg15",
                feature = "pg16",
                feature = "pg17",
            ) => {
                expected.extend([
                    ("post_parse_analyze_hook", "start"),
                    ("post_parse_analyze_hook", "end"),
                    ("planner_hook", "start"),
                    ("planner_hook", "end"),
                ]);
            }
            _ => {}
        }

        expected.extend([
            ("ExecutorStart_hook", "start"),
            ("ExecutorCheckPerms_hook", "start"),
            ("ExecutorCheckPerms_hook", "end"),
            ("ExecutorStart_hook", "end"),
            ("ExecutorRun_hook", "start"),
            ("ExecutorRun_hook", "end"),
            ("guc_assign_hook", "entry"),
            ("fmgr_hook", "END"),
            // Outer ExecutorRun ends because of LIMIT 1
            ("ExecutorRun_hook", "end"),
            ("ExecutorFinish_hook", "start"),
            ("ExecutorFinish_hook", "end"),
            ("ExecutorEnd_hook", "start"),
            // Shutdown callback closes inner SQL SRF query during outer ExecutorEnd
            ("ExecutorFinish_hook", "start"),
            ("ExecutorFinish_hook", "end"),
            ("ExecutorEnd_hook", "start"),
            ("ExecutorEnd_hook", "end"),
            //
            ("ExecutorEnd_hook", "end"),
            ("xact_callback", "PRE_COMMIT"),
            ("xact_callback", "COMMIT"),
        ]);

        verify_that!(super::read_trace(filename), container_eq(expected))?;

        let qd_events = read_executor_end_and_start_qds(filename);
        assert_that!(qd_events, len(eq(6)));
        let qd_outer = qd_events[0].2.expect("outer qd");
        let qd_inner = qd_events[1].2.expect("inner qd");
        assert_that!(qd_outer, not(eq(qd_inner)));
        verify_that!(
            qd_events,
            elements_are![
                eq(&("ExecutorStart_hook", "start", Some(qd_outer))),
                eq(&("ExecutorStart_hook", "start", Some(qd_inner))),
                // Outer ExecutorEnd enters first, invoking shutdown callback for inner SRF before finishing.
                eq(&("ExecutorEnd_hook", "start", Some(qd_outer))),
                eq(&("ExecutorEnd_hook", "start", Some(qd_inner))),
                eq(&("ExecutorEnd_hook", "end", None)),
                eq(&("ExecutorEnd_hook", "end", None)),
            ]
        )?;

        // 3. PL/pgSQL SRF materializes its tuplestore in a single fmgr_hook(START)/(END) pair.
        super::clear_trace(filename);
        client.simple_query("SELECT fn_fmgr_plpgsql_srf()")?;
        verify_that!(
            read_fmgr_events(filename),
            elements_are![
                all!(
                    field!(FmgrEvent.phase, eq(&"START")),
                    field!(FmgrEvent.param, some(eq(&"plpgsql_srf"))),
                ),
                all!(
                    field!(FmgrEvent.phase, eq(&"END")),
                    field!(FmgrEvent.param, none()),
                ),
            ]
        )
    }

    #[pgrx::pg_test]
    fn cursor_fetch_and_deferred_trigger_fmgr_hook_behavior() -> Result<()> {
        let filename = "fmgr_cursor_and_deferred_trigger";
        let mut client = super::setup_test(filename);

        client.simple_query(
            "CREATE FUNCTION fn_fmgr_cursor_val() RETURNS int LANGUAGE plpgsql \
             SET behavior.guc_param = 'cursor' AS $$ \
             BEGIN \
                 RETURN 1; \
             END; $$; \
             CREATE TEMP TABLE t_fmgr_def_src (id int); \
             CREATE TEMP TABLE t_fmgr_def_log (id int); \
             CREATE FUNCTION fn_fmgr_def_trig() RETURNS trigger LANGUAGE plpgsql \
             SET behavior.guc_param = 'def_trig' AS $$ \
             BEGIN \
                 INSERT INTO t_fmgr_def_log VALUES (NEW.id); \
                 RETURN NEW; \
             END; $$; \
             CREATE CONSTRAINT TRIGGER tr_fmgr_def AFTER INSERT ON t_fmgr_def_src \
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION fn_fmgr_def_trig();",
        )?;

        // 1. Cursor: DECLARE runs ExecutorStart; each FETCH runs fmgr_hook(START/END) inside ProcessUtility -> ExecutorRun.
        super::clear_trace(filename);
        client.simple_query(
            "BEGIN; DECLARE c CURSOR FOR SELECT fn_fmgr_cursor_val() FROM generate_series(1, 2); \
             FETCH 1 FROM c; FETCH 1 FROM c; CLOSE c; COMMIT;",
        )?;
        let cursor_hooks: Vec<_> = super::read_trace(filename)
            .into_iter()
            .filter(|(h, _)| {
                matches!(
                    *h,
                    "ProcessUtility_hook"
                        | "ExecutorStart_hook"
                        | "ExecutorRun_hook"
                        | "ExecutorEnd_hook"
                        | "fmgr_hook"
                        | "xact_callback"
                )
            })
            .collect();
        verify_that!(
            cursor_hooks,
            elements_are![
                // BEGIN
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
                // DECLARE
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ExecutorStart_hook", "start")),
                eq(&("ExecutorStart_hook", "end")),
                eq(&("ProcessUtility_hook", "end")),
                // FETCH 1
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ExecutorRun_hook", "start")),
                eq(&("fmgr_hook", "START")),
                eq(&("fmgr_hook", "END")),
                eq(&("ExecutorRun_hook", "end")),
                eq(&("ProcessUtility_hook", "end")),
                // FETCH 1
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ExecutorRun_hook", "start")),
                eq(&("fmgr_hook", "START")),
                eq(&("fmgr_hook", "END")),
                eq(&("ExecutorRun_hook", "end")),
                eq(&("ProcessUtility_hook", "end")),
                // CLOSE
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ExecutorEnd_hook", "start")),
                eq(&("ExecutorEnd_hook", "end")),
                eq(&("ProcessUtility_hook", "end")),
                // COMMIT
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
                eq(&("xact_callback", "PRE_COMMIT")),
                eq(&("xact_callback", "COMMIT")),
            ]
        )?;

        // 2. Deferred constraint trigger with SET: fmgr_hook runs after COMMIT's ProcessUtility_hook(end) and before PRE_COMMIT.
        super::clear_trace(filename);
        client.simple_query("BEGIN")?;
        client.simple_query("INSERT INTO t_fmgr_def_src VALUES (1)")?;
        client.simple_query("COMMIT")?;
        let deferred_hooks: Vec<_> = super::read_trace(filename)
            .into_iter()
            .filter(|(h, _)| {
                matches!(
                    *h,
                    "ProcessUtility_hook"
                        | "ExecutorStart_hook"
                        | "ExecutorRun_hook"
                        | "ExecutorEnd_hook"
                        | "fmgr_hook"
                        | "xact_callback"
                )
            })
            .collect();
        verify_that!(
            deferred_hooks,
            elements_are![
                // BEGIN
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
                // INSERT
                eq(&("ExecutorStart_hook", "start")),
                eq(&("ExecutorStart_hook", "end")),
                eq(&("ExecutorRun_hook", "start")),
                eq(&("ExecutorRun_hook", "end")),
                eq(&("ExecutorEnd_hook", "start")),
                eq(&("ExecutorEnd_hook", "end")),
                // COMMIT
                eq(&("ProcessUtility_hook", "start")),
                eq(&("ProcessUtility_hook", "end")),
                // Deferred trigger runs after ProcessUtility_hook(end)
                eq(&("fmgr_hook", "START")),
                eq(&("ExecutorStart_hook", "start")),
                eq(&("ExecutorStart_hook", "end")),
                eq(&("ExecutorRun_hook", "start")),
                eq(&("ExecutorRun_hook", "end")),
                eq(&("ExecutorEnd_hook", "start")),
                eq(&("ExecutorEnd_hook", "end")),
                eq(&("fmgr_hook", "END")),
                // Commit callbacks
                eq(&("xact_callback", "PRE_COMMIT")),
                eq(&("xact_callback", "COMMIT")),
            ]
        )
    }
}
