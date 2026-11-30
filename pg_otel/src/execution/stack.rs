// SPDX-License-Identifier: MIT

//! Pure trace-context, call-stack, and nested-statement budget state machine.
//!
//! Separates live statement instances (whose lifetimes can outlive their enclosing call or
//! interleave) from the strictly LIFO active backend C call stack and routine budget scopes.

use crate::context::{SpanContext, SpanId};

/// Configuration snapshot governing which generated span contexts may be minted.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Policy {
    pub(super) trace_transactions: bool,
    pub(super) trace_statements: bool,
    pub(super) trace_parallel_workers: bool,
    pub(super) nested_limit: u32,
}

/// Incoming caller contexts extracted before entering a top-level statement or unstarted error.
#[derive(Default)]
pub(super) struct Callers {
    /// `C1`: Transaction caller context (only consumed while transaction state is unresolved).
    pub(super) transaction: Option<SpanContext>,
    /// `C2`: Statement caller context (SQLCommenter preferred over session GUC).
    pub(super) statement: Option<SpanContext>,
}

/// Opaque subtransaction identifier passed from PostgreSQL's `GetCurrentSubTransactionId()`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Subxid(pub(super) u32);

/// Opaque identity for an active routine invocation (e.g. `flinfo.addr()` from `fmgr_hook`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RoutineId(pub(super) usize);

/// Opaque identity for a live statement or parallel-worker instance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StatementId(u64);

/// Span completion metadata needed when finishing an exported statement span.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EndedSpan {
    pub id: StatementId,
    pub dropped_children: usize,
}

/// Context needed to build a statement span.
pub struct StatementContext {
    pub context: SpanContext,
    pub parent: Option<SpanId>,
    pub link: Option<SpanContext>,
}

/// Context needed to finish and export a `TRANSACTION` span.
pub struct TransactionContext {
    pub context: SpanContext,
    pub parent: Option<SpanId>,
}

/// Outcome of entering a statement or parallel-worker scope.
pub(super) struct Entered {
    pub(super) id: StatementId,
    pub(super) is_root: bool,
    pub(super) has_transaction: bool,
    pub(super) span: Option<StatementContext>,
}

/// Outcome of finishing a live statement or executor instance.
pub(super) struct Finished {
    pub(super) is_root: bool,
    pub(super) span: Option<EndedSpan>,
}

/// Outcome of aborting a subtransaction.
pub(super) struct Aborted {
    pub(super) failed: Vec<EndedSpan>,
    pub(super) finished: Vec<EndedSpan>,
    pub(super) unstarted: Option<StatementContext>,
}

/// Outcome of aborting a top-level transaction.
pub(super) struct AbortedTransaction {
    pub(super) failed: Vec<EndedSpan>,
    pub(super) finished: Vec<EndedSpan>,
    pub(super) unstarted: Option<StatementContext>,
    pub(super) transaction: Option<TransactionContext>,
}

/// Live statement instance (utility call or executor `QueryDesc`) awaiting completion or abort.
struct Statement {
    id: StatementId,
    /// Subtransaction that created this statement (mirrors `Portal->createSubid`).
    subxid: Subxid,
    /// `true` when created at call-stack depth 0 (`Server` span or top-level parallel worker).
    is_root: bool,
    /// `Some(S_k)` when minted; `None` when suppressed by policy or budget exhaustion.
    span: Option<SpanContext>,
    /// `C2` or `C_leader` on root statements (used by `current()` when `span` is `None`).
    caller: Option<SpanContext>,
    /// Remaining root nested-statement budget (`is_root` statements only).
    budget: u32,
    /// Count of dropped nested statements under this root statement.
    dropped_children: usize,
}

impl Statement {
    fn ended(&self) -> Option<EndedSpan> {
        self.span.as_ref().map(|_| EndedSpan {
            id: self.id,
            dropped_children: self.dropped_children,
        })
    }
}

/// Active frame currently executing on the PostgreSQL C call stack (strictly LIFO).
struct CallFrame {
    id: StatementId,
    /// Subtransaction active when this C call began.
    subxid: Subxid,
}

/// Routine-local nested-statement sub-budget pushed by `fmgr_hook`.
struct RoutineBudget {
    routine: RoutineId,
    subxid: Subxid,
    remaining: u32,
}

/// Pending pre-execution error context captured before any statement started.
struct UnstartedError {
    subxid: Subxid,
    caller: Option<SpanContext>,
    span: Option<StatementContext>,
}

#[derive(Default)]
enum TransactionState {
    #[default]
    Idle,
    /// Transaction block started without an incoming caller context (`C1`); resolution waits
    /// until the first statement (or `COMMIT`/`ROLLBACK`) so `SET LOCAL` can attach `C1`.
    Deferred { traced: bool },
    Resolved {
        /// `C1`: Transaction caller context.
        caller: Option<SpanContext>,
        /// `T`: Generated context for the `TRANSACTION` span.
        span: Option<SpanContext>,
    },
}

/// Pure state machine managing transaction state, live statements, active calls, and budgets.
pub(super) struct Stack {
    tx: TransactionState,
    statements: Vec<Statement>,
    calls: Vec<CallFrame>,
    routines: Vec<RoutineBudget>,
    unstarted_error: Option<UnstartedError>,
    next_stmt_id: u64,
}

impl Stack {
    pub(super) const fn new() -> Self {
        Self {
            tx: TransactionState::Idle,
            statements: Vec::new(),
            calls: Vec::new(),
            routines: Vec::new(),
            unstarted_error: None,
            next_stmt_id: 1,
        }
    }

    fn alloc_statement_id(&mut self) -> StatementId {
        let id = StatementId(self.next_stmt_id);
        self.next_stmt_id += 1;
        id
    }

    fn statement(&self, id: StatementId) -> Option<&Statement> {
        self.statements.iter().rfind(|s| s.id == id)
    }

    fn statement_mut(&mut self, id: StatementId) -> Option<&mut Statement> {
        self.statements.iter_mut().rfind(|s| s.id == id)
    }

    /// Returns `true` when `id` is still a live statement instance.
    pub(super) fn has_statement(&self, id: StatementId) -> bool {
        self.statement(id).is_some()
    }

    fn tx_caller(&self) -> Option<&SpanContext> {
        match &self.tx {
            TransactionState::Resolved { caller, .. } => caller.as_ref(),
            TransactionState::Idle | TransactionState::Deferred { .. } => None,
        }
    }

    fn tx_span(&self) -> Option<&SpanContext> {
        match &self.tx {
            TransactionState::Resolved { span, .. } => span.as_ref(),
            TransactionState::Idle | TransactionState::Deferred { .. } => None,
        }
    }

    /// Returns the active backend call nesting depth (`0` when idle or between portal calls).
    pub(super) fn depth(&self) -> usize {
        self.calls.len()
    }

    /// Returns `true` when any statement hook call is currently executing on the C stack.
    pub(super) fn in_call(&self) -> bool {
        !self.calls.is_empty()
    }

    /// Returns the nearest active [`SpanContext`] (`S_k > C2 > unstarted > T > C1`) for log
    /// correlation and parallel-worker propagation, skipping unminted frames.
    pub(super) fn current(&self) -> Option<SpanContext> {
        self.calls
            .iter()
            .rev()
            .find_map(|c| self.statement(c.id)?.span.as_ref())
            .or_else(|| {
                self.calls
                    .iter()
                    .rev()
                    .find_map(|c| self.statement(c.id)?.caller.as_ref())
            })
            .or_else(|| {
                self.unstarted_error
                    .as_ref()
                    .and_then(|e| e.span.as_ref().map(|s| &s.context).or(e.caller.as_ref()))
            })
            .or_else(|| self.tx_span())
            .or_else(|| self.tx_caller())
            .cloned()
    }

    /// Returns `true` when transaction caller context (`C1`) has not yet been resolved.
    pub(super) fn wants_transaction_caller(&self) -> bool {
        matches!(
            self.tx,
            TransactionState::Idle | TransactionState::Deferred { .. }
        )
    }

    /// Returns `true` when a transaction block has been started or resolved.
    pub(super) fn has_transaction_state(&self) -> bool {
        !matches!(self.tx, TransactionState::Idle)
    }

    /// Returns `true` when a generated `TRANSACTION` span context (`T`) is resolved and active.
    pub(super) fn has_transaction_span(&self) -> bool {
        matches!(self.tx, TransactionState::Resolved { span: Some(_), .. })
    }

    /// Transitions an idle transaction to `Resolved` (if a caller context is already attached) or
    /// `Deferred` so a subsequent `SET LOCAL` can bind `C1`.
    ///
    /// Returns `true` when transaction tracing is active for this block and a `TRANSACTION` span
    /// should be started.
    pub(super) fn begin_transaction(
        &mut self,
        caller: Option<SpanContext>,
        policy: &Policy,
    ) -> bool {
        if matches!(self.tx, TransactionState::Idle) {
            self.tx = match caller {
                Some(c1) => TransactionState::Resolved {
                    span: policy
                        .trace_transactions
                        .then(|| SpanContext::child_of(&c1)),
                    caller: Some(c1),
                },
                None => TransactionState::Deferred {
                    traced: policy.trace_transactions,
                },
            };
        }

        matches!(
            self.tx,
            TransactionState::Deferred { traced: true }
                | TransactionState::Resolved { span: Some(_), .. }
        )
    }

    /// Resolves a `Deferred` transaction before finalization (for example when `otel.export_traces`
    /// is disabled before the first traced statement and `COMMIT`/`ROLLBACK` tears down).
    pub(super) fn resolve_deferred_transaction(&mut self, caller: Option<SpanContext>) {
        if let TransactionState::Deferred { traced } = self.tx {
            let span = traced.then(|| match caller.as_ref() {
                Some(c1) => SpanContext::child_of(c1),
                None => SpanContext::root(),
            });
            self.tx = TransactionState::Resolved { caller, span };
        }
    }

    fn resolve_tx_for_statement(
        &mut self,
        in_block: bool,
        tx_caller: Option<SpanContext>,
        policy: &Policy,
    ) {
        if !in_block {
            return;
        }
        let should_trace = match self.tx {
            TransactionState::Idle => Some(policy.trace_transactions),
            TransactionState::Deferred { traced } => Some(traced || policy.trace_transactions),
            TransactionState::Resolved { .. } => None,
        };
        if let Some(should_trace) = should_trace {
            let span = should_trace.then(|| match tx_caller.as_ref() {
                Some(c1) => SpanContext::child_of(c1),
                None => SpanContext::root(),
            });
            self.tx = TransactionState::Resolved {
                caller: tx_caller,
                span,
            };
        }
    }

    fn build_root_statement(
        &self,
        stmt_caller: Option<&SpanContext>,
        policy: &Policy,
    ) -> (Option<SpanContext>, Option<StatementContext>) {
        if !policy.trace_statements {
            return (None, None);
        }
        let parent = stmt_caller
            .or_else(|| self.tx_span())
            .or_else(|| self.tx_caller());
        let s1 = match parent {
            Some(p) => SpanContext::child_of(p),
            None => SpanContext::root(),
        };
        let link = stmt_caller
            .is_some()
            .then(|| self.tx_span().cloned())
            .flatten();
        let ctx = StatementContext {
            context: s1.clone(),
            parent: parent.map(|p| p.span_id),
            link,
        };
        (Some(s1), Some(ctx))
    }

    /// Creates a new statement instance and pushes it onto the active call stack.
    pub(super) fn enter_statement(
        &mut self,
        subxid: Subxid,
        in_block: bool,
        allow_nested: bool,
        callers: Callers,
        policy: &Policy,
    ) -> Entered {
        self.unstarted_error = None;
        let id = self.alloc_statement_id();
        let is_root = self.calls.is_empty();

        let stmt_ctx = if is_root {
            self.resolve_tx_for_statement(in_block, callers.transaction, policy);
            self.routines.clear();

            let (span, stmt_ctx) = self.build_root_statement(callers.statement.as_ref(), policy);
            let budget = if span.is_some() {
                policy.nested_limit
            } else {
                0
            };
            self.statements.push(Statement {
                id,
                subxid,
                is_root: true,
                span,
                caller: callers.statement,
                budget,
                dropped_children: 0,
            });
            self.calls.push(CallFrame { id, subxid });
            stmt_ctx
        } else {
            let root_id = self.calls[0].id;
            let parent_ctx = self
                .calls
                .last()
                .and_then(|c| self.statement(c.id)?.span.as_ref())
                .cloned();
            let remaining = self
                .routines
                .last()
                .map(|r| r.remaining)
                .or_else(|| self.statement(root_id).map(|s| s.budget))
                .unwrap_or(0);

            let (child, stmt_ctx) = if allow_nested
                && policy.trace_statements
                && policy.nested_limit > 0
                && let Some(parent_ctx) = parent_ctx
                && remaining.min(policy.nested_limit) > 0
            {
                if let Some(routine) = self.routines.last_mut() {
                    routine.remaining -= 1;
                } else if let Some(root) = self.statement_mut(root_id) {
                    root.budget -= 1;
                }
                let s = SpanContext::child_of(&parent_ctx);
                let ctx = StatementContext {
                    context: s.clone(),
                    parent: Some(parent_ctx.span_id),
                    link: None,
                };
                (Some(s), Some(ctx))
            } else {
                if allow_nested
                    && policy.trace_statements
                    && let Some(root) = self.statement_mut(root_id)
                    && root.span.is_some()
                {
                    root.dropped_children += 1;
                }
                (None, None)
            };

            self.statements.push(Statement {
                id,
                subxid,
                is_root: false,
                span: child,
                caller: None,
                budget: 0,
                dropped_children: 0,
            });
            self.calls.push(CallFrame { id, subxid });
            stmt_ctx
        };

        Entered {
            id,
            is_root,
            has_transaction: self.has_transaction_span(),
            span: stmt_ctx,
        }
    }

    /// Creates a parallel-worker execution scope (`calls` empty adopts `leader` and optionally mints
    /// `S_worker`; deeper frames record unminted scopes so call pairing stays symmetric).
    pub(super) fn enter_worker(
        &mut self,
        subxid: Subxid,
        leader: Option<SpanContext>,
        policy: &Policy,
    ) -> Entered {
        self.unstarted_error = None;
        let id = self.alloc_statement_id();
        let is_root = self.calls.is_empty();

        let (span, caller, stmt_ctx) = if is_root {
            if let Some(c_leader) = leader {
                let s = (policy.trace_statements && policy.trace_parallel_workers)
                    .then(|| SpanContext::child_of(&c_leader));
                let ctx = s.as_ref().map(|child| StatementContext {
                    context: child.clone(),
                    parent: Some(c_leader.span_id),
                    link: None,
                });
                (s, Some(c_leader), ctx)
            } else {
                (None, None, None)
            }
        } else {
            (None, None, None)
        };

        self.statements.push(Statement {
            id,
            subxid,
            is_root,
            span,
            caller,
            budget: 0,
            dropped_children: 0,
        });
        self.calls.push(CallFrame { id, subxid });

        Entered {
            id,
            is_root,
            has_transaction: false,
            span: stmt_ctx,
        }
    }

    /// Records incoming context for an error raised before any statement entered (e.g. parse or
    /// planner errors).
    pub(super) fn enter_unstarted_error(
        &mut self,
        subxid: Subxid,
        in_block: bool,
        callers: Callers,
        policy: &Policy,
    ) {
        self.resolve_tx_for_statement(in_block, callers.transaction, policy);
        let (_, span) = self.build_root_statement(callers.statement.as_ref(), policy);
        self.unstarted_error = Some(UnstartedError {
            subxid,
            caller: callers.statement,
            span,
        });
    }

    /// Activates an existing live statement `id` on the C call stack for the duration of a hook call.
    pub(super) fn push_call(&mut self, id: StatementId, subxid: Subxid) -> bool {
        if self.has_statement(id) {
            self.calls.push(CallFrame { id, subxid });
            true
        } else {
            false
        }
    }

    /// Pops the call frame matching `id` upon normal return from a downstream hook.
    pub(super) fn pop_call(&mut self, id: StatementId) {
        if let Some(pos) = self.calls.iter().rposition(|c| c.id == id) {
            self.calls.remove(pos);
        }
        if self.calls.is_empty() {
            self.routines.clear();
        }
    }

    /// Closes the live statement identified by `id` (popping its call frame if active) and returns
    /// completion metadata when found.
    pub(super) fn finish_statement(&mut self, id: StatementId) -> Option<Finished> {
        self.pop_call(id);
        let pos = self.statements.iter().rposition(|s| s.id == id)?;
        let stmt = self.statements.remove(pos);
        let span = stmt.ended();
        Some(Finished {
            is_root: stmt.is_root,
            span,
        })
    }

    /// Scopes a routine's local nested-statement limit without clobbering unspent caller budget.
    pub(super) fn enter_routine(&mut self, id: RoutineId, subxid: Subxid, limit: u32) {
        let Some(root_id) = self.calls.first().map(|c| c.id) else {
            return;
        };
        if !self.statement(root_id).is_some_and(|s| s.span.is_some()) {
            return;
        }
        let delegated = if let Some(caller) = self.routines.last_mut() {
            let d = caller.remaining.min(limit);
            caller.remaining -= d;
            d
        } else if let Some(root) = self.statement_mut(root_id) {
            let d = root.budget.min(limit);
            root.budget -= d;
            d
        } else {
            return;
        };
        self.routines.push(RoutineBudget {
            routine: id,
            subxid,
            remaining: delegated,
        });
    }

    fn refund_routine_to(&mut self, pos: usize, amount: u32) {
        if let Some(caller) = pos.checked_sub(1).and_then(|i| self.routines.get_mut(i)) {
            caller.remaining += amount;
        } else if let Some(root_id) = self.calls.first().map(|c| c.id)
            && let Some(root) = self.statement_mut(root_id)
        {
            root.budget += amount;
        }
    }

    /// Closes a routine frame and returns its unspent budget to the enclosing scope.
    pub(super) fn exit_routine(&mut self, id: RoutineId) {
        let Some(pos) = self.routines.iter().rposition(|r| r.routine == id) else {
            return;
        };
        let popped = self.routines.remove(pos);
        self.refund_routine_to(pos, popped.remaining);
    }

    /// Reassigns statement, active-call, and routine-budget ownership when a subtransaction commits
    /// into its parent (e.g. `RELEASE SAVEPOINT`).
    pub(super) fn reassign_subxid(&mut self, from: Subxid, to: Subxid) {
        for stmt in &mut self.statements {
            if stmt.subxid == from {
                stmt.subxid = to;
            }
        }
        for call in &mut self.calls {
            if call.subxid == from {
                call.subxid = to;
            }
        }
        for routine in &mut self.routines {
            if routine.subxid == from {
                routine.subxid = to;
            }
        }
        if let Some(err) = self.unstarted_error.as_mut()
            && err.subxid == from
        {
            err.subxid = to;
        }
    }

    /// Unwinds active calls, routine budgets, and idle statements belonging to `subxid`, preserving
    /// enclosing outer call frames and idle outer statements (cursors/portals).
    pub(super) fn abort_subtransaction(&mut self, subxid: Subxid) -> Aborted {
        let mut j = self.routines.len();
        while j > 0 {
            j -= 1;
            if self.routines[j].subxid == subxid {
                let popped = self.routines.remove(j);
                self.refund_routine_to(j, popped.remaining);
            }
        }

        let mut active_ids = Vec::new();
        self.calls.retain(|call| {
            if call.subxid == subxid {
                if !active_ids.contains(&call.id) {
                    active_ids.push(call.id);
                }
                false
            } else {
                true
            }
        });
        if self.calls.is_empty() {
            self.routines.clear();
        }

        let mut failed = Vec::new();
        for id in active_ids {
            if let Some(pos) = self.statements.iter().rposition(|s| s.id == id) {
                let stmt = self.statements.remove(pos);
                if let Some(ended) = stmt.ended() {
                    failed.push(ended);
                }
            }
        }

        let mut finished = Vec::new();
        let mut i = 0;
        while i < self.statements.len() {
            if self.statements[i].subxid == subxid {
                let stmt = self.statements.remove(i);
                if let Some(ended) = stmt.ended() {
                    finished.push(ended);
                }
            } else {
                i += 1;
            }
        }

        let unstarted = if self
            .unstarted_error
            .as_ref()
            .is_some_and(|e| e.subxid == subxid)
        {
            self.unstarted_error.take().and_then(|e| e.span)
        } else {
            None
        };

        Aborted {
            failed,
            finished,
            unstarted,
        }
    }

    /// Closes idle statements (such as unpinned cursors) during a nested internal `SPI_rollback`
    /// while preserving active procedural frames on the C call stack.
    pub(super) fn abort_idle_statements(&mut self) -> Vec<EndedSpan> {
        let mut finished = Vec::new();
        let mut i = 0;
        while i < self.statements.len() {
            let id = self.statements[i].id;
            if !self.calls.iter().any(|c| c.id == id) {
                let stmt = self.statements.remove(i);
                if let Some(ended) = stmt.ended() {
                    finished.push(ended);
                }
            } else {
                i += 1;
            }
        }
        finished
    }

    fn take_transaction(&mut self) -> Option<TransactionContext> {
        let prev_tx = core::mem::take(&mut self.tx);
        match prev_tx {
            TransactionState::Resolved { caller, span } => span.map(|context| TransactionContext {
                context,
                parent: caller.map(|c| c.span_id),
            }),
            TransactionState::Deferred { traced: true } => Some(TransactionContext {
                context: SpanContext::root(),
                parent: None,
            }),
            TransactionState::Idle | TransactionState::Deferred { traced: false } => None,
        }
    }

    /// Aborts active statements into `failed` and closes remaining idle statements into `finished`,
    /// preserving `[C1?, T?]` when `retained` is `true` (explicit `TBLOCK_ABORT`).
    pub(super) fn abort_transaction(&mut self, retained: bool) -> AbortedTransaction {
        let mut active_ids = Vec::new();
        for call in self.calls.drain(..) {
            if !active_ids.contains(&call.id) {
                active_ids.push(call.id);
            }
        }
        self.routines.clear();

        let mut failed = Vec::new();
        for id in active_ids {
            if let Some(pos) = self.statements.iter().rposition(|s| s.id == id) {
                let stmt = self.statements.remove(pos);
                if let Some(ended) = stmt.ended() {
                    failed.push(ended);
                }
            }
        }

        let mut finished = Vec::new();
        for stmt in self.statements.drain(..) {
            if let Some(ended) = stmt.ended() {
                finished.push(ended);
            }
        }

        let unstarted = self.unstarted_error.take().and_then(|e| e.span);
        let transaction = (!retained).then(|| self.take_transaction()).flatten();

        AbortedTransaction {
            failed,
            finished,
            unstarted,
            transaction,
        }
    }

    /// Resets both statement and transaction state, returning any active `TRANSACTION` context.
    pub(super) fn end_transaction(&mut self) -> Option<TransactionContext> {
        self.statements.clear();
        self.calls.clear();
        self.routines.clear();
        self.unstarted_error = None;
        self.take_transaction()
    }
}

#[cfg(any(test, feature = "pg_test"))]
#[pgrx::pg_schema]
mod tests {
    use super::*;
    use crate::context::Headers;
    use googletest::prelude::*;

    fn ctx(span_hex: &str) -> SpanContext {
        SpanContext::try_from(Headers::new(
            &format!("00-11111111111111111111111111111111-{span_hex}-01"),
            None,
        ))
        .unwrap()
    }

    #[test]
    fn current_precedence_and_dropped_nested_frames() {
        let c1 = ctx("0000000000000001");
        let t = ctx("0000000000000002");
        let c2 = ctx("0000000000000003");
        let s1 = ctx("0000000000000004");
        let s2 = ctx("0000000000000005");

        let mut stack = Stack::new();
        assert_that!(stack.current(), none());

        stack.tx = TransactionState::Resolved {
            caller: Some(c1.clone()),
            span: None,
        };
        assert_that!(stack.current(), some(eq(&c1)));

        stack.tx = TransactionState::Resolved {
            caller: Some(c1),
            span: Some(t.clone()),
        };
        assert_that!(stack.current(), some(eq(&t)));

        let id1 = stack.alloc_statement_id();
        stack.statements.push(Statement {
            id: id1,
            subxid: Subxid(1),
            is_root: true,
            span: None,
            caller: Some(c2.clone()),
            budget: 0,
            dropped_children: 0,
        });
        stack.calls.push(CallFrame {
            id: id1,
            subxid: Subxid(1),
        });
        assert_that!(stack.current(), some(eq(&c2)));

        stack.statement_mut(id1).unwrap().span = Some(s1.clone());
        assert_that!(stack.current(), some(eq(&s1)));

        // An unminted nested call keeps `current()` anchored at `S1`.
        let id2 = stack.alloc_statement_id();
        stack.statements.push(Statement {
            id: id2,
            subxid: Subxid(1),
            is_root: false,
            span: None,
            caller: None,
            budget: 0,
            dropped_children: 0,
        });
        stack.calls.push(CallFrame {
            id: id2,
            subxid: Subxid(1),
        });
        assert_that!(stack.current(), some(eq(&s1)));
        let fin2 = stack.finish_statement(id2).unwrap();
        assert_that!(fin2.is_root, eq(false));
        assert!(fin2.span.is_none());

        let id3 = stack.alloc_statement_id();
        stack.statements.push(Statement {
            id: id3,
            subxid: Subxid(1),
            is_root: false,
            span: Some(s2.clone()),
            caller: None,
            budget: 0,
            dropped_children: 0,
        });
        stack.calls.push(CallFrame {
            id: id3,
            subxid: Subxid(1),
        });
        assert_that!(stack.current(), some(eq(&s2)));
    }

    #[pgrx::pg_test]
    fn top_statement_parent_and_link_rules() {
        let c1 = ctx("0000000000000001");
        let c2 = ctx("0000000000000003");
        let policy = Policy {
            trace_transactions: true,
            trace_statements: true,
            trace_parallel_workers: false,
            nested_limit: 5,
        };

        let mut stack = Stack::new();
        assert_that!(stack.begin_transaction(Some(c1), &policy), eq(true));
        let t_span = stack.tx_span().unwrap().clone();

        // Top-level statement with `C2` parents on `C2` and links `T`.
        let s1 = stack.enter_statement(
            Subxid(1),
            true,
            true,
            Callers {
                transaction: None,
                statement: Some(c2.clone()),
            },
            &policy,
        );
        let s1_ctx = s1.span.unwrap();
        assert_that!(s1_ctx.parent, some(eq(c2.span_id)));
        assert_that!(s1_ctx.link, some(eq(&t_span)));

        // Nested statement `S2` parents on `S1` with no span link.
        let s2 = stack.enter_statement(Subxid(1), true, true, Callers::default(), &policy);
        let s2_ctx = s2.span.unwrap();
        assert_that!(s2_ctx.parent, some(eq(s1_ctx.context.span_id)));
        assert_that!(s2_ctx.link, none());
        assert_that!(stack.depth(), eq(2));

        assert_that!(stack.finish_statement(s2.id).unwrap().is_root, eq(false));
        assert_that!(stack.finish_statement(s1.id).unwrap().is_root, eq(true));
        assert!(stack.finish_statement(s1.id).is_none());
        assert_that!(stack.depth(), eq(0));

        // Top-level statement without `C2` parents on `T` and carries no link.
        let plain = stack.enter_statement(Subxid(1), true, true, Callers::default(), &policy);
        let plain_ctx = plain.span.unwrap();
        assert_that!(plain_ctx.parent, some(eq(t_span.span_id)));
        assert_that!(plain_ctx.link, none());
    }

    #[pgrx::pg_test]
    fn suspended_portal_suspends_and_resumes_call_stack() {
        let c1 = ctx("0000000000000001");
        let policy = Policy {
            trace_transactions: true,
            trace_statements: true,
            trace_parallel_workers: false,
            nested_limit: 5,
        };

        let mut stack = Stack::new();
        assert_that!(stack.begin_transaction(Some(c1), &policy), eq(true));
        let tx_span = stack.tx_span().unwrap().clone();

        // Bind(P1) starts root statement P1, then suspends.
        let p1 = stack.enter_statement(Subxid(1), true, true, Callers::default(), &policy);
        let p1_ctx = p1.span.unwrap().context;
        assert_that!(stack.current(), some(eq(&p1_ctx)));
        stack.pop_call(p1.id);
        assert_that!(stack.depth(), eq(0));
        assert_that!(stack.current(), some(eq(&tx_span)));

        // Interleaved query runs at depth 0 while P1 remains live and idle.
        let q = stack.enter_statement(Subxid(1), true, true, Callers::default(), &policy);
        assert_that!(q.is_root, eq(true));
        assert_that!(q.span.as_ref().unwrap().parent, some(eq(tx_span.span_id)));
        assert_that!(stack.finish_statement(q.id).unwrap().is_root, eq(true));

        // Execute(P1) re-activates P1; nested queries parent under P1 and logs see P1.
        assert_that!(stack.push_call(p1.id, Subxid(1)), eq(true));
        assert_that!(stack.depth(), eq(1));
        assert_that!(stack.current(), some(eq(&p1_ctx)));
        let inner = stack.enter_statement(Subxid(1), false, true, Callers::default(), &policy);
        assert_that!(inner.is_root, eq(false));
        assert_that!(inner.span.unwrap().parent, some(eq(p1_ctx.span_id)));
        stack.finish_statement(inner.id);
        stack.pop_call(p1.id);
        assert_that!(stack.depth(), eq(0));
    }

    #[pgrx::pg_test]
    fn routine_budget_delegation_and_refund() {
        let f1 = RoutineId(1);
        let f2 = RoutineId(2);
        let policy = Policy {
            trace_transactions: false,
            trace_statements: true,
            trace_parallel_workers: false,
            nested_limit: 5,
        };

        let mut stack = Stack::new();
        let root = stack.enter_statement(Subxid(1), false, true, Callers::default(), &policy);

        // Silenced routine (`limit = 0`) leaves root's `5` intact and records dropped children.
        stack.enter_routine(f1, Subxid(1), 0);
        assert_that!(stack.routines.last().unwrap().remaining, eq(0));
        assert_that!(stack.statement(root.id).unwrap().budget, eq(5));
        let dropped = stack.enter_statement(Subxid(1), false, true, Callers::default(), &policy);
        assert!(dropped.span.is_none());
        stack.finish_statement(dropped.id);
        stack.exit_routine(f1);
        assert!(stack.routines.is_empty());
        assert_that!(stack.statement(root.id).unwrap().budget, eq(5));
        assert_that!(stack.statement(root.id).unwrap().dropped_children, eq(1));

        // Sub-budgeted routine (`limit = 2`) delegates `2` (root keeps `3`), spends `1`, refunds `1`.
        stack.enter_routine(f1, Subxid(1), 2);
        assert_that!(stack.statement(root.id).unwrap().budget, eq(3));
        assert_that!(stack.routines[0].remaining, eq(2));
        let child = stack.enter_statement(Subxid(1), false, true, Callers::default(), &policy);
        assert!(child.span.is_some());
        stack.finish_statement(child.id);
        assert_that!(stack.routines[0].remaining, eq(1));

        // Inner routine is capped to caller's remaining `1` even when requesting `10`.
        stack.enter_routine(f2, Subxid(1), 10);
        assert_that!(stack.routines[1].remaining, eq(1));
        stack.exit_routine(f2);
        assert_that!(stack.routines[0].remaining, eq(1));

        stack.exit_routine(f1);
        assert!(stack.routines.is_empty());
        assert_that!(stack.statement(root.id).unwrap().budget, eq(4));

        // Exiting an unknown routine id is a safe no-op.
        stack.exit_routine(f2);
        assert_that!(stack.statement(root.id).unwrap().budget, eq(4));
    }

    #[pgrx::pg_test]
    fn subtransaction_abort_unwinds_matching_calls_and_preserves_outer() {
        let c2 = ctx("0000000000000002");
        let policy = Policy {
            trace_transactions: false,
            trace_statements: true,
            trace_parallel_workers: false,
            nested_limit: 5,
        };
        let f_inner = RoutineId(1);

        let mut stack = Stack::new();
        let outer = stack.enter_statement(
            Subxid(1),
            false,
            true,
            Callers {
                transaction: None,
                statement: Some(c2),
            },
            &policy,
        );
        // Idle outer cursor declared at Subxid(1).
        let outer_cursor =
            stack.enter_statement(Subxid(1), false, true, Callers::default(), &policy);
        stack.pop_call(outer_cursor.id);

        // Routine and failing call inside Subxid(2), plus active outer cursor running inside Subxid(2).
        stack.enter_routine(f_inner, Subxid(2), 3);
        let inner = stack.enter_statement(Subxid(2), false, true, Callers::default(), &policy);
        assert_that!(stack.push_call(outer_cursor.id, Subxid(2)), eq(true));

        let unwound = stack.abort_subtransaction(Subxid(2));
        assert_that!(
            unwound.failed,
            elements_are![
                eq(&EndedSpan {
                    id: inner.id,
                    dropped_children: 0
                }),
                eq(&EndedSpan {
                    id: outer_cursor.id,
                    dropped_children: 0
                }),
            ]
        );
        assert!(unwound.finished.is_empty());
        assert!(unwound.unstarted.is_none());
        assert_that!(stack.depth(), eq(1));
        assert!(stack.routines.is_empty());
        // Routine delegated 3, inner spent 1, leaving 2 to refund + 1 kept by outer (+1 for outer_cursor) = 3.
        assert_that!(stack.statement(outer.id).unwrap().budget, eq(3));

        // Reassigning a committed subtransaction transfers ownership to parent.
        let inner2 = stack.enter_statement(Subxid(3), false, true, Callers::default(), &policy);
        stack.reassign_subxid(Subxid(3), Subxid(1));
        let unwound_none = stack.abort_subtransaction(Subxid(3));
        assert!(unwound_none.failed.is_empty());
        assert_that!(stack.depth(), eq(2));

        stack.finish_statement(inner2.id);
        stack.finish_statement(outer.id);
    }

    #[pgrx::pg_test]
    fn transaction_abort_splits_active_and_idle_statements() {
        let c1 = ctx("0000000000000001");
        let c2 = ctx("0000000000000003");
        let policy = Policy {
            trace_transactions: true,
            trace_statements: true,
            trace_parallel_workers: false,
            nested_limit: 5,
        };

        let mut stack = Stack::new();
        assert_that!(stack.begin_transaction(Some(c1.clone()), &policy), eq(true));

        // Idle portal suspended at depth 0.
        let idle = stack.enter_statement(Subxid(1), true, true, Callers::default(), &policy);
        stack.pop_call(idle.id);

        // Active statement with `C2` running when abort strikes.
        let active = stack.enter_statement(
            Subxid(1),
            true,
            true,
            Callers {
                transaction: None,
                statement: Some(c2),
            },
            &policy,
        );

        let retained = stack.abort_transaction(true);
        assert_that!(
            retained.failed,
            elements_are![eq(&EndedSpan {
                id: active.id,
                dropped_children: 0
            })]
        );
        assert_that!(
            retained.finished,
            elements_are![eq(&EndedSpan {
                id: idle.id,
                dropped_children: 0
            })]
        );
        assert!(retained.unstarted.is_none());
        assert!(retained.transaction.is_none());
        assert_that!(stack.depth(), eq(0));
        assert_that!(stack.has_transaction_state(), eq(true));
        assert_that!(stack.has_transaction_span(), eq(true));

        // Subsequent top-level unstarted error before ROLLBACK.
        stack.enter_unstarted_error(Subxid(1), true, Callers::default(), &policy);
        let ended = stack.abort_transaction(false);
        assert!(ended.failed.is_empty());
        assert!(ended.finished.is_empty());
        assert!(ended.unstarted.is_some());
        let tx = ended.transaction.unwrap();
        assert_that!(tx.context.trace_id, eq(c1.trace_id));
        assert_that!(tx.parent, some(eq(c1.span_id)));
        assert_that!(stack.has_transaction_state(), eq(false));
        assert_that!(stack.has_transaction_span(), eq(false));
        assert_that!(stack.current(), none());
    }

    #[pgrx::pg_test]
    fn stack_deferred_transaction_state_and_resolution() {
        let enabled = Policy {
            trace_transactions: true,
            ..Policy::default()
        };
        let disabled = Policy {
            trace_transactions: false,
            ..Policy::default()
        };

        // Case 1: Tracing off at BEGIN stays Deferred { traced: false } and resolves without a span.
        let mut stack = Stack::new();
        assert_that!(stack.wants_transaction_caller(), eq(true));
        assert_that!(stack.has_transaction_state(), eq(false));
        assert_that!(stack.has_transaction_span(), eq(false));

        assert_that!(stack.begin_transaction(None, &disabled), eq(false));
        assert_that!(stack.wants_transaction_caller(), eq(true));
        assert_that!(stack.has_transaction_state(), eq(true));
        assert_that!(stack.has_transaction_span(), eq(false));

        let c1 = ctx("0000000000000001");
        stack.resolve_deferred_transaction(Some(c1.clone()));
        assert_that!(stack.wants_transaction_caller(), eq(false));
        assert_that!(stack.has_transaction_span(), eq(false));
        assert_that!(stack.current(), some(eq(&c1)));
        assert!(stack.end_transaction().is_none());

        // Case 2: Tracing on at BEGIN, then resolved without subsequent statements, mints `T`.
        assert_that!(stack.begin_transaction(None, &enabled), eq(true));
        assert_that!(stack.has_transaction_state(), eq(true));
        assert_that!(stack.wants_transaction_caller(), eq(true));
        stack.resolve_deferred_transaction(Some(c1.clone()));
        assert_that!(stack.has_transaction_span(), eq(true));
        let tx = stack.end_transaction().unwrap();
        assert_that!(tx.context.trace_id, eq(c1.trace_id));
        assert_that!(tx.parent, some(eq(c1.span_id)));

        // Case 3: Deferred { traced: true } still mints a root span if end_transaction runs directly.
        assert_that!(stack.begin_transaction(None, &enabled), eq(true));
        let fallback_tx = stack.end_transaction().unwrap();
        assert_that!(fallback_tx.parent, none());
        assert!(fallback_tx.context.span_id.is_valid());
    }
}
