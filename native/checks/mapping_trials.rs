// SPDX-License-Identifier: MIT
//! Emit deterministic keyboard and controller traces for the pinned reference,
//! standalone header and Rust-linked Mac host. No HID device access.
use std::{
    ffi::{CString, c_char},
    io::{self, Write},
    ptr,
};

type Keys = [i8; 128];
type Pad = [i8; 27];
#[repr(C)]
struct State {
    pressed: [u8; 128],
    held: u32,
}
const _: () = assert!(size_of::<State>() == 132);

unsafe extern "C" {
    fn input_map_valid(spec: *const c_char, pad: i32) -> i32;
    fn key_map_default(keys: *mut Keys);
    fn pad_map_default(pad: *mut Pad);
    fn key_map_parse(keys: *mut Keys, spec: *const c_char) -> i32;
    fn pad_map_parse(pad: *mut Pad, spec: *const c_char) -> i32;
    fn pad_map_is_default(pad: *const Pad) -> i32;
    fn key_code_modifier(code: u32) -> i32;
    fn key_code_bindable(code: u32) -> i32;
    fn key_modifier_down(code: u32, flags: u64) -> i32;
    fn key_map_fn(keys: *const Keys, code: u32) -> i32;
    fn key_state_clear(st: *mut State);
    fn key_state_event(st: *mut State, keys: *const Keys, code: u32, down: i32, shift: i32) -> i32;
    fn key_state_buttons(held: u32) -> u64;
    fn key_state_sticks(held: u32, lx: *mut i32, ly: *mut i32, rx: *mut i32, ry: *mut i32);
    fn pad_map_target(pad: *const Pad, source: i32) -> u64;
    fn pad_map_apply(pad: *const Pad, buttons: u64) -> u64;
    fn pad_map_apply_back(pad: *const Pad, buttons: u64) -> u64;
}

const NAMES: [&str; 27] = [
    "A", "B", "X", "Y", "LS", "RS", "L", "R", "ZL", "ZR", "Plus", "Minus", "Left", "Up", "Right",
    "Down", "LUp", "LDown", "LLeft", "LRight", "RUp", "RDown", "RLeft", "RRight", "SL", "SR",
    "Shake",
];
const EXTRA: [&str; 11] = [
    "GL", "gR", "PADDLE1", "Paddle2", "Paddle3", "Paddle4", "BackL", "BackR", "BackL2", "BackR2",
    "Touchpad",
];
const EDGES: [&[u8]; 14] = [
    b"",
    b",",
    b",,",
    b",A=1",
    b"A=1,,",
    b"A=2,",
    b"b=123,GL=Shake",
    b"A=127,B=128,X=020,Y=200",
    b"A=,y=99 ",
    b"GL=GR,BackR=A",
    b"A=NONE,Up=56,RRight=126",
    b"\xff=A",
    b"A=\xfe",
    b"=none",
];

struct Trial {
    keys: Keys,
    pad: Pad,
    bytes: Vec<u8>,
}

impl Trial {
    fn observe(&mut self, bytes: Option<&[u8]>) {
        let spec = bytes.map(|b| CString::new(b).unwrap());
        let p = spec.as_ref().map_or(ptr::null(), |s| s.as_ptr());
        // SAFETY: spec lives for these synchronous calls and null is a
        // supported input. Both maps have the exact byte widths of the ABI.
        unsafe {
            for value in [
                input_map_valid(p, 0),
                input_map_valid(p, 1),
                key_map_parse(&mut self.keys, p),
                pad_map_parse(&mut self.pad, p),
                pad_map_is_default(&self.pad),
            ] {
                self.bytes.extend(value.to_le_bytes());
            }
        }
        self.bytes.extend(self.keys.map(|v| v as u8));
        self.bytes.extend(self.pad.map(|v| v as u8));
    }
}

fn main() -> io::Result<()> {
    let mut seed = 42u32;
    let mut word = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        seed
    };
    let mut out = io::BufWriter::new(io::stdout().lock());
    for trial in 0..200 {
        let mut t = Trial {
            keys: [0; 128],
            pad: [0; 27],
            bytes: Vec::with_capacity(65536),
        };
        let mut state = State {
            pressed: [0xff; 128],
            held: u32::MAX,
        };
        // SAFETY: every FFI call has a live map and state. Only the Rust
        // implementation is tested with out-of-range pad indices.
        unsafe {
            key_map_default(&mut t.keys);
            pad_map_default(&mut t.pad);
            key_state_clear(&mut state);
            t.observe(EDGES.get(trial % 15).copied());
            for (j, name) in NAMES.iter().enumerate() {
                let spec = format!(
                    "{name}={},{}={},{}=none,{}={}",
                    word() % 144,
                    EXTRA[(trial + j) % 11],
                    NAMES[word() as usize % 27],
                    NAMES[word() as usize % 27],
                    NAMES[word() as usize % 16],
                    NAMES[word() as usize % 16]
                );
                t.observe(Some(spec.as_bytes()));
                t.bytes
                    .extend(pad_map_target(&t.pad, j as i32).to_le_bytes());
            }
            for code in 0..140 {
                for v in [
                    key_code_modifier(code),
                    key_code_bindable(code),
                    key_modifier_down(code, word().into()),
                    key_map_fn(&t.keys, code),
                ] {
                    t.bytes.extend(v.to_le_bytes());
                }
            }
            for event in 0..256 {
                let bits = word();
                let code = (bits >> 12) % 140;
                let changed = key_state_event(
                    &mut state,
                    &t.keys,
                    code,
                    (bits & 1) as i32,
                    (bits & 2) as i32,
                );
                t.bytes.extend(changed.to_le_bytes());
                t.bytes.extend(state.held.to_le_bytes());
                t.bytes.extend(key_state_buttons(state.held).to_le_bytes());
                let [mut x, mut y, mut u, mut v] = [0; 4];
                key_state_sticks(state.held, &mut x, &mut y, &mut u, &mut v);
                for axis in [x, y, u, v] {
                    t.bytes.extend(axis.to_le_bytes());
                }
                let buttons = (u64::from(word()) << 32) | u64::from(word());
                t.bytes.extend(pad_map_apply(&t.pad, buttons).to_le_bytes());
                t.bytes
                    .extend(pad_map_apply_back(&t.pad, buttons).to_le_bytes());
                if event % 16 == 0 {
                    t.bytes.extend(state.pressed);
                    t.observe(EDGES.get(word() as usize % 15).copied());
                }
            }
            for code in (0..128).rev() {
                t.bytes
                    .extend(key_state_event(&mut state, &t.keys, code, 0, 0).to_le_bytes());
            }
            assert_eq!(state.held, 0);
            assert_eq!(state.pressed, [0; 128]);
            #[cfg(feo_host)]
            {
                assert_eq!(pad_map_target(&t.pad, -1), 0);
                assert_eq!(pad_map_target(&t.pad, 27), 0);
                t.pad[1] = 127;
                assert_eq!(pad_map_target(&t.pad, 1), 0);
            }
        }
        out.write_all(&t.bytes)?;
    }
    out.flush()
}
