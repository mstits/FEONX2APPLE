// Identical reflection arrays feed the earlier and current replay paths.
#[path = "../metal_late_buffers.rs"]
mod buffers;
#[cfg(port)]
#[path = "../metal_m5_bind.rs"]
mod encoder;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Binding {
    kind: u8,
    rw: u8,
    dtt: u8,
    dpf: u8,
    reg: u16,
    aid: u16,
    offset: u16,
    count: u16,
    sampler_offset: u16,
    sampler: u8,
    fetch: u8,
    atomic: u8,
    pad: u8,
    fixed: u16,
    border: u8,
    raw: u8,
    bias: u16,
    length: u8,
    image: u8,
    paired: u8,
    tail: u8,
}

unsafe extern "C" {
    fn run_case(mode: u32, stage: i32, bits: u32, bindings: *const Binding, n: i32);
}

fn main() {
    let mut random = 0x26e382c1u32;
    for round in 0..8192 {
        random ^= random << 13;
        random ^= random >> 17;
        random ^= random << 5;
        let mode = if round < 4096 {
            round % 6
        } else {
            6 + round % 4
        };
        let mut bindings = Vec::new();
        let count = if mode == 1 && random & 8 != 0 {
            25
        } else {
            1 + (random as usize % 5)
        };
        for j in 0..count {
            bindings.push(Binding {
                kind: 1,
                reg: ((random.rotate_left(j as u32)) % 19) as u16,
                aid: j as u16,
                ..Binding::default()
            });
        }
        bindings.push(Binding {
            kind: 32,
            aid: 32,
            ..Binding::default()
        });
        let extra: &[(u8, u16, u16)] = match mode {
            1 => &[(9, 0, 7), (28, 0, 8)],
            2 => &[(22, 0, 7), (23, 0, 8)],
            3 => &[(27, 0, 7), (33, 0, 8), (35, 0, 9)],
            4 => &[(3, 0, 7), (11, 1, 8), (2, 2, 9), (6, 2, 10), (15, 5, 11)],
            5 => &[(21, 0, 7), (6, 2, 8), (35, 0, 9), (12, 3, 10)],
            6 => &[(16, 0, 7), (33, 0, 8), (35, 0, 9), (6, 2, 10), (12, 3, 11)],
            7 => &[
                (36, 0, 7),
                (37, 0, 8),
                (38, 0, 9),
                (39, 0, 10),
                (40, 0, 11),
                (41, 0, 12),
                (42, 0, 13),
                (46, 2, 14),
            ],
            8 => &[
                (9, 0, 7),
                (10, 0, 8),
                (34, 0, 9),
                (27, 0, 10),
                (9, 0, 11),
                (10, 0, 12),
                (27, 0, 13),
                (7, 0, 14),
                (8, 0, 15),
            ],
            9 => &[
                (16, 0, 7),
                (6, 2, 8),
                (35, 0, 9),
                (6, 2, 10),
                (12, 3, 11),
                (28, 0, 12),
                (29, 0, 13),
            ],
            _ => &[],
        };
        for &(kind, reg, aid) in extra {
            bindings.push(Binding {
                kind,
                reg,
                aid,
                dtt: 2,
                offset: 7,
                length: u8::from(matches!(kind, 6 | 16 | 33)),
                rw: u8::from(matches!(kind, 6 | 16 | 33) && random & (1 << 23) != 0),
                paired: if matches!(kind, 2 | 15) {
                    count as u8 + 2
                } else {
                    0
                },
                ..Binding::default()
            });
        }
        let stage = if mode == 7 {
            6
        } else if mode == 5 {
            2
        } else {
            ((round / 6) % 7) as i32
        };
        unsafe {
            run_case(
                mode,
                stage,
                random,
                bindings.as_ptr(),
                bindings.len() as i32,
            );
        }
    }
}
