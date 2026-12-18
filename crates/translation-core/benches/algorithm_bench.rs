//! Criterion benchmarks over the AArch64 algorithm fixtures.
//!
//! Two views of every workload:
//!
//! - **decode**: every instruction word goes through the workspace decoder
//!   (`translation_core::arm64::decode`), counting accepted and rejected
//!   words. Until the v0.4 control-flow/memory engine merges, those words are
//!   rejected; the same benchmark starts covering the whole stream
//!   automatically once the decoder supports them.
//! - **reference execution**: the exact Rust semantics of each algorithm on
//!   realistic inputs, i.e. the oracle translated code will be compared
//!   against.
//!
//! All inputs and results pass through `std::hint::black_box`.

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use translation_core::arm64::decode;

#[path = "../tests/fixtures/arm64_algorithms.rs"]
mod arm64_algorithms;

fn decode_algorithm_streams(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("arm64-algorithm-decode");
    for fixture in arm64_algorithms::ALGORITHMS {
        group.throughput(Throughput::Bytes((fixture.code.len() * 4) as u64));
        group.bench_with_input(
            BenchmarkId::new("decode", fixture.name),
            fixture.code,
            |bencher, code| {
                bencher.iter(|| {
                    let mut accepted = 0usize;
                    let mut rejected = 0usize;
                    for (index, &word) in black_box(code).iter().enumerate() {
                        match black_box(decode(black_box(word), black_box(index * 4))) {
                            Ok(_) => accepted += 1,
                            Err(_) => rejected += 1,
                        }
                    }
                    black_box((accepted, rejected))
                });
            },
        );
    }
    group.finish();
}

fn reference_execution(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("arm64-algorithm-reference");

    let fibonacci_inputs: Vec<u64> = (0..64).collect();
    group.bench_function("fibonacci-iterative", |bencher| {
        bencher.iter(|| {
            let mut checksum = 0u64;
            for &n in black_box(&fibonacci_inputs) {
                checksum =
                    checksum.wrapping_add(black_box(arm64_algorithms::fibonacci(black_box(n))));
            }
            black_box(checksum)
        });
    });

    let values: Vec<u64> = (0..1024)
        .map(|index| (index as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
        .collect();
    group.bench_function("array-sum-1k-u64", |bencher| {
        bencher.iter(|| black_box(arm64_algorithms::array_sum(black_box(&values))));
    });

    group.bench_function("hash-mix-256-rounds", |bencher| {
        bencher.iter(|| {
            let mut value = black_box(0x0123_4567_89ab_cdefu64);
            for _ in 0..black_box(256u32) {
                value = black_box(arm64_algorithms::hash_mix(black_box(value)));
            }
            black_box(value)
        });
    });

    group.finish();
}

criterion_group!(benches, decode_algorithm_streams, reference_execution);
criterion_main!(benches);
