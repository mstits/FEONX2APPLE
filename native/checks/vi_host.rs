//! Replay deterministic display changes and frame timelines through the Mach-O
//! handlers. The same C fixture provides all front-end and Metal callbacks.
use std::{
    ffi::{c_char, c_void},
    ptr::{null, null_mut},
};

type Handle = *mut c_void;
type Frame = [u64; 5];

unsafe extern "C" {
    fn bind_handlers();
    fn upstream() -> i32;
    fn display(pass: u32, w: i32, h: i32, peak: u32, res: *const c_char);
    fn sample(out: *mut i32);
    fn frame_clock(frame: u64, done: u64, guest: u64, host: u64);
    fn frame_result(gpu: i32, end: u64, shown: f64);
    fn check_switches();

    fn dm_vi_layer_size(w: *mut i32, h: *mut i32);
    fn dm_vi_layer_crop(crop: *mut i32);
    fn dm_vi_docked_res(w: *mut i32, h: *mut i32) -> i32;
    fn dm_vi_frame_queued(frame: u64, at: u64, grid: u64, tick: u64);
    fn dm_vi_frame_ticket(frame: u64, ticket: u64);

    // bind_handlers resolves each typed pointer once, before any call.
    static mut h_vi_Init: unsafe extern "C" fn();
    static mut h_vi_InitVrrLfc: unsafe extern "C" fn();
    static mut h_vi_OpenDisp: unsafe extern "C" fn(*mut Handle) -> u32;
    static mut h_vi_OpenNamedDisp: unsafe extern "C" fn(*mut Handle, *const c_char) -> u32;
    static mut h_vi_CreateLayer: unsafe extern "C" fn(*mut Handle, Handle) -> u32;
    static mut h_vi_CreateLayerWH: unsafe extern "C" fn(*mut Handle, Handle, i32, i32) -> u32;
    static mut h_vi_CreateLayerSettings:
        unsafe extern "C" fn(*mut Handle, Handle, *const i32) -> u32;
    static mut h_vi_CreateRecordingLayer:
        unsafe extern "C" fn(*mut Handle, Handle, *const i32) -> u32;
    static mut h_vi_SetRecordingLayerEnabled: unsafe extern "C" fn(u32) -> u32;
    static mut h_vi_SetRecordingLayerCompEnabled: unsafe extern "C" fn(Handle, u32);
    static mut h_vi_GetNative: unsafe extern "C" fn(*mut Handle, Handle) -> u32;
    static mut h_vi_SetCrop: unsafe extern "C" fn(Handle, i32, i32, i32, i32) -> u32;
    static mut h_vi_SetScaling: unsafe extern "C" fn(Handle, i32) -> u32;
    static mut h_vi_FrameNo: unsafe extern "C" fn(*mut u64, Handle) -> u32;
    static mut h_vi_FrameHist: unsafe extern "C" fn(*mut Frame, i32, Handle) -> i32;
    static mut h_vi_PanelId: unsafe extern "C" fn(*mut u8) -> u32;
    static mut h_vi_ListDisp: unsafe extern "C" fn(*mut u8, i32) -> i32;
    static mut h_vi_DestroyLayer: unsafe extern "C" fn(Handle);
    static mut h_vi_CloseDisp: unsafe extern "C" fn(Handle);
    static mut h_vi_Fini: unsafe extern "C" fn();
    static mut h_vi_HdrStatus: unsafe extern "C" fn(*mut u8, *mut u32, *mut u16, Handle) -> u32;
    static mut h_vi_PaperWhite: unsafe extern "C" fn(*mut u16, Handle) -> u32;
    static mut h_vi_VrrSupported: unsafe extern "C" fn(*mut u8, Handle) -> u32;
    static mut h_vi_SetVrr: unsafe extern "C" fn(Handle, u32) -> u32;
    static mut h_vi_BufMaxRes: unsafe extern "C" fn(*mut u32, Handle) -> u32;
    static mut h_vi_RefreshRate: unsafe extern "C" fn(*mut u32, Handle) -> u32;
    static mut h_vi_ExtSwap: unsafe extern "C" fn(Handle, i32, i32) -> u32;
    static mut h_vi_ExtSwapClear: unsafe extern "C" fn(Handle) -> u32;
    static mut h_vi_HdrGamut: unsafe extern "C" fn(Handle, u32) -> u32;
    static mut h_vi_HdrToneMap: unsafe extern "C" fn(Handle, u32) -> u32;
    static mut h_vi_HdrExtLum: unsafe extern "C" fn(Handle, u32, u32) -> u32;
    static mut h_vi_HdrStdLum: unsafe extern "C" fn(Handle, u32, u32) -> u32;
    static mut h_vi_HdrBezier: unsafe extern "C" fn(Handle, f32, f32, f32) -> u32;
    static mut h_vi_HdrBezierClear: unsafe extern "C" fn(Handle) -> u32;
    static mut h_vi_HdrGamutClear: unsafe extern "C" fn(Handle) -> u32;
    static mut h_vi_HdrToneMapClear: unsafe extern "C" fn(Handle) -> u32;
}

fn observe() -> [i32; 5] {
    let mut out = [-1; 5];
    unsafe { sample(out.as_mut_ptr()) };
    out
}

fn dimensions(i: usize) -> (i32, i32) {
    let cases = [
        (0, 720),
        (1280, 720),
        (1080, 1920),
        (2559, 1440),
        (2560, 1440),
        (3840, 2160),
        (3840, 2159),
        (-1, 1024),
        (65535, 65535),
        (65536, 1),
        (i32::MAX, i32::MIN),
        (854, 480),
        (4096, 2160),
    ];
    cases[i % cases.len()]
}

fn layers(i: usize, d: Handle, layer: Handle, recording: Handle) {
    let (w, h) = dimensions(i);
    let settings = [h, w, 2];
    let mut alias = null_mut();
    let mut info = [0xa5; 0x60 + 2];
    let mut panel = [0xa5; 0x18 + 2];
    let (mut rw, mut rh, mut tier, mut hz) = (-1, -1, 99, 0);
    let (mut lw, mut lh, mut crop) = (0, 0, [-1; 4]);
    // SAFETY: The handles come from this build's services. The buffers have
    // space for one complete output plus a guard byte on either side.
    unsafe {
        assert_eq!(h_vi_OpenNamedDisp(&mut alias, c"Default".as_ptr()), 0);
        assert_eq!(alias, d);
        for name in [null(), c"default".as_ptr(), c"Default ".as_ptr()] {
            assert_eq!(h_vi_OpenNamedDisp(&mut alias, name), 0x2a2);
            assert_eq!(alias, d);
        }
        assert_eq!(h_vi_PanelId(panel.as_mut_ptr().add(1)), 0);
        assert_eq!(&panel[1..25], &[0; 24]);
        assert_eq!((panel[0], panel[25]), (0xa5, 0xa5));
        assert_eq!(h_vi_ListDisp(info.as_mut_ptr(), -1), 0);
        assert_eq!(h_vi_ListDisp(null_mut(), 1), 0);
        assert_eq!(h_vi_ListDisp(info.as_mut_ptr().add(1), 1), 1);
        assert_eq!((info[0], info[97]), (0xa5, 0xa5));
        assert_eq!(h_vi_RefreshRate(&mut hz, d), 0);
        assert_eq!(h_vi_RefreshRate(&mut hz, recording), 0x272);
        assert_eq!(h_vi_BufMaxRes(&mut tier, d), 0);
        let docked = dm_vi_docked_res(&mut rw, &mut rh);
        assert_eq!(dm_vi_docked_res(null_mut(), null_mut()), docked);
        println!("display {i} {info:?} {hz} {tier} {docked} {rw} {rh}");

        assert_eq!(h_vi_CreateLayerWH(&mut alias, d, w, h), 0);
        assert_eq!(alias, layer);
        let args = if i.is_multiple_of(7) {
            null()
        } else {
            settings.as_ptr()
        };
        assert_eq!(h_vi_CreateLayerSettings(&mut alias, d, args), 0);
        assert_eq!(alias, layer);
        assert_eq!(h_vi_SetScaling(layer, i as i32 - 17), 0);
        let x = [0, 1, -1, 65535, 65536][i % 5];
        let y = (i * 17) as i32;
        for _ in 0..2 {
            assert_eq!(h_vi_SetCrop(layer, x, y, w, h), 0);
        }
        assert_eq!(h_vi_SetCrop(recording, 0, 0, 1280, 720), 0);
        dm_vi_layer_size(&mut lw, &mut lh);
        dm_vi_layer_crop(crop.as_mut_ptr());
        assert_eq!(h_vi_SetRecordingLayerEnabled(i as u32), 0);
        h_vi_SetRecordingLayerCompEnabled(recording, i as u32);
        let mut window = null_mut();
        assert_eq!(h_vi_GetNative(&mut window, layer), 0);
        assert_eq!(h_vi_GetNative(&mut alias, recording), 0);
        assert!(!window.is_null() && !alias.is_null() && window != alias);
        // Only the primary window uses the guest ABI. The off-screen token
        // belongs to the mock front end and must stay opaque.
        assert_eq!(d.cast::<u32>().read(), 0x5053_4944);
        assert_eq!(layer.cast::<u32>().read(), 0x5259_414c);
        assert_eq!(recording.cast::<u32>().read(), 0x5259_414c);
        assert_eq!(window.cast::<u32>().read(), 0x4e49_574e);
        assert!(window.byte_add(8).cast::<Handle>().read().is_null());
        println!("layers {lw} {lh} {crop:?} {:?}", observe());
    }
}

fn settings(i: usize, d: Handle, layer: Handle, recording: Handle) {
    let (mut vrr, mut on, mut format, mut peak, mut white) = (9, 9, 10, 11, 12);
    let a = [-1, 0, 1, 2, 3, 4, 7, i32::MAX][i % 8];
    let b = [120, 60, 45, 0, 61, 72, 90, 121, 119][i % 9];
    let value = 0xabcd0000 | (i as u32 * 113);
    let curve = [0.0, -0.0, 0.5, f32::NAN, f32::INFINITY][i % 5];
    // SAFETY: All outputs have the exact ABI width. Keep the high bits set
    // on some guest bool and luminance arguments to exercise truncation.
    unsafe {
        assert_eq!(h_vi_VrrSupported(&mut vrr, d), 0);
        assert_eq!(h_vi_ExtSwap(layer, a, b), 0);
        let original = observe();
        assert_eq!(h_vi_ExtSwap(recording, 1, 120), 0);
        assert_eq!(h_vi_ExtSwapClear(recording), 0);
        assert_eq!(original, observe());
        assert_eq!(h_vi_SetVrr(d, 0x100 | (i as u32 & 1)), 0);
        println!("vrr {vrr} {original:?} {:?}", observe());
        assert_eq!(h_vi_ExtSwapClear(layer), 0);
        assert_eq!(h_vi_PaperWhite(&mut white, d), 0);
        for next in [value, value ^ 1, value ^ 1] {
            assert_eq!(h_vi_HdrStatus(&mut on, &mut format, &mut peak, d), 0);
            assert_eq!(h_vi_HdrGamut(layer, next), 0);
            assert_eq!(h_vi_HdrToneMap(layer, next), 0);
            assert_eq!(h_vi_HdrExtLum(layer, next, value), 0);
            assert_eq!(h_vi_HdrStdLum(layer, value, next), 0);
            assert_eq!(h_vi_HdrBezier(layer, curve, i as f32 / 17.0, 0.125), 0);
        }
        assert_eq!(h_vi_HdrBezierClear(layer), 0);
        assert_eq!(h_vi_HdrGamutClear(layer), 0);
        assert_eq!(h_vi_HdrToneMapClear(layer), 0);
        println!("hdr {on} {format} {peak} {white}");
    }
}

fn history(layer: Handle, capacity: i32) {
    let mut records = [[u64::MAX; 5]; 10];
    let written = unsafe { h_vi_FrameHist(records.as_mut_ptr(), capacity, layer) };
    assert!((0..=capacity.min(8)).contains(&written));
    let (frames, guard) = records.split_at(written as usize);
    assert!(guard.iter().all(|row| *row == [u64::MAX; 5]));
    assert!(frames.windows(2).all(|pair| pair[0][1] > pair[1][1]));
    assert!(frames.iter().all(|f| matches!(f[0], 1 | 2) && f[3] == f[4]));
    println!("history {frames:?}");
}

fn present(i: u64, layer: Handle) {
    let mut previous = 0;
    assert_eq!(unsafe { h_vi_FrameNo(&mut previous, layer) }, 0);
    assert!((8..4080).contains(&previous));
    for j in 0..16 {
        let frame = previous + j + 1;
        let tick = [8_333_333, 16_666_667, 0][(i % 3) as usize];
        let now = 20_000_000_000 + frame * 33_333_333;
        let guest = if i.is_multiple_of(17) { 10 } else { now / 2 };
        let at = now - (frame * 13_327_133 % 36_000_000);
        let grid = if j == 2 { 0 } else { now - 21_000_000 };
        let ticket = if j == 3 { 0 } else { frame };
        let shown = match (frame + i) % 5 {
            0 => -1.0,
            1 => (now - 10_000_003) as f64 / 1e9,
            2 => (now + 12_345) as f64 / 1e9,
            _ => 0.0,
        };
        // SAFETY: The mock clock and ticket arrays cover frames 1..4095.
        // Reverse ticket binding, delay GPU completion and inject stale
        // callbacks for the evicted slot before inspecting the next latch.
        unsafe {
            frame_clock(frame, frame - 1, guest, now);
            frame_result((frame % 3) as i32 - 1, now + 1000, shown);
            if j % 2 == 0 {
                dm_vi_frame_ticket(frame, ticket);
            }
            dm_vi_frame_queued(frame, at, grid, tick);
            history(layer, (j % 10 + 1) as i32);
            if j % 2 != 0 {
                dm_vi_frame_ticket(frame, ticket);
            }
            dm_vi_frame_ticket(frame - 8, 0);
            frame_clock(frame, frame, guest, now);
            history(layer, 8);
            frame_clock(frame, frame, guest + 21_000_000, now + 21_000_000);
            frame_result(1, now, shown);
            history(layer, 10);
            let mut number = u64::MAX;
            assert_eq!(h_vi_FrameNo(&mut number, layer), 0);
            assert_eq!(number, frame);
        }
    }
}

fn main() {
    // SAFETY: The process is single-threaded. Resolve the service table once
    // and run the pinned upstream assertions before our own event streams.
    unsafe {
        bind_handlers();
        assert_eq!(upstream(), 0);
        for i in 0usize..200 {
            let (w, h) = dimensions(i * 3);
            let prefs = [c"auto", c"720", c"1080", c"1440", c"2160", c"1080p", c""];
            let res = prefs.get(i % 9).map_or(null(), |s| s.as_ptr());
            display(i as u32, w, h, (i as u32 * 317) & 0xffff, res);
            h_vi_Init();
            h_vi_InitVrrLfc();
            let (mut d, mut layer, mut recording) = (null_mut(), null_mut(), null_mut());
            assert_eq!(h_vi_OpenDisp(&mut d), 0);
            assert_eq!(h_vi_CreateLayer(&mut layer, d), 0);
            assert_eq!(h_vi_CreateRecordingLayer(&mut recording, d, null()), 0);
            assert!(!d.is_null() && !layer.is_null() && !recording.is_null());
            assert_ne!(layer, recording);
            layers(i, d, layer, recording);
            settings(i, d, layer, recording);
            present(i as u64, layer);
            h_vi_DestroyLayer(recording);
            h_vi_DestroyLayer(layer);
            h_vi_CloseDisp(d);
            h_vi_Fini();
        }
        check_switches();
    }
}
