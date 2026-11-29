// SPDX-License-Identifier: BSD-2-Clause

//! The Go worker owns concrete calls, verification and its clock. The Rust
//! coordinator owns case identities, block order and journal publication.

use super::{
    Result,
    record::{self, CaseInput},
};
use crate::plan::{Execution, InputCase, record_bytes};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    fs::File,
    io::{BufRead, BufReader, BufWriter, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    time::Duration,
};

pub(super) struct Worker {
    child: Child,
    input: BufWriter<ChildStdin>,
    output: BufReader<ChildStdout>,
}

pub(super) fn check_input_digest(
    case: &InputCase,
    name: &str,
    expected: &str,
    response: &Value,
) -> Result<()> {
    if response["digest"].as_str() != Some(expected) {
        return Err(format!(
            "{}: Go input digest differs from Rust for {name}",
            case.id()
        )
        .into());
    }
    Ok(())
}

pub(super) fn case_descriptor(case: &InputCase, execution: Execution) -> Value {
    json!({
        "id": case.worker_id("go", execution),
        "case": case,
        "record_bytes": record_bytes(&case.ty),
    })
}

impl Worker {
    pub(super) fn start(binary: &Path, execution: Execution, lock: Option<&File>) -> Result<Self> {
        let mut command = Command::new(binary);
        if let Some(lock) = lock {
            // The inherited descriptor keeps the scheduler lease while an
            // orphaned worker completes its current batch and sees stdin close.
            command.stderr(lock.try_clone()?);
        }
        Self::spawn(command.env("GOMAXPROCS", execution.threads().unwrap_or(1).to_string()))
    }

    fn spawn(command: &mut Command) -> Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        Ok(Self {
            input: BufWriter::new(child.stdin.take().expect("piped stdin")),
            output: BufReader::new(child.stdout.take().expect("piped stdout")),
            child,
        })
    }

    pub(super) fn request(&mut self, request: &Value) -> Result<Value> {
        self.exchange(request, None)
    }

    fn exchange(&mut self, request: &Value, records: Option<&CaseInput>) -> Result<Value> {
        serde_json::to_writer(&mut self.input, request)?;
        self.input.write_all(b"\n")?;
        if let Some(records) = records {
            record::write_input(records, &mut self.input)?;
        }
        self.input.flush()?;
        let mut line = String::new();
        if self.output.read_line(&mut line)? == 0 {
            return Err(format!("Go worker exited while handling {}", request["action"]).into());
        }
        let response: Value = serde_json::from_str(&line)?;
        if let Some(message) = response["error"].as_str() {
            return Err(message.to_owned().into());
        }
        Ok(response)
    }

    pub(super) fn case(
        &mut self,
        action: &str,
        name: &str,
        case: &InputCase,
        execution: Execution,
        records: Option<&CaseInput>,
    ) -> Result<Value> {
        let mut request = case_descriptor(case, execution);
        request["action"] = json!(action);
        request["implementation"] = json!(name);
        request["threads"] = json!(execution.threads().unwrap_or(1));
        request["parallel"] = json!(execution.threads().is_some());
        let result = self.exchange(&request, records)?;
        if result["id"] != request["id"] {
            return Err(format!(
                "Go worker returned the wrong timed ID for {}",
                request["id"]
            )
            .into());
        }
        Ok(result)
    }

    pub(super) fn batch(&mut self, count: usize) -> Result<Duration> {
        let result = self.request(&json!({"action":"batch", "batch":count}))?;
        let elapsed = result["elapsed_ns"].as_u64().filter(|&ns| ns > 0);
        let Some(ns) = elapsed.filter(|_| result["sorts"] == count) else {
            return Err("invalid Go batch response".into());
        };
        Ok(Duration::from_nanos(ns))
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Once the final response has been read, no worker activity should
        // carry into the next slot. Also reap a failed worker.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Go adapters from the shared catalog; capabilities are queried from the worker.
pub fn variants() -> impl Iterator<Item = super::Variant> {
    super::variant::go_variants()
}

/// Probes one language adapter without materializing an input.
pub fn capability(
    binary: &Path,
    name: &str,
    case: &InputCase,
    execution: Execution,
) -> Result<Value> {
    Worker::start(binary, execution, None)?.case("list", name, case, execution, None)
}

/// Prepares a Go operation behind the same verified-batch boundary as Rust adapters.
/// Generation, restoration and verification stay outside Go's native clock.
pub fn prepare_kernel(
    binary: &Path,
    name: &str,
    case: &InputCase,
    execution: Execution,
    lock: Option<&File>,
    input: &CaseInput,
) -> Result<Box<dyn super::Kernel>> {
    let mut worker = Worker::start(binary, execution, lock)?;
    let ready = worker.case("prepare", name, case, execution, Some(input))?;
    check_input_digest(
        case,
        name,
        &format!("{:016x}", record::input_digest(input)),
        &ready,
    )?;
    let bytes = ready["buffer_bytes"]
        .as_u64()
        .filter(|&bytes| bytes > 0)
        .ok_or("invalid Go batch buffer size")?
        .try_into()?;
    let route = ready["route"]
        .as_str()
        .ok_or("missing Go route")?
        .to_owned();
    Ok(Box::new(GoKernel {
        worker: RefCell::new(worker),
        bytes,
        threads: execution.threads().unwrap_or(1),
        route,
    }))
}

struct GoKernel {
    worker: RefCell<Worker>,
    bytes: usize,
    threads: usize,
    route: String,
}

impl super::Kernel for GoKernel {
    fn restore(&mut self, batch: usize) {
        self.worker
            .get_mut()
            .request(&json!({"action": "restore", "batch": batch}))
            .expect("restore Go batch");
    }
    fn run_batch(&mut self) {
        self.worker
            .get_mut()
            .request(&json!({"action": "run"}))
            .expect("run Go batch");
    }
    fn check(&self) -> std::result::Result<(), String> {
        self.worker
            .borrow_mut()
            .request(&json!({"action": "check"}))
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
    fn measure_batch(&mut self, batch: usize) -> std::result::Result<Duration, String> {
        self.worker
            .get_mut()
            .batch(batch)
            .map_err(|error| error.to_string())
    }
    fn buffer_bytes(&self) -> usize {
        self.bytes
    }
    fn worker_threads(&self) -> usize {
        self.threads
    }
    fn description(&self) -> &str {
        &self.route
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_verified_batch_shape() {
        for (reply, message) in [
            (r#"{"elapsed_ns":11,"sorts":2}"#, None),
            (
                r#"{"elapsed_ns":11,"sorts":1}"#,
                Some("invalid Go batch response"),
            ),
            (
                r#"{"elapsed_ns":0,"sorts":2}"#,
                Some("invalid Go batch response"),
            ),
            (r#"{"error":"incorrect output"}"#, Some("incorrect output")),
            ("", Some("Go worker exited")),
        ] {
            let mut child = Command::new("sh");
            child.args([
                "-c",
                r#"read -r request; if [ -n "$1" ]; then printf '%s\n' "$1"; fi"#,
                "fixture",
                reply,
            ]);
            let mut worker = Worker::spawn(&mut child).unwrap();
            let result = worker.batch(2);
            if let Some(message) = message {
                assert!(result.unwrap_err().to_string().contains(message));
            } else {
                assert_eq!(result.unwrap(), Duration::from_nanos(11));
            }
        }
    }
}
