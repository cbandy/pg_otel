// SPDX-License-Identifier: MIT

//! PostgreSQL engine adapter translating backend hooks and GUCs into [`stack::Stack`] transitions.
//!
//! Delegates all context, parentage, link, call-stack, and budget logic to [`stack::Stack`] after
//! absorbing PostgreSQL quirks: multi-statement batch cursors, `QueryDesc` executor lifetimes,
//! transaction block phases, parallel-worker GUC propagation, and routine-local GUC values.
//!
//! # PostgreSQL Transaction Terminology
//!
//! - **aborted block** (`IsAbortedTransactionBlockState()`): `TBLOCK_ABORT` or `TBLOCK_SUBABORT`
//!   after an error inside an explicit block or savepoint. Exit statements (`COMMIT`, `ROLLBACK`,
//!   `PREPARE TRANSACTION`, `ROLLBACK TO`) still enter `ProcessUtility_hook`; any error raised
//!   during them unwinds via `longjmp` without firing `xact_callback` or `subxact_callback`.
//!
//! - **explicit vs. implicit block**: `IsTransactionBlock()` is `true` for both multi-statement
//!   implicit blocks (`TBLOCK_IMPLICIT_INPROGRESS`) and explicit `BEGIN`/`START` blocks (plus
//!   transient `TBLOCK_BEGIN` and ending states), whereas only `TBLOCK_INPROGRESS` transitions into
//!   a retained `TBLOCK_ABORT` on error.
//!
//! - **aborted-block teardown**: `TBLOCK_ABORT_END`; exiting `TBLOCK_ABORT` cleans up without
//!   firing `xact_callback` again, unlike `TBLOCK_SUBABORT_END`.
//!
//! - **chained transaction**: `AND CHAIN`; `xact_callback` fires before `AtEOXact_GUC()` resets
//!   GUCs; `IsTransactionState()` only becomes `true` again once the chained transaction enters
//!   `TRANS_INPROGRESS`.

mod batch;
mod stack;

// This intentionally does not import `logging`, `tracing`, or `otlp` so PostgreSQL lifecycle
// tracking stays decoupled from telemetry emission; the `hooks` module routes `Event` values to
// `tracing::record` and log correlation contexts to `logging::record`.
pub use self::stack::{Aborted, EndedSpan, StatementContext, StatementId, TransactionContext};
use self::stack::{Callers, Policy, Stack};
use crate::context::{Headers, SpanContext};
use core::cell::{Cell, RefCell};
use pgrx::pg_sys::{self, PgNode};
use std::{ffi, ptr, time};

/// Transaction block lifecycle phase tracked independently of telemetry export flags.
///
/// Updated unconditionally on top-level `TransactionStmt` boundaries so GUC toggles mid-transaction,
/// failed `BEGIN` statements, aborted-block `ROLLBACK TO` errors, and post-`AtEOXact_GUC` chained
/// transactions remain synchronized with PostgreSQL's `TransactionState->blockState`.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum BlockPhase {
    /// No active explicit transaction block; `TBLOCK_DEFAULT`, `TBLOCK_STARTED`, or
    /// `TBLOCK_IMPLICIT_INPROGRESS`.
    #[default]
    Implicit,
    /// Inside `BEGIN` or `START TRANSACTION` execution before `standard_ProcessUtility` returns.
    /// An abort here `TBLOCK_BEGIN` returns PostgreSQL to `TBLOCK_DEFAULT`, not `TBLOCK_ABORT`.
    Beginning { was_in_block: bool },
    /// Explicit transaction block started by `AND CHAIN`, holding the boundary timestamp until
    /// the first post-`AtEOXact_GUC` hook starts the chained transaction.
    Chained(time::SystemTime),
    /// Inside an active explicit transaction block; `TBLOCK_INPROGRESS`, `TBLOCK_ABORT`, or
    /// subtransactions.
    Explicit,
    /// Inside or awaiting completion of `COMMIT` or `PREPARE TRANSACTION`.
    Committing { chain: bool },
    /// Inside or awaiting completion of `ROLLBACK` (or `COMMIT`/`PREPARE` in an aborted block).
    RollingBack { chain: bool },
}

impl BlockPhase {
    fn enter_begin(&mut self) {
        if matches!(self, Self::Implicit) {
            *self = Self::Beginning {
                was_in_block: unsafe { pg_sys::IsTransactionBlock() },
            };
        }
    }

    fn leave_begin(&mut self) {
        if matches!(self, Self::Beginning { .. }) {
            *self = Self::Explicit;
        }
    }

    fn enter_commit(&mut self, chain: bool) {
        if unsafe { pg_sys::IsAbortedTransactionBlockState() } {
            *self = Self::RollingBack { chain };
        } else {
            *self = Self::Committing { chain };
        }
    }

    fn enter_prepare(&mut self) {
        self.enter_commit(false);
    }

    fn enter_rollback(&mut self, chain: bool) {
        *self = Self::RollingBack { chain };
    }

    fn is_rolling_back(&self) -> bool {
        matches!(self, Self::RollingBack { .. })
    }

    /// Called on normal return from `ROLLBACK` or aborted-block `COMMIT` / `PREPARE`. Returns
    /// `true` if the transaction ended here, or `false` if `xact_callback` will run next.
    fn leave_rollback(&mut self, now: time::SystemTime) -> bool {
        // Distinguish `TBLOCK_ABORT_END` from `TBLOCK_SUBABORT_END` and active states:
        //
        // - `TBLOCK_ABORT_PENDING`, `TBLOCK_SUBABORT_PENDING`, and `TBLOCK_STARTED` (rollback
        //   outside a block) have `IsTransactionState() == true` and will fire `xact_callback`.
        //
        // - `TBLOCK_SUBABORT_END` has `IsTransactionState() == false` (for the failed
        //   subtransaction) but `IsSubTransaction() == true`; PostgreSQL unwinds it into the
        //   parent and still fires `xact_callback(ABORT)`.
        //
        // - Only `TBLOCK_ABORT_END` has `!IsTransactionState() && !IsSubTransaction()`, meaning the
        //   top-level transaction already aborted and Postgres will not fire `xact_callback` again;
        //   finish immediately.
        if unsafe { pg_sys::IsTransactionState() } || unsafe { pg_sys::IsSubTransaction() } {
            false
        } else if matches!(self, Self::RollingBack { chain: true }) {
            *self = Self::Chained(now);
            true
        } else {
            *self = Self::Implicit;
            true
        }
    }

    /// Called when `xact_callback` reports a top-level transaction abort; returns `true` if the
    /// explicit block stays open awaiting `ROLLBACK`/`COMMIT`, or `false` if it ended.
    fn on_abort(&mut self, now: time::SystemTime) -> bool {
        // When aborting an explicit or chained transaction while in a transaction block,
        // the transaction will stay open in `TBLOCK_ABORT` awaiting `ROLLBACK`/`COMMIT`.
        if matches!(self, Self::Explicit | Self::Chained(_))
            && unsafe { pg_sys::IsTransactionBlock() }
        {
            *self = Self::Explicit;
            true
        } else if matches!(self, Self::RollingBack { chain: true }) {
            *self = Self::Chained(now);
            false
        } else {
            *self = Self::Implicit;
            false
        }
    }

    /// Called when `xact_callback` says the top-level transaction is successful.
    fn on_commit(&mut self, now: time::SystemTime) {
        if matches!(self, Self::Committing { chain: true }) {
            *self = Self::Chained(now)
        } else {
            *self = Self::Implicit
        }
    }

    /// Called when a utility statement unwinds via `longjmp`.
    fn on_unwind(&mut self) {
        // When `COMMIT`, `ROLLBACK`, or `PREPARE` is unwinding while in an aborted block, no
        // `xact_callback` will follow, so transition now.
        if self.is_ending() && unsafe { pg_sys::IsAbortedTransactionBlockState() } {
            *self = Self::Explicit;
        }
    }

    fn take_chain_start(&mut self) -> Option<time::SystemTime> {
        // Do not start the chained transaction until the backend has entered `TRANS_INPROGRESS`
        // (strictly after `AtEOXact_GUC()` finishes); otherwise a `LOG`/`DEBUG` message emitted
        // during `CommitTransaction()` / `AbortTransaction()` post-callback cleanup would sample
        // pre-reset GUCs.
        if let Self::Chained(at) = *self
            && !pgrx::IsParallelWorker!()
            && unsafe { pg_sys::IsTransactionState() }
        {
            *self = Self::Explicit;
            Some(at)
        } else {
            None
        }
    }

    fn is_ending(&self) -> bool {
        matches!(self, Self::Committing { .. } | Self::RollingBack { .. })
    }

    fn in_transaction_block(&self) -> bool {
        match *self {
            Self::Beginning { was_in_block } => was_in_block,
            _ => unsafe { pg_sys::IsTransactionBlock() },
        }
    }
}

/// Classification of a started statement span, eliminating impossible flag combinations.
pub enum StatementKind {
    /// Top-level client statement (`SpanKind::Server`).
    Root { has_transaction: bool },
    /// Parallel worker execution (`SpanKind::Internal`; never starts a transaction span).
    Worker,
    /// Nested statement inside a routine or trigger (`SpanKind::Internal`).
    Child { is_trigger: bool },
}

/// Semantic PostgreSQL lifecycle event distilled from backend hooks for [`crate::tracing::record`].
pub enum Event {
    StatementStarted {
        id: StatementId,
        name: &'static str,
        kind: StatementKind,
        span: StatementContext,
    },
    StatementEnded {
        span: EndedSpan,
    },
    StatementsFinished(Vec<EndedSpan>),
    TransactionStarted {
        at: Option<time::SystemTime>,
    },
    TransactionEnded {
        finished: Vec<EndedSpan>,
        transaction: Option<TransactionContext>,
    },
    Aborted {
        aborted: Aborted,
        scope: AbortScope,
        sqlstate: Option<crate::SqlState>,
    },
}

/// Scope settled by an [`Event::Aborted`].
pub enum AbortScope {
    Subtransaction,
    TransactionRetained,
    TransactionEnded(Option<TransactionContext>),
}

/// Fixed-capacity stack buffer of lifecycle events emitted by a single hook invocation.
pub struct Events([Option<Event>; 2]);

impl Events {
    const EMPTY: Self = Self([None, None]);

    fn push(&mut self, event: impl Into<Option<Event>>) {
        let Some(event) = event.into() else { return };
        match &mut self.0 {
            [slot @ None, _] | [Some(_), slot @ None] => *slot = Some(event),
            [Some(_), Some(_)] => debug_assert!(false, "Events buffer overflow"),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0[0].is_none() && self.0[1].is_none()
    }
}

impl From<Option<Event>> for Events {
    fn from(event: Option<Event>) -> Self {
        Self([event, None])
    }
}

impl IntoIterator for Events {
    type Item = Event;
    type IntoIter = core::iter::Flatten<core::array::IntoIter<Option<Event>, 2>>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter().flatten()
    }
}

enum ExecutorLeave {
    Pop(StatementId),
    PopAndClearTraceContext(StatementId),
}

/// Call guard returned by [`executor_start_enter`], [`executor_run_enter`], and
/// [`executor_finish_enter`] tracking live executor hook frames across normal returns and
/// `longjmp` unwinds via `Drop`.
///
/// `Drop` intentionally only decrements `LIVE_EXECUTOR_CALLS`:
/// - `longjmp` unwinds keep call frames on `Stack` so abort callbacks can attribute the error.
/// - calling `set_config_option` during unwinding risks a secondary error (aborting the backend),
///   and `AtEOXact_GUC` / `AtEOSubXact_GUC` reverts the internal parallel GUC write anyway.
pub struct ExecutorCall {
    on_leave: Option<ExecutorLeave>,
}

impl Drop for ExecutorCall {
    fn drop(&mut self) {
        LIVE_EXECUTOR_CALLS.set(LIVE_EXECUTOR_CALLS.get().saturating_sub(1));
    }
}

impl ExecutorCall {
    fn enter(on_leave: Option<ExecutorLeave>) -> Self {
        LIVE_EXECUTOR_CALLS.set(LIVE_EXECUTOR_CALLS.get() + 1);
        Self { on_leave }
    }

    /// Pops the active executor call frame upon normal return from `ExecutorStart`, `ExecutorRun`,
    /// or `ExecutorFinish`.
    pub fn leave(self) {
        match self.on_leave {
            Some(ExecutorLeave::Pop(id)) => {
                BACKEND.with_borrow_mut(|b| b.context.pop_call(id));
            }
            Some(ExecutorLeave::PopAndClearTraceContext(id)) => {
                BACKEND.with_borrow_mut(|b| b.context.pop_call(id));
                crate::config::clear_trace_context();
            }
            None => {}
        }
    }
}

/// Opaque identity for a live executor invocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecutorId(usize);

impl core::convert::From<*mut pg_sys::QueryDesc> for ExecutorId {
    /// PostgreSQL allocates each `QueryDesc` with non-moving `palloc`, passes that same pointer
    /// across `ExecutorStart`, `ExecutorRun`, `ExecutorFinish`, and `ExecutorEnd`, and frees it
    /// afterward.
    fn from(qd: *mut pg_sys::QueryDesc) -> Self {
        Self(qd.addr())
    }
}

/// Opaque identity for an active routine invocation.
///
/// Recursive invocations may share an identity; `Stack::exit_routine` pops the innermost matching
/// entry via `rposition`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoutineId(usize);

impl core::convert::From<*mut pg_sys::FmgrInfo> for RoutineId {
    /// `fmgr_security_definer` allocates its cache once with non-moving `MemoryContextAllocZero`
    /// and passes `&fcache->flinfo` across `FHET_START`, `FHET_ABORT`, and `FHET_END`. Because the
    /// cache is reused across invocations at the same call site, recursive calls may share an
    /// address.
    fn from(fi: *mut pg_sys::FmgrInfo) -> Self {
        Self(fi.addr())
    }
}

/// Opaque subtransaction identifier passed from PostgreSQL's `GetCurrentSubTransactionId()`.
///
/// Must be unique and never reused within a top-level transaction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SubXactId(pg_sys::SubTransactionId);

impl core::convert::From<pg_sys::SubTransactionId> for SubXactId {
    fn from(id: pg_sys::SubTransactionId) -> Self {
        Self(id)
    }
}

impl SubXactId {
    /// Returns the active subtransaction identifier from PostgreSQL. Matches the values delivered
    /// to `SubXactCallback` and resets at each new top-level transaction.
    fn current() -> Self {
        Self(unsafe { pg_sys::GetCurrentSubTransactionId() })
    }
}

/// Call token returned by [`executor_end_enter`].
///
/// Intentionally does not implement `Drop`: `longjmp` unwinds must keep the active call frame on
/// `Stack` so `subtransaction_abort` and `transaction_abort` can attribute the error. Unlike
/// [`ExecutorCall`], this also does not track `LIVE_EXECUTOR_CALLS` because `ExecutorEnd` is
/// teardown only and is not expected to run nested SQL.
pub struct ExecutorEndCall {
    id: Option<StatementId>,
    advance: Option<(i32, i32)>,
}

impl ExecutorEndCall {
    /// Finalizes the executor entered by [`executor_start_enter`] after `ExecutorEnd` completes
    /// cleanly, and advances the multi-statement batch cursor when leaving a top-level executor.
    pub fn leave(self) -> Option<Event> {
        if let Some((stmt_location, stmt_len)) = self.advance {
            batch::advance(stmt_location, stmt_len);
        }
        let id = self.id?;
        BACKEND.with_borrow_mut(|b| {
            if let Some(pos) = b.executors.iter().rposition(|e| e.id == id) {
                b.executors.remove(pos);
            }
            let finished = b.context.finish_statement(id)?;
            finished.span.map(|span| Event::StatementEnded { span })
        })
    }
}

/// Call guard returned by [`planner_enter`] tracking live `planner_hook` frames across normal
/// returns and `longjmp` unwinds via `Drop`.
pub struct PlannerCall;

impl Drop for PlannerCall {
    fn drop(&mut self) {
        LIVE_PLANNER_CALLS.set(LIVE_PLANNER_CALLS.get().saturating_sub(1));
    }
}

/// Called from [`pg_sys::planner_hook`] before chaining downstream hooks.
pub fn planner_enter() -> PlannerCall {
    LIVE_PLANNER_CALLS.set(LIVE_PLANNER_CALLS.get() + 1);
    PlannerCall
}

/// Call guard returned by [`utility_enter`] tracking live `ProcessUtility_hook` frames across
/// normal returns and `longjmp` unwinds via `Drop`.
pub struct UtilityCall {
    is_top_level: bool,
    on_leave: Option<UtilityLeave>,
}

impl Drop for UtilityCall {
    fn drop(&mut self) {
        LIVE_UTILITY_CALLS.set(LIVE_UTILITY_CALLS.get().saturating_sub(1));

        // `Some` when `leave()` did not run due to a panic, meaning this `drop` is unwinding.
        //
        // Borrowing `BACKEND` is safe here because no borrow is held across the call to
        // `standard_ProcessUtility`.
        if self.on_leave.is_some() {
            BACKEND.with_borrow_mut(|b| b.block_phase.on_unwind());
        }
    }
}

impl UtilityCall {
    fn enter() -> Self {
        LIVE_UTILITY_CALLS.set(LIVE_UTILITY_CALLS.get() + 1);
        Self {
            is_top_level: false,
            on_leave: None,
        }
    }

    /// Finalizes a completed `ProcessUtility` invocation.
    pub fn leave(
        mut self,
        pstmt: &pg_sys::PlannedStmt,
        qs: *const ffi::c_char,
        now: time::SystemTime,
    ) -> Option<Event> {
        // `take()` disarms `Drop` so `on_unwind()` does not run after normal return.
        let event = match self.on_leave.take() {
            Some(UtilityLeave::Begin(Some(start_time))) => {
                let (in_call, wants_tx_caller) = BACKEND
                    .with_borrow(|b| (b.context.in_call(), b.context.wants_transaction_caller()));
                let caller = if !in_call && wants_tx_caller {
                    let sql = unsafe { cstr_to_bytes(qs) };
                    take_statement_caller(pstmt, sql)
                } else {
                    None
                };
                let policy = current_policy();

                BACKEND.with_borrow_mut(|b| {
                    b.block_phase.leave_begin();
                    let started = if !b.context.in_call() {
                        b.context.begin_transaction(caller, &policy)
                    } else {
                        false
                    };
                    started.then_some(Event::TransactionStarted {
                        at: Some(start_time),
                    })
                })
            }
            Some(UtilityLeave::Begin(None)) => {
                BACKEND.with_borrow_mut(|b| b.block_phase.leave_begin());
                None
            }
            Some(UtilityLeave::Rollback(id)) => BACKEND.with_borrow_mut(|b| {
                if b.block_phase.leave_rollback(now) {
                    let had_tx = b.context.has_transaction_state();
                    b.clear_transaction();
                    let (finished, transaction) = b.context.end_transaction();
                    (had_tx || id.is_some()).then_some(Event::TransactionEnded {
                        finished,
                        transaction,
                    })
                } else {
                    if let Some(id) = id {
                        // Pop now so `transaction_abort` puts it in `finished`, not `failed`.
                        b.context.pop_call(id);
                    }
                    None
                }
            }),
            Some(UtilityLeave::Statement(id)) => BACKEND.with_borrow_mut(|b| {
                let finished = b.context.finish_statement(id)?;
                finished.span.map(|span| Event::StatementEnded { span })
            }),
            Some(UtilityLeave::VarSet(_guard)) => None,
            Some(UtilityLeave::Commit) | None => None,
        };

        // Advance last so `Begin` still sees the prior statement's offset on PostgreSQL 18+.
        if self.is_top_level {
            batch::advance(pstmt.stmt_location, pstmt.stmt_len);
        }

        event
    }
}

enum UtilityLeave {
    /// Finish a top-level `BEGIN`/`START`; carries the entry timestamp when telemetry was enabled.
    Begin(Option<time::SystemTime>),
    /// Finish a top-level `COMMIT` or `PREPARE TRANSACTION` outside an aborted block.
    Commit,
    /// Finish a top-level `ROLLBACK`, or `COMMIT`/`PREPARE TRANSACTION` inside an aborted block;
    /// `Some` when telemetry was enabled on entry.
    Rollback(Option<StatementId>),
    /// Finish a utility statement with a frame on `Stack` (top-level or nested).
    Statement(StatementId),
    /// Finish a top-level `SET`/`RESET`.
    VarSet(crate::config::TraceContextWriteGuard),
}

/// Utility statement categories distinguished by [`utility_enter`].
enum UtilityKind {
    Begin,
    Commit { chain: bool },
    Prepare,
    Rollback { chain: bool },
    RollbackTo,
    VarSet,
    Other,
}

impl From<&pg_sys::Node> for UtilityKind {
    fn from(tree: &pg_sys::Node) -> Self {
        use pg_sys::{NodeTag, TransactionStmtKind::*};

        if tree.is_a(NodeTag::T_VariableSetStmt) {
            return Self::VarSet;
        }
        let Some(xact) = tree.try_as::<pg_sys::TransactionStmt>() else {
            return Self::Other;
        };
        match xact.kind {
            TRANS_STMT_BEGIN | TRANS_STMT_START => Self::Begin,

            // PostgreSQL allows only these four statements during an aborted block; see
            // `IsTransactionExitStmt()`.
            TRANS_STMT_COMMIT => Self::Commit { chain: xact.chain },
            TRANS_STMT_PREPARE => Self::Prepare,
            TRANS_STMT_ROLLBACK => Self::Rollback { chain: xact.chain },
            TRANS_STMT_ROLLBACK_TO => Self::RollbackTo,

            _ => Self::Other,
        }
    }
}

enum FrameMode {
    /// Top-level `COMMIT` / `ROLLBACK` / `PREPARE TRANSACTION`: disallows nested child spans,
    /// skips trigger detection, and uses an explicit name.
    TransactionEnd(&'static str),
    /// General utility statement (`DO`, `CALL`, DDL, cursors, `SAVEPOINT`, nested `COMMIT`).
    Utility,
    /// Executor query (`SELECT`, `INSERT`, `UPDATE`, `DELETE`, `MERGE`).
    Executor(ExecutorId),
}

struct ExecutorEntry {
    executor: ExecutorId,
    id: StatementId,
    /// `true` for unexecuted leader executors whose plan uses parallel workers (cleared on first
    /// `ExecutorRun`; always `false` in workers).
    parallel_mode: bool,
}

struct Backend {
    /// SQLSTATE of the most recent aborting error observed by [`emit_log_enter`] while tracing is
    /// enabled, awaiting settlement by `subtransaction_abort` or `transaction_abort`.
    pending_error: Option<crate::SqlState>,
    /// Current transaction block lifecycle phase.
    block_phase: BlockPhase,
    /// Active transaction, statement, call-stack, and routine-budget state.
    context: Stack,
    /// Live executor instances entered via `executor_start_enter` and awaiting `ExecutorEnd` or
    /// abort.
    executors: Vec<ExecutorEntry>,
}

impl Backend {
    const fn new() -> Self {
        Self {
            pending_error: None,
            block_phase: BlockPhase::Implicit,
            context: Stack::new(),
            executors: Vec::new(),
        }
    }

    fn clear_transaction(&mut self) {
        self.pending_error = None;
        self.executors.clear(); // retains capacity
    }

    fn is_top_level(&self) -> bool {
        !self.context.in_call() && !self.block_phase.is_ending() && !pgrx::IsParallelWorker!()
    }

    fn prune_executors(&mut self) {
        self.executors
            .retain(|entry| self.context.has_statement(entry.id));
    }
}

thread_local! {
    static BACKEND: RefCell<Backend> = const { RefCell::new(Backend::new()) };

    // These counters are separate from `BACKEND` so `Drop` during panic unwinding never collides
    // with a `RefCell` borrow.
    static LIVE_EXECUTOR_CALLS: Cell<usize> = const { Cell::new(0) };
    static LIVE_PLANNER_CALLS: Cell<usize> = const { Cell::new(0) };
    static LIVE_UTILITY_CALLS: Cell<usize> = const { Cell::new(0) };
}

/// Converts a nullable C string pointer into a borrowed byte slice without UTF-8 validation.
///
/// # Safety
///
/// When `ptr` is non-null, it must point to a valid, initialized, NUL-terminated C string that
/// outlives `'a` without concurrent mutation.
unsafe fn cstr_to_bytes<'a>(ptr: *const ffi::c_char) -> Option<&'a [u8]> {
    (!ptr.is_null()).then(|| unsafe { ffi::CStr::from_ptr(ptr) }.to_bytes())
}

fn nested_limit() -> u32 {
    crate::config::nested_statements_request().min(crate::config::nested_statements_max())
}

fn current_policy() -> Policy {
    let traces = crate::config::export_traces();
    Policy {
        trace_transactions: traces && crate::config::trace_transactions(),
        trace_statements: traces && crate::config::trace_statements(),
        trace_parallel_workers: traces && crate::config::trace_parallel_workers(),
        nested_limit: nested_limit(),
    }
}

fn operation_name(pstmt: &pg_sys::PlannedStmt) -> &'static str {
    match pstmt.commandType {
        pg_sys::CmdType::CMD_SELECT => "SELECT",
        pg_sys::CmdType::CMD_UPDATE => "UPDATE",
        pg_sys::CmdType::CMD_INSERT => "INSERT",
        pg_sys::CmdType::CMD_DELETE => "DELETE",
        pg_sys::CmdType::CMD_MERGE => "MERGE",
        pg_sys::CmdType::CMD_UTILITY if !pstmt.utilityStmt.is_null() => unsafe {
            ffi::CStr::from_ptr(pg_sys::GetCommandTagName(pg_sys::CreateCommandTag(
                pstmt.utilityStmt,
            )))
        }
        .to_str()
        .unwrap_or("UNKNOWN"),
        _ => "UNKNOWN",
    }
}

fn is_trigger_context() -> bool {
    // `pg_trigger_depth` is a SQL-callable (`PG_FUNCTION_ARGS`) C function that ignores its
    // `FunctionCallInfo` pointer and reads PostgreSQL's internal trigger nesting counter.
    unsafe { pg_sys::pg_trigger_depth(ptr::null_mut()).value() > 0 }
}

/// Extracts SQLCommenter headers for a bounded `PlannedStmt`.
fn extract_statement_headers<'a>(
    pstmt: &pg_sys::PlannedStmt,
    sql: &'a [u8],
    prefix_start: usize,
) -> Option<Headers<'a>> {
    // Top-level statements from the parser always have a non-negative `stmt_location`.
    let start = usize::try_from(pstmt.stmt_location).ok()?;

    // Slice as raw bytes before UTF-8 validation so invalid bytes in another statement of the
    // batch do not discard headers.
    let len = usize::try_from(pstmt.stmt_len).ok().filter(|&n| n > 0);
    let body = match len {
        Some(n) => start.checked_add(n).and_then(|end| sql.get(start..end)),
        None => sql.get(start..),
    }?;

    // Trailing comments (SQLCommenter) take precedence over leading comments.
    //
    // Since PostgreSQL 18, `PlannedStmt::stmt_location` points to the first SQL keyword.
    // Leading comments therefore reside at the tail of the area between the previous
    // statement's terminating delimiter (`prefix_start`) and `start`.
    std::cfg_select! {
        any(feature = "pg15", feature = "pg16", feature = "pg17") => {
            let _ = prefix_start;
            let body = core::str::from_utf8(body).ok()?;
            Headers::from_tail(body).or_else(|| Headers::from_head(body))
        }
        _ => {
            core::str::from_utf8(body)
                .ok()
                .and_then(Headers::from_tail)
                .or_else(|| {
                    let prefix = sql.get(prefix_start..start)?;
                    Headers::from_tail(core::str::from_utf8(prefix).ok()?)
                })
        }
    }
}

/// Resolves `C2` (statement caller) from optional comment headers, falling back to session GUCs.
///
/// Must be called outside any `BACKEND` borrow because `take_trace_context()` invokes `SetConfigOption`.
fn resolve_statement_caller(comment_headers: Option<Headers<'_>>) -> Option<SpanContext> {
    let guc_ctx = crate::config::take_trace_context();
    comment_headers
        .and_then(|h| SpanContext::try_from(h).ok())
        .or(guc_ctx)
}

/// Consumes any pending `C1` GUC outside any `BACKEND` borrow so an initial transaction
/// `SET LOCAL` attaches to `C1` rather than being consumed as `C2`.
fn take_transaction_caller(in_block: bool) -> Option<SpanContext> {
    if in_block && BACKEND.with_borrow(|b| b.context.wants_transaction_caller()) {
        crate::config::take_trace_context()
    } else {
        None
    }
}

/// Extracts incoming caller for a `BEGIN` statement whose `C1` is resolved on leave.
fn take_statement_caller(pstmt: &pg_sys::PlannedStmt, sql: Option<&[u8]>) -> Option<SpanContext> {
    let headers = sql
        .filter(|_| crate::config::sqlcommenter())
        .and_then(|s| extract_statement_headers(pstmt, s, batch::offset()));
    resolve_statement_caller(headers)
}

/// Extracts incoming callers for a top-level framed statement outside any `BACKEND` borrow.
fn take_statement_callers(
    in_block: bool,
    pstmt: &pg_sys::PlannedStmt,
    sql: Option<&[u8]>,
) -> Callers {
    Callers {
        transaction: take_transaction_caller(in_block),
        statement: take_statement_caller(pstmt, sql),
    }
}

/// Enters a framed statement (`ProcessUtility` or `ExecutorStart`), resolving incoming callers
/// outside any `BACKEND` borrow and constructing the corresponding lifecycle event.
fn enter_framed_statement(
    pstmt: &pg_sys::PlannedStmt,
    source_text: *const ffi::c_char,
    export_traces: bool,
    mode: FrameMode,
) -> (StatementId, Option<Event>) {
    let (is_root, in_block) = BACKEND.with_borrow(|b| {
        let is_root = !b.context.in_call();
        (is_root, is_root && b.block_phase.in_transaction_block())
    });
    let callers = if is_root {
        let sql = unsafe { cstr_to_bytes(source_text) };
        take_statement_callers(in_block, pstmt, sql)
    } else {
        Callers::default()
    };
    let policy = current_policy();
    let allow_nested = !matches!(mode, FrameMode::TransactionEnd(_));
    let entered = BACKEND.with_borrow_mut(|b| {
        let entered = b.context.enter_statement(
            SubXactId::current(),
            in_block,
            allow_nested,
            callers,
            &policy,
        );
        if let FrameMode::Executor(executor) = mode {
            b.executors.push(ExecutorEntry {
                executor,
                id: entered.id,
                parallel_mode: pstmt.parallelModeNeeded,
            });
        }
        entered
    });
    if !export_traces {
        return (entered.id, None);
    }

    let event = if let Some(span) = entered.span {
        let name = match mode {
            FrameMode::TransactionEnd(name) => name,
            _ => operation_name(pstmt),
        };
        let kind = if entered.is_root {
            StatementKind::Root {
                has_transaction: entered.has_transaction,
            }
        } else {
            StatementKind::Child {
                is_trigger: allow_nested && is_trigger_context(),
            }
        };
        Some(Event::StatementStarted {
            id: entered.id,
            name,
            kind,
            span,
        })
    } else if entered.is_root && entered.has_transaction {
        Some(Event::TransactionStarted { at: None })
    } else {
        None
    };
    (entered.id, event)
}

/// Evaluates `current_policy()` for a pending `AND CHAIN` after `AtEOXact_GUC()` has restored
/// session-level GUCs. Starts the chained `TRANSACTION` span if transaction tracing is enabled.
fn start_chained_transaction() -> Option<Event> {
    let started_at = BACKEND.with_borrow_mut(|b| b.block_phase.take_chain_start())?;

    if !(crate::config::export_logs() || crate::config::export_traces()) {
        return None;
    }

    let policy = current_policy();
    BACKEND.with_borrow_mut(|b| {
        (!b.context.in_call() && b.context.begin_transaction(None, &policy)).then_some(
            Event::TransactionStarted {
                at: Some(started_at),
            },
        )
    })
}

fn observe_error(record: &pg_sys::ErrorData, export_traces: bool) -> Option<Event> {
    // Parse, syntax, and planning errors fire `emit_log_hook` before any statement call opens,
    // so this may be the first traced event in an implicit transaction.
    if let Some(in_block) = BACKEND.with_borrow(|b| {
        b.is_top_level()
            .then(|| b.block_phase.in_transaction_block())
    }) {
        let policy = current_policy();
        let subxid = SubXactId::current();

        // Resolve `callers` before borrowing `BACKEND` mutably: `take_transaction_caller` borrows
        // `BACKEND` and `resolve_statement_caller` calls `SetConfigOption`, which may re-enter.
        let transaction = take_transaction_caller(in_block);
        let statement = batch::with_remainder(|remainder| {
            // Trim away leading and trailing semicolon U+003B and whitespace:
            //  - The start/cursor sits on the prior statement's delimiter.
            //  - SQLCommenter comments precede the terminating delimiter.
            //
            // After that, only trust a trailing comment when no internal semicolon remains.
            // This is a deliberately simple and conservative heuristic intended to:
            //  - prevent false positives (read comment of the wrong statement).
            //  - tolerate false negatives (ignore the comment of the right statement).
            let headers = remainder
                .filter(|_| crate::config::sqlcommenter())
                .and_then(|sql| core::str::from_utf8(sql).ok())
                .map(|s| s.trim_matches(|c: char| c == ';' || c.is_ascii_whitespace()))
                .and_then(|s| {
                    let tail = (!s.contains(';')).then(|| Headers::from_tail(s)).flatten();
                    tail.or_else(|| Headers::from_head(s))
                });
            resolve_statement_caller(headers)
        });
        let callers = Callers {
            transaction,
            statement,
        };

        BACKEND.with_borrow_mut(|b| {
            b.context
                .enter_unstarted_error(subxid, in_block, callers, &policy);
        });
    }

    // Keep recording `pending_error` for already-started spans even after `export_traces` is
    // turned off so a failed transaction or statement is not exported as successful.
    let has_tx_span = BACKEND.with_borrow_mut(|b| {
        if export_traces || b.context.has_active_span() {
            b.pending_error = Some(crate::SqlState(record.sqlerrcode));
        }
        b.context.has_transaction_span()
    });
    (export_traces && has_tx_span).then_some(Event::TransactionStarted { at: None })
}

/// Called from [`pg_sys::emit_log_hook`] before chaining downstream hooks.
///
/// Resolves incoming context for log correlation and records an unstarted error when an aborting
/// error arrives before `ExecutorStart` or `ProcessUtility` opens a call frame. Stores the error's
/// SQLSTATE in `pending_error` for settlement by [`subtransaction_abort`] or [`transaction_abort`].
/// Errors raised while already in `TBLOCK_ABORT` / `TBLOCK_SUBABORT` return log context only, since
/// PostgreSQL fires no abort callback and [`utility_enter`] ignores non-exit utilities there.
///
/// See `docs/postgres/errors.md` for the full PostgreSQL error path matrix.
pub fn emit_log_enter(
    record: &pg_sys::ErrorData,
    export_logs: bool,
) -> (Option<SpanContext>, Events) {
    use pg_sys::errcodes::PgSqlErrorCode;

    let is_error = record.elevel >= pg_sys::PGERROR as i32
        && record.sqlerrcode != PgSqlErrorCode::ERRCODE_SUCCESSFUL_COMPLETION as i32;

    let mut events = Events::EMPTY;
    if !(is_error && unsafe { pg_sys::IsAbortedTransactionBlockState() }) {
        events.push(start_chained_transaction());
        let export_traces = crate::config::export_traces();
        if is_error {
            if export_logs || export_traces {
                events.push(observe_error(record, export_traces));
            } else {
                // Keep recording `pending_error` for already-started spans even when both export
                // flags are off, without opening new scopes or consuming GUCs.
                BACKEND.with_borrow_mut(|b| {
                    if b.context.has_active_span() {
                        b.pending_error = Some(crate::SqlState(record.sqlerrcode));
                    }
                });
            }
        }
    }

    let context = export_logs
        .then(|| BACKEND.with_borrow(|b| b.context.current()))
        .flatten();
    (context, events)
}

/// Called from [`pg_sys::ProcessUtility_hook`] before downstream hooks.
pub fn utility_enter(
    stmt: Option<(&pg_sys::PlannedStmt, &pg_sys::Node)>,
    qs: *const ffi::c_char,
) -> (UtilityCall, Events) {
    let Some((pstmt, tree)) = stmt else {
        return (UtilityCall::enter(), Events::EMPTY);
    };

    let kind = UtilityKind::from(tree);
    let is_top_level = LIVE_EXECUTOR_CALLS.get() == 0
        && LIVE_PLANNER_CALLS.get() == 0
        && LIVE_UTILITY_CALLS.get() == 0
        && BACKEND.with_borrow(Backend::is_top_level);
    let is_worker = pgrx::IsParallelWorker!();
    let export_logs = crate::config::export_logs();
    let export_traces = crate::config::export_traces();
    let telemetry_on = export_logs || export_traces;

    let mut call = UtilityCall::enter();
    let mut events = if is_worker {
        Events::EMPTY
    } else {
        batch::enter_statement();
        Events::from(start_chained_transaction())
    };

    if !is_top_level {
        // Nested `SET`/`RESET` do not open statement spans. Skip opening a frame in an aborted
        // block because errors there fire no abort callback and would leak.
        if telemetry_on
            && !matches!(kind, UtilityKind::VarSet)
            && !unsafe { pg_sys::IsAbortedTransactionBlockState() }
        {
            let (id, event) = enter_framed_statement(pstmt, qs, export_traces, FrameMode::Utility);
            call.on_leave = Some(UtilityLeave::Statement(id));
            events.push(event);
        }
        return (call, events);
    }

    call.is_top_level = true;

    // Top-level `COMMIT` / `ROLLBACK` / `PREPARE TRANSACTION`: enter `Committing` or `RollingBack`
    // so deferred triggers do not open new frames and `transaction_abort()` ends the transaction
    // rather than retaining it.
    let mut enter_tx_end = |name: &'static str, is_rolling_back: bool| {
        let id = if telemetry_on {
            let (id, event) =
                enter_framed_statement(pstmt, qs, export_traces, FrameMode::TransactionEnd(name));
            events.push(event);
            Some(id)
        } else {
            // Telemetry is off, but transaction state may still need teardown (and any deferred
            // `TRANSACTION` context must resolve before `xact_callback` exports it).
            if BACKEND.with_borrow(|b| {
                b.context.has_transaction_state() && b.context.wants_transaction_caller()
            }) {
                let caller = crate::config::take_trace_context();
                BACKEND.with_borrow_mut(|b| b.context.resolve_deferred_transaction(caller));
            }
            None
        };
        call.on_leave = Some(if is_rolling_back {
            UtilityLeave::Rollback(id)
        } else {
            UtilityLeave::Commit
        });
    };

    match kind {
        // Explicit `BEGIN`/`START`: defer transitioning to `BlockPhase::Explicit` and opening the
        // `TRANSACTION` span until `UtilityCall::leave()` so a failing `BEGIN` (`TBLOCK_BEGIN`)
        // does not leak explicit block state, while keeping call depth at `0` so `SET LOCAL` can
        // still bind `C1`.
        UtilityKind::Begin => {
            let start_time = telemetry_on.then(time::SystemTime::now);
            BACKEND.with_borrow_mut(|b| b.block_phase.enter_begin());
            call.on_leave = Some(UtilityLeave::Begin(start_time));
        }

        UtilityKind::Commit { chain } => {
            let rolling_back = BACKEND.with_borrow_mut(|b| {
                b.block_phase.enter_commit(chain);
                b.block_phase.is_rolling_back()
            });
            enter_tx_end("COMMIT", rolling_back);
        }

        UtilityKind::Prepare => {
            let rolling_back = BACKEND.with_borrow_mut(|b| {
                b.block_phase.enter_prepare();
                b.block_phase.is_rolling_back()
            });
            enter_tx_end("PREPARE TRANSACTION", rolling_back);
        }

        UtilityKind::Rollback { chain } => {
            BACKEND.with_borrow_mut(|b| b.block_phase.enter_rollback(chain));
            enter_tx_end("ROLLBACK", true);
        }

        // `SET`/`RESET`: neither opens a statement span nor bumps call depth (so they can assign
        // trace context ahead of another statement).
        UtilityKind::VarSet => {
            call.on_leave = Some(UtilityLeave::VarSet(
                crate::config::allow_client_trace_context(),
            ));
        }

        // In an aborted block, `ROLLBACK TO` still enters `ProcessUtility_hook`. Skip opening a
        // frame because an error inside it fires no abort callback and would leak the frame; see
        // `docs/postgres/errors.md`.
        UtilityKind::RollbackTo | UtilityKind::Other => {
            if telemetry_on && !unsafe { pg_sys::IsAbortedTransactionBlockState() } {
                let (id, event) =
                    enter_framed_statement(pstmt, qs, export_traces, FrameMode::Utility);
                call.on_leave = Some(UtilityLeave::Statement(id));
                events.push(event);
            }
        }
    }

    (call, events)
}

fn executor_start_enter_worker(
    executor: ExecutorId,
    pstmt: &pg_sys::PlannedStmt,
) -> (ExecutorCall, Events) {
    let export_logs = crate::config::export_logs();
    let export_traces = crate::config::export_traces();
    let telemetry_on = export_logs || export_traces;
    if !telemetry_on {
        return (ExecutorCall::enter(None), Events::EMPTY);
    }

    let policy = current_policy();
    let (id, span) = BACKEND.with_borrow_mut(|b| {
        let leader = (!b.context.in_call())
            .then(crate::config::read_trace_context)
            .flatten();
        let (id, span) = b
            .context
            .enter_worker(SubXactId::current(), leader, &policy);
        b.executors.push(ExecutorEntry {
            executor,
            id,
            parallel_mode: false,
        });
        (id, span)
    });
    let event = span
        .filter(|_| export_traces)
        .map(|span| Event::StatementStarted {
            id,
            name: operation_name(pstmt),
            kind: StatementKind::Worker,
            span,
        });
    (
        ExecutorCall::enter(Some(ExecutorLeave::Pop(id))),
        Events::from(event),
    )
}

/// Called from [`pg_sys::ExecutorStart_hook`] before chaining downstream hooks.
///
/// Queries triggered during `COMMIT`/`ROLLBACK` teardown run under the enclosing transaction
/// control frame and leave without popping a statement frame.
pub fn executor_start_enter(
    executor: ExecutorId,
    query: Option<(&pg_sys::PlannedStmt, *const ffi::c_char)>,
) -> (ExecutorCall, Events) {
    let Some((pstmt, source_text)) = query else {
        return (ExecutorCall::enter(None), Events::EMPTY);
    };
    if pgrx::IsParallelWorker!() {
        return executor_start_enter_worker(executor, pstmt);
    }
    // Skip SQL executed during planner constant-folding so it does not open a spurious root span
    // or consume the outer query's incoming trace context.
    if LIVE_PLANNER_CALLS.get() != 0 {
        return (ExecutorCall::enter(None), Events::EMPTY);
    }

    batch::enter_statement();
    let mut events = Events::from(start_chained_transaction());
    let mut on_leave = None;

    let export_logs = crate::config::export_logs();
    let export_traces = crate::config::export_traces();
    let telemetry_on = export_logs || export_traces;
    let is_ending = BACKEND.with_borrow(|b| b.block_phase.is_ending());

    if telemetry_on && !is_ending {
        let (id, event) = enter_framed_statement(
            pstmt,
            source_text,
            export_traces,
            FrameMode::Executor(executor),
        );
        on_leave = Some(ExecutorLeave::Pop(id));
        events.push(event);
    }

    (ExecutorCall::enter(on_leave), events)
}

/// Called from [`pg_sys::ExecutorRun_hook`] before chaining downstream hooks.
///
/// Re-activates `executor`'s statement on the active call stack and, when entering a fresh parallel
/// leader run (`count == 0` outside parallel mode), publishes the active trace context to
/// `otel.traceparent` / `otel.tracestate` strictly for the duration of `standard_ExecutorRun`.
pub fn executor_run_enter(executor: ExecutorId, count: u64) -> ExecutorCall {
    let entry = BACKEND.with_borrow_mut(|b| {
        let entry = b.executors.iter_mut().rfind(|e| e.executor == executor)?;
        let id = entry.id;
        let publish_parallel = core::mem::take(&mut entry.parallel_mode)
            && count == 0
            && unsafe { !pg_sys::IsInParallelMode() };

        b.context.push_call(id, SubXactId::current()).then(|| {
            let parallel_ctx = publish_parallel.then(|| b.context.current()).flatten();
            (id, parallel_ctx)
        })
    });

    let Some((id, parallel_ctx)) = entry else {
        return ExecutorCall::enter(None);
    };

    if let Some(ctx) = &parallel_ctx {
        crate::config::set_trace_context(&ctx.w3c_traceparent(), &ctx.trace_state);
    }

    ExecutorCall::enter(Some(if parallel_ctx.is_some() {
        ExecutorLeave::PopAndClearTraceContext(id)
    } else {
        ExecutorLeave::Pop(id)
    }))
}

fn push_executor_call(executor: ExecutorId) -> Option<StatementId> {
    let subxid = SubXactId::current();
    BACKEND.with_borrow_mut(|b| {
        let entry = b.executors.iter().rfind(|e| e.executor == executor)?;
        let id = entry.id;
        b.context.push_call(id, subxid).then_some(id)
    })
}

/// Called from [`pg_sys::ExecutorFinish_hook`] before chaining downstream hooks.
pub fn executor_finish_enter(executor: ExecutorId) -> ExecutorCall {
    let on_leave = push_executor_call(executor).map(ExecutorLeave::Pop);
    ExecutorCall::enter(on_leave)
}

/// Called from [`pg_sys::ExecutorEnd_hook`] before chaining downstream hooks.
pub fn executor_end_enter(executor: ExecutorId, offsets: Option<(i32, i32)>) -> ExecutorEndCall {
    // Only top-level executors advance the batch cursor. Skip nested calls, parallel workers,
    // triggers, and transaction teardown.
    let advance = offsets.filter(|_| {
        !pgrx::IsParallelWorker!()
            && LIVE_EXECUTOR_CALLS.get() == 0
            && LIVE_PLANNER_CALLS.get() == 0
            && LIVE_UTILITY_CALLS.get() == 0
            && !is_trigger_context()
            && BACKEND.with_borrow(|b| !b.context.in_call() && !b.block_phase.is_ending())
    });

    // Push after checking `in_call()`, otherwise traced top-level executors would never advance.
    ExecutorEndCall {
        id: push_executor_call(executor),
        advance,
    }
}

/// Called from [`pg_sys::fmgr_hook`] on `FHET_START` to scope a routine's local nested-statement
/// limit without clobbering the enclosing statement's unused budget.
pub fn routine_start(id: RoutineId) {
    let subxid = SubXactId::current();
    let limit = nested_limit();
    BACKEND.with_borrow_mut(|b| b.context.enter_routine(id, subxid, limit));
}

/// Called from [`pg_sys::fmgr_hook`] on `FHET_END` and `FHET_ABORT` to return unspent budget to
/// the caller scope.
pub fn routine_end(id: RoutineId) {
    BACKEND.with_borrow_mut(|b| b.context.exit_routine(id));
}

/// Called unconditionally via [`pg_sys::RegisterSubXactCallback`] on subtransaction abort.
///
/// Unwinds active calls, routine budgets, and idle statements belonging to `my_sub_id`, while
/// keeping enclosing outer call frames and idle statements from ancestor subtransactions intact.
pub fn subtransaction_abort(my_sub_id: SubXactId) -> Event {
    BACKEND.with_borrow_mut(|b| {
        // Clear so a later abort does not reuse this SQLSTATE.
        let sqlstate = b.pending_error.take();
        let aborted = b.context.abort_subtransaction(my_sub_id);
        b.prune_executors();

        Event::Aborted {
            aborted,
            scope: AbortScope::Subtransaction,
            sqlstate,
        }
    })
}

/// Called unconditionally via [`pg_sys::RegisterSubXactCallback`] on subtransaction commit.
///
/// Reassigns statements, active calls, and routine budgets created in `my_sub_id` to
/// `parent_sub_id`.
pub fn subtransaction_commit(my_sub_id: SubXactId, parent_sub_id: SubXactId) {
    BACKEND.with_borrow_mut(|b| {
        b.context.reassign_subxid(my_sub_id, parent_sub_id);
    });
}

/// Called unconditionally via [`pg_sys::RegisterXactCallback`] on transaction commit or prepare.
///
/// Ignores internal commits triggered mid-procedure (`SPI_commit`) or by `VACUUM` while a
/// `ProcessUtility` call is live; otherwise returns the transaction-end lifecycle event after
/// resetting statement and transaction state (and arming deferred chaining on `COMMIT AND CHAIN`).
pub fn transaction_commit(now: time::SystemTime) -> Option<Event> {
    if LIVE_UTILITY_CALLS.get() > 0 {
        return None;
    }

    Some(BACKEND.with_borrow_mut(|b| {
        b.clear_transaction();
        b.block_phase.on_commit(now);
        let (finished, transaction) = b.context.end_transaction();
        Event::TransactionEnded {
            finished,
            transaction,
        }
    }))
}

/// Called unconditionally via [`pg_sys::RegisterXactCallback`] on transaction abort.
///
/// Ignores internal rollbacks triggered mid-procedure (`SPI_rollback` or failed `SPI_commit`)
/// except for closing idle unpinned cursors; otherwise retains explicit transaction context when
/// an explicit transaction block aborts mid-block or resets all state.
pub fn transaction_abort(now: time::SystemTime) -> Option<Event> {
    if LIVE_UTILITY_CALLS.get() > 0 {
        let finished = BACKEND.with_borrow_mut(|b| {
            let finished = b.context.abort_idle_statements();
            b.prune_executors();
            finished
        });
        return (!finished.is_empty()).then_some(Event::StatementsFinished(finished));
    }

    Some(BACKEND.with_borrow_mut(|b| {
        let sqlstate = b.pending_error;
        b.clear_transaction();
        let retained = b.block_phase.on_abort(now);
        let (aborted, transaction) = b.context.abort_transaction(retained);
        Event::Aborted {
            aborted,
            scope: if retained {
                AbortScope::TransactionRetained
            } else {
                AbortScope::TransactionEnded(transaction)
            },
            sqlstate,
        }
    }))
}
