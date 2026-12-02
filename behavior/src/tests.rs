// SPDX-License-Identifier: MIT

use pgrx::pg_sys;
use std::{ffi, fs, path};

mod cursors;
mod debug_query_string;
mod dml;
mod errors;
mod explain;
mod fmgr;
mod guc;
mod parallel;
mod prepared;
mod shutdown;
mod statement_offsets;
mod transaction_state;
mod transactions;
mod triggers;
mod utility;

fn clear_trace(filename: &str) {
    let data = unsafe { ffi::CStr::from_ptr(pg_sys::DataDir) };

    // ignore missing
    let _ = fs::remove_file(
        path::Path::new(&data.to_string_lossy().into_owned()).join(format!("{filename}.tsv")),
    );
}

struct TraceRow {
    pid: &'static str,
    hook: &'static str,
    phase: &'static str,
    tx_state: &'static str,
    tx_block: &'static str,
    tx_aborted: &'static str,
    tx_sub: &'static str,
    tx_subxid: &'static str,
    worker: &'static str,
    in_parallel_mode: &'static str,
    trigger_depth: &'static str,
    proc_exit: &'static str,
    dqs: &'static str,
    dqs_ptr: &'static str,
    details: &'static str,
}

fn read_trace_rows(filename: &str) -> Vec<TraceRow> {
    let data = unsafe { ffi::CStr::from_ptr(pg_sys::DataDir) };
    let filepath =
        path::Path::new(&data.to_string_lossy().into_owned()).join(format!("{filename}.tsv"));

    let Ok(content) = fs::read_to_string(filepath) else {
        return vec![];
    };
    let content: &'static str = Box::leak(content.into_boxed_str());

    content
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(16, '\t');
            let pid = parts.next()?;
            let _seq = parts.next()?;
            Some(TraceRow {
                pid,
                hook: parts.next()?,
                phase: parts.next()?,
                tx_state: parts.next()?,
                tx_block: parts.next()?,
                tx_aborted: parts.next()?,
                tx_sub: parts.next()?,
                tx_subxid: parts.next()?,
                worker: parts.next()?,
                in_parallel_mode: parts.next()?,
                trigger_depth: parts.next()?,
                proc_exit: parts.next()?,
                dqs: parts.next()?,
                dqs_ptr: parts.next()?,
                details: parts.next()?,
            })
        })
        .collect()
}

fn read_trace(filename: &str) -> Vec<(&'static str, &'static str)> {
    read_trace_rows(filename)
        .into_iter()
        .map(|row| (row.hook, row.phase))
        .collect()
}

fn new_client(filename: &str) -> postgres::Client {
    // clear any leftovers
    clear_trace(filename);

    let conn_str: String = pgrx::Spi::get_one_with_args(
        "SELECT format('host=%L port=%L user=%L dbname=%L options=%L', \
                split_part(current_setting('unix_socket_directories'), ',', 1), \
                current_setting('port'), current_user, current_database(), \
                format('-c behavior.trace_file=%s.tsv', $1))",
        &[filename.into()],
    )
    .expect("failed to generate connection string")
    .expect("some connection string");

    postgres::Client::connect(&conn_str, postgres::NoTls).unwrap()
}

fn setup_test(filename: &str) -> postgres::Client {
    const FNV: u64 = 0x811C9DC5;
    const KEY: i64 = FNV as i64;
    pgrx::Spi::get_one::<()>(format!("SELECT pg_advisory_xact_lock({KEY})").as_str())
        .expect("failed to acquire pg_advisory_xact_lock");

    new_client(filename)
}
