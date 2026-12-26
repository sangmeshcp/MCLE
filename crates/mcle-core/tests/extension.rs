#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_core::{build_host, CoreOptions};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

struct Outer(Arc<Inner>);
struct Inner(u32);

#[test]
fn extensions_are_created_once_per_host_and_may_nest() {
    let opts = CoreOptions::default();
    let host = build_host(&opts).unwrap();
    let runs = AtomicUsize::new(0);
    let init = || {
        runs.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(20));
        Outer(host.extension(|| Inner(7)))
    };
    let all: Vec<Arc<Outer>> = std::thread::scope(|s| {
        let threads: Vec<_> = (0..8).map(|_| s.spawn(|| host.extension(init))).collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert!(all.iter().all(|o| Arc::ptr_eq(o, &all[0])));
    assert_eq!(all[0].0 .0, 7);
    assert!(Arc::ptr_eq(&host.clone().extension(|| Inner(0)), &all[0].0));
    let other = build_host(&opts).unwrap();
    assert_eq!(other.extension(|| Inner(1)).0, 1);
}
