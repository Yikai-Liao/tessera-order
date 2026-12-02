// SPDX-License-Identifier: BSD-2-Clause

//! Criterion and paired scheduling over the shared plan, inputs and batch kernels.

use criterion::Criterion;
#[cfg(feature = "layout-study")]
use std::hint::black_box;
use std::{collections::BTreeMap, time::Duration};
use tessera_bench::{
    CaseInput, Kernel, list_variants,
    plan::{Execution, InputCase, Plan, criterion_batch_iterations, revision_sampling},
};

/// All protocols consume the same restorable kernel; only their scheduling differs.
fn measure(
    criterion: &mut Criterion,
    case: &InputCase,
    execution: Execution,
    kernel: &mut dyn Kernel,
    id: &str,
) {
    let args = std::env::args().collect::<Vec<_>>();
    assert!(
        !args.iter().any(|arg| arg == "--bench")
            || args.iter().any(|arg| arg == "--test")
            || std::thread::available_parallelism().unwrap().get() >= kernel.worker_threads(),
        "insufficient allowed CPUs"
    );
    let settings = revision_sampling(case.len);
    if std::env::var_os("TESSERA_BENCH_PAIRED").is_some() {
        // Paired sessions verify every warm and sample batch inside `sampling::serve`.
        tessera_bench::sampling::serve(id, kernel, case.len, settings);
        return;
    }
    kernel.restore(1);
    kernel.run_batch();
    kernel.check().expect("verified output");
    #[cfg(feature = "layout-study")]
    if let Ok(count) = std::env::var("TESSERA_BENCH_FIXED_SORTS") {
        let count: usize = count.parse().expect("integer fixed sort count");
        assert!(
            (1..=1024).contains(&count),
            "fixed sort count must be 1..1024"
        );
        kernel.restore(count);
        tessera_counted_sorts(&mut || kernel.run_batch());
        kernel.check().expect("verified output");
        println!("{}", serde_json::json!({ "id": id, "sorts": count }));
        return;
    }
    let mut group = criterion.benchmark_group(id.rsplit_once('/').expect("timed case ID").0);
    group
        .warm_up_time(Duration::from_millis(settings.warm_ms))
        .measurement_time(Duration::from_millis(settings.window_ms))
        .sample_size(settings.samples);
    group.bench_function(execution.to_string(), |b| {
        b.iter_custom(|iterations| {
            let mut remaining = iterations;
            let mut elapsed = Duration::ZERO;
            while remaining > 0 {
                let batch = remaining.min(criterion_batch_iterations(case.len));
                elapsed += kernel
                    .measure_batch(batch as usize)
                    .expect("verified batch");
                remaining -= batch;
            }
            elapsed
        })
    });
    group.finish();
    kernel.check().expect("verified output");
}

#[cfg(feature = "layout-study")]
#[inline(never)]
#[unsafe(no_mangle)]
fn tessera_counted_sorts(run: &mut dyn FnMut()) {
    run();
    black_box(());
}

fn main() {
    if std::env::var_os("TESSERA_BENCH_PAIRED").is_some() {
        let mut request = String::new();
        std::io::stdin()
            .read_line(&mut request)
            .expect("read start request");
        assert_eq!(request.trim(), "start");
    }
    let text = std::env::var("TESSERA_BENCH_PLAN").map_or_else(
        |_| include_str!("../../plans/continuous.toml").to_owned(),
        |path| std::fs::read_to_string(path).expect("read benchmark plan"),
    );
    let plan = Plan::parse(&text).expect("valid benchmark plan");
    let go_worker = std::env::var_os("TESSERA_GO_WORKER").map(std::path::PathBuf::from);
    let available: Vec<_> = list_variants()
        .into_iter()
        .chain(tessera_bench::go::variants().filter(|_| go_worker.is_some()))
        .collect();
    assert!(
        plan.implementations().iter().all(|id| available
            .iter()
            .any(|v| v.name == id && v.adapter != "revision")),
        "unavailable implementation"
    );
    // Criterion IDs name no implementation, so one session measures one.
    let [variant] = available
        .into_iter()
        .filter(|v| plan.implementations().iter().any(|id| id == v.name))
        .collect::<Vec<_>>()[..]
    else {
        panic!("Criterion measures exactly one implementation");
    };
    let listing = std::env::var_os("TESSERA_BENCH_LIST").is_some();
    let selected = if listing {
        None
    } else {
        std::env::var("TESSERA_BENCH_IDS").ok()
    };
    let language = if variant.adapter == "go" {
        "go"
    } else {
        "rust"
    };
    // Skip spawning a throwaway Go capability worker when the caller already picked
    // specific case IDs; `prepare_kernel` still rejects unsupported cases.
    let mut go_capabilities = go_worker
        .as_deref()
        .filter(|_| variant.adapter == "go" && (listing || selected.is_none()))
        .map(tessera_bench::go::capabilities)
        .transpose()
        .expect("start Go capability worker");
    // An adapter's capability decides coverage; unsupported columns are not listed.
    // Serial IDs precede every worker count, and worker counts ascend.
    let mut supported: Vec<_> = plan
        .cases()
        .unwrap()
        .into_iter()
        .flat_map(|(case, executions)| executions.into_iter().map(move |e| (case.clone(), e)))
        // A fresh-process sample probes only its selected case.
        .filter(|(case, e)| selected.as_ref().is_none_or(|ids| ids.lines().any(|id| id == case.worker_id(language, *e))))
        // The consumed filter drops its untimed worker before timing starts.
        .filter(move |(case, e)| {
            if variant.adapter == "go" {
                go_capabilities.as_mut().is_none_or(|query| {
                    query(variant.name, case, *e).expect("Go capability")["route"].is_string()
                })
            } else {
                variant.supports(&CaseInput::new(&case.probe()), *e)
            }
        })
        .map(|(case, e)| {
            let id = case.worker_id(language, e);
            (case, e, id)
        })
        .collect();
    supported.sort_by(|(a, ae, _), (b, be, _)| (ae, a).cmp(&(be, b)));
    if listing {
        for (_, _, id) in &supported {
            println!("{id}");
        }
        return;
    }
    if let Some(ids) = &selected {
        assert!(
            !ids.is_empty()
                && ids
                    .lines()
                    .all(|id| supported.iter().any(|(_, _, expected)| expected == id)),
            "unknown or unsupported case selection"
        );
    }
    if let Some(export_path) = std::env::var_os("TESSERA_BENCH_EXPORT_INPUT") {
        assert!(
            std::env::var_os("TESSERA_BENCH_PAIRED").is_none(),
            "TESSERA_BENCH_EXPORT_INPUT cannot be combined with TESSERA_BENCH_PAIRED"
        );
        let [(case, _, id)] = supported.as_slice() else {
            panic!("TESSERA_BENCH_EXPORT_INPUT requires exactly one selected case");
        };
        let input = CaseInput::new(case);
        let digest = input
            .write_canonical_file(std::path::Path::new(&export_path))
            .expect("write canonical input file");
        let mut response = serde_json::json!({ "id": id, "digest": format!("{digest:016x}") });
        if let Some(ranks_path) = std::env::var_os("TESSERA_BENCH_EXPORT_RANKS") {
            let ranks_digest = input
                .write_canonical_ranks_file(std::path::Path::new(&ranks_path))
                .expect("write canonical ranks file");
            response["ranks_digest"] = serde_json::json!(format!("{ranks_digest:016x}"));
        }
        println!("{response}");
        return;
    }
    assert!(
        std::env::var_os("TESSERA_BENCH_EXPORT_RANKS").is_none(),
        "TESSERA_BENCH_EXPORT_RANKS requires TESSERA_BENCH_EXPORT_INPUT"
    );
    let input_file = std::env::var_os("TESSERA_BENCH_INPUT_FILE").map(std::path::PathBuf::from);
    let input_digest = std::env::var("TESSERA_BENCH_INPUT_DIGEST").ok();
    let ranks_file = std::env::var_os("TESSERA_BENCH_RANKS_FILE").map(std::path::PathBuf::from);
    let ranks_digest = std::env::var("TESSERA_BENCH_RANKS_DIGEST").ok();
    assert!(
        ranks_file.is_none() || input_file.is_some(),
        "TESSERA_BENCH_RANKS_FILE requires TESSERA_BENCH_INPUT_FILE"
    );
    assert_eq!(
        ranks_file.is_some(),
        ranks_digest.is_some(),
        "TESSERA_BENCH_RANKS_FILE and TESSERA_BENCH_RANKS_DIGEST must be set together"
    );
    let scratch: BTreeMap<String, usize> = if plan
        .implementations()
        .iter()
        .any(|id| id == "glidesort-sqrt")
    {
        tessera_bench::read_scratch(std::path::Path::new(
            &std::env::var("TESSERA_BENCH_SCRATCH").expect("scratch measurement required"),
        ))
        .expect("compatible memory evidence")
    } else {
        BTreeMap::new()
    };
    let mut criterion = Criterion::default().without_plots().configure_from_args();
    for (case, execution, id) in supported {
        if selected
            .as_ref()
            .is_some_and(|ids| !ids.lines().any(|selected| selected == id))
        {
            continue;
        }
        let bytes = if variant.name == "glidesort-sqrt" {
            *scratch.get(&case.id()).expect("missing exact-case scratch")
        } else {
            0
        };
        let mut kernel = if variant.adapter == "go" {
            if let Some(path) = input_file.as_deref() {
                let expected = input_digest
                    .as_deref()
                    .expect("TESSERA_BENCH_INPUT_DIGEST required with TESSERA_BENCH_INPUT_FILE");
                tessera_bench::go::prepare_kernel_from_file(
                    go_worker.as_ref().expect("Go worker"),
                    variant.name,
                    &case,
                    execution,
                    None,
                    path,
                    expected,
                    ranks_file.as_deref(),
                    ranks_digest.as_deref(),
                )
                .expect("prepare Go kernel from canonical file")
            } else {
                let input = CaseInput::new(&case);
                tessera_bench::go::prepare_kernel(
                    go_worker.as_ref().expect("Go worker"),
                    variant.name,
                    &case,
                    execution,
                    None,
                    &input,
                )
                .expect("prepare Go kernel")
            }
        } else {
            let input = CaseInput::new(&case);
            // Build Rust's stable reference before warm-up so lazy initialization
            // never consumes the per-sample warm-up wall budget.
            input.prepare_reference();
            variant
                .prepare(&input, execution, bytes)
                .expect("listed capability changed")
        };
        measure(&mut criterion, &case, execution, kernel.as_mut(), &id);
    }
    criterion.final_summary();
}
