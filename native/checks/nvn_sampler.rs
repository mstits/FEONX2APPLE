// SPDX-License-Identifier: MIT
//! Exercise the pinned NVN sampler API and the Rust host on identical inputs.
//! Use aligned storage for the pin and all eight byte offsets for the host.
mod nvn_compare;
#[path = "../nvn_sampler.rs"]
mod nvn_sampler;
use nvn_compare::{Device, Object, Random, api};
use std::{
    ffi::c_char,
    ptr::{null, null_mut},
};

type Builder = Object<96>;
type Sampler = Object<48>;

mod builder {
    use super::*;
    api! {
        "nvnSamplerBuilder";
        SetDevice(*mut Builder, *mut Device);
        SetDefaults(*mut Builder);
        SetMinMagFilter(*mut Builder, u32, u32);
        SetWrapMode(*mut Builder, u32, u32, u32);
        SetLodClamp(*mut Builder, f32, f32);
        SetLodBias(*mut Builder, f32);
        SetCompare(*mut Builder, u32, u32);
        SetBorderColor(*mut Builder, *const [f32; 4]);
        SetBorderColori(*mut Builder, *const [i32; 4]);
        SetBorderColorui(*mut Builder, *const [u32; 4]);
        SetMaxAnisotropy(*mut Builder, f32);
        SetLodSnap(*mut Builder, f32);
        SetReductionFilter(*mut Builder, u32);
        GetDevice(*const Builder) -> *mut Device;
        GetMinMagFilter(*const Builder, *mut u32, *mut u32);
        GetWrapMode(*const Builder, *mut u32, *mut u32, *mut u32);
        GetLodClamp(*const Builder, *mut f32, *mut f32);
        GetLodBias(*const Builder) -> f32;
        GetCompare(*const Builder, *mut u32, *mut u32);
        GetBorderColor(*const Builder, *mut f32);
        GetMaxAnisotropy(*const Builder) -> f32;
        GetReductionFilter(*const Builder) -> u32;
    }
}

api! {
    "nvnSampler";
    Initialize(*mut Sampler, *const Builder) -> u8;
    Finalize(*mut Sampler);
    SetDebugLabel(*mut Sampler, *const c_char);
    Compare(*const Sampler, *const Sampler) -> u8;
    GetMinMagFilter(*const Sampler, *mut u32, *mut u32);
    GetWrapMode(*const Sampler, *mut u32, *mut u32, *mut u32);
    GetLodClamp(*const Sampler, *mut f32, *mut f32);
    GetLodBias(*const Sampler) -> f32;
    GetCompare(*const Sampler, *mut u32, *mut u32);
    GetBorderColor(*const Sampler, *mut f32);
    GetMaxAnisotropy(*const Sampler) -> f32;
    GetReductionFilter(*const Sampler) -> u32;
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Objects {
    before: [u8; 8],
    builder: Builder,
    middle: [u8; 8],
    sampler: Sampler,
    after: [u8; 8],
}
const _: () = assert!(size_of::<Objects>() == 168);

fn sample(index: usize, rng: &mut Random) -> f32 {
    const BITS: [u32; 13] = [
        0,
        0x8000_0000,
        1,
        0x807f_ffff,
        0x3f80_0000,
        0xbf80_0000,
        0x7f7f_ffff,
        0xff7f_ffff,
        0x7f80_0000,
        0xff80_0000,
        0x7fc1_2345,
        0xffc1_2345,
        0x7fa0_0001,
    ];
    f32::from_bits(BITS.get(index % 32).copied().unwrap_or_else(|| rng.next()))
}

// Compare every bit returned by the getters, including NaN payloads, signed
// zeroes and the sentinel following the last enum. Each output is a 32-bit word.
macro_rules! read {
    ($api:path, $object:expr) => {{
        use $api as api;
        let obj = $object;
        let mut words = [0xdddd_ddddu32; 17];
        let p = words.as_mut_ptr();
        api::GetMinMagFilter(obj, p, p.add(1));
        api::GetWrapMode(obj, p.add(2), p.add(3), p.add(4));
        api::GetLodClamp(obj, p.add(5).cast(), p.add(6).cast());
        words[7] = api::GetLodBias(obj).to_bits();
        api::GetCompare(obj, p.add(8), p.add(9));
        api::GetBorderColor(obj, p.add(10).cast());
        words[14] = api::GetMaxAnisotropy(obj).to_bits();
        words[15] = api::GetReductionFilter(obj);
        words
    }};
}

fn snapshot(reference: &mut Objects, builder: *mut Builder, sampler: *mut Sampler) {
    // Every host pointer refers to a live (possibly unaligned) byte buffer.
    unsafe {
        assert_eq!(
            builder::pinned::GetDevice(&reference.builder),
            builder::host::GetDevice(builder)
        );
        assert_eq!(
            read!(builder::pinned, &reference.builder),
            read!(builder::host, builder)
        );
        let result = pinned::Initialize(&mut reference.sampler, &reference.builder);
        assert_eq!(result, 1);
        assert_eq!(host::Initialize(sampler, builder), result);
        assert_eq!(reference.sampler, sampler.read_unaligned());
        assert_eq!(read!(pinned, &reference.sampler), read!(host, sampler));

        // The tag and reserved word are excluded from equality. Mutate each
        // byte, including all 40 descriptor bytes, and check both orders.
        for i in 0..size_of::<Sampler>() {
            let mut other = reference.sampler;
            other.0[i] ^= 1;
            let equal = pinned::Compare(&reference.sampler, &other);
            assert_eq!(host::Compare(sampler, &other), equal, "byte {i}");
            assert_eq!(host::Compare(&other, sampler), equal, "reverse byte {i}");
        }
        assert_eq!(
            pinned::Compare(&reference.sampler, &reference.sampler),
            host::Compare(sampler, sampler)
        );
    }
}

fn trial(round: usize, rng: &mut Random) {
    static DEVICES: [Device; 2] = [Object([0; 0x3000]); 2];
    let fill = (rng.next() >> 24) as u8;
    let mut reference = Objects {
        before: [fill; 8],
        builder: Object([fill; 96]),
        middle: [fill; 8],
        sampler: Object([fill; 48]),
        after: [fill; 8],
    };
    let mut bytes = Object([0; size_of::<Objects>() + 7]);
    // No Rust reference to the host objects is formed at any byte offset.
    let (objects, builder, sampler) = unsafe {
        let objects = bytes.0.as_mut_ptr().add(round & 7).cast::<Objects>();
        objects.write_unaligned(reference);
        (
            objects,
            &raw mut (*objects).builder,
            &raw mut (*objects).sampler,
        )
    };
    macro_rules! same {
        () => {
            assert_eq!(
                reference,
                unsafe { objects.read_unaligned() },
                "round {round}"
            )
        };
    }
    macro_rules! set {
        ($name:ident $(, $arg:expr)*) => {{
            unsafe {
                builder::pinned::$name(&mut reference.builder $(, $arg)*);
                builder::host::$name(builder $(, $arg)*);
            }
            same!();
        }};
    }
    let device = if round.is_multiple_of(3) {
        null_mut()
    } else {
        (&raw const DEVICES[round & 1]).cast_mut()
    };
    set!(SetDevice, device);
    set!(SetDefaults);
    assert_eq!(unsafe { builder::host::GetDevice(builder) }, device);
    snapshot(&mut reference, builder, sampler);
    same!();

    let [a, b, c] = std::array::from_fn(|_| rng.next());
    let [lo, hi, bias, aniso, snap] = std::array::from_fn(|i| sample(round + i, rng));
    set!(SetMinMagFilter, a, b);
    set!(SetWrapMode, b, c, a);
    set!(SetCompare, c, b);
    set!(SetLodClamp, lo, hi);
    set!(SetLodBias, bias);
    set!(SetMaxAnisotropy, aniso);
    set!(SetReductionFilter, a);
    set!(SetLodSnap, snap);

    let rgba = std::array::from_fn(|i| sample(round + 5 + i, rng));
    let signed = [i32::MIN, i32::MAX, a as i32, (round & 1) as i32];
    let unsigned = [u32::MAX, b, 0x0100_0001, (round & 1) as u32];
    set!(SetBorderColor, &rgba);
    snapshot(&mut reference, builder, sampler);
    same!();
    set!(SetBorderColori, &signed);
    snapshot(&mut reference, builder, sampler);
    same!();
    set!(SetBorderColorui, &unsigned);
    snapshot(&mut reference, builder, sampler);
    same!();

    let label = if round & 1 != 0 {
        c"test sampler".as_ptr()
    } else {
        null()
    };
    unsafe {
        pinned::SetDebugLabel(&mut reference.sampler, label);
        host::SetDebugLabel(sampler, label);
    }
    same!();
    set!(SetDefaults);
    for _ in 0..2 {
        unsafe {
            pinned::Finalize(&mut reference.sampler);
            host::Finalize(sampler);
        }
        same!();
    }
    snapshot(&mut reference, builder, sampler);
    same!();
}

fn float_equality() {
    let mut builder = Object([0; 96]);
    let mut a = Object([0; 48]);
    let mut b = Object([0; 48]);
    let nan = f32::from_bits(0x7fc1_2345);
    let compare = |x: &Sampler, y: &Sampler, expected: u8| unsafe {
        assert_eq!(pinned::Compare(x, y), expected);
        assert_eq!(host::Compare(x, y), expected);
    };
    // LOD bias uses numeric equality, border colors use bitwise equality.
    unsafe {
        builder::pinned::SetDefaults(&mut builder);
        pinned::Initialize(&mut a, &builder);
        builder::pinned::SetLodBias(&mut builder, -0.0);
        pinned::Initialize(&mut b, &builder);
        compare(&a, &b, 1);
        let mut border = [-0.0, 0.0, 0.0, 0.0];
        builder::pinned::SetBorderColor(&mut builder, &border);
        pinned::Initialize(&mut b, &builder);
        compare(&a, &b, 0);
        border[1] = nan;
        builder::pinned::SetBorderColor(&mut builder, &border);
        pinned::Initialize(&mut b, &builder);
        compare(&b, &b, 1);
        builder::pinned::SetLodBias(&mut builder, nan);
        pinned::Initialize(&mut b, &builder);
        compare(&b, &b, 0);
    }
}

#[unsafe(export_name = "main")]
pub extern "C" fn compare() -> i32 {
    let mut rng = Random(0x381b_5ff0);
    for i in 0..512 {
        trial(i, &mut rng);
    }
    float_equality();
    println!(
        "NVN sampler matched 34 functions in 512 synthetic rounds, including unaligned storage and float equality"
    );
    0
}
