// SPDX-License-Identifier: MIT
//! Reproducible traces spanning registration, sparse and storage histories.
#[cfg(image_port)]
#[path = "../metal_late_image.rs"]
mod metal_late_image;

unsafe extern "C" {
    fn image_step(parameters: *const u32, rows: *const u32);
}

fn main() {
    for round in 0..256 {
        let mut state = 0x58329d5c1290142a_u64.wrapping_add(round);
        let mut random = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u32
        };
        let count = if round == 255 {
            32777
        } else {
            16 + random() % 200
        };
        let mut rows: Vec<u32> = (0..count).map(|_| random()).collect();
        // An all-sparse pool without fallback IDs checks the covered
        // sparse-note fast path. The last history overflows stamp lists.
        if round % 7 == 0 {
            for row in &mut rows {
                *row = (*row & !31) | 8;
            }
        }
        if round == 255 {
            rows.fill(0x2408);
        }
        let base = if round % 4 == 0 { 0 } else { random() % 8 };
        let texture = [2, 3, 5, 7, 9][round as usize % 5];
        let pixel = random() % 3;
        let atom = (round % 3) as u32;
        let writable = u32::from(round % 5 != 0);
        let mode = (round % 4) as u32;
        let events = [
            1,
            0,
            2,
            8,
            4,
            16,
            32,
            64,
            128 | 4096,
            256,
            512,
            1024,
            2048 | 64,
            8192,
            16384,
            32768,
            65536,
            2 | (1 << 17),
            2 | (2 << 17),
            8192 | 16 | (3 << 17),
            2 | (1 << 19),
            2 | 4 | 64 | 256 | 16384,
            1 | (1 << 20),
            random() & 0xffffe,
        ];
        for event in events {
            let parameters = [
                event,
                base,
                count,
                count + 100,
                mode,
                texture,
                pixel,
                writable,
                atom,
                random() % count,
                random(),
                random() % (count + 1),
            ];
            unsafe { image_step(parameters.as_ptr(), rows.as_ptr()) }
        }
    }
}
