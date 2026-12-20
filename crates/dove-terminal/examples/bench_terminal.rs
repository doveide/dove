use std::time::Instant;

fn main() {
    let mut ansi = String::new();
    for row in 0..60 {
        ansi.push_str(&format!(
            "\x1b[1;32m   Compiling\x1b[0m crate-{row:02} v0.1.4 \x1b[2m(/workspace/crates/crate-{row:02})\x1b[0m \x1b[33mwarning:\x1b[0m sample output line with 180 columns of text padding ......... {row:04}\r\n"
        ));
    }
    let frames = 2_000;
    // Warm up
    let _ = dove_terminal::bench_build_frames(200, 60, ansi.as_bytes(), 100);
    let start = Instant::now();
    let total_segments = dove_terminal::bench_build_frames(200, 60, ansi.as_bytes(), frames);
    let elapsed = start.elapsed();
    let us_per_frame = elapsed.as_secs_f64() * 1_000_000.0 / frames as f64;
    println!(
        "dove-terminal build_frame (200x60, {frames} frames): total={:.2} ms | avg={us_per_frame:.1} us/frame ({:.0} FPS) | segments={total_segments}",
        elapsed.as_secs_f64() * 1000.0,
        1_000_000.0 / us_per_frame,
    );
}
