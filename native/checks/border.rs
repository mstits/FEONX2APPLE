//! Compare the sampler indices and exact shader weight bits with the pinned NVN header.
mod parity;
use core::ffi::c_int;

parity::paired! {
    fn nvn_border(color: *const f32, wrap: *const u8, reduction: c_int, nearest: *mut c_int, twin: *mut c_int, weights: *mut f32) -> c_int;
}

type Border = unsafe extern "C" fn(*const f32, *const u8, i32, *mut i32, *mut i32, *mut f32) -> i32;

fn check(color: [f32; 4], wrap: [u8; 3], reduction: i32) {
    let sample = |select: Border| {
        let (mut nearest, mut twin) = (-11, -23);
        let mut weights = [17.5; 4];
        let enabled = unsafe {
            select(
                color.as_ptr(),
                wrap.as_ptr(),
                reduction,
                &mut nearest,
                &mut twin,
                weights.as_mut_ptr(),
            )
        };
        (enabled, nearest, twin, weights.map(f32::to_bits))
    };
    assert_eq!(
        sample(native::nvn_border),
        sample(reference::nvn_border),
        "color {:08x?}, wrap {wrap:?}, reduction {reduction}",
        color.map(f32::to_bits)
    );
}

fn main() {
    // When no correction is needed the C contract permits unused outputs
    // to be absent. Check both early exits before trying the full matrix.
    for select in [
        native::nvn_border as Border,
        reference::nvn_border as Border,
    ] {
        for (color, reduction, expected) in [([1.0; 4], 0, 2), ([0.25; 4], 2, 0)] {
            let mut nearest = -1;
            let enabled = unsafe {
                select(
                    color.as_ptr(),
                    [5; 3].as_ptr(),
                    reduction,
                    &mut nearest,
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                )
            };
            assert_eq!(enabled, 0);
            assert_eq!(nearest, expected);
        }
    }
    let channels = [
        0.0,
        -0.0,
        1.0,
        0.5,
        0.5_f32.next_up(),
        0.5_f32.next_down(),
        f32::from_bits(1),
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::from_bits(0xffc0_1234),
        f32::from_bits(0x7f80_4567),
    ];
    let modes = [
        ([4, 0, 0], 0),
        ([1, 5, 1], 0),
        ([0, 0, 4], -1),
        ([3, 6, 255], 0),
        ([5; 3], 1),
        ([5; 3], 2),
    ];
    let mut count = 0;
    for mut n in 0..channels.len().pow(4) {
        let color = core::array::from_fn(|_| {
            let channel = channels[n % channels.len()];
            n /= channels.len();
            channel
        });
        for (wrap, reduction) in modes {
            check(color, wrap, reduction);
            count += 1;
        }
    }
    let mut rng = parity::Rng(0x44aa_61cb);
    for _ in 0..4096 {
        let color = core::array::from_fn(|_| f32::from_bits(rng.word()));
        let wrap = core::array::from_fn(|_| (rng.word() % 8) as u8);
        check(color, wrap, rng.word() as i32);
        count += 1;
    }
    println!("nvn_border matched {count} sampler decisions and weight bit patterns");
}
