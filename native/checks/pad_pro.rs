// SPDX-License-Identifier: MIT
//! Test-only C adapter for the shared report decoder. All buffers are fixed
//! arrays owned by the synthetic Objective-C fixture.
#[path = "../input.rs"]
mod input;
#[path = "../mapping.rs"]
mod mapping;
#[path = "../metal_library.rs"]
mod metal_library;
#[path = "../pad_pro.rs"]
mod pad_pro;
#[path = "../pad_pro_proto.rs"]
pub mod pad_pro_proto;
#[path = "../switch2_proto.rs"]
pub mod switch2_proto;

#[unsafe(no_mangle)]
unsafe extern "C" fn trial_calibration(
    counter: u8,
    replies: *const [[u8; 42]; 3],
    lengths: *const [usize; 3],
    data: *const [u8; 49],
    cmds: *mut [[u8; 16]; 2],
    result: *mut [i32; 21],
) -> u64 {
    let mut pad = pad_pro_proto::PadPro::default();
    let mut out = [0; 21];
    let (replies, lengths, data) = unsafe { (&*replies, &*lengths, &*data) };
    for i in 0..3 {
        out[i] = pad.spi_reply(&replies[i][..lengths[i]])
    }
    let (buttons, axes) = pad.decode(data).unwrap();
    out[3..5].copy_from_slice(&pad.cal);
    out[5..9].copy_from_slice(&pad.rest);
    out[9..17].copy_from_slice(pad.reach.as_flattened());
    out[17..].copy_from_slice(&axes);
    unsafe {
        cmds.write([false, true].map(|user| pad_pro_proto::pad_pro_spi_read(counter, user)));
        result.write(out);
    }
    buttons
}
