// The script appends these tests to the implementation so they can also
// exercise the private occupancy walk without exporting a test-only API.
#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" {
        fn image_inputs(tt: u8, pf: u32, parent_pf: u32, bits: u32) -> Id;
        fn img_atomic_ok(texture: Id, binding: &Bind) -> i32;
        fn img_binding_tt(id: i32, b: &Bind, rid: *mut u64, real: *mut i32, tt: *mut u8) -> Id;
        fn nvn2_sw_class_bit(tt: i32, class: i32, atom: i32) -> i32;
        fn image_active(stages: *const Stage, active: u32, cache: *mut i8) -> u32;
        fn image_feedback(b: &Bind) -> i32;
        fn image_depth(target: *mut Id, snapshot: *mut Id) -> i32;
        fn image_writable(pf: Pixel, target: i32) -> i32;
        fn MTLCreateSystemDefaultDevice() -> Id;
        fn objc_autoreleasePoolPush() -> Id;
        fn objc_autoreleasePoolPop(pool: Id);
    }

    fn random(state: &mut u64) -> u32 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        (*state >> 17) as u32
    }

    fn binding(kind: u8, tt: u8, class: u8, bits: u32) -> Bind {
        Bind {
            kind,
            tt,
            class,
            rw: (bits & 1) as u8,
            atom: ((bits >> 1) % 3) as u8,
            reg: ((bits >> 4) & 63) as u16,
            aid: 0,
            off: 0,
            _unused: MaybeUninit::zeroed(),
            _extra: MaybeUninit::zeroed(),
            read: 0,
            _tail: MaybeUninit::zeroed(),
        }
    }

    #[test]
    fn direct_image_and_atomic_choices_match_the_pin() {
        let formats = [
            0, 10, 13, 14, 23, 24, 40, 53, 54, 55, 70, 71, 80, 81, 103, 104, 105, 123, 124, 125,
        ];
        let mut seed = 0xbb1c_7f22_8447_ecd9;
        for round in 0..512 {
            let pool = unsafe { objc_autoreleasePoolPush() };
            for index in 0..64 {
                let mut next = || random(&mut seed);
                let flags = next();
                let source = if index % 3 == 0 {
                    9
                } else {
                    (next() % 10) as u8
                };
                let tt = if index % 2 == 0 {
                    source
                } else {
                    (next() % 10) as u8
                };
                let pf = formats[next() as usize % formats.len()];
                let parent_pf = if index % 4 == 0 {
                    pf
                } else {
                    formats[next() as usize % formats.len()]
                };
                let class = (next() % 3) as u8;
                let bind = binding(DIRECT, tt, class, next());
                let id = if index == 7 { -1 } else { 0 };
                unsafe {
                    let texture = image_inputs(source, pf, parent_pf, flags);
                    assert_eq!(
                        feo_m5_image_atomic(texture, &bind),
                        img_atomic_ok(texture, &bind)
                    );
                    assert_eq!(
                        feo_m5_image_feedback(0, &bind, texture),
                        image_feedback(&bind)
                    );
                    let (mut target, mut snapshot) = (null_mut(), null_mut());
                    let expected = image_depth(&mut target, &mut snapshot);
                    assert_eq!(feo_m5_image_depth(texture, target, snapshot), expected);
                    let mut reference = (0, 0, 0);
                    let mut result = (0, 0, 0);
                    let a = img_binding_tt(
                        id,
                        &bind,
                        &mut reference.0,
                        &mut reference.1,
                        &mut reference.2,
                    );
                    let b = feo_m5_image_binding(
                        id,
                        &bind,
                        &mut result.0,
                        &mut result.1,
                        &mut result.2,
                    );
                    assert_eq!(
                        (a, reference),
                        (b, result),
                        "round {round}, case {index}, flags {flags:#x}"
                    );
                }
            }
            unsafe { objc_autoreleasePoolPop(pool) };
        }
    }

    #[test]
    fn class_latches_and_occupied_descriptors_keep_linear_order() {
        let mut seed = 0x43e1_c42e_85f1_ae55;
        for round in 0..1024 {
            let tt = (random(&mut seed) % 13) as u8;
            let class = (random(&mut seed) % 5) as u8;
            let bind = binding(POOL, tt, class, random(&mut seed));
            let bit =
                unsafe { nvn2_sw_class_bit(tt.into(), class.into(), (bind.atom != 0).into()) };
            let expected = if bit < 0 || tt == BUFFER || !bind.writes() {
                0
            } else {
                1u64 << bit
            };
            assert_eq!(class_mask(&bind), expected);
            let n = (random(&mut seed) as usize) % 65537;
            let mut words = vec![0; n.div_ceil(64)];
            for word in &mut words {
                *word = match round % 5 {
                    0 => 0,
                    1 => 1u64 << (random(&mut seed) & 63),
                    2 => u64::MAX,
                    _ => (u64::from(random(&mut seed)) << 32) | u64::from(random(&mut seed)),
                };
            }
            let mut actual = Vec::new();
            visit_occupied(&words, n, |id| actual.push(id));
            assert!(actual.into_iter().eq(
                (0..n as i32).filter(|&id| words[id as usize / 64] & (1u64 << (id & 63)) != 0)
            ));
        }
    }

    #[test]
    fn program_write_cache_and_stage_masks_match_the_pin() {
        let mut seed = 0x9d12_793d_3450_fd02;
        let kinds = [DIRECT, UNIFORM, POOL, PUSH, 0, 1, 2, 3, 5, 6, 7, 8];
        for round in 0..4096 {
            let rows: [Vec<Bind>; 6] = std::array::from_fn(|_| {
                let count = random(&mut seed) % 8;
                (0..count)
                    .map(|_| {
                        let kind = kinds[random(&mut seed) as usize % kinds.len()];
                        binding(
                            kind,
                            2,
                            1,
                            if round % 4 == 0 { 0 } else { random(&mut seed) },
                        )
                    })
                    .collect()
            });
            let stages = rows.each_ref().map(|bindings| Stage {
                bindings: if bindings.is_empty() {
                    null()
                } else {
                    bindings.as_ptr()
                },
                count: bindings.len() as i32,
            });
            let mut old = 0;
            let mut new = 0;
            for _ in 0..3 {
                let active = random(&mut seed) & 63;
                let mut observed = 0;
                unsafe {
                    let expected = image_active(stages.as_ptr(), active, &mut old);
                    visit_stages(&stages, active, &mut new, |s, i| {
                        if !s.bindings.is_null() {
                            observed |= 1 << i;
                        }
                    });
                    assert_eq!((new, observed), (old, expected));
                }
            }
        }
    }

    #[test]
    fn storage_formats_match_the_pin() {
        for pf in 0..512 {
            for target in 0..=10 {
                unsafe {
                    assert_eq!(
                        feo_m5_image_writable(pf, target),
                        image_writable(pf, target)
                    );
                }
            }
        }
    }

    #[test]
    #[ignore = "Requires a Metal device. No command buffers are submitted."]
    fn metal_atomic_sinks_remain_valid_after_the_inner_autorelease_pool_drains() {
        static REGISTRATIONS: AtomicU32 = AtomicU32::new(0);
        unsafe extern "C" fn register(object: Id, _line: i32) {
            if !object.is_null() {
                REGISTRATIONS.fetch_add(1, Relaxed);
            }
        }
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let device = Owned(MTLCreateSystemDefaultDevice());
            assert!(!device.0.is_null());
            let wide_supported = send!(device.0,c"supportsFamily:",usize=>1009;bool);
            for round in 0..256 {
                let tt = if round % 2 == 0 { 2 } else { 9 };
                let class = (round / 2) % 3;
                let wide = round / 6 % 2;
                let available = wide_supported && round / 12 % 2 != 0;
                let mut cache = [null_mut(); 3];
                let inner = objc_autoreleasePoolPush();
                image_inputs(tt as u8, 53, 53, u32::from(available));
                REGISTRATIONS.store(0, Relaxed);
                let t = feo_m5_image_dummy(device.0, cache.as_mut_ptr(), tt, class, wide, register);
                assert!(!t.is_null());
                objc_autoreleasePoolPop(inner);
                assert_eq!(texture_type(t), tt as usize);
                let expected = if available && wide != 0 {
                    RG32U
                } else if class == 2 {
                    R32I
                } else {
                    R32U
                };
                assert_eq!(pixel(t), expected);
                assert!(writable(t));
                assert_eq!(
                    feo_m5_image_dummy(device.0, cache.as_mut_ptr(), tt, class, wide, register),
                    t
                );
                assert_eq!(REGISTRATIONS.load(Relaxed), if tt == 9 { 2 } else { 1 });
                for slot in &mut cache {
                    objc_storeStrong(slot, null_mut())
                }
            }
            drop(device);
            objc_autoreleasePoolPop(pool);
        }
    }
}
