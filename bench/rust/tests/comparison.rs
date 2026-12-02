// SPDX-License-Identifier: BSD-2-Clause

//! Recovery contracts exercised through the retained executable pair.

use std::{fs, process::Command};

#[cfg(unix)]
#[test]
fn mixed_case_checks_prepared_digest_before_go_batches() {
    use std::os::unix::fs::PermissionsExt;

    let directory =
        std::env::temp_dir().join(format!("tessera-mixed-input-{}", std::process::id()));
    fs::create_dir_all(&directory).unwrap();
    let plan = directory.join("plan.json");
    let worker = directory.join("worker.sh");
    // Seed-one u64/random digest at a length outside the shared fixture lengths.
    let digest = 0xf14e00cc5cb085feu64;
    let case_id = "sort/u64/random/1000/s1";
    fs::write(
        &plan,
        serde_json::json!({
            "schema": 3, "implementations": ["tessera", "std-stable", "go-tessera"],
            "include": [{"types": ["u64"], "distributions": ["random"], "lengths": [1000]}]
        })
        .to_string(),
    )
    .unwrap();
    fs::write(&worker, format!(r#"#!/bin/sh
while read -r request; do
    case "$request" in
        *'"action":"info"'*) printf '%s\n' '{{"GoVersion":"probe"}}' ;;
        *'"action":"list"'*) printf '%s\n' '{{"id":"go/{case_id}/serial","route":"probe"}}' ;;
        *'"action":"prepare"'*)
            dd bs=1 count=8000 of=/dev/null 2>/dev/null || exit
            printf '{{"id":"go/{case_id}/serial","digest":"%s","buffer_bytes":8000,"route":"probe"}}\n' "$PROBE_DIGEST" ;;
        *'"action":"batch"'*)
            printf 'batch\n' >> "$PROBE_LOG"
            printf '%s\n' '{{"elapsed_ns":1000000,"sorts":1}}' ;;
        *) exit 1 ;;
    esac
done
"#)).unwrap();
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o700)).unwrap();
    for (name, reported) in [("mismatch", digest ^ 1), ("match", digest)] {
        let output = directory.join(name);
        let log = directory.join(format!("{name}.log"));
        fs::write(&log, "").unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_compare"))
            .args(["run", "--plan"])
            .arg(&plan)
            .arg("--go-worker")
            .arg(&worker)
            .arg("--out")
            .arg(&output)
            .args(["--sample-ms", "1", "--blocks", "3", "--memory-mib", "1"])
            .env("PROBE_DIGEST", format!("{reported:016x}"))
            .env("PROBE_LOG", &log)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&result.stderr);
        if reported == digest {
            assert!(result.status.success(), "{stderr}");
            let manifest: serde_json::Value =
                serde_json::from_slice(&fs::read(output.join("manifest.json")).unwrap()).unwrap();
            assert_eq!(
                manifest["cases"][0]["memory_columns"],
                serde_json::json!(["tessera/serial", "std-stable/serial"])
            );
            assert_eq!(
                manifest["cases"][0]["routes"]["tessera/serial"],
                "tessera_order::sort"
            );
            let journal = fs::read_to_string(output.join("blocks.jsonl")).unwrap();
            let samples = journal
                .lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                .filter(|row| row["column"] == "go-tessera/serial")
                .count();
            assert_eq!(samples, 3);
        } else {
            assert!(!result.status.success(), "mismatched digest passed");
            assert!(
                stderr.contains(&format!("{case_id}: Go input digest differs from Rust")),
                "{stderr}"
            );
            assert!(fs::read_to_string(&log).unwrap().is_empty());
        }
    }
    fs::remove_dir_all(directory).unwrap();
}

#[cfg(feature = "operations")]
#[test]
fn category_batches_budget_and_measure_retained_offsets() {
    let directory =
        std::env::temp_dir().join(format!("tessera-category-batch-{}", std::process::id()));
    fs::create_dir_all(&directory).unwrap();
    let plan = directory.join("plan.json");
    let output = directory.join("results");
    let bucket_count = 70_000;
    fs::write(
        &plan,
        serde_json::to_vec(&serde_json::json!({
            "schema": 3, "implementations": ["tessera", "std-stable"],
            "include": [{
                "types": ["u32"], "distributions": ["random"], "lengths": [1],
                "operation": { "kind": "partition-buckets", "bucket_count": bucket_count }
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_compare"))
        .args(["run", "--plan"])
        .arg(plan)
        .arg("--out")
        .arg(&output)
        .args(["--blocks", "3", "--sample-ms", "50", "--memory-mib", "1"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let retained = (bucket_count + 1) * size_of::<usize>();
    let max_batch = (1 << 20) / (size_of::<u32>() + retained);
    let records = |file| {
        fs::read_to_string(output.join(file))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>()
    };
    let samples = records("blocks.jsonl")
        .into_iter()
        .filter(|row| row["kind"] == "sample")
        .collect::<Vec<_>>();
    assert_eq!(samples.len(), 9);
    assert!(
        samples
            .iter()
            .all(|row| row["batch"].as_u64().unwrap() as usize <= max_batch)
    );
    let memory = records("memory.jsonl");
    assert_eq!(memory.len(), 2);
    assert!(
        memory
            .iter()
            .all(|row| row["verified"] == true && row["output_bytes"] == retained)
    );
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn memory_resumes_missing_adapters() {
    let directory =
        std::env::temp_dir().join(format!("tessera-memory-resume-{}", std::process::id()));
    fs::create_dir_all(&directory).unwrap();
    let plan = directory.join("plan.json");
    let mut implementations = vec!["tessera", "std-stable"];
    let mut columns = vec!["tessera/serial", "std-stable/serial"];
    let mut executions = vec!["serial"];
    if cfg!(tessera_bench_revisions) {
        implementations.extend(["tessera-baseline", "tessera-baseline-copy", "tessera-copy"]);
        columns.extend([
            "tessera-baseline/serial",
            "tessera-baseline-copy/serial",
            "tessera-copy/serial",
        ]);
    }
    if cfg!(feature = "rayon") {
        implementations.push("rayon-stable");
        columns.extend(["tessera/t8", "rayon-stable/t8"]);
        executions.push("t8");
    }
    fs::write(
        &plan,
        serde_json::to_vec(&serde_json::json!({
            "schema": 3,  "implementations": implementations,
            "include": [{
                "types": ["u64"], "distributions": ["random"], "lengths": [49],
                "executions": executions
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let measure = || {
        let output = Command::new(env!("CARGO_BIN_EXE_compare"))
            .arg("run")
            .arg("--plan")
            .arg(&plan)
            .arg("--out")
            .arg(&directory)
            .args(["--sample-ms", "1", "--memory-mib", "1"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    measure();
    let journal = directory.join("memory.jsonl");
    let original = fs::read_to_string(&journal).unwrap();
    let rows: Vec<_> = original
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect();
    let mut measured: Vec<_> = rows
        .iter()
        .map(|row| row["column"].as_str().unwrap())
        .collect();
    measured.sort_unstable();
    columns.sort_unstable();
    assert_eq!(measured, columns);
    let tessera = rows
        .iter()
        .find(|row| row["column"] == "tessera/serial")
        .unwrap();
    fs::write(&journal, format!("{tessera}\n{{\"partial\":")).unwrap();
    let records = |path| {
        fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>()
    };
    let blocks = records(directory.join("blocks.jsonl"));
    measure();
    let resumed = records(journal);
    assert_eq!(resumed.len(), rows.len());
    assert_eq!(resumed.first(), Some(tessera));
    // Missing adapters are measured again; parallel scheduling can change peaks.
    for (mut recovered, mut expected) in resumed.into_iter().zip(rows) {
        assert!(recovered["peak_extra_bytes"].as_u64().is_some());
        recovered
            .as_object_mut()
            .unwrap()
            .remove("peak_extra_bytes");
        expected.as_object_mut().unwrap().remove("peak_extra_bytes");
        assert_eq!(recovered, expected);
    }
    assert_eq!(records(directory.join("blocks.jsonl")), blocks);
    // glidesort-sqrt memory requires serial Tessera's scratch measurement on the same case.
    fs::write(
        &plan,
        serde_json::to_vec(&serde_json::json!({
            "schema": 3, "implementations": ["glidesort-sqrt"],
            "include": [{"types": ["u64"], "distributions": ["random"], "lengths": [49]}]
        }))
        .unwrap(),
    )
    .unwrap();
    let missing_scratch = Command::new(env!("CARGO_BIN_EXE_memory"))
        .args(["--plan"])
        .arg(&plan)
        .arg("--out")
        .arg(directory.join("no-scratch"))
        .output()
        .unwrap();
    assert!(!missing_scratch.status.success());
    assert!(
        String::from_utf8_lossy(&missing_scratch.stderr)
            .contains("missing Tessera scratch measurement for glidesort-sqrt")
    );
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn short_budget_is_retained_and_fixed() {
    let directory =
        std::env::temp_dir().join(format!("tessera-short-budget-{}", std::process::id()));
    fs::create_dir_all(&directory).unwrap();
    let plan = directory.join("plan.json");
    fs::write(
        &plan,
        serde_json::to_vec(&serde_json::json!({
            "schema": 3,  "implementations": ["tessera", "std-stable"],
            "include": [{"types": ["u64"], "distributions": ["random"], "lengths": [49]}]
        }))
        .unwrap(),
    )
    .unwrap();
    let measure = |blocks: &str| {
        Command::new(env!("CARGO_BIN_EXE_compare"))
            .args(["run", "--plan"])
            .arg(&plan)
            .arg("--out")
            .arg(&directory)
            .args(["--sample-ms", "1", "--memory-mib", "1", "--blocks", blocks])
            .output()
            .unwrap()
    };
    let invalid = measure("2");
    assert!(!invalid.status.success());
    assert!(!directory.join("manifest.json").exists());
    let first = measure("3");
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    for file in ["manifest.json", "memory-manifest-default.json"] {
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(directory.join(file)).unwrap()).unwrap();
        assert_eq!(manifest["blocks"], 3);
    }
    let path = directory.join("blocks.jsonl");
    let original = fs::read_to_string(&path).unwrap();
    let records = || {
        fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>()
    };
    let rows = records();
    let samples: Vec<_> = rows.iter().filter(|row| row["kind"] == "sample").collect();
    assert_eq!(samples.len(), 9); // Three adapters, including A/A, in each of three blocks.
    assert!(
        samples
            .iter()
            .all(|row| row["block"].as_u64().unwrap() < 3 && row["verified"] == true)
    );
    assert!(measure("3").status.success());
    assert_eq!(records(), rows);
    assert!(!measure("9").status.success());
    assert_eq!(records(), rows);
    // An interrupted group is remeasured at the same budget, not promoted to nine.
    fs::write(
        &path,
        original.lines().take(2).collect::<Vec<_>>().join("\n") + "\n",
    )
    .unwrap();
    assert!(measure("3").status.success());
    assert_eq!(
        fs::read_to_string(&path).unwrap().lines().count(),
        rows.len()
    );
    fs::remove_dir_all(directory).unwrap();
}

#[cfg(feature = "rayon")]
#[test]
fn large_parallel_memory_is_measured() {
    let directory =
        std::env::temp_dir().join(format!("tessera-parallel-memory-{}", std::process::id()));
    fs::create_dir_all(&directory).unwrap();
    let plan = directory.join("plan.json");
    fs::write(
        &plan,
        serde_json::to_vec(&serde_json::json!({
            "schema": 3,
            "implementations": ["tessera"],
            "include": [{
                "types": ["u32", "row_u32"],
                "distributions": ["equal"], "lengths": [1_000_001],
                "executions": ["t8"]
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_memory"))
        .arg("--plan")
        .arg(&plan)
        .arg("--out")
        .arg(&directory)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let journal = fs::read_to_string(directory.join("memory.jsonl")).unwrap();
    let rows: Vec<serde_json::Value> = journal
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for ty in ["u32", "row_u32"] {
        assert!(rows.iter().any(|row| {
            row["case_id"] == format!("sort/{ty}/equal/1000001/s1")
                && row["column"] == "tessera/t8"
                && row["verified"] == true
        }));
    }
    fs::remove_dir_all(directory).unwrap();
}

#[cfg(feature = "rayon")]
#[test]
fn parallel_adapters_validate_records() {
    let directory =
        std::env::temp_dir().join(format!("tessera-parallel-validate-{}", std::process::id()));
    fs::create_dir_all(&directory).unwrap();
    let plan = directory.join("plan.json");
    fs::write(
        &plan,
        serde_json::to_vec(&serde_json::json!({
            "schema": 3,
            "implementations": ["tessera", "rayon-stable"],
            "include": [{
                "types": ["f64", "reverse_u64", "reverse_f64", "row_u64", "record128", "owned"],
                "distributions": ["random", "d16"], "lengths": [131_073],
                "executions": ["t8"]
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_compare"))
        .arg("validate")
        .arg("--plan")
        .arg(&plan)
        .arg("--out")
        .arg(&directory)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::remove_dir_all(directory).unwrap();
}

#[cfg(feature = "parallel-operations")]
#[test]
fn parallel_argsort_validates_above_cutoff() {
    let directory = std::env::temp_dir().join(format!(
        "tessera-par-argsort-validate-{}",
        std::process::id()
    ));
    fs::create_dir_all(&directory).unwrap();
    let plan = directory.join("plan.json");
    // 65,537 16-byte rows exceed both `4 * tile_len` (32,768) and the 1 MiB
    // parallel cutoff, exercising the real Rayon root path and thread check.
    fs::write(
        &plan,
        serde_json::to_vec(&serde_json::json!({
            "schema": 3,
            "implementations": ["tessera", "rayon-stable"],
            "include": [{
                "types": ["row_u64"],
                "distributions": ["random", "d16"],
                "lengths": [65_537],
                "operation": { "kind": "argsort" },
                "executions": ["t4"]
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_memory"))
        .arg("--plan")
        .arg(&plan)
        .arg("--out")
        .arg(&directory)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let journal = fs::read_to_string(directory.join("memory.jsonl")).unwrap();
    let rows: Vec<serde_json::Value> = journal
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for column in ["tessera/t4", "rayon-stable/t4"] {
        for distribution in ["random", "d16"] {
            let expected = format!("argsort/row_u64/{distribution}/65537/s1");
            assert!(
                rows.iter().any(|row| {
                    row["case_id"] == expected && row["column"] == column && row["verified"] == true
                }),
                "missing verified memory row for {column} on {expected}"
            );
        }
    }
    fs::remove_dir_all(directory).unwrap();
}
