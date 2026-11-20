# behavior

Internal extension containing [characterization tests](https://en.wikipedia.org/wiki/Characterization_test) for PostgreSQL runtime behavior.
These tests empirically document hook invocation order, transaction state, GUC lifecycles, parallel execution, and backend exit sequencing that `pg_otel` relies on.
This crate is for development and verification only; do not install it in production.

For PostgreSQL reference material alongside the tests, see [docs/postgres](../docs/postgres/).

## How It Works

When preloaded (`shared_preload_libraries = 'behavior'`), [`src/lib.rs`](src/lib.rs) registers PostgreSQL hooks and callbacks.
Each of these appends a tab-separated row to a per-test `.tsv` file inside `DataDir` configured by GUC `behavior.trace_file`.
Tests under `src/tests/` drive client queries over Unix sockets and assert against parsed records via helpers in [`src/tests.rs`](src/tests.rs).

A single userset GUC, `behavior.guc_param`, lets tests observe check/assign hook invocations and trigger hook-driven side effects using sentinel values.

## Running Tests

Run tests with `cargo pgrx test`:

```bash
# Fast iteration against a single PostgreSQL version
cargo pgrx test pg15 -p behavior

# Run a single test by name
cargo pgrx test pg15 -p behavior -- pg_extended_query

# Verify formatting and lints
cargo fmt --check
cargo clippy --all-targets -p behavior -- -D warnings
```

Before committing changes, verify across every `pgXX` feature in [`Cargo.toml`](Cargo.toml).

## PostgreSQL Version Policy

- Older PostgreSQL versions supported by `pgrx` remain in [`Cargo.toml`](Cargo.toml) and assertions as historical reference even after retirement from CI.
- `cfg_select!` blocks in [`src/lib.rs`](src/lib.rs) list every supported `pgXX` feature explicitly so a new PostgreSQL release forces compile-time verification.
