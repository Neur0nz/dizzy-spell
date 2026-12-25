//! `testkit::alloc::Counting` installed as this test binary's global allocator: it must count
//! what is allocated, on every thread, and what is freed.

//!
//! One test function only: when a binary has two, the harness's main thread records the first
//! one's result (about 10 KB of its own allocations) while the second measures, which
//! `exclusive()` cannot hold off, and the counts are off by that much.

#[global_allocator]
static ALLOC: testkit::alloc::Counting = testkit::alloc::Counting::new();

#[test]
fn counts_allocations_on_every_thread() {
    let _one = testkit::alloc::exclusive();
    counts_the_peak_and_what_is_held();
    counts_other_threads_and_growth();
}

fn counts_the_peak_and_what_is_held() {
    let (kept, used) = ALLOC.measure(|| {
        let big = vec![1u8; 1 << 20];
        drop(std::hint::black_box(big));
        vec![2u8; 1000]
    });
    assert!(
        used.peak >= 1 << 20 && used.peak < (1 << 20) + 4096,
        "{used:?}"
    );
    assert_eq!(used.held, 1000);
    assert!(used.allocations >= 2 && used.allocated >= (1 << 20) + 1000);
    let (_, freed) = ALLOC.measure(|| drop(kept));
    assert_eq!((freed.peak, freed.held), (0, -1000));
}

fn counts_other_threads_and_growth() {
    let (_, used) = ALLOC.measure(|| {
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    let mut v: Vec<u64> = Vec::new();
                    for i in 0..100_000 {
                        v.push(i);
                    }
                    std::hint::black_box(v.len())
                });
            }
        });
    });
    // Four vectors of 100k u64s grew by doubling to 131072 (1 MiB): at least one was whole
    // at the peak, and each held at most 1.5 MiB (a realloc counts the new size before the
    // old one is freed only in its growth).
    assert!(used.peak >= 800_000, "{used:?}");
    assert!(used.peak <= 4 * (3 << 19) + 65_536, "{used:?}");
    // Thread stacks are not heap; the threads' own bookkeeping is freed when they end.
    assert!(used.held.unsigned_abs() < 4096, "{used:?}");
}
