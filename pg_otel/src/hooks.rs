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
use pgrx::bgworkers::BackgroundWorker;
use pgrx::pg_sys;
use std::{ffi, ptr, time};

#[allow(clippy::missing_safety_doc)]
pub fn install() {
    debug_assert!(crate::assert_postmaster_startup());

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
        let is_worker = unsafe { !pg_sys::MyBgworkerEntry.is_null() };
        let is_exporter = is_worker && BackgroundWorker::get_extra() == "E";
        let export_logs = !is_exporter && !edata.is_null() && crate::config::export_logs();

        let event = (!is_exporter)
            .then(|| crate::execution::emit_log(edata))
            .flatten();
        let now = (export_logs || event.is_some()).then(time::SystemTime::now);
        if let (Some(now), Some(event)) = (now, event) {
            crate::tracing::record(now, event);
        }

        unsafe {
            if let Some(next) = HOOK_EMIT_LOG {
                pg_sys::ffi::pg_guard_ffi_boundary(|| next(edata));
            }
        }

        // Borrow edata after chained hooks so we observe any `output_to_server = false` mutation.
        if export_logs
            && let Some(now) = now
            && let Err(error) = crate::logging::record(now, unsafe { &*edata })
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
        let (call, event) = crate::execution::utility_enter(ps, qs);
        if let Some(event) = event {
            crate::tracing::record(time::SystemTime::now(), event);
        }

        unsafe {
            if let Some(next) = HOOK_PROCESS_UTILITY {
                pg_sys::ffi::pg_guard_ffi_boundary(|| next(ps, qs, ro, pc, pl, qe, dr, qc));
            } else {
                pg_sys::standard_ProcessUtility(ps, qs, ro, pc, pl, qe, dr, qc);
            }
        }

        // NOTE: An error during the above hooks jumps to the Postgres error handler and unwinds the
        // stack as a Rust panic. That is, this function stops executing, and does not make the
        // calls below. Transaction callbacks must cleanup anything produced above.
        if let Some(event) = call.leave(qs) {
            crate::tracing::record(time::SystemTime::now(), event);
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
                    crate::execution::subtransaction_abort(my_sub_id),
                );
            }
            SUBXACT_EVENT_COMMIT_SUB => {
                crate::execution::subtransaction_commit(my_sub_id, parent_sub_id);
            }
            _ => (),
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
                if let Some(event) = crate::execution::transaction_abort() {
                    crate::tracing::record(time::SystemTime::now(), event);
                }
            }
            XACT_EVENT_COMMIT | XACT_EVENT_PREPARE => {
                if let Some(event) = crate::execution::transaction_commit() {
                    crate::tracing::record(time::SystemTime::now(), event);
                }
            }
            _ => (),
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
        let (call, event) = crate::execution::executor_start_enter(qd);
        if let Some(event) = event {
            crate::tracing::record(time::SystemTime::now(), event);
        }

        if let Some(next) = unsafe { HOOK_EXECUTOR_START } {
            unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| next(qd, ef)) };
        } else {
            unsafe { pg_sys::standard_ExecutorStart(qd, ef) };
        }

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
                let call = crate::execution::executor_run_enter(qd, count);

                unsafe {
                    if let Some(next) = HOOK_EXECUTOR_RUN {
                        pg_sys::ffi::pg_guard_ffi_boundary(|| next(qd, direction, count, execute_once));
                    } else {
                        pg_sys::standard_ExecutorRun(qd, direction, count, execute_once);
                    }
                }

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
                let call = crate::execution::executor_run_enter(qd, count);

                unsafe {
                    if let Some(next) = HOOK_EXECUTOR_RUN {
                        pg_sys::ffi::pg_guard_ffi_boundary(|| next(qd, direction, count));
                    } else {
                        pg_sys::standard_ExecutorRun(qd, direction, count);
                    }
                }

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
        let call = crate::execution::executor_finish_enter(qd);

        if let Some(next) = unsafe { HOOK_EXECUTOR_FINISH } {
            unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| next(qd)) };
        } else {
            unsafe { pg_sys::standard_ExecutorFinish(qd) };
        }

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
        let call = crate::execution::executor_end_enter(qd);

        unsafe {
            if let Some(next) = HOOK_EXECUTOR_END {
                pg_sys::ffi::pg_guard_ffi_boundary(|| next(qd));
            } else {
                pg_sys::standard_ExecutorEnd(qd);
            }
        }

        if let Some(event) = call.leave(qd) {
            crate::tracing::record(time::SystemTime::now(), event);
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
        flinfo: *mut pg_sys::FmgrInfo,
        arg: *mut pg_sys::Datum,
    ) {
        match event {
            pg_sys::FmgrHookEventType::FHET_START => {
                crate::execution::routine_start(flinfo);
                unsafe {
                    if let Some(next) = HOOK_FMGR {
                        pg_sys::ffi::pg_guard_ffi_boundary(|| next(event, flinfo, arg));
                    }
                }
            }
            pg_sys::FmgrHookEventType::FHET_END | pg_sys::FmgrHookEventType::FHET_ABORT => {
                unsafe {
                    if let Some(next) = HOOK_FMGR {
                        pg_sys::ffi::pg_guard_ffi_boundary(|| next(event, flinfo, arg));
                    }
                }
                crate::execution::routine_end(flinfo);
            }
            _ => unsafe {
                if let Some(next) = HOOK_FMGR {
                    pg_sys::ffi::pg_guard_ffi_boundary(|| next(event, flinfo, arg));
                }
            },
        }
    }
}
