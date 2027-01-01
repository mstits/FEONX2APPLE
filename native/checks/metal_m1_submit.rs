#[cfg(port)]
#[path = "../metal_m1_submit.rs"]
mod submit;
#[cfg(port)]
#[path = "../metal_m1_upload.rs"]
mod upload;

unsafe extern "C" {
    fn prepare();
    fn enqueue(id: u64, seed: u32);
    fn finish(id: u64, seed: u32) -> u64;
    fn write_step(a: u64, size: u32, value: u32, flags: u32) -> u64;
}

fn main() {
    let mut state = 13578u32;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    unsafe { prepare() };
    for i in 0..4096 {
        let a = 0x10000 + u64::from(next() % 16) * 8;
        let size = match i % 8 {
            0 => 0,
            1 => 65536,
            2 => 196616,
            3 => next() & !7 & 0x3ffff,
            _ => next() % 256,
        };
        let value = if i % 3 == 0 {
            u32::from_ne_bytes([next() as u8; 4])
        } else {
            next()
        };
        let flags = if i < 1024 {
            8
        } else {
            next() & if i % 97 == 0 { 2047 } else { 1023 }
        };
        println!("{:016x}", unsafe { write_step(a, size, value, flags) });
    }
    for id in 1..=6144 {
        unsafe { enqueue(id, next()) };
        if id % 3 == 0 {
            println!("{:016x}", unsafe { finish(id, next()) });
        }
    }
}
