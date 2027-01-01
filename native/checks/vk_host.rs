// SPDX-License-Identifier: MIT
//! Completion ordering and strong descriptor copies using real Darwin
//! blocks, the Objective-C runtime, and pthread waiters. No GPU required.
use std::{
    ffi::{CStr, c_char},
    sync::atomic::{AtomicU64, Ordering::SeqCst},
};

static TIME: AtomicU64 = AtomicU64::new(0);
#[unsafe(no_mangle)]
extern "C" fn now_ns() -> u64 {
    TIME.load(SeqCst)
}
#[unsafe(no_mangle)]
extern "C" fn dm_teardown_is_parking() -> i32 {
    0
}
#[unsafe(no_mangle)]
extern "C" fn dm_teardown_check_current_thread() {
    panic!("Unexpected guest teardown")
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_log(fmt: *const c_char) {
    panic!("Unexpected host diagnostic {:?}", unsafe {
        CStr::from_ptr(fmt)
    });
}

#[link(name = "Foundation", kind = "framework")]
#[link(name = "Metal", kind = "framework")]
unsafe extern "C" {}

#[test]
fn snapshot_owns_all_metal_objects() {
    use crate::{vk_desc::Descriptor, vk_metal::*};
    use std::ptr::null_mut;
    unsafe extern "C" {
        fn feo_vk_record_snapshot(out: Id, prev: Id, count: u32);
    }
    pool(|| unsafe {
        let source = new(c"NSObject");
        let previous = new(c"NSObject");
        assert!(!source.is_null() && !previous.is_null());
        let count = |value| msg!(value,"retainCount"=>usize);
        for round in 0usize..512 {
            let n = round % 33;
            let mut expected = 0;
            let input: Vec<_> = (0..n)
                .map(|i| {
                    let mut field = |bit| {
                        if ((i + round * 7) >> bit) & 1usize == 0 {
                            null_mut()
                        } else {
                            expected += 1;
                            source
                        }
                    };
                    Descriptor {
                        buffer: field(0u32),
                        offset: ((i as u64) << 32) | round as u64,
                        texture: field(1u32),
                        sampler: field(2u32),
                    }
                })
                .collect();
            let mut out: Vec<_> = (0..n)
                .map(|_| Descriptor {
                    buffer: retain(previous),
                    offset: 0,
                    texture: retain(previous),
                    sampler: retain(previous),
                })
                .collect();
            feo_vk_record_snapshot(
                out.as_mut_ptr().cast(),
                input.as_ptr().cast_mut().cast(),
                n as u32,
            );
            assert_eq!(count(source), 1 + expected);
            assert_eq!(count(previous), 1);
            for (dst, src) in out.iter_mut().zip(&input) {
                assert_eq!(
                    (dst.buffer, dst.offset, dst.texture, dst.sampler),
                    (src.buffer, src.offset, src.texture, src.sampler)
                );
                for slot in [&mut dst.buffer, &mut dst.sampler, &mut dst.texture] {
                    strong(slot, null_mut());
                }
            }
            assert_eq!(count(source), 1);
        }
        release(previous);
        release(source);
    });
}
