// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Synthetic replay commands for the pinned and installed Objective-C hosts.
#[repr(C)]
struct ClassicCommand {
    pass: *const RenderPass,
    fb: *const Framebuffer,
    area: Rect,
    count: u32,
    values: [Clear; 16],
}

unsafe extern "C-unwind" {
    fn test_texture(w: u32, h: u32, parent: Handle, flags: u32) -> Handle;
    fn free_texture(t: Handle);
    fn original_pass(
        out: *mut u64,
        first: *const ClassicCommand,
        second: *const ClassicCommand,
        dynamic: *const Rendering,
        p: *mut Pipeline,
        set: *const ReplaySet,
        flags: u32,
    ) -> u32;
    fn adapted_pass(
        out: *mut u64,
        first: *const ClassicCommand,
        second: *const ClassicCommand,
        dynamic: *const Rendering,
        p: *mut Pipeline,
        set: *const ReplaySet,
        flags: u32,
    ) -> u32;
}

fn round(n: u32) -> u32 {
    let mut seed = (n + 1).wrapping_mul(0x6e257985);
    let mut random = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    let w = 50 + random() % 3000;
    let h = 40 + random() % 1800;
    let full = Rect {
        x: 0,
        y: 0,
        size: Extent {
            width: w,
            height: h,
        },
    };
    let area = match n % 6 {
        0 => Rect {
            x: -10,
            y: -20,
            size: Extent {
                width: w + 10,
                height: h + 20,
            },
        },
        1 => Rect {
            x: 10,
            y: 15,
            ..full
        },
        2 => Rect {
            x: i32::MIN,
            y: i32::MAX,
            size: Extent {
                width: u32::MAX,
                height: 0,
            },
        },
        3 => Rect {
            x: -1,
            y: -1,
            ..full
        },
        _ => full,
    };
    let flags = if n < 512 { random() & !5 } else { random() };
    let classic_layers = if n < 512 { 1 } else { 1 + random() % 4 };
    let colors = if n < 512 {
        1 + random() % 8
    } else {
        random() % 9
    };

    // Run both hosts while all stack handles and retained textures are live.
    unsafe {
        let mut textures = [null_mut(); 16];
        for i in 0..16 {
            let parent = if i == 12 { textures[0] } else { null_mut() };
            let bits = match i {
                0 if (256..512).contains(&n) && n.is_multiple_of(10) => 16,
                9 => 1,
                12 if (256..512).contains(&n) && n % 10 == 1 => 1 << (random() % 4),
                _ => 0,
            };
            let wider = i == 10 && n & 4 != 0;
            textures[i] = test_texture(w + wider as u32, h, parent, bits);
        }
        let mut views: [View; 16] = std::array::from_fn(|i| View {
            texture: textures[i],
            image: &textures[i],
            format: match i {
                8 => 130,
                9 => 127,
                _ => [37, 41, 42, 44][i % 4],
            },
        });
        if n & 1 != 0 {
            views[9].image = &textures[8];
        }
        if n >= 512 && n.is_multiple_of(5) {
            views[0].texture = null_mut();
        }
        let fb = Framebuffer {
            count: 16,
            width: w,
            height: h,
            layers: classic_layers,
            views: std::array::from_fn(|i| &views[i] as *const View),
        };
        let mut next_fb = Framebuffer {
            views: fb.views,
            ..fb
        };
        next_fb.views[0] = &views[12];
        let make_pass = || RenderPass {
            count: 16,
            colors,
            attachments: std::array::from_fn(|i| Attachment {
                format: views[i].format,
                load: 0,
                stencil_load: 0,
                store: 0,
                stencil_store: 0,
            }),
            color: std::array::from_fn(|i| i as i32),
            resolve: [-1; 8],
            depth: if n & 2 != 0 { 8 } else { -1 },
        };
        let mut first = make_pass();
        let mut second = make_pass();
        for a in &mut first.attachments {
            a.load = random() % 3;
            a.store = random() % 2;
            a.stencil_load = random() % 3;
            a.stencil_store = random() % 2;
        }
        for a in &mut second.attachments {
            a.load = random() & 2;
            a.store = random() % 2;
            a.stencil_store = random() % 2;
        }
        if (256..512).contains(&n) {
            match n % 10 {
                0 | 1 => (),
                2 => next_fb.layers = 2,
                3 => next_fb.width = w - 1,
                4 => second.color[0] = -1,
                5 => second.attachments[0].format = 44,
                6 => second.resolve[0] = 10,
                7 => second.attachments[0].load = 1,
                8 => second.depth = if first.depth < 0 { 8 } else { -1 },
                _ => next_fb.views[0] = &views[13],
            }
        } else if n >= 512 {
            for i in 0..colors as usize {
                if random() % 4 == 0 {
                    first.color[i] = -1;
                }
                if random() % 2 == 0 {
                    first.resolve[i] = 10;
                }
            }
            if n.is_multiple_of(3) {
                first.depth = -1;
            }
        }
        let mut clear = || MaybeUninit::new([random(), random(), random(), random()]);
        let a = ClassicCommand {
            pass: &first,
            fb: &fb,
            area,
            count: n % 17,
            values: std::array::from_fn(|_| clear()),
        };
        let b = ClassicCommand {
            pass: &second,
            fb: &next_fb,
            area: if n.is_multiple_of(2) { full } else { area },
            count: 16,
            values: a.values,
        };
        let dynamic = Rendering {
            flags: (n / 3) % 8,
            area,
            layers: 1 + (n / 7) % 3,
            colors: n % 9,
            depth: ((n >> 2) & 1) as i32,
            stencil: ((n >> 4) & 1) as i32,
            attachments: std::array::from_fn(|slot| DynamicAttachment {
                view: if random() % 8 == 0 {
                    null()
                } else {
                    &views[slot]
                },
                resolve: MaybeUninit::new(if random() % 5 == 0 {
                    null()
                } else {
                    &views[10]
                }),
                resolve_mode: MaybeUninit::new([0, 1, 2, 4, 8][(random() % 5) as usize]),
                load: MaybeUninit::new(random() % 3),
                store: MaybeUninit::new(random() % 2),
                clear: MaybeUninit::new([random(), random(), random(), random()]),
            }),
        };

        let mut layout: Layout = std::mem::zeroed();
        layout.index.fill(-1);
        layout.index[0] = 0;
        layout.bindings[0].count = 300;
        layout.bindings[0].kind = n % 11;
        let descriptors: [Descriptor; 300] = std::array::from_fn(|i| Descriptor {
            buffer: null_mut(),
            offset: 0,
            texture: if i == 1 && !n.is_multiple_of(3) {
                textures[12]
            } else {
                textures[11]
            },
            sampler: null_mut(),
        });
        let set = DescriptorSet {
            layout: &layout,
            pool: if n.is_multiple_of(5) {
                null_mut()
            } else {
                textures[0]
            },
            prev: null_mut(),
            next: null_mut(),
            data: descriptors.as_ptr(),
        };
        let bound = ReplaySet {
            set: &set,
            compat: (n % 2) as u64,
            offsets: [0; 16],
        };
        let r = Resource {
            kind: b"tTcBbsu"[(n % 7) as usize],
            set: if n.is_multiple_of(23) { 8 } else { 0 },
            slot: 0,
            count: [1, 2, 256, 257, 300][(n % 5) as usize],
            binding: if n.is_multiple_of(17) { 128 } else { 0 },
            arg: 0,
        };
        let shader = Shader {
            header: MaybeUninit::uninit(),
            count: 1,
            workgroup: MaybeUninit::uninit(),
            resources: &r,
        };
        let mut pipeline: Pipeline = std::mem::zeroed();
        pipeline.layouts[0] = &layout;
        pipeline.set_count = 1;
        match n % 5 {
            0 => pipeline.vertex = &shader,
            1 => pipeline.control = &shader,
            2 => pipeline.evaluation = &shader,
            3 => pipeline.geometry = &shader,
            _ => pipeline.fragment = &shader,
        }
        // The 256-element inspection budget is shared across shader stages.
        if n.is_multiple_of(3) {
            pipeline.fragment = &shader;
        }
        let mut pin = [0u64; 2048];
        let mut port = [0u64; 2048];
        let joined = original_pass(
            pin.as_mut_ptr(),
            &a,
            &b,
            &dynamic,
            &mut pipeline,
            &bound,
            flags,
        );
        pipeline.stores = 0;
        assert_eq!(
            joined,
            adapted_pass(
                port.as_mut_ptr(),
                &a,
                &b,
                &dynamic,
                &mut pipeline,
                &bound,
                flags
            ),
            "join in round {n}"
        );
        for (i, (&x, &y)) in pin.iter().zip(&port).enumerate() {
            assert_eq!(x, y, "pass {n}, trace word {i}");
        }
        for texture in textures {
            free_texture(texture);
        }
        joined
    }
}

fn main() {
    let joined: u32 = (0..1024).map(round).sum();
    if std::env::var("DM_VK_PASS_JOIN").as_deref() == Ok("1") {
        assert!(joined >= 256);
    } else {
        assert_eq!(joined, 0);
    }
    println!("Vulkan render passes matched across 1024 synthetic rounds ({joined} joins)");
}
