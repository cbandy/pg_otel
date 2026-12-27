// SPDX-License-Identifier: MIT

//! Interception layer for PostgreSQL backend hooks and callbacks.
//!
//! # Architecture & Responsibilities
//!
//! PostgreSQL exposes extension hook points via global function pointers and callback registries.
//! Extensions must cooperate: each hook point is intercepted at most once per process and must call
//! any previously registered hook.
//!
//! This module is intended to manage all the hooks for this crate. A single hook function is
//! registered for each PostgreSQL lifecycle event and calls other modules as needed.
//!
//! # FFI, Safety, and Boundary Protection
//!
//! - **Entry Point Guards**: Every hook is called directly by PostgreSQL through the C ABI
//!   `extern "C-unwind"` and must be annotated with `#[pgrx::pg_guard]` to ensure Rust panics don't
//!   unwind across C ABI frames.
//! - **Chaining Boundaries**: When chaining to downstream C hooks, calls must be wrapped in
//!   `pg_sys::ffi::pg_guard_ffi_boundary` to interact correctly with PostgreSQL error recovery.
//!
//! # Aliasing Rules Across Postgres Calls
//!
//! Hook arguments arrive as raw C pointers. Downstream hooks and PostgreSQL internals are C code
//! that may inspect or mutate these structures. Holding an active immutable Rust reference across
//! a call into those functions violates Rust aliasing rules. Therefore, all pre-chain reads must
//! end before invoking downstream hooks, and post-chain reads must re-borrow from the raw pointer
//! to observe any mutations made downstream.

use crate::PG_OTEL_LIBRARY;
use pgrx::pg_sys;
use std::{ffi, ptr, time};

#[allow(clippy::missing_safety_doc)]
pub fn install() {
    #[cfg(debug_assertions)]
    crate::assert_postmaster_startup();

    /// All logging in Postgres is initiated via the `elog` and `ereport` macros and processed by
    /// `EmitErrorReport`, which:
    /// (1) populates an `ErrorData` struct,
    /// (2) passes it to `emit_log_hook`, then
    /// (3) sends it to the logging collector or stderr.
    ///
    /// NOTE: The hook is **not** called when the `output_to_server` field is false.
    /// NOTE: The hook may **not** change the contents of `ErrorData` **except** to change `output_to_server` to false.
    ///
    /// - https://doxygen.postgresql.org/structErrorData.html
    /// - https://doxygen.postgresql.org/elog_8c.html
    ///
    /// # Safety
    ///
    /// This variable is assigned during Postmaster startup and inherited by every child process.
    static mut HOOK_EMIT_LOG: pg_sys::emit_log_hook_type = None;
    unsafe {
        HOOK_EMIT_LOG = pg_sys::emit_log_hook;
        pg_sys::emit_log_hook = Some(emit_log_hook);
    }

    /// Called by Postgres when a log message is not suppressed by parameter
    /// [`log_min_messages`](https://www.postgresql.org/docs/current/runtime-config-logging.html#GUC-LOG-MIN-MESSAGES).
    ///
    /// # Safety
    ///
    /// This is called by Postgres via C FFI and must have the `#[pgrx::pg_guard]` attribute.
    #[pgrx::pg_guard]
    unsafe extern "C-unwind" fn emit_log_hook(edata: *mut pg_sys::ErrorData) {
        // Chain and return early when logging from the exporter or edata is null.
        if crate::exporter::is_worker() || edata.is_null() {
            unsafe {
                if let Some(next) = HOOK_EMIT_LOG {
                    pg_sys::ffi::pg_guard_ffi_boundary(|| next(edata));
                }
            }
            return;
        }

        let export_logs = crate::config::export_logs();
        let (context, events) = crate::execution::emit_log_enter(unsafe { &*edata }, export_logs);
        let now = (export_logs || !events.is_empty()).then(time::SystemTime::now);
        if let Some(now) = now {
            for event in events {
                crate::tracing::record(now, event);
            }
        }

        unsafe {
            if let Some(next) = HOOK_EMIT_LOG {
                pg_sys::ffi::pg_guard_ffi_boundary(|| next(edata));
            }
        }

        // Borrow edata after chained hooks so we observe any `output_to_server = false` mutation.
        if export_logs
            && let Some(now) = now
            && let Some(record) = unsafe { edata.as_ref() }
            && let Err(error) = crate::logging::record(now, record, context.as_ref())
        {
            eprintln!("{PG_OTEL_LIBRARY}: unable to move log internally: {error}");
        }
    }

    static mut HOOK_PROCESS_UTILITY: pg_sys::ProcessUtility_hook_type = None;
    unsafe {
        HOOK_PROCESS_UTILITY = pg_sys::ProcessUtility_hook;
        pg_sys::ProcessUtility_hook = Some(process_utility_hook);
    }

    /// Intercepts utility statements in PostgreSQL.
    ///
    /// # Safety
    ///
    /// This is called by Postgres via C FFI and must have the `#[pgrx::pg_guard]` attribute.
    #[pgrx::pg_guard]
    #[allow(clippy::too_many_arguments)]
    unsafe extern "C-unwind" fn process_utility_hook(
        ps: *mut pg_sys::PlannedStmt,
        qs: *const ffi::c_char,
        ro: bool,
        pc: pg_sys::ProcessUtilityContext::Type,
        pl: pg_sys::ParamListInfo,
        qe: *mut pg_sys::QueryEnvironment,
        dr: *mut pg_sys::DestReceiver,
        qc: *mut pg_sys::QueryCompletion,
    ) {
        // Check for nulls here out of an abundance of caution.
        let (call, events) = crate::execution::utility_enter(
            unsafe { ps.as_ref() }
                .and_then(|pstmt| Some((pstmt, unsafe { pstmt.utilityStmt.as_ref() }?))),
            qs,
        );

        // Read the clock only when necessary.
        if !events.is_empty() {
            let now = time::SystemTime::now();
            for event in events {
                crate::tracing::record(now, event);
            }
        }

        unsafe {
            if let Some(next) = HOOK_PROCESS_UTILITY {
                pg_sys::ffi::pg_guard_ffi_boundary(|| next(ps, qs, ro, pc, pl, qe, dr, qc));
            } else {
                pg_sys::standard_ProcessUtility(ps, qs, ro, pc, pl, qe, dr, qc);
            }
        }

        // On error, `leave()` does not run so `emit_log_hook` and abort callbacks still see the
        // active frame for log correlation and cleanup.
        //
        // Re-read `ps` after chained hooks in case downstream code mutated it.
        if let Some(pstmt) = unsafe { ps.as_ref() } {
            let now = time::SystemTime::now();
            if let Some(event) = call.leave(pstmt, qs, now) {
                crate::tracing::record(now, event);
            }
        }
    }

    unsafe { pg_sys::RegisterSubXactCallback(Some(subxact_callback), ptr::null_mut()) };
    unsafe { pg_sys::RegisterXactCallback(Some(xact_callback), ptr::null_mut()) };

    /// Callback for subtransaction lifecycle events.
    ///
    /// # Safety
    ///
    /// This is called by Postgres via C FFI and must have the `#[pgrx::pg_guard]` attribute.
    #[pgrx::pg_guard]
    unsafe extern "C-unwind" fn subxact_callback(
        event: pg_sys::SubXactEvent::Type,
        my_sub_id: pg_sys::SubTransactionId,
        parent_sub_id: pg_sys::SubTransactionId,
        _arg: pgrx::void_mut_ptr,
    ) {
        use pg_sys::SubXactEvent::*;

        // NOTE: This does NOT check `export_traces` because these functions clean up anything
        // created by the start hooks.
        match event {
            SUBXACT_EVENT_ABORT_SUB => {
                crate::tracing::record(
                    time::SystemTime::now(),
                    crate::execution::subtransaction_abort(my_sub_id.into()),
                );
            }
            SUBXACT_EVENT_COMMIT_SUB => {
                crate::execution::subtransaction_commit(my_sub_id.into(), parent_sub_id.into());
            }
            SUBXACT_EVENT_START_SUB | SUBXACT_EVENT_PRE_COMMIT_SUB => (),
            _ => {
                debug_assert!(false, "unexpected SubXactEvent: {event}");
            }
        }
    }

    /// Callback for top-level transaction commit/abort lifecycle events.
    ///
    /// # Safety
    ///
    /// This is called by Postgres via C FFI and must have the `#[pgrx::pg_guard]` attribute.
    #[pgrx::pg_guard]
    unsafe extern "C-unwind" fn xact_callback(
        event: pg_sys::XactEvent::Type,
        _arg: pgrx::void_mut_ptr,
    ) {
        use pg_sys::XactEvent::*;

        // NOTE: This does NOT check `export_traces` because these functions clean up anything
        // created by the start hooks.
        match event {
            XACT_EVENT_ABORT | XACT_EVENT_PARALLEL_ABORT => {
                let now = time::SystemTime::now();
                if let Some(event) = crate::execution::transaction_abort(now) {
                    crate::tracing::record(now, event);
                }
            }
            XACT_EVENT_COMMIT | XACT_EVENT_PARALLEL_COMMIT | XACT_EVENT_PREPARE => {
                let now = time::SystemTime::now();
                if let Some(event) = crate::execution::transaction_commit(now) {
                    crate::tracing::record(now, event);
                }
            }
            XACT_EVENT_PRE_COMMIT | XACT_EVENT_PARALLEL_PRE_COMMIT | XACT_EVENT_PRE_PREPARE => (),
            _ => {
                debug_assert!(false, "unexpected XactEvent: {event}");
            }
        }
    }

    static mut HOOK_EXECUTOR_START: pg_sys::ExecutorStart_hook_type = None;
    unsafe {
        HOOK_EXECUTOR_START = pg_sys::ExecutorStart_hook;
        pg_sys::ExecutorStart_hook = Some(executor_start_hook);
    }

    /// Intercepts query executor start in PostgreSQL.
    ///
    /// # Safety
    ///
    /// This is called by Postgres via C FFI and must have the `#[pgrx::pg_guard]` attribute.
    #[pgrx::pg_guard]
    unsafe extern "C-unwind" fn executor_start_hook(qd: *mut pg_sys::QueryDesc, ef: i32) {
        // Check for nulls here out of an abundance of caution.
        let (call, events) = crate::execution::executor_start_enter(
            qd.into(),
            unsafe { qd.as_ref() }
                .and_then(|q| Some((unsafe { q.plannedstmt.as_ref() }?, q.sourceText))),
        );

        // Read the clock only when necessary.
        if !events.is_empty() {
            let now = time::SystemTime::now();
            for event in events {
                crate::tracing::record(now, event);
            }
        }

        if let Some(next) = unsafe { HOOK_EXECUTOR_START } {
            unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| next(qd, ef)) };
        } else {
            unsafe { pg_sys::standard_ExecutorStart(qd, ef) };
        }

        // On error, `leave()` does not run so `emit_log_hook` and abort callbacks still see the
        // active frame for log correlation and cleanup.
        call.leave();
    }

    static mut HOOK_EXECUTOR_RUN: pg_sys::ExecutorRun_hook_type = None;
    unsafe {
        HOOK_EXECUTOR_RUN = pg_sys::ExecutorRun_hook;
        pg_sys::ExecutorRun_hook = Some(executor_run_hook);
    }

    std::cfg_select! {
        any(feature = "pg15", feature = "pg16", feature = "pg17") => {
            /// Intercepts query executor run in PostgreSQL.
            ///
            /// # Safety
            ///
            /// This is called by Postgres via C FFI and must have the `#[pgrx::pg_guard]` attribute.
            #[pgrx::pg_guard]
            unsafe extern "C-unwind" fn executor_run_hook(
                qd: *mut pg_sys::QueryDesc,
                direction: pg_sys::ScanDirection::Type,
                count: u64,
                execute_once: bool,
            ) {
                let call = crate::execution::executor_run_enter(qd.into(), count);

                unsafe {
                    if let Some(next) = HOOK_EXECUTOR_RUN {
                        pg_sys::ffi::pg_guard_ffi_boundary(|| next(qd, direction, count, execute_once));
                    } else {
                        pg_sys::standard_ExecutorRun(qd, direction, count, execute_once);
                    }
                }

                // On error, `leave()` does not run so `emit_log_hook` and abort callbacks still see
                // the active frame for log correlation and cleanup.
                call.leave();
            }
        }
        _ => {
            /// Intercepts query executor run in PostgreSQL.
            ///
            /// # Safety
            ///
            /// This is called by Postgres via C FFI and must have the `#[pgrx::pg_guard]` attribute.
            #[pgrx::pg_guard]
            unsafe extern "C-unwind" fn executor_run_hook(
                qd: *mut pg_sys::QueryDesc,
                direction: pg_sys::ScanDirection::Type,
                count: u64,
            ) {
                let call = crate::execution::executor_run_enter(qd.into(), count);

                unsafe {
                    if let Some(next) = HOOK_EXECUTOR_RUN {
                        pg_sys::ffi::pg_guard_ffi_boundary(|| next(qd, direction, count));
                    } else {
                        pg_sys::standard_ExecutorRun(qd, direction, count);
                    }
                }

                // On error, `leave()` does not run so `emit_log_hook` and abort callbacks still see
                // the active frame for log correlation and cleanup.
                call.leave();
            }
        }
    }

    static mut HOOK_EXECUTOR_FINISH: pg_sys::ExecutorFinish_hook_type = None;
    unsafe {
        HOOK_EXECUTOR_FINISH = pg_sys::ExecutorFinish_hook;
        pg_sys::ExecutorFinish_hook = Some(executor_finish_hook);
    }

    /// Intercepts query executor finish in PostgreSQL so `AFTER` triggers run under the enclosing
    /// statement call frame.
    ///
    /// # Safety
    ///
    /// This is called by Postgres via C FFI and must have the `#[pgrx::pg_guard]` attribute.
    #[pgrx::pg_guard]
    unsafe extern "C-unwind" fn executor_finish_hook(qd: *mut pg_sys::QueryDesc) {
        let call = crate::execution::executor_finish_enter(qd.into());

        if let Some(next) = unsafe { HOOK_EXECUTOR_FINISH } {
            unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| next(qd)) };
        } else {
            unsafe { pg_sys::standard_ExecutorFinish(qd) };
        }

        // On error, `leave()` does not run so `emit_log_hook` and abort callbacks still see the
        // active frame for log correlation and cleanup.
        call.leave();
    }

    static mut HOOK_EXECUTOR_END: pg_sys::ExecutorEnd_hook_type = None;
    unsafe {
        HOOK_EXECUTOR_END = pg_sys::ExecutorEnd_hook;
        pg_sys::ExecutorEnd_hook = Some(executor_end_hook);
    }

    /// Intercepts query executor end in PostgreSQL.
    ///
    /// # Safety
    ///
    /// This is called by Postgres via C FFI and must have the `#[pgrx::pg_guard]` attribute.
    #[pgrx::pg_guard]
    unsafe extern "C-unwind" fn executor_end_hook(qd: *mut pg_sys::QueryDesc) {
        let call = crate::execution::executor_end_enter(
            qd.into(),
            unsafe { qd.as_ref() }
                .and_then(|q| unsafe { q.plannedstmt.as_ref() })
                .map(|p| (p.stmt_location, p.stmt_len)),
        );

        unsafe {
            if let Some(next) = HOOK_EXECUTOR_END {
                pg_sys::ffi::pg_guard_ffi_boundary(|| next(qd));
            } else {
                pg_sys::standard_ExecutorEnd(qd);
            }
        }

        // On error, `leave()` does not run so `emit_log_hook` and abort callbacks still see the
        // active frame for log correlation and cleanup.
        if let Some(event) = call.leave() {
            let now = time::SystemTime::now();
            crate::tracing::record(now, event);
        }
    }

    static mut HOOK_PLANNER: pg_sys::planner_hook_type = None;
    unsafe {
        HOOK_PLANNER = pg_sys::planner_hook;
        pg_sys::planner_hook = Some(planner_hook);
    }

    std::cfg_select! {
        any(feature = "pg15", feature = "pg16", feature = "pg17", feature = "pg18") => {
            /// Intercepts query planning so SQL executed during constant-folding is excluded from
            /// client-level statement tracking and batch cursor advancement.
            ///
            /// # Safety
            ///
            /// This is called by Postgres via C FFI and must have the `#[pgrx::pg_guard]` attribute.
            #[pgrx::pg_guard]
            unsafe extern "C-unwind" fn planner_hook(
                pq: *mut pg_sys::Query,
                qs: *const ffi::c_char,
                co: i32,
                bp: pg_sys::ParamListInfo,
            ) -> *mut pg_sys::PlannedStmt {
                let _call = crate::execution::planner_enter();
                unsafe {
                    if let Some(next) = HOOK_PLANNER {
                        pg_sys::ffi::pg_guard_ffi_boundary(|| {
                            next(pq, qs, co, bp)
                        })
                    } else {
                        pg_sys::standard_planner(pq, qs, co, bp)
                    }
                }
            }
        }
        _ => {
            /// Intercepts query planning so SQL executed during constant-folding is excluded from
            /// client-level statement tracking and batch cursor advancement.
            ///
            /// # Safety
            ///
            /// This is called by Postgres via C FFI and must have the `#[pgrx::pg_guard]` attribute.
            #[pgrx::pg_guard]
            unsafe extern "C-unwind" fn planner_hook(
                pq: *mut pg_sys::Query,
                qs: *const ffi::c_char,
                co: i32,
                bp: pg_sys::ParamListInfo,
                es: *mut pg_sys::ExplainState,
            ) -> *mut pg_sys::PlannedStmt {
                let _call = crate::execution::planner_enter();
                unsafe {
                    if let Some(next) = HOOK_PLANNER {
                        pg_sys::ffi::pg_guard_ffi_boundary(|| {
                            next(pq, qs, co, bp, es)
                        })
                    } else {
                        pg_sys::standard_planner(pq, qs, co, bp, es)
                    }
                }
            }
        }
    }

    static mut HOOK_FMGR: pg_sys::fmgr_hook_type = None;
    unsafe {
        HOOK_FMGR = pg_sys::fmgr_hook;
        pg_sys::fmgr_hook = Some(fmgr_hook);
    }

    /// Intercepts function manager entry, exit, and error unwinds for routines executed via
    /// `fmgr_security_definer` (such as routines with per-function `SET` GUC parameters).
    ///
    /// # Safety
    ///
    /// This is called by Postgres via C FFI and must have the `#[pgrx::pg_guard]` attribute.
    #[pgrx::pg_guard]
    unsafe extern "C-unwind" fn fmgr_hook(
        event: pg_sys::FmgrHookEventType::Type,
        finfo: *mut pg_sys::FmgrInfo,
        arg: *mut pg_sys::Datum,
    ) {
        match event {
            pg_sys::FmgrHookEventType::FHET_START => {
                crate::execution::routine_start(finfo.into());
                unsafe {
                    if let Some(next) = HOOK_FMGR {
                        pg_sys::ffi::pg_guard_ffi_boundary(|| next(event, finfo, arg));
                    }
                }
            }
            pg_sys::FmgrHookEventType::FHET_END | pg_sys::FmgrHookEventType::FHET_ABORT => {
                unsafe {
                    if let Some(next) = HOOK_FMGR {
                        pg_sys::ffi::pg_guard_ffi_boundary(|| next(event, finfo, arg));
                    }
                }
                crate::execution::routine_end(finfo.into());
            }
            _ => {
                // All valid `FmgrHookEventType` variants are handled above.
                core::hint::cold_path();
                unsafe {
                    if let Some(next) = HOOK_FMGR {
                        pg_sys::ffi::pg_guard_ffi_boundary(|| next(event, finfo, arg));
                    }
                }
            }
        }
    }
}
