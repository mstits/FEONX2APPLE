#[cfg(port)]
#[path = "../metal_residency.rs"]
mod residency;

use std::io::Write;

unsafe extern "C" {
    fn read_events(count: *mut usize) -> *const u64;
    fn seed(ws: u64, count: u32, on: i32);
    fn request(size: u64, mode: u32, report: i32) -> u64;
    fn trim(time: u64, all: i32);
    fn change(step: u64, dimension: u64);
    fn cleanup();
    fn thread_ns() -> u64;
}

fn bench() {
    let mut ns = [0; 201];
    let mut check = 0;
    unsafe {
        seed(8 << 30, 384, 1);
        for t in &mut ns {
            let start = thread_ns();
            for index in 0..512 {
                check ^= request((128 + (index * 7 % 39)) * 8192, index as u32, 0);
            }
            *t = thread_ns() - start;
        }
        trim(0, 1);
        cleanup();
    }
    ns.sort_unstable();
    println!(
        "{} residency 201 batches of 512 best-fit acquire/return operations, median {:.2} ns/op, check {check}",
        if cfg!(port) { "Rust" } else { "pinned" },
        ns[100] as f64 / 512.
    );
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("bench") {
        return bench();
    }
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    let mut record = || {
        let mut count = 0;
        let events = unsafe { read_events(&mut count) };
        out.write_all(&count.to_le_bytes()).unwrap();
        out.write_all(unsafe { std::slice::from_raw_parts(events.cast(), count * 8) })
            .unwrap();
    };
    for round in 0_u64..512 {
        let ws = [0, 99, 3 << 30, (6 << 30) - 1, 6 << 30, 16 << 30, u64::MAX][round as usize % 7];
        unsafe {
            seed(ws, (round * 97 % 319) as u32, i32::from(round % 19 != 0));
            for j in 0..24 {
                let size = match j {
                    0 => 0,
                    1..=3 => (ws / 100) * [75, 85, 92][j - 1],
                    4 => u64::MAX,
                    _ => (120 + (round + 17 * j as u64) % 77) * 8192,
                };
                request(size, j as u32, 1);
            }
            trim([101700, 3000100000, 4000000000][round as usize % 3], 0);
            record();
            trim(0, 1);
            record();
            change(round, 1 + (round / 3) % 5);
            record();
        }
    }
    unsafe {
        cleanup();
    }
}
