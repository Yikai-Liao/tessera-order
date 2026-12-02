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
    io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    time::Duration,
};

pub(super) struct Worker {
    child: Child,
    input: BufWriter<ChildStdin>,
    output: BufReader<ChildStdout>,
    diagnostics: Option<(File, u64)>,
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
        command.env("GOMAXPROCS", execution.threads().unwrap_or(1).to_string());
        Self::spawn(&mut command, lock)
    }

    fn spawn(command: &mut Command, lock: Option<&File>) -> Result<Self> {
        let diagnostics = if let Some(lock) = lock {
            // The inherited descriptor keeps the scheduler lease while an
            // orphaned worker completes its current batch and sees stdin close.
            let mut file = lock.try_clone()?;
            let start = file.seek(SeekFrom::End(0))?;
            command.stderr(file.try_clone()?);
            Some((file, start))
        } else {
            None
        };
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        Ok(Self {
            input: BufWriter::with_capacity(1 << 20, child.stdin.take().expect("piped stdin")),
            output: BufReader::new(child.stdout.take().expect("piped stdout")),
            child,
            diagnostics,
        })
    }

    pub(super) fn request(&mut self, request: &Value) -> Result<Value> {
        Ok(self.exchange(request, None)?.0)
    }

    fn exchange(
        &mut self,
        request: &Value,
        records: Option<&CaseInput>,
    ) -> Result<(Value, Option<u64>)> {
        serde_json::to_writer(&mut self.input, request)?;
        self.input.write_all(b"\n")?;
        let digest = if let Some(records) = records {
            Some(record::write_input_and_digest(records, &mut self.input)?)
        } else {
            None
        };
        self.input.flush()?;
        let mut line = String::new();
        if self.output.read_line(&mut line)? == 0 {
            self.stop();
            let mut message = format!("Go worker exited while handling {}\n", request["action"]);
            if let Some((file, start)) = &mut self.diagnostics {
                // Clones share a cursor: read only after the child has exited.
                file.seek(SeekFrom::Start(*start))?;
                file.read_to_string(&mut message)?;
            }
            return Err(message.into());
        }
        let response: Value = serde_json::from_str(&line)?;
        if let Some(message) = response["error"].as_str() {
            return Err(message.to_owned().into());
        }
        Ok((response, digest))
    }

    pub(super) fn case(
        &mut self,
        action: &str,
        name: &str,
        case: &InputCase,
        execution: Execution,
        records: Option<&CaseInput>,
    ) -> Result<Value> {
        Ok(self
            .case_with_digest(action, name, case, execution, records)?
            .0)
    }

    fn case_with_digest(
        &mut self,
        action: &str,
        name: &str,
        case: &InputCase,
        execution: Execution,
        records: Option<&CaseInput>,
    ) -> Result<(Value, Option<u64>)> {
        let mut request = case_descriptor(case, execution);
        request["action"] = json!(action);
        request["implementation"] = json!(name);
        request["threads"] = json!(execution.threads().unwrap_or(1));
        request["parallel"] = json!(execution.threads().is_some());
        let (result, digest) = self.exchange(&request, records)?;
        if result["id"] != request["id"] {
            return Err(format!(
                "Go worker returned the wrong timed ID for {}",
                request["id"]
            )
            .into());
        }
        Ok((result, digest))
    }

    pub(super) fn build_info(&mut self, binary: &Path) -> Result<Value> {
        use sha2::{Digest, Sha256};
        Ok(json!({
            "binary_sha256": format!("{:x}", Sha256::digest(std::fs::read(binary)?)),
            "build_info": self.request(&json!({"action": "info"}))?,
        }))
    }

    pub(super) fn capability(
        &mut self,
        name: &str,
        case: &InputCase,
        execution: Execution,
    ) -> Result<Capability> {
        let reply = self.case("list", name, case, execution, None)?;
        match (reply["route"].as_str(), reply["decline"].as_str()) {
            (Some(route), None) if !route.is_empty() => Ok(Ok(route.to_owned())),
            (None, Some(reason)) if !reason.is_empty() => Ok(Err(reason.to_owned())),
            _ => Err("invalid Go capability response".into()),
        }
    }

    pub(super) fn batch(&mut self, count: usize) -> Result<Duration> {
        let result = self.request(&json!({"action":"batch", "batch":count}))?;
        let elapsed = result["elapsed_ns"].as_u64().filter(|&ns| ns > 0);
        let Some(ns) = elapsed.filter(|_| result["sorts"] == count) else {
            return Err("invalid Go batch response".into());
        };
        Ok(Duration::from_nanos(ns))
    }

    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Once the final response has been read, no worker activity should
        // carry into the next slot. Also reap a failed worker.
        self.stop();
    }
}

/// Validated Go route (`Ok(route)`) or decline reason (`Err(reason)`).
pub type Capability = std::result::Result<String, String>;

/// Queries validated capabilities without inputs or timing, reusing one worker until dropped.
pub fn capabilities(
    binary: &Path,
) -> Result<impl FnMut(&str, &InputCase, Execution) -> Result<Capability>> {
    let mut worker = Worker::start(binary, Execution::Serial, None)?;
    Ok(move |name: &str, case: &InputCase, execution: Execution| {
        worker.capability(name, case, execution)
    })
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
    let (ready, digest) = worker.case_with_digest("prepare", name, case, execution, Some(input))?;
    let digest = digest.ok_or("missing input digest")?;
    finish_kernel(
        worker,
        name,
        case,
        execution,
        &format!("{digest:016x}"),
        &ready,
    )
}

/// Prepares a Go operation from a pre-serialized canonical input file written by the coordinator.
///
/// Go still decodes the records into fresh memory and returns their FNV-64a digest for verification.
/// When `ranks_file` is supplied, Go also verifies its FNV-64a digest against `expected_ranks_digest`.
#[allow(clippy::too_many_arguments)]
pub fn prepare_kernel_from_file(
    binary: &Path,
    name: &str,
    case: &InputCase,
    execution: Execution,
    lock: Option<&File>,
    input_file: &Path,
    expected_digest: &str,
    ranks_file: Option<&Path>,
    expected_ranks_digest: Option<&str>,
) -> Result<Box<dyn super::Kernel>> {
    let mut worker = Worker::start(binary, execution, lock)?;
    let mut request = case_descriptor(case, execution);
    request["action"] = json!("prepare");
    request["implementation"] = json!(name);
    request["threads"] = json!(execution.threads().unwrap_or(1));
    request["parallel"] = json!(execution.threads().is_some());
    request["input_file"] = json!(
        input_file
            .to_str()
            .ok_or("canonical input file path must be UTF-8")?
    );
    if let Some(path) = ranks_file {
        if expected_ranks_digest.is_none() {
            return Err("missing expected ranks digest for canonical ranks file".into());
        }
        request["ranks_file"] = json!(
            path.to_str()
                .ok_or("canonical ranks file path must be UTF-8")?
        );
    } else if expected_ranks_digest.is_some() {
        return Err("expected ranks digest provided without canonical ranks file".into());
    }
    let ready = worker.request(&request)?;
    if ready["id"] != request["id"] {
        return Err(format!(
            "Go worker returned the wrong timed ID for {}",
            request["id"]
        )
        .into());
    }
    if let Some(expected) = expected_ranks_digest
        && ready["ranks_digest"].as_str() != Some(expected)
    {
        return Err(format!(
            "{}: Go ranks digest differs from Rust for {name}",
            case.id()
        )
        .into());
    }
    finish_kernel(worker, name, case, execution, expected_digest, &ready)
}

fn finish_kernel(
    worker: Worker,
    name: &str,
    case: &InputCase,
    execution: Execution,
    expected_digest: &str,
    ready: &Value,
) -> Result<Box<dyn super::Kernel>> {
    check_input_digest(case, name, expected_digest, ready)?;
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
    fn failed_worker_reports_current_diagnostics() {
        let directory =
            std::env::temp_dir().join(format!("tessera-go-diagnostics-{}", std::process::id()));
        let lock = super::super::lock_worker(&directory, "comparison").unwrap();
        (&lock).write_all(b"previous worker diagnostic\n").unwrap();
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "read -r request; printf 'panic: broken sort\\n\\ngoroutine 1 [running]:\\nmain.main()\\n' >&2",
        ]);
        let mut worker = Worker::spawn(&mut command, Some(&lock)).unwrap();
        let message = worker.batch(1).unwrap_err().to_string();
        assert!(message.contains("Go worker exited while handling \"batch\""));
        assert!(message.contains("panic: broken sort\n\ngoroutine 1 [running]:\nmain.main()"));
        assert!(!message.contains("previous worker diagnostic"));
        drop(worker);
        drop(lock);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn active_worker_retains_lock_without_parent_handles() {
        let directory =
            std::env::temp_dir().join(format!("tessera-go-lease-{}", std::process::id()));
        let lock = super::super::lock_worker(&directory, "comparison").unwrap();
        let mut command = Command::new("sh");
        command.args(["-c", "read -r request; printf '{}\\n'; read -r release"]);
        let mut worker = Worker::spawn(&mut command, Some(&lock)).unwrap();
        drop(command);
        worker.request(&json!({"action":"fixture"})).unwrap();
        // Closing every parent copy models the coordinator exiting mid-batch.
        drop(lock);
        drop(worker.diagnostics.take());
        assert!(super::super::lock_worker(&directory, "comparison").is_err());
        worker.stop();
        // Concurrent test threads may temporarily duplicate CLOEXEC descriptors
        // across fork/execve on Linux, so poll briefly until the lock clears.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while let Err(err) = super::super::lock_worker(&directory, "comparison") {
            assert!(
                std::time::Instant::now() < deadline,
                "worker lock remained held after child exit: {err}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(worker);
        std::fs::remove_dir_all(directory).unwrap();
    }

    fn fixture_worker(reply: &str) -> Worker {
        let mut child = Command::new("sh");
        child.args([
            "-c",
            r#"read -r _; if [ -n "$1" ]; then printf '%s\n' "$1"; fi"#,
            "sh",
            reply,
        ]);
        Worker::spawn(&mut child, None).unwrap()
    }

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
            let result = fixture_worker(reply).batch(2);
            if let Some(message) = message {
                assert!(result.unwrap_err().to_string().contains(message));
            } else {
                assert_eq!(result.unwrap(), Duration::from_nanos(11));
            }
        }
    }

    #[test]
    fn accepts_only_valid_capability_shape() {
        let case = InputCase {
            ty: "u64".into(),
            distribution: "random".into(),
            len: 32,
            operation: crate::plan::Operation::Sort {},
        };
        let id = case.worker_id("go", Execution::Serial);
        for (body, expected) in [
            (r#""route":"Sort""#, Some(Ok("Sort".to_owned()))),
            (r#""decline":"no""#, Some(Err("no".to_owned()))),
            (r#""route":"""#, None),
            (r#""route":"Sort","decline":"no""#, None),
            (r#""other":1"#, None),
        ] {
            let reply = format!(r#"{{"id":"{id}",{body}}}"#);
            assert_eq!(
                fixture_worker(&reply)
                    .capability("go-tessera", &case, Execution::Serial)
                    .ok(),
                expected
            );
        }
    }
}
