// SPDX-License-Identifier: MIT

mod batches;
mod errors;
mod nested;
mod queries;
mod transactions;
mod utility;

use postgres::SimpleQueryMessage;
use prost::Message;
use url::Url as URL;

use crate::otlp::*;

struct TracingHarness {
    client: postgres::Client,
    traces: URL,
    logs: URL,
}

impl TracingHarness {
    fn new() -> Result<Self, postgres::Error> {
        crate::acquire_test_lock();
        let client = crate::connect_test_client();
        let base = crate::config::otlp_endpoint();

        Ok(Self {
            client,
            traces: base.join("/test/traces").unwrap(),
            logs: base.join("/test/logs").unwrap(),
        })
    }

    /// Drains any residual telemetry for the specified signals from the queue and mock collector
    /// and sets `otel.export_traces` and/or `otel.export_logs`.
    fn enable_telemetry(&mut self, signals: &str) -> Result<(), postgres::Error> {
        let mut sql = String::new();
        if signals.contains("trace") || signals.contains("span") {
            let _ = self.collect_spans();
            sql.push_str("SET otel.export_traces = on; ");
        }
        if signals.contains("log") {
            let _ = self.collect_logs();
            sql.push_str("SET otel.export_logs = on; ");
        }
        self.client.batch_execute(&sql)
    }

    /// Drains any residual spans from the mock collector and sets `otel.export_traces = on`.
    fn enable_tracing(&mut self) -> Result<(), postgres::Error> {
        self.enable_telemetry("traces")
    }

    /// Send one [Query](https://www.postgresql.org/docs/current/protocol-flow.html#PROTOCOL-FLOW-SIMPLE-QUERY)
    /// message ('Q') to the backend.
    ///
    /// To execute an [Extended Query](https://www.postgresql.org/docs/current/protocol-flow.html#PROTOCOL-FLOW-EXT-QUERY)
    /// flow (Parse, Describe, Bind, Execute), use `client.query` instead.
    fn simple_query(&mut self, query: &str) -> Result<Vec<SimpleQueryMessage>, postgres::Error> {
        self.client.simple_query(query)
    }

    fn next_fence_marker() -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_FENCE: AtomicU64 = AtomicU64::new(1);

        format!(
            "{}-{}",
            std::process::id(),
            NEXT_FENCE.fetch_add(1, Ordering::Relaxed)
        )
    }

    fn fetch_fenced(&self, base: &URL, marker: &str) -> crate::BytesMut {
        let url = base.join(&format!("{}/{marker}", base.path())).unwrap();
        let client = reqwest::blocking::Client::builder()
            .timeout(crate::config::otlp_timeout())
            .build()
            .expect("failed to build HTTP client");

        let response = client
            .get(url)
            .send()
            .expect("timed out waiting for test fence");
        let body = response.bytes().expect("failed to read test response");
        crate::BytesMut::from(body.as_ref())
    }

    /// Synchronizes with the client backend before sending a fence.
    ///
    /// PostgreSQL flushes `ErrorResponse` inside `EmitErrorReport()` *before* calling
    /// `AbortCurrentTransaction()` (which invokes `xact_callback(XACT_EVENT_ABORT)`), and
    /// `postgres::Client` returns `Err` on `ErrorResponse` without waiting for `ReadyForQuery`.
    /// An empty simple query forces the backend to finish abort recovery first while emitting no
    /// spans or logs.
    fn sync_client(&mut self) {
        self.client
            .simple_query("")
            .expect("failed to synchronize test client");
    }

    /// Enqueues a log fence directly onto the shared-memory queue and waits until the mock
    /// collector delivers all log records up to (and excluding) that fence.
    fn collect_logs(&mut self) -> Vec<LogRecord> {
        self.sync_client();
        let marker = Self::next_fence_marker();
        crate::exporter::send_log_fence(&marker);

        let body = self.fetch_fenced(&self.logs, &marker);
        let decoded = LogsData::decode(body).expect("failed to decode LogsData");

        decoded
            .resource_logs
            .into_iter()
            .flat_map(|rl| rl.scope_logs)
            .flat_map(|sl| sl.log_records)
            .collect()
    }

    /// Enqueues a trace fence directly onto the shared-memory queue and waits until the mock
    /// collector delivers all resource spans up to (and excluding) that fence.
    fn collect_resource_spans(&mut self) -> Vec<ResourceSpans> {
        self.sync_client();
        let marker = Self::next_fence_marker();
        crate::exporter::send_trace_fence(&marker);

        let body = self.fetch_fenced(&self.traces, &marker);
        TracesData::decode(body)
            .expect("failed to decode TracesData")
            .resource_spans
    }

    /// Enqueues a trace fence directly onto the shared-memory queue and waits until the mock
    /// collector delivers all spans up to (and excluding) that fence.
    fn collect_spans(&mut self) -> Vec<Span> {
        self.collect_resource_spans()
            .into_iter()
            .flat_map(|rs| rs.scope_spans)
            .flat_map(|ss| ss.spans)
            .collect()
    }
}
