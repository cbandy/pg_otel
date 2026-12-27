This is a pgrx extension for emitting telemetry about PostgreSQL at runtime.

- **Target Personas**: `docs/personas.md` defines the primary users and their operational priorities.

## Development

- **Workspace Crates**:
  - `pg_otel`: The OpenTelemetry extension.
  - `behavior`: Standalone characterization-test extension for empirically cataloging PostgreSQL runtime behavior before changing `pg_otel`. Retains tests for older PostgreSQL releases for reference, even after they are retired from active CI.
- **Testing**: Use `cargo pgrx test` (NOT `cargo test`) to run tests.
- **Workflow**: Test with `cargo pgrx test pg15` for fast iteration; before completing changes that touch hooks, shared memory, or Postgres internals, run `cargo fmt --check`, `cargo clippy --all-targets`, and verify across every `pgXX` feature in the crate's `Cargo.toml`.
- **PostgreSQL Ground Truth**: Verify hook signatures and Postgres behavior against the C headers and backend source in `${PGRX_HOME:-~/.pgrx}/` (or via `cargo pgrx info path <pgXX>`) rather than assuming single-version behavior generalizes.
- **Version Conditionals**: In `std::cfg_select!`, match older PostgreSQL versions explicitly and place the newest behavior in the `_ =>` catch-all arm — except in `behavior/src/lib.rs`, where every `pgXX` feature is listed explicitly so new PostgreSQL releases fail to compile until hook signatures are verified.
- **Boundary Type Adaptation**: Keep internal domain logic free of defensive guards (such as `.max(0)`) by adapting raw PostgreSQL C primitives into semantic Rust types (`u32`, `Option<&CStr>`) directly at the GUC boundary in `pg_otel::config`.

## Architectural Decision Records (ADRs)

ADRs are located in `docs/decisions/` and follow the [MADR](https://adr.github.io/madr) format.

- **Consult Existing ADRs**: When exploring, proposing, or modifying components, review relevant records in `docs/decisions/`.
- **Proposing Decisions**: When proposing architectural changes or significant technical trade-offs, follow the template in `docs/decisions/adr-template/README.md`.
- **Process & Concurrency Constraints**: See `.agents/rules/postgres-constraints.md` for critical constraints (e.g., no threading; non-blocking hooks).

## PostgreSQL Technical References

- **Process Architecture & Lifecycles**: `docs/postgres/lifecycle.md` details the Postmaster supervisor model, background worker lifecycles, shared-memory startup hooks, latches, and shutdown phases.
- **Extension Hook Catalog**: `docs/postgres/hooks.md` catalogs all shared-library extension hooks, function signatures, process contexts, chaining conventions, and callback registries.
- **Query, Transaction & SQL Hook Lifecycles**: `docs/postgres/sql-hooks.md` details query processing, transaction lifecycles, and hook execution ordering across utility, transaction, and DML commands.
- **Error Lifecycles**: `docs/postgres/errors.md` maps the PostgreSQL error paths and `longjmp` ordering relative to `emit_log_hook` and abort callbacks.
- **Autovacuum Lifecycles**: `docs/postgres/autovacuum.md` details worker lifecycles, per-table transaction flows, hook availability, and telemetry mechanisms.
