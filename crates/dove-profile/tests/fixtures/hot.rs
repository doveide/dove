use std::hint::black_box;
use std::time::{Duration, Instant};

#[inline(never)]
fn hot_spin(n: u64) -> u64 {
    let mut x = n;
    for i in 0..20_000 {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(i);
        x ^= x >> 13;
    }
    x
}

#[inline(never)]
fn cold_spin(n: u64) -> u64 {
    let mut x = n;
    for i in 0..2_000 {
        x = x.wrapping_add(i * 3);
    }
    x
}

fn main() {
    let start = Instant::now();
    let mut acc = 0u64;
    while start.elapsed() < Duration::from_millis(1500) {
        acc ^= hot_spin(black_box(acc));
        acc ^= cold_spin(black_box(acc));
    }
    println!("{acc}");
}
