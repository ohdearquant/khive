#[path = "hub_scope/fixture.rs"]
mod fixture;
#[path = "hub_scope/screen.rs"]
mod screen;

use std::time::Duration;

use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion};
use fixture::{executor, Hub};

fn hub_scope(c: &mut Criterion) {
    let executor = executor();
    executor.block_on(fixture::controls());
    let mut group = c.benchmark_group("runtime_hub_scope");
    for backends in [1, 3] {
        for degree in [1_000, 10_000] {
            let hub = executor.block_on(Hub::new(degree, backends, false));
            executor.block_on(hub.verify());
            let scenario = format!("{backends}_backends/{degree}_neighbors");
            group.bench_function(BenchmarkId::new("neighbors", &scenario), |b| {
                b.iter(|| black_box(executor.block_on(hub.neighbors()).expect("neighbors")));
            });
            group.bench_function(BenchmarkId::new("traverse", &scenario), |b| {
                b.iter(|| black_box(executor.block_on(hub.traverse()).expect("traverse")));
            });
            executor.block_on(hub.verify());
        }
    }
    group.finish();
}

criterion_group! {
    name = benches;
    config = Criterion::default().sample_size(10).warm_up_time(Duration::from_millis(100)).measurement_time(Duration::from_secs(2));
    targets = hub_scope
}
criterion_main!(benches);
