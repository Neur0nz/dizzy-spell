//! Replay a timed read trace through the simulated device (docs/perf/device-model.md).
//!
//! ```text
//! TRACE_OUT=reads.tsv cargo run --profile gate -p engine --example paged_bench -- <store> disk 450
//! cargo run --profile gate -p index-core --example disk_replay -- reads.tsv [--open] [spec...]
//! ```
//!
//! The trace is what `index_core::write_trace` writes (`paged_bench` and `hdd_bench` with
//! `TRACE_OUT`): each read's issue and completion time, thread, kind, file, offset and
//! length. Each spec (a preset or `key=value` list, as `DISK_MODEL` takes; default every
//! preset) gets one line: reads, MB, the span from the first issue to the last completion as
//! recorded and as modeled, and each read's latency p50 and p99, recorded and modeled. Closed
//! loop by default (each thread's next read follows its last one's completion after the gap it
//! left); `--open` issues every read at its recorded time instead. Run on a trace recorded on
//! a real disk, the recorded and modeled columns say how close the model is; on a trace
//! recorded here, the modeled span says how long those reads would take on that device.

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = a.first() else {
        eprintln!("usage: disk_replay <trace.tsv> [--open] [spec...]");
        std::process::exit(2);
    };
    let text = std::fs::read_to_string(path).expect("reads the trace");
    let trace = index_core::parse_trace(&text).expect("a trace from write_trace");
    let open = a.iter().any(|x| x == "--open");
    let mut specs: Vec<String> = a[1..].iter().filter(|x| *x != "--open").cloned().collect();
    if specs.is_empty() {
        specs = index_core::PRESETS
            .iter()
            .map(|p| p.0.to_string())
            .collect();
    }
    let kinds = |k: index_core::ReadKind| trace.iter().filter(|r| r.kind == k).count();
    println!(
        "trace\t{} reads\tdemand {}\tahead {}\tsweep {}\tother {}\tthreads {}",
        trace.len(),
        kinds(index_core::ReadKind::Demand),
        kinds(index_core::ReadKind::Ahead),
        kinds(index_core::ReadKind::Sweep),
        kinds(index_core::ReadKind::Other),
        trace
            .iter()
            .map(|r| r.worker)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    );
    println!(
        "spec\treads\tMB\trecorded_ms\tmodeled_ms\trec_p50_us\trec_p99_us\tmod_p50_us\tmod_p99_us"
    );
    for s in specs {
        let spec = index_core::DeviceSpec::parse(&s).expect("a device spec");
        let r = index_core::replay(&spec, &trace, open);
        let us = |ns: u64| ns as f64 / 1e3;
        println!(
            "{s}\t{}\t{:.1}\t{:.1}\t{:.1}\t{:.0}\t{:.0}\t{:.0}\t{:.0}",
            r.reads,
            r.bytes as f64 / 1e6,
            r.recorded_ns as f64 / 1e6,
            r.modeled_ns as f64 / 1e6,
            us(r.recorded_latency[0]),
            us(r.recorded_latency[1]),
            us(r.modeled_latency[0]),
            us(r.modeled_latency[1]),
        );
    }
}

testkit::global_allocator!();
