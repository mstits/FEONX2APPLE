// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Pinned screenshot differentials over synthetic MTLTextures and queue slots.
use super::*;

unsafe extern "C" {
    fn MTLCreateSystemDefaultDevice() -> Id;
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(p: Id);
    fn objc_retain(p: Id) -> Id;
    fn dispatch_group_create() -> Id;
    fn dispatch_group_wait(group: Id, timeout: u64) -> isize;
    fn dispatch_release(object: Id);
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn CGImageGetWidth(image: Ref) -> usize;
    fn CGImageGetHeight(image: Ref) -> usize;
    fn check_window(cb: Callback, ctx: Id);
    fn ref_layer(w: u32, h: u32);
    fn ref_size(t: Id, crop: *const i32, w: *mut usize, h: *mut usize) -> i32;
    fn ref_shot_at(delay: i64, path: Text);
    fn ref_png(t: Id, path: Text, screen: i32, crop: *const i32);
    fn ref_capture_next(cb: Option<Callback>, context: Id) -> u64;
    fn ref_capture_cancel(id: u64);
    fn mtl_present_layer(w: u32, h: u32);
    static mut g_dev: Id;
    static mut g_present_n: u64;
    static mut g_shotq_mu: u8;
    static mut g_shotq: [Shot; 8];
    static mut g_nshotq: i32;
    static mut t_present_origin_ll: i32;
    static g_cap_pending: AtomicI32;
}

static mut BOUND: Id = null_mut();
static mut COLOR: Texture = unsafe { std::mem::zeroed() };
static mut COLORS: [*const Texture; 8] = [null(); 8];
static mut LIST: Id = null_mut();
static mut PATH: Text = null();
static mut TARGET_FRAME: i64 = -2;
static mut LAYER_FRAME: i64 = -1;
static mut LAYERS: i32 = 0;
static mut DONE: i32 = 0;
static mut SNAP_COUNT: i32 = 0;
static mut SNAP_TEX: [Id; 8] = [null_mut(); 8];
static mut PASS: u64 = 0;
static FRAME: AtomicU64 = AtomicU64::new(0);
static mut QUEUE: Id = null_mut();
static mut GROUP: Id = null_mut();
static mut WINDOW: Id = null_mut();
static SUSPENDED: AtomicI32 = AtomicI32::new(0);
static ENCODE: AtomicI32 = AtomicI32::new(0);
static mut Q4: Id = null_mut();
static mut SHOT: [Shot; 8] = unsafe { std::mem::zeroed() };
static mut NSHOT: i32 = 0;
static mut ID: u64 = 0;
static PENDING: AtomicI32 = AtomicI32::new(0);

#[unsafe(export_name = "feo_m8_capture")]
static mut STATE: State = State {
    dev: &raw const g_dev,
    q4: &raw const Q4,
    readbacks: &raw const GROUP,
    window: &raw mut WINDOW,
    suspended: &SUSPENDED,
    present: &raw const g_present_n,
    target: &raw mut TARGET_FRAME,
    lframe: &raw mut LAYER_FRAME,
    layers: &raw mut LAYERS,
    done: &raw mut DONE,
    list: &raw mut LIST,
    path: &raw mut PATH,
    snap: (&raw mut SNAP_TEX).cast(),
    nsnap: &raw mut SNAP_COUNT,
    frame: &FRAME,
    pass: &raw const PASS,
    colors: (&raw const COLORS).cast(),
    ncolors: &1,
    mu: (&raw mut g_shotq_mu).cast(),
    shots: (&raw mut SHOT).cast(),
    nshot: &raw mut NSHOT,
    cap_id: &raw mut ID,
    pending: &PENDING,
    ..unsafe { std::mem::zeroed() }
};

#[unsafe(no_mangle)]
unsafe extern "C" fn q_cb() -> Id {
    unsafe { send!(QUEUE, c"commandBuffer"; Id) }
}

// Async cases copy equal-sized BGRA8 textures on the classic queue.
// Regular uncropped shots must bypass this encoder on both implementations.
#[unsafe(export_name = "feo_capture_encode")]
unsafe extern "C" fn draw(cb: Id, src: Id, target: Id, _: *const i32) -> i32 {
    unsafe {
        match ENCODE.load(SeqCst) {
            1 => {
                let blit = send!(cb, c"blitCommandEncoder"; Id);
                send!(blit, c"copyFromTexture:toTexture:", Id => src, Id => target; ());
                send!(blit, c"endEncoding"; ());
                1
            }
            -1 => 0,
            _ => panic!("unexpected redraw"),
        }
    }
}

#[unsafe(export_name = "feo_capture_m4")]
extern "C" fn unexpected_m4(_: Id, _: *const i32, _: Id, _: i32, _: Completed, _: Id) -> i32 {
    panic!("unexpected Metal 4 submission")
}
#[unsafe(export_name = "feo_capture_wait")]
extern "C" fn unexpected_wait(_: Id, _: *const i32, _: Id) -> i32 {
    panic!("unexpected offscreen wait")
}

unsafe extern "C" fn record(image: Id, context: Id) {
    assert!(image.is_null());
    unsafe { *context.cast::<usize>() += 1 };
}

unsafe extern "C" fn reenter(image: Id, context: Id) {
    unsafe {
        record(image, context);
        dm_gfx_capture_cancel(0);
    }
}

unsafe fn requests() {
    unsafe {
        let (mut a, mut b) = ([0usize; 2048], [0usize; 2048]);
        for i in 0..a.len() {
            let cb = (!i.is_multiple_of(9)).then_some(record as Callback);
            let x = ref_capture_next(cb, (&raw mut a[i]).cast());
            let y = dm_gfx_capture_next(cb, (&raw mut b[i]).cast());
            assert_eq!(x, y);
            let cancel = match i % 5 {
                0 => 0,
                1 => x,
                2 => x.wrapping_sub(1),
                _ => x.wrapping_add(1),
            };
            ref_capture_cancel(cancel);
            dm_gfx_capture_cancel(cancel);
            assert_eq!(g_cap_pending.load(SeqCst), PENDING.load(SeqCst));
        }
        ref_capture_cancel(0);
        dm_gfx_capture_cancel(0);
        assert_eq!(a, b);
        let mut called = 0usize;
        let ctx = (&raw mut called).cast();
        dm_gfx_capture_next(Some(reenter), ctx);
        dm_gfx_capture_next(Some(record), ctx);
        assert_eq!(called, 2);
        assert_eq!(PENDING.load(SeqCst), 0);
        for i in 0..512 {
            g_present_n = if i % 3 == 0 { u64::MAX - i } else { 91 * i };
            g_nshotq = 0;
            NSHOT = 0;
            for j in 0..10 {
                let delay = i as i64 - j * 39;
                let path = CString::new(format!("{}_{}", i, "x".repeat((i as usize * 193) % 1651)))
                    .unwrap();
                ref_shot_at(delay, path.as_ptr());
                dm_gfx_shot_at(delay, path.as_ptr());
                assert_eq!(g_nshotq as usize, NSHOT as usize);
            }
            for k in 0..8 {
                assert_eq!(g_shotq[k].frame, SHOT[k].frame);
                assert_eq!(
                    CStr::from_ptr(g_shotq[k].path.as_ptr()),
                    CStr::from_ptr(SHOT[k].path.as_ptr())
                );
            }
        }
    }
}

unsafe extern "C" fn image_done(image: Id, ctx: Id) {
    unsafe {
        let (count, size) = &mut *ctx.cast::<(usize, Option<(usize, usize)>)>();
        *count += 1;
        if !image.is_null() {
            *size = Some((CGImageGetWidth(image), CGImageGetHeight(image)));
        }
    }
}
unsafe fn asynchronous(t: Id, w: usize, h: usize) {
    unsafe {
        mtl_present_layer(w as u32, h as u32);
        for job in 0..4 {
            SUSPENDED.store(i32::from(job == 2), SeqCst);
            ENCODE.store(if job == 3 { -1 } else { 1 }, SeqCst);
            let mut result = (0usize, None::<(usize, usize)>);
            let ctx = (&raw mut result).cast();
            if job == 1 {
                check_window(image_done, ctx);
                check_window(image_done, ctx);
                grab_present(t, null(), WindowSize(w as f64, h as f64));
            } else {
                let id = dm_gfx_capture_next(Some(image_done), ctx);
                grab_capture(t, null());
                dm_gfx_capture_cancel(id);
            }
            assert_eq!(
                dispatch_group_wait(GROUP, dispatch_time(0, 5_000_000_000)),
                0
            );
            assert_eq!(result, (1, (job < 2).then_some((w, h))));
        }
        ENCODE.store(0, SeqCst);
    }
}

#[repr(C)]
struct Region(Size, Size);

#[unsafe(export_name = "feo_capture_lib")]
unsafe extern "C" fn library(src: Id, error: *mut Id) -> Id {
    unsafe {
        send!(g_dev, c"newLibraryWithSource:options:error:",Id => src, Id => null_mut(), *mut Id => error; Id)
    }
}

#[unsafe(export_name = "feo_capture_pipeline")]
unsafe extern "C" fn render(descriptor: Id, error: *mut Id) -> Id {
    unsafe {
        send!(g_dev, c"newRenderPipelineStateWithDescriptor:error:", Id => descriptor, *mut Id => error; Id)
    }
}

#[unsafe(export_name = "feo_capture_tex")]
unsafe extern "C" fn from_table(serial: u64) -> Id {
    unsafe {
        let current = COLOR.serial;
        assert_eq!(serial, current);
        objc_retain(BOUND)
    }
}

#[unsafe(export_name = "feo_capture_finish")]
unsafe extern "C" fn submitted() {
    unsafe {
        let cb = retained_command();
        wait(cb.0);
    }
}

unsafe fn retained_command() -> Owned {
    unsafe { Owned(feo_capture_cb()) }
}

#[unsafe(export_name = "feo_capture_end")]
unsafe extern "C" fn end_pass() {
    assert!(unsafe { DONE == 1 && SNAP.active == 0 });
}

#[unsafe(export_name = "feo_capture_copy")]
unsafe extern "C" fn snapshot(t: Id, copy: Id, level: usize, size: Size) {
    unsafe {
        assert_eq!(dimensions(t, level), (size.0, size.1));
        let cb = retained_command();
        let blit = send!(cb.0, c"blitCommandEncoder"; Id);
        send!(blit, c"copyFromTexture:toTexture:", Id => t, Id => copy; ());
        send!(blit, c"endEncoding"; ());
        wait(cb.0);
    }
}

fn output(path: &str) -> Vec<u8> {
    let contents = std::fs::read(path).unwrap_or_else(|_| panic!("missing {path}"));
    std::fs::remove_file(path).unwrap();
    contents
}

unsafe fn dumps(t: Id, serial: u64, pixels: &[u8]) {
    unsafe {
        BOUND = t;
        COLOR.serial = serial;
        COLORS[0] = &raw const COLOR;
        let (w, h) = dimensions(t, 0);
        let format = send!(t, c"pixelFormat"; usize);
        dm_gfx_texraw(serial, c"level.raw".as_ptr());
        let raw = output("level.raw");
        let row = w * 16;
        let header = format!("{w} {h} {format} {row}\n");
        assert!(raw.starts_with(header.as_bytes()));
        assert_eq!(raw.len(), header.len() + h * row);
        for y in 0..h {
            let start = header.len() + row * y;
            assert_eq!(
                &raw[start..start + w * 4],
                &pixels[y * w * 4..(y + 1) * w * 4]
            );
        }

        dm_gfx_texdump_next(c"frame-%d.png".as_ptr());
        FRAME.fetch_add(1, SeqCst);
        PASS += 1;
        let pd = Owned(send!(objc_getClass(c"MTL4RenderPassDescriptor".as_ptr()), c"new"; Id));
        let pass = pd.0;
        assert!(!pass.is_null());
        let attachment = color(pass, 0);
        send!(attachment, c"setTexture:", Id => t; ());
        td_note(pass, 1);
        td_note(pass, 1);
        td_note_layer(t, serial, 0, 1);
        assert_eq!(send!(LIST, c"count"; usize), 1);
        ts_note(pass, 1);
        ts_after();
        assert_eq!(send!(LIST, c"count"; usize), 2);
        FRAME.fetch_add(1, SeqCst);
        td_note(pass, 1);
        assert_eq!(send!(LIST, c"count"; usize), 0);
        let png = output(&format!("frame-{}.png", serial * 100));
        assert!(png.starts_with(b"\x89PNG"));
        assert_eq!(png, output(&format!("frame-0_s000_{serial}_0.png")));
        let raw = output(&format!("frame-{}.png.raw", serial * 100));
        let pitch = w * 4;
        let header = format!("{w} {h} {format} {pitch}\n");
        assert!(raw.starts_with(header.as_bytes()));
        assert_eq!(&raw[header.len()..], pixels);
        assert_eq!(raw, output(&format!("frame-{}.png_s000.raw", serial * 100)));
        BOUND = null_mut();
    }
}

unsafe fn images() {
    unsafe {
        let device = Owned(MTLCreateSystemDefaultDevice());
        assert!(!device.0.is_null());
        g_dev = device.0;
        let queue = Owned(send!(device.0, c"newCommandQueue"; Id));
        QUEUE = queue.0;
        GROUP = dispatch_group_create();
        for i in 0..256usize {
            let pool = objc_autoreleasePoolPush();
            let w = 3 + (i * 17) % 47;
            let h = 2 + (i * 13) % 39;
            let format = [70, 71, 80, 81][i % 4];
            let desc = send!(objc_getClass(c"MTLTextureDescriptor".as_ptr()),
                c"texture2DDescriptorWithPixelFormat:width:height:mipmapped:",
                usize => format, usize => w, usize => h, bool => false; Id);
            send!(desc, c"setStorageMode:", usize => 0; ());
            let t = Owned(send!(device.0, c"newTextureWithDescriptor:", Id => desc; Id));
            assert!(!t.0.is_null());
            let data: Vec<u8> = (0..w * h * 4)
                .map(|p| ((p * 1641 + i * 193 + p / 5) % 256) as u8)
                .collect();
            send!(t.0, c"replaceRegion:mipmapLevel:withBytes:bytesPerRow:",
                Region => Region(Size::default(),Size(w,h,1)), usize => 0, *const u8 => data.as_ptr(), usize => w*4; ());
            for j in 0..8 {
                let (sw, sh) = match j {
                    0 => (0, 0),
                    1 => (16, 9),
                    2 => (w, h),
                    3 => (w * 101, h * 100),
                    _ => (i * 13 + 3, j * 10 + 1),
                };
                ref_layer(sw as u32, sh as u32);
                mtl_present_layer(sw as u32, sh as u32);
                let crop = match j {
                    4 => [-1, 0, 1, 1],
                    5 => [0, 0, w as i32 + 1, 1],
                    6 => [1, 1, w as i32 - 1, h as i32 - 1],
                    7 => [1, 0, 1, h as i32],
                    _ => [0; 4],
                };
                let (mut rw, mut rh, mut ow, mut oh) = (901, 902, 901, 902);
                let a = ref_size(t.0, crop.as_ptr(), &mut rw, &mut rh);
                let b = present_capture_size(t.0, crop.as_ptr(), &mut ow, &mut oh);
                assert_eq!((a, rw, rh), (b, ow, oh));
            }
            let screen = i32::from(i % 7 != 0);
            let lower = ((i / 4) % 2) as i32;
            t_present_origin_ll = lower;
            ref_png(t.0, c"pin.png".as_ptr(), screen, null());
            feo_m8_shot(t.0, c"rust.png".as_ptr(), screen, null(), lower);
            let reference = std::fs::read("pin.png").unwrap();
            let actual = std::fs::read("rust.png").unwrap();
            assert!(reference.len() > 64);
            assert_eq!(reference, actual, "round {i} {w}x{h} format {format}");
            std::fs::remove_file("pin.png").unwrap();
            std::fs::remove_file("rust.png").unwrap();
            if format == BGRA {
                asynchronous(t.0, w, h);
            }
            dumps(t.0, i as u64 + 1, &data);
            drop(t);
            objc_autoreleasePoolPop(pool);
        }
        objc_storeStrong((&raw mut SNAP_TEX).cast(), null_mut());
        objc_storeStrong(&raw mut LIST, null_mut());
        dispatch_release(GROUP);
        GROUP = null_mut();
        QUEUE = null_mut();
        g_dev = null_mut();
    }
}

pub(super) fn run() {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        requests();
        images();
        objc_autoreleasePoolPop(pool);
    }
    println!(
        "Pinned capture matched for 512 queues, 2048 replacements, 2048 crops and 256 Metal PNGs. Verified 256 async submissions and 256 render-target dumps."
    );
}
