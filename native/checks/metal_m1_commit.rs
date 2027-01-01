#[cfg(port)]
#[path = "../metal_m1_commit.rs"]
mod commit;

unsafe extern "C" {
    fn run(bits: u32, address: u64, size: u64) -> u64;
}

fn main() {
    let mut seed = 13579u32;
    for i in 0..16384 {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let address = match i % 19 {
            0 => u64::MAX - u64::from(seed & 255),
            1 => 0,
            _ => u64::from(seed),
        };
        let size = if i % 23 == 0 {
            0
        } else {
            u64::from(seed & 65535)
        };
        println!("{:016x}", unsafe { run(seed, address, size) });
    }
}
