// SPDX-License-Identifier: MIT

//! PostgreSQL engine adapter translating backend hooks and GUCs into [`stack::Stack`] transitions.
//!
//! Delegates all context, parentage, link, call-stack, and budget logic to [`stack::Stack`] after
//! absorbing PostgreSQL quirks: multi-statement batch cursors, `QueryDesc` executor lifetimes,
//! transaction block phases, parallel-worker GUC propagation, and routine-local GUC values.

mod stack;

// This intentionally does not import `tracing` or `otlp` so PostgreSQL lifecycle tracking stays
// decoupled from span emission; the `hooks` module routes `Event` values to `tracing::record`.
use self::stack::{Callers, Entered, Policy, RoutineId, Stack, Subxid};
pub use self::stack::{EndedSpan, StatementContext, StatementId, TransactionContext};
use crate::context::{Headers, SpanContext};
use core::cell::{Cell, RefCell};
use core::ffi;
use pgrx::pg_sys::{self, PgNode};

/// Which transaction termination path should immediately open a chained explicit transaction block.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ChainOn {
    /// Do not start a chained transaction block.
    #[default]
    None,
    /// Open a chained transaction block only if the transaction commits (`COMMIT AND CHAIN` in a
    /// healthy block; a commit-time failure must not chain).
    Commit,
    /// Open a chained transaction block when the transaction aborts or exits `TBLOCK_ABORT_END`
    /// (`ROLLBACK AND CHAIN`, or `COMMIT AND CHAIN` in an already-aborted block).
    Abort,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum CommitPhase {
    #[default]
    None,
    /// Inside or awaiting completion of `COMMIT`, `ROLLBACK`, or `PREPARE TRANSACTION`.
    Active,
}

/// Semantic PostgreSQL lifecycle event distilled from backend hooks for [`crate::tracing::record`].
pub enum Event {
    TransactionStarted,
    StatementStarted {
        id: StatementId,
        name: &'static str,
        is_root: bool,
        is_worker: bool,
        is_trigger: bool,
        has_transaction: bool,
        span: StatementContext,
    },
    StatementEnded {
        span: EndedSpan,
    },
    StatementsFinished(Vec<EndedSpan>),
    ErrorRecorded {
        sqlstate: String,
        has_transaction: bool,
    },
    SubtransactionAborted {
        failed: Vec<EndedSpan>,
        finished: Vec<EndedSpan>,
        unstarted: Option<StatementContext>,
    },
    TransactionAborted {
        failed: Vec<EndedSpan>,
        finished: Vec<EndedSpan>,
        unstarted: Option<StatementContext>,
        transaction: Option<TransactionContext>,
        ended: bool,
        start_next: bool,
    },
    TransactionEnded {
        transaction: Option<TransactionContext>,
        start_next: bool,
    },
}

/// Call token returned by [`executor_start_enter`], [`executor_run_enter`], and
/// [`executor_finish_enter`].
///
/// Intentionally does not implement `Drop`: `longjmp` unwinds must keep the active call frame on
/// `Stack` so `subtransaction_abort` and `transaction_abort` can attribute the error.
pub struct ExecutorCall {
    id: Option<StatementId>,
    clear_parallel_guc: bool,
}

impl ExecutorCall {
    const IDLE: Self = Self {
        id: None,
        clear_parallel_guc: false,
    };

    /// Pops the active executor call frame upon normal return from `ExecutorStart`, `ExecutorRun`,
    /// or `ExecutorFinish`.
    pub fn leave(self) {
        if let Some(id) = self.id {
            BACKEND.with_borrow_mut(|b| b.context.pop_call(id));
        }
        if self.clear_parallel_guc {
            crate::config::clear_trace_context();
        }
    }
}

/// Call token returned by [`executor_end_enter`].
///
/// Intentionally does not implement `Drop`: `longjmp` unwinds must keep the active call frame on
/// `Stack` so `subtransaction_abort` and `transaction_abort` can attribute the error.
pub struct ExecutorEndCall {
    id: Option<StatementId>,
}

impl ExecutorEndCall {
    /// Finalizes the `QueryDesc` entered by [`executor_start_enter`] after `ExecutorEnd` completes
    /// cleanly.
    pub fn leave(self, qd: *const pg_sys::QueryDesc) -> Option<Event> {
        let id = self.id?;
        let query = unsafe { qd.as_ref() };
        let pstmt = query.and_then(|q| unsafe { q.plannedstmt.as_ref() });
        let sql = query.and_then(|q| unsafe { cstr_to_str(q.sourceText) });

        BACKEND.with_borrow_mut(|b| {
            let finished = b.context.finish_statement(id)?;
            let pos = b.engine.executors.iter().rposition(|e| e.qd == qd)?;
            let entry = b.engine.executors.remove(pos);

            if finished.is_root
                && !entry.is_worker
                && let Some(p) = pstmt
                && let Some(src) = sql
            {
                b.engine
                    .batch_advance_cursor(src, p.stmt_location, p.stmt_len);
            }

            finished.span.map(|span| Event::StatementEnded { span })
        })
    }
}

/// Call guard returned by [`utility_enter`] tracking live `ProcessUtility_hook` frames across
/// normal returns and `longjmp` unwinds via `Drop`.
pub struct UtilityCall {
    end: Option<UtilityEnd>,
}

impl Drop for UtilityCall {
    fn drop(&mut self) {
        LIVE_UTILITY_CALLS.set(LIVE_UTILITY_CALLS.get().saturating_sub(1));
    }
}

impl UtilityCall {
    /// Finalizes a completed `ProcessUtility` invocation.
    pub fn leave(self, qs: *const ffi::c_char) -> Option<Event> {
        let end = self.end?;
        let sql = unsafe { cstr_to_str(qs) };
        match end.kind {
            UtilityEndKind::AdvanceCursor => {
                BACKEND.with_borrow_mut(|b| {
                    if !b.context.in_call()
                        && let Some(src) = sql
                    {
                        b.engine
                            .batch_advance_cursor(src, end.stmt_location, end.stmt_len);
                    }
                });
                None
            }

            UtilityEndKind::CommitOrRollback {
                advance_cursor,
                chain_on,
            } => {
                if advance_cursor && let Some(src) = sql {
                    BACKEND.with_borrow_mut(|b| {
                        b.engine
                            .batch_advance_cursor(src, end.stmt_location, end.stmt_len);
                    });
                }

                // Distinguish `TBLOCK_ABORT_END` from `TBLOCK_SUBABORT_END` and active states:
                //
                // - `TBLOCK_END`, `TBLOCK_PREPARE`, `TBLOCK_ABORT_PENDING`, `TBLOCK_SUBCOMMIT`,
                //   `TBLOCK_SUBABORT_PENDING` have `IsTransactionState() == true` and will fire
                //   `xact_callback` next.
                //
                // - `TBLOCK_SUBABORT_END` has `IsTransactionState() == false` (for the failed
                //   subtransaction) but `IsSubTransaction() == true`; PostgreSQL unwinds it into
                //   the parent and still fires `xact_callback(ABORT)`.
                //
                // - Only `TBLOCK_ABORT_END` has `!IsTransactionState() && !IsSubTransaction()`,
                //   meaning the top-level transaction already aborted and Postgres will not fire
                //   `xact_callback` again; clean up immediately here.
                //
                if !unsafe { pg_sys::IsTransactionState() }
                    && !unsafe { pg_sys::IsSubTransaction() }
                {
                    let policy = current_policy();
                    BACKEND.with_borrow_mut(|b| {
                        b.engine.reset_transaction();
                        let transaction = b.context.end_transaction();
                        let start_next = if chain_on == ChainOn::Abort {
                            b.engine.explicit_transaction = true;
                            b.context.begin_transaction(None, &policy)
                        } else {
                            false
                        };
                        Some(Event::TransactionEnded {
                            transaction,
                            start_next,
                        })
                    })
                } else {
                    BACKEND.with_borrow_mut(|b| {
                        b.engine.chain_next = chain_on;
                    });
                    None
                }
            }

            UtilityEndKind::Statement(id) => BACKEND.with_borrow_mut(|b| {
                let finished = b.context.finish_statement(id)?;
                if finished.is_root
                    && let Some(src) = sql
                {
                    b.engine
                        .batch_advance_cursor(src, end.stmt_location, end.stmt_len);
                }
                finished.span.map(|span| Event::StatementEnded { span })
            }),
        }
    }
}

#[derive(Clone, Copy)]
struct UtilityEnd {
    kind: UtilityEndKind,
    stmt_location: i32,
    stmt_len: i32,
}

#[derive(Clone, Copy)]
enum UtilityEndKind {
    AdvanceCursor,
    CommitOrRollback {
        advance_cursor: bool,
        chain_on: ChainOn,
    },
    Statement(StatementId),
}

struct ExecutorEntry {
    qd: *const pg_sys::QueryDesc,
    id: StatementId,
    is_worker: bool,
    parallel_mode: bool,
    already_executed: bool,
}

struct Engine {
    /// Starting byte offset of the unparsed remainder in a multi-statement simple query batch.
    ///
    /// Since PostgreSQL 18, `PlannedStmt::stmt_location` advances past leading comments to the first
    /// SQL keyword. This marks where the previous statement ended so leading comments can be
    /// recovered without backward scanning, and anchors synthetic error spans when a batch aborts.
    batch_cursor: usize,
    /// Whether the current transaction was started explicitly via `BEGIN` / `START`.
    explicit_transaction: bool,
    /// Whether the backend is currently executing or tearing down `COMMIT` / `ROLLBACK` / `PREPARE`.
    commit_phase: CommitPhase,
    /// Live executor instances entered via `executor_start_enter` and awaiting `ExecutorEnd` or
    /// abort.
    ///
    /// PostgreSQL's `CreateQueryDesc()` allocates each `QueryDesc` with non-moving `palloc`, passes
    /// that same pointer across `Start` / `Run` / `Finish` / `End`, and frees it in
    /// `FreeQueryDesc()` afterward. Both `transaction_abort()` and `subtransaction_abort()` prune
    /// unwound entries so freed addresses cannot collide with later queries.
    executors: Vec<ExecutorEntry>,
    /// Whether the completing `COMMIT AND CHAIN` / `ROLLBACK AND CHAIN` should open a new explicit
    /// transaction block after `xact_callback`.
    chain_next: ChainOn,
}

impl Engine {
    const fn new() -> Self {
        Self {
            batch_cursor: 0,
            explicit_transaction: false,
            commit_phase: CommitPhase::None,
            executors: Vec::new(),
            chain_next: ChainOn::None,
        }
    }

    fn reset_transaction(&mut self) {
        self.batch_cursor = 0;
        self.explicit_transaction = false;
        self.commit_phase = CommitPhase::None;
        self.chain_next = ChainOn::None;
        self.executors.clear();
    }

    /// Advances the batch SQL cursor to the position immediately after the completed statement's
    /// terminating semicolon.
    fn batch_advance_cursor(&mut self, sql: &str, stmt_location: i32, stmt_len: i32) {
        if stmt_location < 0 || stmt_len <= 0 {
            self.batch_cursor = 0;
            return;
        }
        let stmt_end = (stmt_location + stmt_len) as usize;
        let next_pos = if sql.as_bytes().get(stmt_end) == Some(&b';') {
            stmt_end + 1
        } else {
            stmt_end
        };
        let reached_end = sql
            .get(next_pos..)
            .is_none_or(|s| s.trim_ascii_start().is_empty());

        self.batch_cursor = if reached_end { 0 } else { next_pos };
    }
}

struct Backend {
    engine: Engine,
    context: Stack,
}

impl Backend {
    const fn new() -> Self {
        Self {
            engine: Engine::new(),
            context: Stack::new(),
        }
    }
}

thread_local! {
    static BACKEND: RefCell<Backend> = const { RefCell::new(Backend::new()) };
    /// Separate from `BACKEND` so `UtilityCall::drop` during panic unwinding never collides
    /// with a `RefCell` borrow.
    static LIVE_UTILITY_CALLS: Cell<usize> = const { Cell::new(0) };
}

/// Converts a nullable C string pointer into a borrowed Rust `&str`.
///
/// # Safety
///
/// When `ptr` is non-null, it must point to a valid, initialized, NUL-terminated C string that
/// outlives `'a` without concurrent mutation.
unsafe fn cstr_to_str<'a>(ptr: *const ffi::c_char) -> Option<&'a str> {
    (!ptr.is_null())
        .then(|| unsafe { ffi::CStr::from_ptr(ptr) }.to_str().ok())
        .flatten()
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

fn is_trigger_context(is_root: bool) -> bool {
    // `pg_trigger_depth` is a SQL-callable (`PG_FUNCTION_ARGS`) C function that ignores its
    // `FunctionCallInfo` pointer and reads PostgreSQL's internal trigger nesting counter.
    !is_root && unsafe { pg_sys::pg_trigger_depth(core::ptr::null_mut()).value() } > 0
}

/// Returns the unparsed remainder of `debug_query_string`.
fn batch_remainder() -> Option<&'static str> {
    let sql = unsafe { cstr_to_str(pg_sys::debug_query_string) }?;
    let cursor = BACKEND.with_borrow(|b| b.engine.batch_cursor);
    Some(sql.get(cursor..).unwrap_or(sql))
}

fn extract_comment_headers<'a>(
    pstmt: Option<&pg_sys::PlannedStmt>,
    sql: &'a str,
) -> Option<Headers<'a>> {
    let (start, len) = pstmt.map_or((None, None), |p| {
        (
            usize::try_from(p.stmt_location).ok(),
            usize::try_from(p.stmt_len).ok().filter(|&l| l > 0),
        )
    });
    let body = match (start, len) {
        (Some(loc), Some(l)) => sql.get(loc..loc + l),
        (Some(loc), None) => sql.get(loc..),
        (None, _) => None,
    }
    .unwrap_or(sql);

    // Trailing comments (SQLCommenter) take precedence over leading comments.
    //
    // Since PostgreSQL 18, `PlannedStmt::stmt_location` points to the first SQL keyword.
    // Leading comments therefore reside at the tail of the area between the previous
    // statement's terminating delimiter (`batch_cursor`) and `start`.
    std::cfg_select! {
        any(feature = "pg15", feature = "pg16", feature = "pg17") => {
            Headers::from_tail(body).or_else(|| Headers::from_head(body))
        }
        _ => {
            Headers::from_tail(body).or_else(|| {
                let cursor = BACKEND.with_borrow(|b| b.engine.batch_cursor);
                let prefix = sql.get(cursor..start?)?;
                Headers::from_tail(prefix)
            })
        }
    }
}

/// Extracts incoming trace context for a statement, preferring SQL comments over session GUCs.
///
/// Must be called outside any `BACKEND` borrow because `take_trace_context()` invokes `SetConfigOption`.
fn take_statement_caller(
    pstmt: Option<&pg_sys::PlannedStmt>,
    sql: Option<&str>,
) -> Option<SpanContext> {
    let guc_ctx = crate::config::take_trace_context();
    let comment_ctx = sql
        .filter(|_| crate::config::sqlcommenter())
        .and_then(|s| extract_comment_headers(pstmt, s))
        .and_then(|h| SpanContext::try_from(h).ok());

    comment_ctx.or(guc_ctx)
}

/// Extracts incoming callers for a top-level statement outside any `BACKEND` borrow.
///
/// Consumes any pending `C1` GUC before `take_statement_caller` reads `C2` so an initial transaction
/// `SET LOCAL` attaches to `C1` rather than being consumed as `C2`.
fn take_callers(in_block: bool, pstmt: Option<&pg_sys::PlannedStmt>, sql: Option<&str>) -> Callers {
    let transaction = if in_block && BACKEND.with_borrow(|b| b.context.wants_transaction_caller()) {
        crate::config::take_trace_context()
    } else {
        None
    };
    let statement = take_statement_caller(pstmt, sql);
    Callers {
        transaction,
        statement,
    }
}

fn statement_started_event(
    entered: Entered,
    name: &'static str,
    is_worker: bool,
    is_trigger: bool,
    export_traces: bool,
) -> Option<Event> {
    if !export_traces {
        return None;
    }
    if let Some(span) = entered.span {
        Some(Event::StatementStarted {
            id: entered.id,
            name,
            is_root: entered.is_root,
            is_worker,
            is_trigger,
            has_transaction: entered.has_transaction,
            span,
        })
    } else if entered.is_root && !is_worker && entered.has_transaction {
        Some(Event::TransactionStarted)
    } else {
        None
    }
}

/// Returns the current active call nesting depth, `0` when idle or between portal calls.
pub fn depth() -> usize {
    BACKEND.with_borrow(|b| b.context.depth())
}

/// Returns the currently active [`SpanContext`], if any.
pub fn current() -> Option<SpanContext> {
    BACKEND.with_borrow(|b| b.context.current())
}

/// Called from [`pg_sys::emit_log_hook`] before chaining downstream hooks.
///
/// Resolves incoming context for log correlation and any unstarted error span when an aborting
/// error arrives before `ExecutorStart` or `ProcessUtility` opens a call frame, and returns an
/// [`Event::ErrorRecorded`] when tracing is enabled for an error that will unwind a transaction
/// or subtransaction (`None` for non-errors or `25P02` errors in an already-aborted transaction).
pub fn emit_log(edata: *const pg_sys::ErrorData) -> Option<Event> {
    use pg_sys::errcodes::PgSqlErrorCode;

    let export_logs = crate::config::export_logs();
    let export_traces = crate::config::export_traces();
    if !(export_logs || export_traces) {
        return None;
    }

    let record = unsafe { edata.as_ref() }?;
    if !(record.elevel >= pg_sys::PGERROR as i32
        && record.sqlerrcode != PgSqlErrorCode::ERRCODE_SUCCESSFUL_COMPLETION as i32
        && !unsafe { pg_sys::IsAbortedTransactionBlockState() })
    {
        return None;
    }

    // Parse, syntax, and planning errors fire `emit_log_hook` before any statement call opens,
    // so this may be the first traced event in an implicit transaction.
    if BACKEND.with_borrow(|b| b.engine.commit_phase == CommitPhase::None && !b.context.in_call()) {
        let in_block = unsafe { pg_sys::IsTransactionBlock() };
        let subxid = Subxid(unsafe { pg_sys::GetCurrentSubTransactionId() });
        let callers = take_callers(in_block, None, batch_remainder());
        let policy = current_policy();
        BACKEND.with_borrow_mut(|b| {
            b.context
                .enter_unstarted_error(subxid, in_block, callers, &policy);
        });
    }

    if !export_traces {
        return None;
    }

    // `unpack_sql_state` returns a pointer to a static buffer; make a copy here.
    let unpacked = unsafe { pg_sys::unpack_sql_state(record.sqlerrcode) };
    let sqlstate = (unsafe { ffi::CStr::from_ptr(unpacked) })
        .to_str()
        .ok()?
        .to_owned();

    Some(Event::ErrorRecorded {
        sqlstate,
        has_transaction: BACKEND.with_borrow(|b| b.context.has_transaction_span()),
    })
}

/// Called from [`pg_sys::ProcessUtility_hook`] before downstream hooks.
pub fn utility_enter(
    ps: *const pg_sys::PlannedStmt,
    qs: *const ffi::c_char,
) -> (UtilityCall, Option<Event>) {
    use pg_sys::{NodeTag, TransactionStmtKind as StmtKind};

    LIVE_UTILITY_CALLS.set(LIVE_UTILITY_CALLS.get() + 1);

    let telemetry_on = crate::config::export_logs() || crate::config::export_traces();
    let (in_call, tx_active, wants_tx_caller) = BACKEND.with_borrow(|b| {
        (
            b.context.in_call(),
            b.engine.explicit_transaction || b.context.has_transaction_state(),
            b.context.wants_transaction_caller(),
        )
    });

    if !(telemetry_on || tx_active || in_call) {
        return (UtilityCall { end: None }, None);
    }
    let Some(pstmt) = (unsafe { ps.as_ref() }) else {
        return (UtilityCall { end: None }, None);
    };
    let Some(tree) = (unsafe { pstmt.utilityStmt.as_ref() }) else {
        return (UtilityCall { end: None }, None);
    };

    let sql = unsafe { cstr_to_str(qs) };
    let stmt_location = pstmt.stmt_location;
    let stmt_len = pstmt.stmt_len;
    let txn = tree
        .try_as::<pg_sys::TransactionStmt>()
        .map(|xact| (xact.kind, xact.chain));
    let txn_kind = txn.map(|(kind, _)| kind);
    let chain_on = match txn {
        Some((StmtKind::TRANS_STMT_COMMIT, true)) => {
            if unsafe { pg_sys::IsAbortedTransactionBlockState() } {
                ChainOn::Abort
            } else {
                ChainOn::Commit
            }
        }
        Some((StmtKind::TRANS_STMT_ROLLBACK, true)) => ChainOn::Abort,
        _ => ChainOn::None,
    };

    let (end, event) = match (telemetry_on, txn_kind) {
        // Telemetry is off, but transaction state may need to be torn down (and any deferred
        // `TRANSACTION` context must resolve before `xact_callback` exports it).
        (
            false,
            Some(
                StmtKind::TRANS_STMT_COMMIT
                | StmtKind::TRANS_STMT_ROLLBACK
                | StmtKind::TRANS_STMT_PREPARE,
            ),
        ) if tx_active && !in_call => {
            if wants_tx_caller {
                let caller = crate::config::take_trace_context();
                BACKEND.with_borrow_mut(|b| b.context.resolve_deferred_transaction(caller));
            }
            BACKEND.with_borrow_mut(|b| b.engine.commit_phase = CommitPhase::Active);

            (
                Some(UtilityEnd {
                    kind: UtilityEndKind::CommitOrRollback {
                        advance_cursor: true,
                        chain_on,
                    },
                    stmt_location,
                    stmt_len,
                }),
                None,
            )
        }
        (false, _) => (None, None),

        // Explicit `BEGIN`/`START`: mark the block so mid-transaction aborts retain context until
        // `ROLLBACK`/`COMMIT`, and keep call depth at `0` so `SET LOCAL` can still bind `C1`.
        (true, Some(StmtKind::TRANS_STMT_BEGIN | StmtKind::TRANS_STMT_START)) => {
            let caller = if !in_call && wants_tx_caller {
                take_statement_caller(Some(pstmt), sql)
            } else {
                None
            };
            let policy = current_policy();

            let has_transaction = BACKEND.with_borrow_mut(|b| {
                b.engine.explicit_transaction = true;
                if !b.context.in_call() {
                    b.context.begin_transaction(caller, &policy)
                } else {
                    b.context.has_transaction_span()
                }
            });

            (
                Some(UtilityEnd {
                    kind: UtilityEndKind::AdvanceCursor,
                    stmt_location,
                    stmt_len,
                }),
                has_transaction.then_some(Event::TransactionStarted),
            )
        }

        // Top-level `COMMIT` / `ROLLBACK` / `PREPARE TRANSACTION`: enter `CommitPhase::Active` so
        // deferred triggers do not open new frames and `transaction_abort()` ends the transaction
        // rather than retaining it. State stays active until `reset_transaction()` on commit,
        // abort, prepare, or `TBLOCK_ABORT_END`.
        (
            true,
            Some(
                kind @ (StmtKind::TRANS_STMT_COMMIT
                | StmtKind::TRANS_STMT_ROLLBACK
                | StmtKind::TRANS_STMT_PREPARE),
            ),
        ) if !in_call => {
            let in_block = unsafe { pg_sys::IsTransactionBlock() };
            let subxid = Subxid(unsafe { pg_sys::GetCurrentSubTransactionId() });
            let callers = take_callers(in_block, Some(pstmt), sql);
            let policy = current_policy();
            let entered = BACKEND.with_borrow_mut(|b| {
                b.engine.commit_phase = CommitPhase::Active;
                b.context
                    .enter_statement(subxid, in_block, false, callers, &policy)
            });

            let name = match kind {
                StmtKind::TRANS_STMT_COMMIT => "COMMIT",
                StmtKind::TRANS_STMT_PREPARE => "PREPARE TRANSACTION",
                _ => "ROLLBACK",
            };
            let event = statement_started_event(
                entered,
                name,
                false,
                false,
                crate::config::export_traces(),
            );

            (
                Some(UtilityEnd {
                    kind: UtilityEndKind::CommitOrRollback {
                        advance_cursor: true,
                        chain_on,
                    },
                    stmt_location,
                    stmt_len,
                }),
                event,
            )
        }

        // `SET`/`RESET`: neither opens a statement span nor bumps call depth (so `SET`/`SET LOCAL`
        // can configure trace context ahead of statements), but still advances `batch_cursor`.
        (true, _) if tree.is_a(NodeTag::T_VariableSetStmt) => (
            Some(UtilityEnd {
                kind: UtilityEndKind::AdvanceCursor,
                stmt_location,
                stmt_len,
            }),
            None,
        ),

        // General utility: `DO`, `CALL`, DDL, `DECLARE`, `FETCH`, `CLOSE`, `SAVEPOINT`, etc.
        (true, _) => {
            let is_top_level = !in_call;
            let in_block = is_top_level && unsafe { pg_sys::IsTransactionBlock() };
            let subxid = Subxid(unsafe { pg_sys::GetCurrentSubTransactionId() });
            let callers = if is_top_level {
                take_callers(in_block, Some(pstmt), sql)
            } else {
                Callers::default()
            };
            let policy = current_policy();
            let entered = BACKEND.with_borrow_mut(|b| {
                b.context
                    .enter_statement(subxid, in_block, true, callers, &policy)
            });

            let id = entered.id;
            let name = if entered.span.is_some() {
                operation_name(pstmt)
            } else {
                ""
            };
            let is_trigger = entered.span.is_some() && is_trigger_context(entered.is_root);
            let event = statement_started_event(
                entered,
                name,
                false,
                is_trigger,
                crate::config::export_traces(),
            );

            (
                Some(UtilityEnd {
                    kind: UtilityEndKind::Statement(id),
                    stmt_location,
                    stmt_len,
                }),
                event,
            )
        }
    };

    (UtilityCall { end }, event)
}

/// Called from [`pg_sys::ExecutorStart_hook`] before chaining downstream hooks.
///
/// Queries triggered during `COMMIT`/`ROLLBACK` teardown run under the enclosing transaction
/// control frame and return an idle [`ExecutorCall`].
pub fn executor_start_enter(qd: *const pg_sys::QueryDesc) -> (ExecutorCall, Option<Event>) {
    let export_logs = crate::config::export_logs();
    let export_traces = crate::config::export_traces();

    if !(export_logs || export_traces) {
        return (ExecutorCall::IDLE, None);
    }
    let Some(query) = (unsafe { qd.as_ref() }) else {
        return (ExecutorCall::IDLE, None);
    };
    let Some(pstmt) = (unsafe { query.plannedstmt.as_ref() }) else {
        return (ExecutorCall::IDLE, None);
    };
    let sql = unsafe { cstr_to_str(query.sourceText) };
    let (in_call, commit_active) = BACKEND.with_borrow(|b| {
        (
            b.context.in_call(),
            b.engine.commit_phase == CommitPhase::Active,
        )
    });
    if commit_active {
        return (ExecutorCall::IDLE, None);
    }

    let is_worker = unsafe { pg_sys::ParallelWorkerNumber >= 0 };
    let subxid = Subxid(unsafe { pg_sys::GetCurrentSubTransactionId() });
    let policy = current_policy();

    if is_worker {
        let leader = (!in_call).then(crate::config::read_trace_context).flatten();
        let entered = BACKEND.with_borrow_mut(|b| {
            let entered = b.context.enter_worker(subxid, leader, &policy);
            b.engine.executors.push(ExecutorEntry {
                qd,
                id: entered.id,
                is_worker: true,
                parallel_mode: false,
                already_executed: false,
            });
            entered
        });
        let id = entered.id;
        let name = if entered.span.is_some() {
            operation_name(pstmt)
        } else {
            ""
        };
        let event = statement_started_event(entered, name, true, false, export_traces);
        return (
            ExecutorCall {
                id: Some(id),
                clear_parallel_guc: false,
            },
            event,
        );
    }

    let is_top_level = !in_call;
    let in_block = is_top_level && unsafe { pg_sys::IsTransactionBlock() };
    let callers = if is_top_level {
        take_callers(in_block, Some(pstmt), sql)
    } else {
        Callers::default()
    };

    let entered = BACKEND.with_borrow_mut(|b| {
        let entered = b
            .context
            .enter_statement(subxid, in_block, true, callers, &policy);
        b.engine.executors.push(ExecutorEntry {
            qd,
            id: entered.id,
            is_worker: false,
            parallel_mode: pstmt.parallelModeNeeded,
            already_executed: false,
        });
        entered
    });

    let id = entered.id;
    let name = if entered.span.is_some() {
        operation_name(pstmt)
    } else {
        ""
    };
    let is_trigger = entered.span.is_some() && is_trigger_context(entered.is_root);
    let event = statement_started_event(entered, name, false, is_trigger, export_traces);

    (
        ExecutorCall {
            id: Some(id),
            clear_parallel_guc: false,
        },
        event,
    )
}

/// Called from [`pg_sys::ExecutorRun_hook`] before chaining downstream hooks.
///
/// Re-activates `qd`'s statement on the active call stack and, when entering a fresh parallel
/// leader run (`count == 0` outside parallel mode), publishes the active trace context to
/// `otel.traceparent` / `otel.tracestate` strictly for the duration of `standard_ExecutorRun`.
pub fn executor_run_enter(qd: *const pg_sys::QueryDesc, count: u64) -> ExecutorCall {
    let subxid = Subxid(unsafe { pg_sys::GetCurrentSubTransactionId() });
    let (id, parallel_ctx) = BACKEND.with_borrow_mut(|b| {
        let Some(entry) = b.engine.executors.iter_mut().rfind(|e| e.qd == qd) else {
            return (None, None);
        };
        let id = entry.id;
        let publish_parallel = !entry.is_worker
            && entry.parallel_mode
            && !entry.already_executed
            && count == 0
            && !unsafe { pg_sys::IsInParallelMode() };
        entry.already_executed = true;

        if !b.context.push_call(id, subxid) {
            return (None, None);
        }
        let parallel_ctx = publish_parallel.then(|| b.context.current()).flatten();
        (Some(id), parallel_ctx)
    });

    let clear_parallel_guc = if let Some(ctx) = parallel_ctx {
        crate::config::set_trace_context(&ctx.w3c_traceparent(), &ctx.trace_state);
        true
    } else {
        false
    };

    ExecutorCall {
        id,
        clear_parallel_guc,
    }
}

fn push_executor_call(qd: *const pg_sys::QueryDesc) -> Option<StatementId> {
    let subxid = Subxid(unsafe { pg_sys::GetCurrentSubTransactionId() });
    BACKEND.with_borrow_mut(|b| {
        let entry = b.engine.executors.iter().rfind(|e| e.qd == qd)?;
        let id = entry.id;
        b.context.push_call(id, subxid).then_some(id)
    })
}

/// Called from [`pg_sys::ExecutorFinish_hook`] before chaining downstream hooks.
pub fn executor_finish_enter(qd: *const pg_sys::QueryDesc) -> ExecutorCall {
    ExecutorCall {
        id: push_executor_call(qd),
        clear_parallel_guc: false,
    }
}

/// Called from [`pg_sys::ExecutorEnd_hook`] before chaining downstream hooks.
pub fn executor_end_enter(qd: *const pg_sys::QueryDesc) -> ExecutorEndCall {
    ExecutorEndCall {
        id: push_executor_call(qd),
    }
}

/// Called from [`pg_sys::fmgr_hook`] on `FHET_START` to scope a routine's local nested-statement
/// limit without clobbering the enclosing statement's unused budget.
pub fn routine_start(flinfo: *const pg_sys::FmgrInfo) {
    let id = RoutineId(flinfo.addr());
    let subxid = Subxid(unsafe { pg_sys::GetCurrentSubTransactionId() });
    let limit = nested_limit();
    BACKEND.with_borrow_mut(|b| b.context.enter_routine(id, subxid, limit));
}

/// Called from [`pg_sys::fmgr_hook`] on `FHET_END` and `FHET_ABORT` to return unspent budget to
/// the caller scope.
pub fn routine_end(flinfo: *const pg_sys::FmgrInfo) {
    let id = RoutineId(flinfo.addr());
    BACKEND.with_borrow_mut(|b| b.context.exit_routine(id));
}

/// Called unconditionally via [`pg_sys::RegisterSubXactCallback`] on subtransaction abort.
///
/// Unwinds active calls, routine budgets, and idle statements belonging to `my_sub_id`, while
/// keeping enclosing outer call frames and idle statements from ancestor subtransactions intact.
pub fn subtransaction_abort(my_sub_id: pg_sys::SubTransactionId) -> Event {
    BACKEND.with_borrow_mut(|b| {
        let aborted = b.context.abort_subtransaction(Subxid(my_sub_id));
        b.engine
            .executors
            .retain(|entry| b.context.has_statement(entry.id));

        Event::SubtransactionAborted {
            failed: aborted.failed,
            finished: aborted.finished,
            unstarted: aborted.unstarted,
        }
    })
}

/// Called unconditionally via [`pg_sys::RegisterSubXactCallback`] on subtransaction commit.
///
/// Reassigns statements, active calls, and routine budgets created in `my_sub_id` to
/// `parent_sub_id`.
pub fn subtransaction_commit(
    my_sub_id: pg_sys::SubTransactionId,
    parent_sub_id: pg_sys::SubTransactionId,
) {
    BACKEND.with_borrow_mut(|b| {
        b.context
            .reassign_subxid(Subxid(my_sub_id), Subxid(parent_sub_id));
    });
}

/// Called unconditionally via [`pg_sys::RegisterXactCallback`] on transaction commit or prepare.
///
/// Ignores internal commits triggered mid-procedure (`SPI_commit`) or by `VACUUM` while a
/// `ProcessUtility` call is live; otherwise returns the transaction-end lifecycle event after
/// resetting statement and transaction state (and re-arming explicit transaction state on
/// `COMMIT AND CHAIN`).
pub fn transaction_commit() -> Option<Event> {
    if LIVE_UTILITY_CALLS.get() > 0 {
        return None;
    }

    let policy = current_policy();
    Some(BACKEND.with_borrow_mut(|b| {
        let chain = b.engine.chain_next == ChainOn::Commit;
        b.engine.reset_transaction();
        let transaction = b.context.end_transaction();
        let start_next = if chain {
            b.engine.explicit_transaction = true;
            b.context.begin_transaction(None, &policy)
        } else {
            false
        };
        Event::TransactionEnded {
            transaction,
            start_next,
        }
    }))
}

/// Called unconditionally via [`pg_sys::RegisterXactCallback`] on transaction abort.
///
/// Ignores internal rollbacks triggered mid-procedure (`SPI_rollback` or failed `SPI_commit`)
/// except for closing idle unpinned cursors; otherwise retains explicit transaction context when
/// an explicit transaction block aborts mid-block or resets all state.
pub fn transaction_abort() -> Option<Event> {
    if LIVE_UTILITY_CALLS.get() > 0 {
        let finished = BACKEND.with_borrow_mut(|b| {
            let finished = b.context.abort_idle_statements();
            b.engine
                .executors
                .retain(|entry| b.context.has_statement(entry.id));
            finished
        });
        return (!finished.is_empty()).then_some(Event::StatementsFinished(finished));
    }

    let policy = current_policy();
    Some(BACKEND.with_borrow_mut(|b| {
        b.engine.batch_cursor = 0;
        b.engine.executors.clear();

        // Retain explicit transaction context while `TBLOCK_INPROGRESS` transitions to
        // `TBLOCK_ABORT` awaiting `ROLLBACK` / `COMMIT`, unless aborting inside `COMMIT`/`ROLLBACK`.
        let retained = b.engine.explicit_transaction
            && unsafe { pg_sys::IsTransactionBlock() }
            && b.engine.commit_phase == CommitPhase::None;

        let aborted = b.context.abort_transaction(retained);
        if retained {
            Event::TransactionAborted {
                failed: aborted.failed,
                finished: aborted.finished,
                unstarted: aborted.unstarted,
                transaction: None,
                ended: false,
                start_next: false,
            }
        } else {
            let chain = b.engine.chain_next == ChainOn::Abort;
            b.engine.reset_transaction();
            let start_next = if chain {
                b.engine.explicit_transaction = true;
                b.context.begin_transaction(None, &policy)
            } else {
                false
            };
            Event::TransactionAborted {
                failed: aborted.failed,
                finished: aborted.finished,
                unstarted: aborted.unstarted,
                transaction: aborted.transaction,
                ended: true,
                start_next,
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    #[test]
    fn batch_advance_cursor_tracks_semicolons_and_eof() {
        let mut engine = Engine::new();
        let sql = "SELECT 1; SELECT 2;  ";

        engine.batch_advance_cursor(sql, 0, 8);
        assert_that!(engine.batch_cursor, eq(9));

        engine.batch_advance_cursor(sql, 10, 8);
        assert_that!(engine.batch_cursor, eq(0));

        engine.batch_cursor = 5;
        engine.batch_advance_cursor(sql, -1, 0);
        assert_that!(engine.batch_cursor, eq(0));
    }
}
