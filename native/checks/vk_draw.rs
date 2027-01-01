// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// The Objective-C fixture owns all strong fields. Populate only scalar and
// borrowed state, then run either implementation on the same synthetic inputs.
mod cases {
    use super::*;

    unsafe extern "C" {
        fn exercise(
            s: *mut Replay,
            count: u32,
            instances: u32,
            first: u32,
            base: i32,
            first_instance: u32,
            indexed: i32,
        );
    }

    struct Random(u32);
    impl Random {
        fn next(&mut self) -> u32 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            self.0 = x;
            x
        }
        fn flag(&mut self) -> i32 {
            (self.next() & 1) as i32
        }
        fn floats<const N: usize>(&mut self) -> [f32; N] {
            std::array::from_fn(|_| (self.next() as i32 % 1024) as f32 / 32.)
        }
        fn bounds(&mut self) -> [f32; 2] {
            let values = [f32::NAN, -1., -0., 0., 0.25, 0.875, 1., 2.];
            std::array::from_fn(|_| values[(self.next() % 8) as usize])
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn fixture(
        state: *mut Replay,
        pipe: *mut Pipe,
        previous: *mut Pipe,
        memory: Id,
        other: Id,
        mode: u32,
        round: u32,
    ) {
        let mut r = Random(0x9634_1d3f ^ (round + 173 * mode));
        // The metadata is plain integer and pointer fields, initially all zero.
        let [mut vs, mut fs, mut tc, mut te, mut gs]: [Shader; 5] = unsafe { std::mem::zeroed() };
        let (s, p, old) = unsafe { (&mut *state, &mut *pipe, &mut *previous) };
        vs.metadata.write([1; 15]);
        fs.metadata.write([2; 15]);
        te.metadata.write([3; 15]);
        tc.metadata.write([4; 15]);
        gs.metadata.write([5; 15]);
        vs.input.stride = (1 + r.next() % 96) * 4;
        vs.geometry.stride = (1 + r.next() % 128) * 4;
        vs.geometry.position = r.next();
        vs.geometry.locations = std::array::from_fn(|_| r.next());
        tc.domain = if r.flag() != 0 { 3 } else { 4 };
        tc.points = r.next() % 32 + 1;
        tc.control.stride = 4 * (r.next() % 48);
        tc.patch.stride = 4 * (r.next() % 64);
        gs.geom_out = 1 + (r.next() % 3) as u8;
        gs.invocations = 1 + (r.next() % 16) as u8;
        p.eds = r.next() & 4095;
        p.fan = i32::from(round.is_multiple_of(31));
        p.prim = (r.next() % 5) as usize;
        p.input_points = if mode == 1 { 1 + r.next() % 32 } else { 0 };
        p.geom = u8::from(mode == 2);
        s.dyn_prim = (round % 5) as usize;
        s.dyn_fan = i32::from(round.is_multiple_of(59));
        s.have_prim = r.flag();
        let topology = if p.eds & PRIM != 0 && s.have_prim != 0 {
            s.dyn_prim
        } else {
            p.prim
        };
        gs.geom_in = if round.is_multiple_of(17) {
            4
        } else {
            [1, 2, 2, 3, 3][topology]
        };
        p.vs = &vs;
        if !round.is_multiple_of(9) {
            p.fs = &fs;
        }
        p.tc = &tc;
        p.te = &te;
        p.gs = &gs;
        p.stores = 1 + r.flag();
        p.logic = if mode == 0 { 7 } else { 0 };
        if r.flag() != 0 {
            p.keys[0] = b'x' as c_char;
        }
        p.cull = (r.next() % 3) as usize;
        p.cull_both = i32::from(round.is_multiple_of(13));
        p.wind = r.flag() as usize;
        p.fill = r.flag() as usize;
        p.clip = r.flag() as usize;
        p.bias = r.flag();
        p.dyn_bias = r.flag();
        p.dyn_blend = r.flag();
        [p.constant, p.clamp, p.slope] = r.floats();
        p.blend = r.floats();
        p.refs = [r.next(), r.next()];
        p.db_ok = i32::from(mode == 0 || round.is_multiple_of(4));
        p.db_enabled = r.flag();
        p.dyn_db = r.flag();
        p.db_kind = (r.next() % 3) as i32;
        p.bounds = [0.125, 0.75];
        p.has_depth = r.flag();
        p.has_stencil = r.flag();
        p.dtest = r.flag();
        p.dwrite = r.flag();
        p.dcmp = (r.next() % 8) as usize;
        p.dyn_sref = r.flag();
        p.dyn_smask = (r.next() % 4) as i32;
        p.stencil = r.flag();
        p.faces = std::array::from_fn(|_| std::array::from_fn(|_| r.next()));

        s.pipe = if mode == 0 && round.is_multiple_of(97) {
            null_mut()
        } else {
            pipe
        };
        s.applied = match round % 4 {
            0 => pipe,
            1 => null_mut(),
            _ => previous,
        };
        s.cut = r.flag();
        s.joined = r.flag();
        s.join_check = r.flag();
        s.stored = r.flag();
        s.sdyn = std::array::from_fn(|_| [r.next(), r.next()]);
        s.sdyn_set = std::array::from_fn(|_| r.flag());
        s.s_dirty = r.flag();
        s.blend = r.floats();
        s.bias = r.floats();
        s.db = r.bounds();
        s.db_cur = if r.flag() != 0 { p.bounds } else { [0., 1.] };
        s.have_blend = r.flag();
        s.have_bias = r.flag();
        s.have_db = r.flag();
        s.db_live = r.flag();
        s.d_dirty = r.flag();
        s.cull = r.next() % 4;
        s.wind = r.flag() as usize;
        s.dtest = r.flag();
        s.dwrite = r.flag();
        s.stest = r.flag();
        s.dcmp = (r.next() % 8) as usize;
        s.db_enabled = r.flag();
        s.sop = std::array::from_fn(|_| std::array::from_fn(|_| r.next()));
        s.have_cull = r.flag();
        s.have_wind = r.flag();
        s.have_dtest = r.flag();
        s.have_dwrite = r.flag();
        s.have_dcmp = r.flag();
        s.have_db_enable = r.flag();
        s.have_stest = r.flag();
        s.have_sop = [r.flag(), r.flag()];
        s.eds_dirty = r.flag();
        s.enc_cull = (r.next() % 4) as i32 - 1;
        s.enc_wind = r.flag();
        s.enc_fill = r.flag();
        s.enc_clip = r.flag();
        s.res_dirty = r.next();
        s.pc_dirty = r.next();

        s.width = 1 + r.next() % 2048;
        s.height = 1 + r.next() % 2048;
        s.vp = std::array::from_fn(|_| r.floats());
        s.sc = std::array::from_fn(|i| match i % 3 {
            0 => [r.next(), r.next(), r.next(), r.next()],
            1 => [(-32_i32) as u32, 17, r.next() % 3000, r.next() % 3000],
            _ => [r.next() % 2500, r.next() % 2500, u32::MAX, u32::MAX],
        });
        let views: [Viewport; VP_MAX] =
            std::array::from_fn(|_| Viewport(r.floats().map(f64::from)));
        let mut prior = views;
        if round.is_multiple_of(5) {
            prior[0].0[0] = -0.;
        }
        let rects = s.sc;
        p.view_count = if round.is_multiple_of(3) {
            1
        } else {
            1 + r.next() % 16
        };
        if p.eds & VP_COUNT == 0 && r.flag() != 0 {
            p.vp = views.as_ptr();
        }
        if p.eds & SC_COUNT == 0 && r.flag() != 0 {
            p.sc = rects.as_ptr();
        }
        old.view_count = if round % 5 == 1 { 1 } else { p.view_count };
        old.vp = if round.is_multiple_of(3) {
            p.vp
        } else {
            prior.as_ptr()
        };
        if round % 3 == 1 {
            old.sc = rects.as_ptr();
        }
        old.eds = if round % 5 == 2 { r.next() } else { p.eds };
        s.have_vp = r.next();
        s.have_sc = r.next();
        s.vp_n = r.next() % 21;
        s.sc_n = r.next() % 21;
        s.vp_dirty = r.flag();
        s.sc_dirty = r.flag();

        let buffers: [Buffer; 15] = std::array::from_fn(|i| Buffer {
            size: u64::MAX,
            usage: 0,
            memory: if i == 7 && round.is_multiple_of(11) {
                null_mut()
            } else if r.flag() != 0 {
                memory
            } else {
                other
            },
            offset: r.next() as usize * 16,
        });
        p.vb_mask = r.next() & 0x3fff;
        p.slots = std::array::from_fn(|i| 30 - i as u8);
        p.strides = std::array::from_fn(|_| r.next() % 256);
        old.vb_mask = p.vb_mask;
        old.slots = p.slots;
        old.strides = p.strides;
        match round % 4 {
            0 => old.vb_mask ^= 1,
            1 => old.slots[6] = 0,
            2 => old.strides[5] += 1,
            _ => (),
        }
        s.vb = std::array::from_fn(|i| {
            if i == 4 && round.is_multiple_of(7) {
                null()
            } else {
                &buffers[i]
            }
        });
        s.vb_dirty = r.next();
        s.offsets = std::array::from_fn(|_| r.next() as usize);
        s.strides = std::array::from_fn(|_| r.next() as usize);
        s.stride_mask = r.next();
        if !round.is_multiple_of(13) {
            s.ib = &buffers[14];
        }
        s.ib_offset = r.next() as usize;
        s.index_size = if round % 31 == 1 {
            1
        } else if r.flag() != 0 {
            2
        } else {
            4
        };
        let (count, instances) = match round % 47 {
            0 => (0, 3),
            1 => (1, 4),
            2 => (3, 0),
            3 => (u32::MAX, u32::MAX),
            4 => (u32::MAX, 1),
            _ => (97 + r.next() % 4000, 1 + r.next() % 16),
        };
        unsafe {
            exercise(
                state,
                count,
                instances,
                r.next(),
                r.next() as i32,
                r.next(),
                r.flag(),
            );
        }
    }
}
