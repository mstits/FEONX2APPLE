//! Compare the exported Rust ABI to the pinned pipeline and depth helpers.
mod parity;
use parity::Rng;
use std::ptr::{null, null_mut};

type Plane = *mut u32;
type Colors = *const u32;
parity::paired! {
    fn pso_ds_pair(depth: Plane, stencil: Plane);
    fn pso_ds_valid(depth: u32, stencil: u32) -> i32;
    fn pso_color_valid(format: u32) -> i32;
    fn pso_color_int_kind(format: u32) -> i32;
    fn pso_formats_valid(colors: Colors, depth: u32, stencil: u32) -> i32;
    fn nvn_depth16_clear_value(depth: f64) -> f64;
}

fn formats() {
    let colors = [0, 10, 14, 25, 55, 70, 91, 125];
    let candidates = (0..=300).chain([0x8000_0000, u32::MAX]);
    for d in candidates.clone() {
        for s in candidates.clone() {
            let (mut rd, mut rs) = (d, s);
            let (mut nd, mut ns) = (d, s);
            unsafe {
                assert_eq!(native::pso_ds_valid(d, s), reference::pso_ds_valid(d, s));
                assert_eq!(
                    native::pso_formats_valid(colors.as_ptr(), d, s),
                    reference::pso_formats_valid(colors.as_ptr(), d, s)
                );
                reference::pso_ds_pair(&mut rd, &mut rs);
                native::pso_ds_pair(&mut nd, &mut ns);
                assert_eq!((nd, ns), (rd, rs), "pair ({d}, {s})");
            }
        }
    }
    let mut rng = Rng(0x51a0_ed16);
    for f in candidates.chain((0..512).map(|_| rng.word())) {
        unsafe {
            assert_eq!(native::pso_color_valid(f), reference::pso_color_valid(f));
            assert_eq!(
                native::pso_color_int_kind(f),
                reference::pso_color_int_kind(f)
            );
            for slot in 0..8 {
                let mut key = colors;
                key[slot] = f;
                assert_eq!(
                    native::pso_formats_valid(key.as_ptr(), 260, 260),
                    reference::pso_formats_valid(key.as_ptr(), 260, 260),
                    "slot {slot}, pixel format {f}"
                );
            }
        }
    }
}

fn guards() {
    // Invalid pointers and packed storage are checked only on the Rust side.
    let mut bytes = [0xaa_u8; 34];
    unsafe {
        let colors = bytes.as_mut_ptr().add(1).cast::<u32>();
        colors.cast::<[u32; 8]>().write_unaligned([70; 8]);
        assert_eq!(native::pso_formats_valid(colors, 0, 0), 1);
        assert_eq!(native::pso_formats_valid(null(), 0, 0), 0);
        let stencil = colors.add(7);
        colors.write_unaligned(260);
        stencil.write_unaligned(0);
        native::pso_ds_pair(null_mut(), stencil);
        native::pso_ds_pair(colors, null_mut());
        assert_eq!(stencil.read_unaligned(), 0);
        native::pso_ds_pair(colors, stencil);
        assert_eq!(stencil.read_unaligned(), 260);
        assert_eq!(bytes[0], 0xaa);
        assert_eq!(bytes[33], 0xaa);
    }
}

fn clear(depth: f64) {
    unsafe {
        assert_eq!(
            native::nvn_depth16_clear_value(depth).to_bits(),
            reference::nvn_depth16_clear_value(depth).to_bits(),
            "depth {depth:?}"
        );
    }
}

fn main() {
    formats();
    guards();
    for d in [
        -0.0,
        0.0,
        1.0,
        -1.0,
        2.0,
        f64::MIN_POSITIVE,
        0.0_f64.next_up(),
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::from_bits(0xfff8_0000_0000_0001),
    ] {
        clear(d);
    }
    let max = f64::from(u16::MAX);
    for bin in 0..u16::MAX {
        clear(f64::from(bin) / max);
        let half = (f64::from(bin) + 0.5) / max;
        clear(half.next_down());
        clear(half);
        clear(half.next_up());
        let input = half as f32;
        clear(input.next_down().into());
        clear(input.into());
        clear(input.next_up().into());
    }
    println!("Pipeline format pairs, eight color slots and all D16 bin boundaries match");
}
