// SPDX-License-Identifier: MIT

use crate::shmem::{Queue, QueueSharedMemory};
use core::ffi::CStr;
use pgrx::bgworkers::{BackgroundWorker, SignalWakeFlags};
use pgrx::pg_sys;
use std::time;

// IPC queue in shared memory. Other backends will produce telemetry to be consumed by the
// background worker.
static QUEUE: QueueSharedMemory = QueueSharedMemory::new(c"pg_otel_exporter_queue", || {
    1024 * 1024 // TODO: make configurable, PGC_POSTMASTER
});

pub fn initialize_worker() {
    #[cfg(debug_assertions)]
    crate::assert_postmaster_startup();

    pgrx::pg_shmem_init!(QUEUE);

    pgrx::bgworkers::BackgroundWorkerBuilder::new("OpenTelemetry exporter")
        .set_start_time(pgrx::bgworkers::BgWorkerStartTime::PostmasterStart)
        .set_restart_time(Some(time::Duration::from_secs(1)))
        .set_function("exporter_main")
        .set_library(crate::PG_OTEL_LIBRARY)
        .load();
}

/// Returns whether the current process is this extension's exporter background worker.
pub fn is_worker() -> bool {
    let Some(entry) = (unsafe { pg_sys::MyBgworkerEntry.as_ref() }) else {
        return false;
    };

    // Check `bgw_library_name` byte-wise first. These values are from other workers, and the
    // meaning of other fields are unknown until it matches.
    if unsafe { CStr::from_ptr(entry.bgw_library_name.as_ptr()) }.to_bytes()
        != crate::PG_OTEL_LIBRARY.as_bytes()
    {
        return false;
    }

    // No UTF-8 validation needed; compare raw bytes.
    unsafe { CStr::from_ptr(entry.bgw_function_name.as_ptr()) }.to_bytes() == b"exporter_main"
}

pub fn send(data: &crate::BytesMut, notify: bool) {
    let result = QUEUE.push(data);
    if notify && result.is_ok() {
        QUEUE.notify();
    }
}

pub fn send_one(data: &crate::BytesMut) {
    send(data, true);
}

/// Export an accumulated batch of OTLP data.
fn export_batch(batch: &[Vec<u8>]) {
    use crate::otlp::*;

    let scope = InstrumentationScope::build()
        .name(crate::PG_OTEL_LIBRARY)
        .version(crate::PG_OTEL_VERSION)
        .finish();

    let records: Vec<LogRecord> = batch
        .iter()
        .filter_map(|bytes| prost::Message::decode(bytes.as_slice()).ok())
        .collect();

    let spans: Vec<Span> = batch
        .iter()
        .filter_map(|bytes| prost::Message::decode(bytes.as_slice()).ok())
        .collect();

    let resource = crate::config::resource();

    if !records.is_empty() {
        let path = "v1/logs";

        let scope_logs = ScopeLogs::new(scope.clone(), records);
        let resource_logs = ResourceLogs::new(resource.clone(), vec![scope_logs]);
        let service_request = ExportLogsServiceRequest::new(vec![resource_logs]);

        let mut body = Vec::new();
        if let Err(error) = prost::Message::encode(&service_request, &mut body) {
            pgrx::warning!("pg_otel: failed to encode OTLP {path} request: {error}");
        } else {
            export_otlp(path, "application/x-protobuf", body);
        }
    }

    if !spans.is_empty() {
        let path = "v1/traces";

        let scope_spans = ScopeSpans::new(scope.clone(), spans);
        let resource_spans = ResourceSpans::create(resource, vec![scope_spans]);
        let service_request = ExportTraceServiceRequest::new(vec![resource_spans]);

        let mut body = Vec::new();
        if let Err(error) = prost::Message::encode(&service_request, &mut body) {
            pgrx::warning!("pg_otel: failed to encode OTLP {path} request: {error}");
        } else {
            export_otlp(path, "application/x-protobuf", body);
        }
    }
}

fn export_otlp(path: &str, content: &str, body: Vec<u8>) {
    let endpoint = crate::config::otlp_endpoint();
    let timeout = crate::config::otlp_timeout();

    let mut request = match reqwest::blocking::Client::builder()
        .timeout(timeout)
        .build()
    {
        Ok(client) => client.post(endpoint.join(path).unwrap().as_str()),
        Err(error) => {
            return pgrx::warning!("pg_otel: failed to build HTTP client: {error}");
        }
    };

    for (k, v) in crate::config::otlp_headers() {
        request = request.header(k, v);
    }

    let response = match request.header("Content-Type", content).body(body).send() {
        Ok(response) => response,
        Err(error) => {
            return pgrx::warning!("pg_otel: failed to send OTLP {path} batch: {error}");
        }
    };

    if let status = response.status()
        && !status.is_success()
    {
        pgrx::warning!("pg_otel: export HTTP {path} failed with status: {status}");
    }
}

#[unsafe(no_mangle)]
#[pgrx::pg_guard]
pub extern "C-unwind" fn exporter_main(_arg: pg_sys::Datum) {
    // Immediately register handlers and unblock signals.
    // These handlers set MyLatch, ConfigReloadPending, and ShutdownRequestPending.
    BackgroundWorker::attach_signal_handlers(SignalWakeFlags::SIGHUP | SignalWakeFlags::SIGTERM);

    pgrx::log!("{} is starting", BackgroundWorker::get_name());

    let mut batch = Vec::new();
    let mut limit = crate::config::otlp_batch_max_items();
    QUEUE.set_latch(unsafe { pg_sys::MyLatch });

    let mut shutdown_deadline: Option<time::Instant> = None;
    let max_shutdown_delay = time::Duration::from_secs(5);

    loop {
        // Check for configuration changes before doing any work.
        // SAFETY: This is set atomically by the SIGHUP handler and is safe to read here.
        if unsafe { pg_sys::ConfigReloadPending } != 0 {
            // Reset the signal flag then load the config file.
            // SAFETY: These are safe to call from the main thread.
            unsafe { pg_sys::ConfigReloadPending = 0 };
            unsafe { pg_sys::ProcessConfigFile(pg_sys::GucContext::PGC_SIGHUP) };

            limit = crate::config::otlp_batch_max_items();
        }

        while let Some(data) = QUEUE.pop() {
            batch.push(data);

            if batch.len() >= limit {
                export_batch(&batch);
                batch.clear();
            }
        }
        if !batch.is_empty() {
            export_batch(&batch);
            batch.clear();
        }

        // When this process as been signaled to terminate, check for work more frequently and exit
        // only after other backends have stopped.
        //
        // SAFETY: This is set atomically by the SIGTERM handler and is safe to read here.
        let next_wait = if unsafe { pg_sys::ShutdownRequestPending } != 0 {
            let now = time::Instant::now();
            let deadline = *shutdown_deadline.get_or_insert_with(|| now + max_shutdown_delay);

            // Continue exporting telemetry until all client backends and workers have terminated.
            // Auxiliary processes (checkpointer, bgwriter, walwriter) are ignored/excluded here
            // because they are not signaled until AFTER all background workers terminate.
            //
            // SAFETY: `CountDBBackends` acquires `ProcArrayLock` internally.
            if now >= deadline || unsafe { pg_sys::CountDBBackends(pg_sys::InvalidOid) } <= 0 {
                break;
            }

            crate::config::otlp_batch_max_delay()
                .min(deadline.saturating_duration_since(now))
                .min(time::Duration::from_millis(100))
        } else {
            crate::config::otlp_batch_max_delay()
        };

        // Sleep until (1) `next_wait` elapses, (2) the latch is set by a `QUEUE` producer, or (3)
        // the latch is set by a SIGHUP or SIGTERM handler. Zero here waits forever, so clamp the
        // value to at least one.
        BackgroundWorker::wait_latch(Some(next_wait.max(time::Duration::from_millis(1))));
    }

    // Received a SIGTERM; gracefully shutdown by draining the queue.
    while let Some(data) = QUEUE.pop() {
        batch.push(data);

        if batch.len() >= limit {
            export_batch(&batch);
            batch.clear();
        }
    }
    if !batch.is_empty() {
        export_batch(&batch);
        batch.clear();
    }

    pgrx::log!("{} stopped", BackgroundWorker::get_name());
}

#[cfg(any(test, feature = "pg_test"))]
const TEST_FENCE_NAME: &str = "pg_otel.test.fence";

/// Enqueues a sentinel log record tagged with `marker` directly onto `QUEUE` and wakes the exporter.
#[cfg(any(test, feature = "pg_test"))]
pub fn send_log_fence(marker: &str) {
    use crate::otlp::{KeyValue, KeyValueExt, LogRecord, LogRecordExt};

    let record = LogRecord::build()
        // Non-zero `time_unix_nano` ensures `Span::decode` rejects this payload.
        .time_unix_nano(1)
        .attribute(KeyValue::new_string(TEST_FENCE_NAME, marker))
        .finish();

    let mut buffer = crate::BytesMut::new();
    prost::Message::encode(&record, &mut buffer).expect("failed to encode test log fence");
    send_one(&buffer);
}

/// Enqueues a sentinel span tagged with `marker` directly onto `QUEUE` and wakes the exporter.
#[cfg(any(test, feature = "pg_test"))]
pub fn send_trace_fence(marker: &str) {
    use crate::otlp::{KeyValue, KeyValueExt, Span, SpanExt};

    let span = Span::build()
        // Non-zero `trace_id` ensures `LogRecord::decode` rejects this payload.
        .trace_id(vec![0xff; 16])
        .attribute(KeyValue::new_string(TEST_FENCE_NAME, marker))
        .finish();

    let mut buffer = crate::BytesMut::new();
    prost::Message::encode(&span, &mut buffer).expect("failed to encode test trace fence");
    send_one(&buffer);
}

#[cfg(test)]
pub mod tests {
    use prost::Message;
    use std::sync::LazyLock;
    use tiny_http::*;

    /// Mock OTLP collector for integration testing.
    ///
    /// The Rust test binary invokes this constructor once before initializing Postgres.
    /// The server here listens for OTLP requests on a random port until the Rust test binary exits.
    ///
    /// NOTE: The `[pg_test]` macro (1) turns the function body into a SQL function annotated with
    /// `#[cfg(feature = "pg_test")]` and (2) changes the test function into one remote call of that
    /// SQL function.
    ///
    /// For the test function body to validate the OTLP requests sent to this listener, it must
    /// reach (back) from the Postgres process to the test runner process.
    pub static HTTP_OTLP_SERVER: LazyLock<ListenAddr> = LazyLock::new(|| {
        let addr = ConfigListenAddr::from_socket_addrs("127.0.0.1:0").unwrap();
        let config = ServerConfig { addr, ssl: None };
        let server = Server::new(config).unwrap();
        let mut sink = OTLP::default();
        let bound = server.server_addr();

        std::thread::spawn(move || {
            while let Ok(request) = server.recv() {
                sink.handle(request);
            }
        });

        bound
    });

    trait Drain {
        type Out;

        fn drain_to(&mut self, marker: &str) -> Option<Self::Out>;
        fn has_fence(attrs: &[crate::otlp::KeyValue], marker: &str) -> bool {
            use opentelemetry_proto::tonic::common::v1::any_value::Value;

            attrs.iter().any(|kv| {
                kv.key == super::TEST_FENCE_NAME
                    && matches!(
                        kv.value.as_ref().and_then(|v| v.value.as_ref()),
                        Some(Value::StringValue(s)) if s == marker
                    )
            })
        }
    }

    impl Drain for Vec<crate::otlp::ResourceLogs> {
        type Out = crate::otlp::LogsData;

        fn drain_to(&mut self, marker: &str) -> Option<Self::Out> {
            use crate::otlp::LogsDataExt;

            let fence = self.iter().position(|r| {
                r.scope_logs.iter().any(|s| {
                    s.log_records
                        .iter()
                        .any(|v| Self::has_fence(&v.attributes, marker))
                })
            })?;

            let mut out: Vec<_> = self.drain(..=fence).collect();
            for s in &mut out[fence].scope_logs {
                s.log_records
                    .retain(|v| !Self::has_fence(&v.attributes, marker));
            }
            Some(Self::Out::new(out))
        }
    }

    impl Drain for Vec<crate::otlp::ResourceSpans> {
        type Out = crate::otlp::TracesData;

        fn drain_to(&mut self, marker: &str) -> Option<Self::Out> {
            use crate::otlp::TracesDataExt;

            let fence = self.iter().position(|r| {
                r.scope_spans.iter().any(|s| {
                    s.spans
                        .iter()
                        .any(|v| Self::has_fence(&v.attributes, marker))
                })
            })?;

            let mut out: Vec<_> = self.drain(..=fence).collect();
            for s in &mut out[fence].scope_spans {
                s.spans.retain(|v| !Self::has_fence(&v.attributes, marker));
            }
            Some(Self::Out::new(out))
        }
    }

    #[derive(Default)]
    struct OTLP {
        logs: Vec<crate::otlp::ResourceLogs>,
        traces: Vec<crate::otlp::ResourceSpans>,
        waiter_logs: Option<(String, Request)>,
        waiter_traces: Option<(String, Request)>,
    }

    impl OTLP {
        fn handle(&mut self, request: Request) {
            match (request.method(), request.url()) {
                // https://opentelemetry.io/docs/specs/otlp#otlphttp
                (Method::Post, "/v1/logs") => self.handle_otlp_logs(request),
                (Method::Post, "/v1/traces") => self.handle_otlp_traces(request),

                // Returns all items of a requested signal once the matching fence marker arrives;
                // "/test/{signal}/{marker}"
                (Method::Get, url) if url.starts_with("/test/") => {
                    let path = url.strip_prefix("/test/").unwrap();
                    let (signal, marker) = path.split_once('/').unwrap_or((path, ""));
                    let (signal, marker) = (signal.to_owned(), marker.to_owned());
                    self.handle_test(request, signal, marker);
                }
                _ => self.reject(request, None),
            }
        }

        fn handle_otlp_logs(&mut self, mut request: Request) {
            let n = request.body_length().unwrap_or(0);
            let mut body = crate::BytesMut::zeroed(n);
            let _ = request.as_reader().read_exact(body.as_mut());

            match crate::otlp::ExportLogsServiceRequest::decode(body) {
                Err(error) => self.reject(request, Some(error.into())),
                Ok(export) => {
                    self.logs.extend(export.resource_logs);
                    let _ = request.respond(Response::empty(200));

                    if let Some((marker, _)) = &self.waiter_logs
                        && let Some(drained) = self.logs.drain_to(marker)
                        && let Some((_, waiter)) = self.waiter_logs.take()
                    {
                        let body = prost::Message::encode_to_vec(&drained);
                        Self::respond_proto(waiter, body);
                    }
                }
            }
        }

        fn handle_otlp_traces(&mut self, mut request: Request) {
            let n = request.body_length().unwrap_or(0);
            let mut body = crate::BytesMut::zeroed(n);
            let _ = request.as_reader().read_exact(body.as_mut());

            match crate::otlp::ExportTraceServiceRequest::decode(body) {
                Err(error) => self.reject(request, Some(error.into())),
                Ok(export) => {
                    self.traces.extend(export.resource_spans);
                    let _ = request.respond(Response::empty(200));

                    if let Some((marker, _)) = &self.waiter_traces
                        && let Some(drained) = self.traces.drain_to(marker)
                        && let Some((_, waiter)) = self.waiter_traces.take()
                    {
                        let body = prost::Message::encode_to_vec(&drained);
                        Self::respond_proto(waiter, body);
                    }
                }
            }
        }

        fn handle_test(&mut self, request: Request, signal: String, marker: String) {
            match signal.as_str() {
                "logs" if !marker.is_empty() => {
                    if let Some(drained) = self.logs.drain_to(&marker) {
                        let body = prost::Message::encode_to_vec(&drained);
                        Self::respond_proto(request, body);
                    } else {
                        self.waiter_logs = Some((marker, request));
                    }
                }
                "traces" if !marker.is_empty() => {
                    if let Some(drained) = self.traces.drain_to(&marker) {
                        let body = prost::Message::encode_to_vec(&drained);
                        Self::respond_proto(request, body);
                    } else {
                        self.waiter_traces = Some((marker, request));
                    }
                }
                _ => self.reject(request, None),
            }
        }

        fn respond_proto(request: Request, body: Vec<u8>) {
            let proto: Header = "Content-Type: application/x-protobuf".parse().unwrap();
            let _ = request.respond(
                Response::empty(200)
                    .with_header(proto)
                    .with_data(&body[..], Some(body.len())),
            );
        }

        fn reject(&self, request: Request, error: Option<eyre::Error>) {
            if let Some(error) = error {
                let body = error.to_string();
                let _ = request.respond(Response::new(
                    StatusCode(400),
                    Vec::new(),
                    body.as_bytes(),
                    Some(body.len()),
                    None,
                ));
            } else {
                let _ = request.respond(Response::empty(400));
            }
        }
    }
}
