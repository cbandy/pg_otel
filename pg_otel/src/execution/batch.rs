// SPDX-License-Identifier: MIT

//! Per-message byte cursor for multi-statement simple query batches.
//!
//! Tracks where the previous statement ended so leading SQL comments can be recovered on
//! PostgreSQL 18+ and synthetic error spans anchor to the failing statement's remainder. Cleared
//! via a one-shot `MessageContext` reset callback strictly between client protocol messages.

use core::cell::{Cell, UnsafeCell};
use core::ptr;
use pgrx::pg_sys;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Cursor {
    Offset(usize),
    End,
}

thread_local! {
    /// Starting byte offset of the unparsed remainder in a multi-statement simple query batch.
    ///
    /// Since PostgreSQL 18, `PlannedStmt::stmt_location` advances past leading comments to the
    /// first SQL keyword. This marks where the previous statement ended so leading comments can be
    /// recovered without backward scanning, and anchors synthetic error spans when a batch aborts.
    static CURSOR: Cell<Cursor> = const { Cell::new(Cursor::Offset(0)) };

    /// Callback node linked into `MessageContext` reset callbacks. PostgreSQL never frees this
    /// and pops it before invoking `func`. `func` is `Some` while linked and `None` otherwise.
    static MESSAGE_RESET: UnsafeCell<pg_sys::MemoryContextCallback> = const {
        UnsafeCell::new(pg_sys::MemoryContextCallback {
            func: None,
            arg: ptr::null_mut(),
            next: ptr::null_mut(),
        })
    };
}

/// Registers our one-shot reset callback on `MessageContext` on the first statement of a client
/// protocol message so the batch cursor clears strictly when the message ends (including on
/// errors, trailing comments, and empty semicolons).
pub(super) fn enter_statement() {
    let ctx = unsafe { pg_sys::MessageContext }; // NULL in parallel/background workers.
    if !ctx.is_null() {
        MESSAGE_RESET.with(|callback| unsafe {
            let p = callback.get();
            if (*p).func.is_none() {
                (*p).func = Some(message_reset);
                pg_sys::MemoryContextRegisterResetCallback(ctx, p);
            }
        });
    }

    /// Callback invoked by PostgreSQL immediately before `MessageContext` is reset or deleted.
    ///
    /// # Safety
    ///
    /// Called by PostgreSQL via C FFI as a `MemoryContextCallbackFunction` with `#[pgrx::pg_guard]`.
    #[allow(clippy::missing_safety_doc)]
    #[pgrx::pg_guard]
    unsafe extern "C-unwind" fn message_reset(_arg: pgrx::void_mut_ptr) {
        MESSAGE_RESET.with(|callback| unsafe { (*callback.get()).func = None });
        reset();
    }
}

/// Advances the batch cursor to `stmt_location + stmt_len`, or marks it at `End` when the final
/// statement runs to EOF. Resets occur only in the callback registered in [`enter_statement`].
pub(super) fn advance(stmt_location: i32, stmt_len: i32) {
    // Leave the cursor unchanged when `stmt_location < 0` (PostgreSQL only sets `-1` on parallel
    // worker `PlannedStmt`).
    if stmt_location < 0 {
        return;
    }

    CURSOR.set(if stmt_len <= 0 {
        Cursor::End
    } else {
        stmt_location
            .checked_add(stmt_len)
            .map_or(Cursor::End, |end| Cursor::Offset(end as usize))
    });
}

/// Returns the current batch cursor byte offset, or `usize::MAX` once past the final statement.
pub(super) fn offset() -> usize {
    match CURSOR.get() {
        Cursor::Offset(n) => n,
        Cursor::End => usize::MAX,
    }
}

/// Calls `f` with the unparsed tail of `debug_query_string` starting at the current batch cursor,
/// or `None` when unavailable or past the final statement.
pub(super) fn with_remainder<R>(f: impl FnOnce(Option<&[u8]>) -> R) -> R {
    let sql = unsafe { super::cstr_to_bytes(pg_sys::debug_query_string) };
    let tail = match (sql, CURSOR.get()) {
        (Some(sql), Cursor::Offset(offset)) => sql.get(offset..),
        _ => None,
    };

    // Passing via `FnOnce` keeps the `debug_query_string` borrow scoped to `f`.
    f(tail)
}

/// Resets the batch cursor to the start of the query string.
fn reset() {
    CURSOR.set(Cursor::Offset(0));
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    #[test]
    fn cursor_tracks_offsets_and_reset() {
        reset();
        advance(0, 8);
        assert_that!(CURSOR.get(), eq(Cursor::Offset(8)));

        advance(10, 8);
        assert_that!(CURSOR.get(), eq(Cursor::Offset(18)));

        advance(18, 0);
        assert_that!(CURSOR.get(), eq(Cursor::End));
        assert_that!(offset(), eq(usize::MAX));

        advance(-1, 0);
        assert_that!(CURSOR.get(), eq(Cursor::End));

        CURSOR.set(Cursor::Offset(5));
        reset();
        assert_that!(CURSOR.get(), eq(Cursor::Offset(0)));
    }
}
