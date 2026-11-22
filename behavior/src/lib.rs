// SPDX-License-Identifier: MIT

//! Characterization tests for PostgreSQL runtime behavior.
//!
//! These tests document what PostgreSQL actually does across versions: hook invocation order,
//! statement offsets, transaction state predicates, and runtime globals. `pg_otel` relies on the
//! behavior identified here.

#![allow(clippy::missing_safety_doc)]

use pgrx::pg_sys;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{ffi, fs, path, ptr};

#[cfg(any(test, feature = "pg_test"))]
mod tests;

pgrx::pg_module_magic!(name, version);

static SEQUENCE_COUNTER: AtomicU64 = AtomicU64::new(1);
static GUC_TRACE_FILE: pgrx::guc::GucSetting<Option<ffi::CString>> =
    pgrx::guc::GucSetting::<Option<ffi::CString>>::new(None);

#[allow(non_snake_case)]
#[pgrx::pg_guard]
pub extern "C-unwind" fn _PG_init() {
    pgrx::guc::GucRegistry::define_string_guc(
        c"behavior.trace_file",
        c"",
        c"",
        &GUC_TRACE_FILE,
        pgrx::guc::GucContext::Userset,
        pgrx::guc::GucFlags::empty(),
    );

    static mut HOOK_CLIENT_AUTHENTICATION: pg_sys::libpq::ClientAuthentication_hook_type = None;
    unsafe {
        HOOK_CLIENT_AUTHENTICATION = pg_sys::libpq::ClientAuthentication_hook;
        pg_sys::libpq::ClientAuthentication_hook = Some(client_authentication_hook);

        #[pgrx::pg_guard]
        unsafe extern "C-unwind" fn client_authentication_hook(
            port: *mut pg_sys::libpq::be::Port,
            status: std::os::raw::c_int,
        ) {
            let phase = if status == pg_sys::STATUS_OK as std::os::raw::c_int {
                "STATUS_OK"
            } else {
                "!STATUS_OK"
            };

            log_event("ClientAuthentication_hook", phase, "");

            if let Some(next) = unsafe { HOOK_CLIENT_AUTHENTICATION } {
                unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| next(port, status)) };
            }
        }
    }

    static mut HOOK_EMIT_LOG: pg_sys::emit_log_hook_type = None;
    unsafe {
        HOOK_EMIT_LOG = pg_sys::emit_log_hook;
        pg_sys::emit_log_hook = Some(emit_log_hook);

        #[pgrx::pg_guard]
        unsafe extern "C-unwind" fn emit_log_hook(edata: *mut pg_sys::ErrorData) {
            if let Some(err) = unsafe { edata.as_mut() } {
                let message = if !err.message.is_null() {
                    unsafe { ffi::CStr::from_ptr(err.message).to_string_lossy() }
                } else {
                    Default::default()
                };
                let sqlstate = unsafe {
                    ffi::CStr::from_ptr(pg_sys::unpack_sql_state(err.sqlerrcode)).to_string_lossy()
                };
                log_event(
                    "emit_log_hook",
                    "entry",
                    &format!(
                        "elevel={} sqlstate={} message={:?}",
                        err.elevel,
                        sqlstate.as_ref(),
                        message.as_ref()
                    ),
                );
            }
            if let Some(next) = unsafe { HOOK_EMIT_LOG } {
                unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| next(edata)) };
            }
        }
    }

    static mut HOOK_EXECUTOR_CHECK_PERMS: pg_sys::ExecutorCheckPerms_hook_type = None;
    unsafe {
        HOOK_EXECUTOR_CHECK_PERMS = pg_sys::ExecutorCheckPerms_hook;
        pg_sys::ExecutorCheckPerms_hook = Some(executor_check_perms_hook);

        cfg_select! {
            any(feature = "pg13", feature = "pg14", feature = "pg15") => {
                #[pgrx::pg_guard]
                unsafe extern "C-unwind" fn executor_check_perms_hook(
                    rtl: *mut pg_sys::List,
                    eov: bool,
                ) -> bool {
                    log_event("ExecutorCheckPerms_hook", "start", "");
                    let result = if let Some(next) = unsafe { HOOK_EXECUTOR_CHECK_PERMS } {
                        unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| next(rtl, eov)) }
                    } else {
                        true
                    };
                    log_event("ExecutorCheckPerms_hook", "end", "");
                    result
                }
            }
            any(feature = "pg16", feature = "pg17", feature = "pg18", feature = "pg19") => {
                #[pgrx::pg_guard]
                unsafe extern "C-unwind" fn executor_check_perms_hook(
                    _rtl: *mut pg_sys::List,
                    pil: *mut pg_sys::List,
                    eov: bool,
                ) -> bool {
                    log_event("ExecutorCheckPerms_hook", "start", "");
                    let result = if let Some(next) = unsafe { HOOK_EXECUTOR_CHECK_PERMS } {
                        unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| next(_rtl, pil, eov)) }
                    } else {
                        true
                    };
                    log_event("ExecutorCheckPerms_hook", "end", "");
                    result
                }
            }
        }
    }

    static mut HOOK_EXECUTOR_END: pg_sys::ExecutorEnd_hook_type = None;
    unsafe {
        HOOK_EXECUTOR_END = pg_sys::ExecutorEnd_hook;
        pg_sys::ExecutorEnd_hook = Some(executor_end_hook);

        #[pgrx::pg_guard]
        unsafe extern "C-unwind" fn executor_end_hook(query: *mut pg_sys::QueryDesc) {
            // Invariants guaranteed by PostgreSQL core:
            // 1. `query`: standard_ExecutorEnd() asserts `Assert(queryDesc != NULL)`.
            // 2. `qd.plannedstmt`: CreateQueryDesc() unconditionally dereferences `plannedstmt->commandType`.
            //    Remains valid on QueryDesc until FreeQueryDesc().
            // 3. `qd.sourceText`: PortalDefineQuery() asserts `AssertArg(sourceText != NULL)`.
            //
            // If these assertions fail, investigate third-party extensions or custom backend code
            // that may have allocated a raw QueryDesc without CreateQueryDesc() or PortalDefineQuery().
            let qd =
                unsafe { query.as_ref() }.expect("ExecutorEnd_hook: expected QueryDesc not null");
            unsafe { qd.plannedstmt.as_ref() }
                .expect("ExecutorEnd_hook: expected plannedstmt not null");
            assert!(
                !qd.sourceText.is_null(),
                "ExecutorEnd_hook: expected sourceText not null"
            );

            let details = unsafe { query_desc_offsets(query) };
            log_event("ExecutorEnd_hook", "start", &details);
            if let Some(next) = unsafe { HOOK_EXECUTOR_END } {
                unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| next(query)) };
            } else {
                unsafe { pg_sys::standard_ExecutorEnd(query) };
            }
            log_event("ExecutorEnd_hook", "end", "");
        }
    }

    static mut HOOK_EXECUTOR_FINISH: pg_sys::ExecutorFinish_hook_type = None;
    unsafe {
        HOOK_EXECUTOR_FINISH = pg_sys::ExecutorFinish_hook;
        pg_sys::ExecutorFinish_hook = Some(executor_finish_hook);

        #[pgrx::pg_guard]
        unsafe extern "C-unwind" fn executor_finish_hook(query: *mut pg_sys::QueryDesc) {
            let details = unsafe { query_desc_offsets(query) };
            log_event("ExecutorFinish_hook", "start", &details);
            if let Some(next) = unsafe { HOOK_EXECUTOR_FINISH } {
                unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| next(query)) };
            } else {
                unsafe { pg_sys::standard_ExecutorFinish(query) };
            }
            log_event("ExecutorFinish_hook", "end", "");
        }
    }

    static mut HOOK_EXECUTOR_RUN: pg_sys::ExecutorRun_hook_type = None;
    unsafe {
        HOOK_EXECUTOR_RUN = pg_sys::ExecutorRun_hook;
        pg_sys::ExecutorRun_hook = Some(executor_run_hook);

        cfg_select! {
            any(feature = "pg13", feature = "pg14", feature = "pg15", feature = "pg16", feature = "pg17") => {
                #[pgrx::pg_guard]
                unsafe extern "C-unwind" fn executor_run_hook(
                    query: *mut pg_sys::QueryDesc,
                    dir: pg_sys::ScanDirection::Type,
                    count: u64,
                    once: bool,
                ) {
                    let details = unsafe { query_desc_offsets(query) };
                    log_event("ExecutorRun_hook", "start", &details);
                    if let Some(next) = unsafe { HOOK_EXECUTOR_RUN } {
                        unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| next(query, dir, count, once)) };
                    } else {
                        unsafe { pg_sys::standard_ExecutorRun(query, dir, count, once) };
                    }
                    log_event("ExecutorRun_hook", "end", "");
                }
            }
            any(feature = "pg18", feature = "pg19") => {
                #[pgrx::pg_guard]
                unsafe extern "C-unwind" fn executor_run_hook(
                    query: *mut pg_sys::QueryDesc,
                    dir: pg_sys::ScanDirection::Type,
                    count: u64,
                ) {
                    let details = unsafe { query_desc_offsets(query) };
                    log_event("ExecutorRun_hook", "start", &details);
                    if let Some(next) = unsafe { HOOK_EXECUTOR_RUN } {
                        unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| next(query, dir, count)) };
                    } else {
                        unsafe { pg_sys::standard_ExecutorRun(query, dir, count) };
                    }
                    log_event("ExecutorRun_hook", "end", "");
                }
            }
        }
    }

    static mut HOOK_EXECUTOR_START: pg_sys::ExecutorStart_hook_type = None;
    unsafe {
        HOOK_EXECUTOR_START = pg_sys::ExecutorStart_hook;
        pg_sys::ExecutorStart_hook = Some(executor_start_hook);

        #[pgrx::pg_guard]
        unsafe extern "C-unwind" fn executor_start_hook(
            query: *mut pg_sys::QueryDesc,
            eflags: i32,
        ) {
            // Invariants guaranteed by PostgreSQL core:
            // 1. `query`: ExecutorStart() dereferences `queryDesc->plannedstmt->queryId` for `pgstat_report_query_id`.
            //    standard_ExecutorStart() also asserts `Assert(queryDesc != NULL)`.
            // 2. `qd.plannedstmt`: CreateQueryDesc() unconditionally dereferences `plannedstmt->commandType`.
            // 3. `qd.sourceText`: PortalDefineQuery() asserts `AssertArg(sourceText != NULL)`.
            //
            // If these assertions fail, investigate third-party extensions or custom backend code
            // that may have allocated a raw QueryDesc without CreateQueryDesc() or PortalDefineQuery().
            let qd =
                unsafe { query.as_ref() }.expect("ExecutorStart_hook: expected QueryDesc not null");
            unsafe { qd.plannedstmt.as_ref() }
                .expect("ExecutorStart_hook: expected plannedstmt not null");
            assert!(
                !qd.sourceText.is_null(),
                "ExecutorStart_hook: expected sourceText not null"
            );

            let details = unsafe { query_desc_offsets(query) };
            log_event("ExecutorStart_hook", "start", &details);
            if let Some(next) = unsafe { HOOK_EXECUTOR_START } {
                unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| next(query, eflags)) };
            } else {
                unsafe { pg_sys::standard_ExecutorStart(query, eflags) };
            }
            log_event("ExecutorStart_hook", "end", "");
        }
    }

    #[allow(dead_code)]
    static mut HOOK_EXPLAIN_ONE_QUERY: pg_sys::ExplainOneQuery_hook_type = None;
    #[cfg(any(feature = "pg17", feature = "pg18", feature = "pg19"))]
    unsafe {
        HOOK_EXPLAIN_ONE_QUERY = pg_sys::ExplainOneQuery_hook;
        pg_sys::ExplainOneQuery_hook = Some(explain_one_query_hook);

        #[pgrx::pg_guard]
        unsafe extern "C-unwind" fn explain_one_query_hook(
            q: *mut pg_sys::Query,
            co: i32,
            ic: *mut pg_sys::IntoClause,
            es: *mut pg_sys::ExplainState,
            qs: *const ffi::c_char,
            pl: pg_sys::ParamListInfo,
            qe: *mut pg_sys::QueryEnvironment,
        ) {
            let details = unsafe { query_offsets(q, qs) };
            log_event("ExplainOneQuery_hook", "start", &details);
            if let Some(next) = unsafe { HOOK_EXPLAIN_ONE_QUERY } {
                unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| next(q, co, ic, es, qs, pl, qe)) };
            } else {
                #[cfg(any(feature = "pg17", feature = "pg18", feature = "pg19"))]
                unsafe {
                    pg_sys::standard_ExplainOneQuery(q, co, ic, es, qs, pl, qe);
                }

                #[cfg(not(any(feature = "pg17", feature = "pg18", feature = "pg19")))]
                unreachable!("explain_one_query_hook should only be registered on pg17+");
            }
            log_event("ExplainOneQuery_hook", "end", "");
        }
    }

    static mut HOOK_PLANNER: pg_sys::planner_hook_type = None;
    unsafe {
        HOOK_PLANNER = pg_sys::planner_hook;
        pg_sys::planner_hook = Some(planner_hook);

        cfg_select! {
            any(feature = "pg13", feature = "pg14", feature = "pg15", feature = "pg16", feature = "pg17", feature = "pg18") => {
                #[pgrx::pg_guard]
                unsafe extern "C-unwind" fn planner_hook(
                    q: *mut pg_sys::Query,
                    qs: *const ffi::c_char,
                    co: i32,
                    pl: pg_sys::ParamListInfo,
                ) -> *mut pg_sys::PlannedStmt {
                    let details = unsafe { query_offsets(q, qs) };
                    log_event("planner_hook", "start", &details);
                    let result = if let Some(next) = unsafe { HOOK_PLANNER } {
                        unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| next(q, qs, co, pl)) }
                    } else {
                        unsafe { pg_sys::standard_planner(q, qs, co, pl) }
                    };
                    log_event("planner_hook", "end", "");
                    result
                }
            }
            any(feature = "pg19") => {
                #[pgrx::pg_guard]
                unsafe extern "C-unwind" fn planner_hook(
                    q: *mut pg_sys::Query,
                    qs: *const ffi::c_char,
                    co: i32,
                    pl: pg_sys::ParamListInfo,
                    es: *mut pg_sys::ExplainState,
                ) -> *mut pg_sys::PlannedStmt {
                    let details = unsafe { query_offsets(q, qs) };
                    log_event("planner_hook", "start", &details);
                    let result = if let Some(next) = unsafe { HOOK_PLANNER } {
                        unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| next(q, qs, co, pl, es)) }
                    } else {
                        unsafe { pg_sys::standard_planner(q, qs, co, pl, es) }
                    };
                    log_event("planner_hook", "end", "");
                    result
                }
            }
        }
    }

    static mut HOOK_POST_PARSE_ANALYZE: pg_sys::post_parse_analyze_hook_type = None;
    unsafe {
        HOOK_POST_PARSE_ANALYZE = pg_sys::post_parse_analyze_hook;
        pg_sys::post_parse_analyze_hook = Some(post_parse_analyze_hook);

        cfg_select! {
            feature = "pg13" => {
                #[pgrx::pg_guard]
                unsafe extern "C-unwind" fn post_parse_analyze_hook(
                    pstate: *mut pg_sys::ParseState,
                    query: *mut pg_sys::Query,
                ) {
                    let details = unsafe { parse_state_query_offsets(pstate, query) };
                    log_event("post_parse_analyze_hook", "start", &details);
                    if let Some(next) = unsafe { HOOK_POST_PARSE_ANALYZE } {
                        unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| next(pstate, query)) };
                    }
                    log_event("post_parse_analyze_hook", "end", "");
                }
            }
            any(feature = "pg14", feature = "pg15", feature = "pg16", feature = "pg17", feature = "pg18") => {
                #[pgrx::pg_guard]
                unsafe extern "C-unwind" fn post_parse_analyze_hook(
                    pstate: *mut pg_sys::ParseState,
                    query: *mut pg_sys::Query,
                    jstate: *mut pg_sys::JumbleState,
                ) {
                    let details = unsafe { parse_state_query_offsets(pstate, query) };
                    log_event("post_parse_analyze_hook", "start", &details);
                    if let Some(next) = unsafe { HOOK_POST_PARSE_ANALYZE } {
                        unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| next(pstate, query, jstate)) };
                    }
                    log_event("post_parse_analyze_hook", "end", "");
                }
            }
            any(feature = "pg19") => {
                #[pgrx::pg_guard]
                unsafe extern "C-unwind" fn post_parse_analyze_hook(
                    pstate: *mut pg_sys::ParseState,
                    query: *mut pg_sys::Query,
                    jstate: *const pg_sys::JumbleState,
                ) {
                    let details = unsafe { parse_state_query_offsets(pstate, query) };
                    log_event("post_parse_analyze_hook", "start", &details);
                    if let Some(next) = unsafe { HOOK_POST_PARSE_ANALYZE } {
                        unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| next(pstate, query, jstate)) };
                    }
                    log_event("post_parse_analyze_hook", "end", "");
                }
            }
        }
    }

    static mut HOOK_PROCESS_UTILITY: pg_sys::ProcessUtility_hook_type = None;
    unsafe {
        HOOK_PROCESS_UTILITY = pg_sys::ProcessUtility_hook;
        pg_sys::ProcessUtility_hook = Some(process_utility_hook);

        cfg_select! {
            feature = "pg13" => {
                #[pgrx::pg_guard]
                unsafe extern "C-unwind" fn process_utility_hook(
                    ps: *mut pg_sys::PlannedStmt,
                    qs: *const ffi::c_char,
                    puc: pg_sys::ProcessUtilityContext::Type,
                    pl: pg_sys::ParamListInfo,
                    qe: *mut pg_sys::QueryEnvironment,
                    dr: *mut pg_sys::DestReceiver,
                    qc: *mut pg_sys::QueryCompletion,
                ) {
                    // Invariants guaranteed by PostgreSQL core:
                    // 1. `ps`: ProcessUtility() always wraps utility statements in a PlannedStmt.
                    // 2. `pstmt.utilityStmt`: The AST payload; utility execution requires an active utility node.
                    // 3. `qs`: Core Postgres enforces `Assert(queryString != NULL)` in ProcessUtility().
                    //
                    // If these assertions fail, investigate third-party extensions or custom backend code
                    // invoking ProcessUtility / standard_ProcessUtility directly with null pointers.
                    let pstmt = unsafe { ps.as_ref() }
                        .expect("ProcessUtility_hook: expected PlannedStmt not null");
                    unsafe { pstmt.utilityStmt.as_ref() }
                        .expect("ProcessUtility_hook: expected utilityStmt not null");
                    assert!(
                        !qs.is_null(),
                        "ProcessUtility_hook: expected queryString not null"
                    );

                    let details = unsafe { planned_stmt_offsets(ps, qs) };
                    log_event("ProcessUtility_hook", "start", &details);
                    if let Some(next) = unsafe { HOOK_PROCESS_UTILITY } {
                        unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| next(ps, qs, puc, pl, qe, dr, qc)) };
                    } else {
                        unsafe { pg_sys::standard_ProcessUtility(ps, qs, puc, pl, qe, dr, qc) };
                    }
                    log_event("ProcessUtility_hook", "end", "");
                }
            }
            any(feature = "pg14", feature = "pg15", feature = "pg16", feature = "pg17", feature = "pg18", feature = "pg19") => {
                #[allow(clippy::too_many_arguments)]
                #[pgrx::pg_guard]
                unsafe extern "C-unwind" fn process_utility_hook(
                    ps: *mut pg_sys::PlannedStmt,
                    qs: *const ffi::c_char,
                    ro: bool,
                    puc: pg_sys::ProcessUtilityContext::Type,
                    pl: pg_sys::ParamListInfo,
                    qe: *mut pg_sys::QueryEnvironment,
                    dr: *mut pg_sys::DestReceiver,
                    qc: *mut pg_sys::QueryCompletion,
                ) {
                    // Invariants guaranteed by PostgreSQL core:
                    // 1. `ps`: ProcessUtility() always wraps utility statements in a PlannedStmt.
                    // 2. `pstmt.utilityStmt`: The AST payload; utility execution requires an active utility node.
                    // 3. `qs`: Core Postgres enforces `Assert(queryString != NULL)` in ProcessUtility().
                    //
                    // If any of these assertions fail, investigate third-party extensions or custom backend code
                    // invoking ProcessUtility / standard_ProcessUtility directly with null pointers.
                    let pstmt = unsafe { ps.as_ref() }
                        .expect("ProcessUtility_hook: expected PlannedStmt not null");
                    unsafe { pstmt.utilityStmt.as_ref() }
                        .expect("ProcessUtility_hook: expected utilityStmt not null");
                    assert!(
                        !qs.is_null(),
                        "ProcessUtility_hook: expected queryString not null"
                    );

                    let details = unsafe { planned_stmt_offsets(ps, qs) };
                    log_event("ProcessUtility_hook", "start", &details);
                    if let Some(next) = unsafe { HOOK_PROCESS_UTILITY } {
                        unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| next(ps, qs, ro, puc, pl, qe, dr, qc)) };
                    } else {
                        unsafe { pg_sys::standard_ProcessUtility(ps, qs, ro, puc, pl, qe, dr, qc) };
                    }
                    log_event("ProcessUtility_hook", "end", "");
                }
            }
        }
    }

    unsafe {
        pg_sys::RegisterSubXactCallback(Some(subxact_callback), ptr::null_mut());

        #[pgrx::pg_guard]
        unsafe extern "C-unwind" fn subxact_callback(
            event: pg_sys::SubXactEvent::Type,
            sub_id: pg_sys::SubTransactionId,
            parent_sub_id: pg_sys::SubTransactionId,
            _arg: pgrx::void_mut_ptr,
        ) {
            use pg_sys::SubXactEvent::*;
            let name = match event {
                SUBXACT_EVENT_START_SUB => "START_SUB",
                SUBXACT_EVENT_COMMIT_SUB => "COMMIT_SUB",
                SUBXACT_EVENT_ABORT_SUB => "ABORT_SUB",
                _ => "OTHER_SUB",
            };
            log_event(
                "subxact_callback",
                name,
                &format!("sub_id={sub_id} parent_sub_id={parent_sub_id}"),
            );
        }
    }

    unsafe {
        pg_sys::RegisterXactCallback(Some(xact_callback), ptr::null_mut());

        #[pgrx::pg_guard]
        unsafe extern "C-unwind" fn xact_callback(
            event: pg_sys::XactEvent::Type,
            _arg: pgrx::void_mut_ptr,
        ) {
            use pg_sys::XactEvent::*;
            let name = match event {
                XACT_EVENT_ABORT => "ABORT",
                XACT_EVENT_COMMIT => "COMMIT",
                XACT_EVENT_PARALLEL_ABORT => "PARALLEL_ABORT",
                XACT_EVENT_PARALLEL_COMMIT => "PARALLEL_COMMIT",
                XACT_EVENT_PARALLEL_PRE_COMMIT => "PARALLEL_PRE_COMMIT",
                XACT_EVENT_PRE_COMMIT => "PRE_COMMIT",
                XACT_EVENT_PRE_PREPARE => "PRE_PREPARE",
                XACT_EVENT_PREPARE => "PREPARE",
                _ => "OTHER",
            };
            log_event("xact_callback", name, "");
        }
    }
}

unsafe fn query_desc_offsets(query: *mut pg_sys::QueryDesc) -> String {
    let qd = unsafe { query.as_ref() };
    let offsets = format_offsets(
        qd.and_then(|q| unsafe { q.plannedstmt.as_ref() })
            .map(|p| (p.stmt_location, p.stmt_len)),
        qd.and_then(|q| {
            (!q.sourceText.is_null())
                .then(|| unsafe { ffi::CStr::from_ptr(q.sourceText).to_str().ok() })
        })
        .flatten(),
    );
    if offsets.is_empty() {
        format!("qd={query:p}")
    } else {
        format!("qd={query:p} {offsets}")
    }
}

unsafe fn planned_stmt_offsets(ps: *mut pg_sys::PlannedStmt, qs: *const ffi::c_char) -> String {
    format_offsets(
        unsafe { ps.as_ref() }.map(|p| (p.stmt_location, p.stmt_len)),
        (!qs.is_null())
            .then(|| unsafe { ffi::CStr::from_ptr(qs).to_str().ok() })
            .flatten(),
    )
}

unsafe fn query_offsets(q: *mut pg_sys::Query, qs: *const ffi::c_char) -> String {
    format_offsets(
        unsafe { q.as_ref() }.map(|query| (query.stmt_location, query.stmt_len)),
        (!qs.is_null())
            .then(|| unsafe { ffi::CStr::from_ptr(qs).to_str().ok() })
            .flatten(),
    )
}

unsafe fn parse_state_query_offsets(
    pstate: *mut pg_sys::ParseState,
    query: *mut pg_sys::Query,
) -> String {
    format_offsets(
        unsafe { query.as_ref() }.map(|q| (q.stmt_location, q.stmt_len)),
        unsafe { pstate.as_ref() }
            .and_then(|p| {
                (!p.p_sourcetext.is_null())
                    .then(|| unsafe { ffi::CStr::from_ptr(p.p_sourcetext).to_str().ok() })
            })
            .flatten(),
    )
}

fn format_offsets(loc_len: Option<(i32, i32)>, sql: Option<&str>) -> String {
    match (loc_len, sql) {
        (Some((loc, len)), Some(sql)) => format!("loc={loc} len={len} sql={sql:?}"),
        (Some((loc, len)), None) => format!("loc={loc} len={len}"),
        (None, Some(sql)) => format!("sql={sql:?}"),
        (None, None) => String::new(),
    }
}

fn log_event(hook_name: &str, phase: &str, details: &str) {
    let data = unsafe { ffi::CStr::from_ptr(pg_sys::DataDir) };
    let next = SEQUENCE_COUNTER.fetch_add(1, Ordering::SeqCst);
    let pid = unsafe { pg_sys::MyProcPid };
    let tx_state = unsafe { pg_sys::IsTransactionState() };
    let tx_block = unsafe { pg_sys::IsTransactionBlock() };
    let tx_aborted = unsafe { pg_sys::IsAbortedTransactionBlockState() };
    let tx_sub = unsafe { pg_sys::IsSubTransaction() };
    let tx_subxid = unsafe { pg_sys::GetCurrentSubTransactionId() };
    let dqs = unsafe {
        let ptr = pg_sys::debug_query_string;
        if ptr.is_null() {
            String::new()
        } else {
            format!("{:?}", ffi::CStr::from_ptr(ptr).to_string_lossy().as_ref())
        }
    };
    let filename = GUC_TRACE_FILE
        .get()
        .as_deref()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "default.tsv".to_string());
    let filepath = path::Path::new(&data.to_string_lossy().into_owned()).join(filename);

    if let Ok(mut file) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&filepath)
    {
        // Format the line first for an atomic write; `writeln!` does not.
        let line = format!(
            "{pid}\t{next}\t{hook_name}\t{phase}\t{tx_state}\t{tx_block}\t{tx_aborted}\t{tx_sub}\t{tx_subxid}\t{dqs}\t{details}\n"
        );
        if let Ok(n) = file.write(line.as_bytes()) {
            assert_eq!(n, line.len());
        }
    }
}

#[cfg(test)]
pub mod pg_test {
    pub fn setup(_attributes: Vec<&str>) {}
    pub fn teardown() {}

    #[must_use]
    pub fn postgresql_conf_options() -> Vec<&'static str> {
        vec![
            "shared_preload_libraries = 'behavior'",
            "log_statement = 'all'",
            "max_prepared_transactions = 5",
        ]
    }
}
