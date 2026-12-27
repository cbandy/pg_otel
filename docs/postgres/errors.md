# PostgreSQL Error Lifecycle

PostgreSQL has no single "statement failed" hook. An error unfolds across `longjmp` unwinding, `emit_log_hook`, and
transaction/subtransaction abort callbacks depending on where it was raised and the `TransactionState->blockState`.

---

## Error Lifecycle Matrix

- **A. Pre-execution** (parse, syntax, analysis, planning)
  - No call frame (no `PlannedStmt`) and no Rust `Drop`
  - `emit_log_hook` runs unless suppressed by `log_min_messages`
  - `xact_callback(ABORT)` or `subxact_callback(ABORT_SUB)` runs

- **B. In-statement** (`ProcessUtility` or `Executor*`)
  - Yes, call frame and Rust `Drop`
  - `emit_log_hook` runs unless suppressed
  - `xact_callback(ABORT)` or `subxact_callback(ABORT_SUB)` runs

- **C. Caught in subtransaction**
  - Yes, call frame and Rust `Drop`
  - No `emit_log_hook` call (`pl_exec.c` copies and flushes without `EmitErrorReport()`)
  - `subxact_callback(ABORT_SUB)` runs

- **D. Rejected in aborted block** (`25P02`)
  - No call frame and no Rust `Drop`
  - `emit_log_hook` runs unless suppressed
  - No `xact_callback` and no `subxact_callback` (already in `TBLOCK_ABORT` / `TBLOCK_SUBABORT`)

- **E. Utility error in aborted block** (e.g., `ROLLBACK TO` missing savepoint)
  - Yes, call frame and Rust `Drop`
  - `emit_log_hook` runs unless suppressed
  - No `xact_callback` and no `subxact_callback`

```mermaid
sequenceDiagram
  actor User
  participant Parse as Pre-execution
  participant Stmt as In-statement
  participant EmitLog as emit_log_hook
  participant Xact as xact_callback

  alt A
    User->>Parse: `blah`

    alt log_min_messages <= ERROR
      Parse->>EmitLog: ERROR
    end
    Parse->>Xact: ABORT

  else B
    User->>Stmt: `SELECT`

    alt log_min_messages <= ERROR
      Stmt->>EmitLog: ERROR
    end
    Stmt->>Xact: ABORT

  else D: aborted block
    User->>Parse: `SELECT`

    alt log_min_messages <= ERROR
      Parse->>EmitLog: ERROR (25P02)
    end
    Note over Xact: no call

  else E: aborted block
    User->>Stmt: `ROLLBACK TO missing`
    Note over Stmt: ProcessUtility + impl Drop

    alt log_min_messages <= ERROR
      Stmt->>EmitLog: ERROR (3B001)
    end
    Note over Xact: no call
  end
```

---

## Execution Ordering on `longjmp`

When a chained hook raises an error:

1. `pg_guard_ffi_boundary` catches the `longjmp` and unwinds the Rust stack as a panic → **Rust `Drop` runs**.
2. `#[pgrx::pg_guard]` catches that panic at the C ABI boundary and calls `pg_re_throw()` back into PostgreSQL.
3. PostgreSQL's `PG_CATCH` calls `EmitErrorReport()` → **`emit_log_hook` runs** (unless suppressed by `log_min_messages`).
4. PostgreSQL calls `AbortCurrentTransaction()` → **`subxact_callback(SUBXACT_EVENT_ABORT_SUB)` or `xact_callback(XACT_EVENT_ABORT)` runs** (skipped when already in `TBLOCK_ABORT` / `TBLOCK_SUBABORT`).

Because step 1 runs *before* step 3, `Drop` is strictly for hook-local bookkeeping and must consider: `emit_log_hook` still needs context for log correlation.

---

## Verified PostgreSQL Ground Truth

- **`EmitErrorReport()`**: invokes `emit_log_hook(edata)` only when `edata->output_to_server` is true.
- **`IsAbortedTransactionBlockState()`**: returns `true` for `TBLOCK_ABORT` and `TBLOCK_SUBABORT`.
- **`IsTransactionExitStmt()`**: the only four commands allowed through while aborted are `COMMIT`, `PREPARE`, `ROLLBACK`, and `ROLLBACK_TO`.
  All other commands raise `25P02` in `exec_simple_query`, `exec_parse_message`, and `exec_bind_message` before any parser, planner, utility, or executor hook runs.
  This makes them completely unobservable when `log_min_messages = fatal`.
- **PL/pgSQL `EXCEPTION`**: copies and flushes error state without invoking `EmitErrorReport()`.
- **Pre-execution bounds**: `parsetree` and `pstate` are stack-local in `postgres.c` and `analyze.c`; no global exposes `RawStmt` byte offsets during parse or analysis errors.

---

## See Also

- [Extension Hook Catalog](hooks.md)
- [Query, Transaction & SQL Hook Lifecycles](sql-hooks.md)
- [ADR 0009: Aborted Transaction Lifecycle Phases](../decisions/0009-aborted-transaction-lifecycle-phases/README.md)
