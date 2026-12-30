// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Local screenshot album. Only caller-supplied RGBA8888 frames can be saved.
//! Offline sharing and compositor capture retain their failure responses.
use crate::force::{Entry, service};
use std::{
    env,
    ffi::{CStr, CString, OsStr, c_char, c_void},
    fs::{DirBuilder, File, Permissions},
    io::{self, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, PermissionsExt},
        io::{FromRawFd, IntoRawFd},
    },
    path::Path,
    ptr::{null, null_mut},
    slice,
};

type Ref = *const c_void;
type Text = *const c_char;
type Pixel = [u8; 4];
const FAIL: u32 = 0x2a2;
const UNKNOWN: u32 = 0xcad6;
const INVALID: u32 = 0xccd6;
const FULL: u32 = 0xced6;
const PATH_MAX: usize = 1024;

// Darwin errno values.
const EEXIST: i32 = 17;
const ENOSPC: i32 = 28;
const EDQUOT: i32 = 69;
const ENAMETOOLONG: i32 = 63;
const EPERM: i32 = 1;
const EACCES: i32 = 13;
const ENOTSUP: i32 = 45;
const RENAME_EXCL: u32 = 4;

#[repr(C)]
#[derive(Default)]
struct LocalTime {
    fields: [i32; 9],
    offset: i64,
    zone: Text,
}
const _: () = assert!(size_of::<LocalTime>() == 56);

unsafe extern "C" {
    fn dm_game_app_title_id() -> Text;
    fn dm_log(format: Text, ...);
    fn __error() -> *mut i32;
    fn strerror(code: i32) -> *mut c_char;
    fn mkstemps(path: *mut c_char, suffix: i32) -> i32;
    fn close(fd: i32) -> i32;
    fn link(old: Text, new: Text) -> i32;
    fn unlink(path: Text) -> i32;
    fn renamex_np(old: Text, new: Text, flags: u32) -> i32;
    fn time(now: *mut i64) -> i64;
    fn localtime_r(now: *const i64, out: *mut c_void) -> *mut c_void;
    fn strftime(dst: *mut c_char, cap: usize, fmt: Text, time: Ref) -> usize;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(value: Ref);
    fn CFDataCreateMutable(allocator: Ref, capacity: isize) -> Ref;
    fn CFDataGetLength(data: Ref) -> isize;
    fn CFDataGetBytePtr(data: Ref) -> *const u8;
    fn CFStringCreateWithCString(allocator: Ref, s: Text, encoding: u32) -> Ref;
}
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    static kCGColorSpaceSRGB: Ref;
    fn CGColorSpaceCreateWithName(name: Ref) -> Ref;
    fn CGDataProviderCreateWithData(
        info: *mut c_void,
        data: Ref,
        size: usize,
        release: Option<unsafe extern "C" fn(*mut c_void, Ref, usize)>,
    ) -> Ref;
    fn CGImageCreate(
        w: usize,
        h: usize,
        component: usize,
        bits: usize,
        stride: usize,
        space: Ref,
        layout: u32,
        provider: Ref,
        decode: *const f64,
        interpolate: bool,
        intent: i32,
    ) -> Ref;
}
#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    fn CGImageDestinationCreateWithData(data: Ref, format: Ref, count: usize, options: Ref) -> Ref;
    fn CGImageDestinationAddImage(dst: Ref, image: Ref, properties: Ref);
    fn CGImageDestinationFinalize(dst: Ref) -> bool;
}

// Every Create call below transfers a +1 reference. Release them in reverse
// order, even on a partial setup failure. Capture errno before any release.
struct Owned(Ref);
impl Owned {
    fn new(value: Ref) -> Result<Self, i32> {
        if value.is_null() {
            Err(errno())
        } else {
            Ok(Self(value))
        }
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) };
    }
}

fn errno() -> i32 {
    unsafe { *__error() }
}

fn code(e: i32) -> u32 {
    if matches!(e, ENOSPC | EDQUOT) {
        FULL
    } else {
        UNKNOWN
    }
}

fn io_code(e: io::Error) -> i32 {
    e.raw_os_error().unwrap_or(5)
}

fn directory() -> Option<CString> {
    for key in ["DM_ALBUM_DIR", "DM_ROOT", "DM_SAVE"] {
        let Some(raw) = env::var_os(key).filter(|s| !s.is_empty()) else {
            continue;
        };
        let mut path = raw.as_bytes();
        if path.len() >= PATH_MAX {
            return None;
        }
        while path.len() > 1 && path.ends_with(b"/") {
            path = &path[..path.len() - 1];
        }
        let dir = match key {
            "DM_ALBUM_DIR" => path.to_vec(),
            "DM_SAVE" => match path.iter().rposition(|&b| b == b'/') {
                Some(at) => [&path[..at], b"/album"].concat(),
                None => b"album".to_vec(),
            },
            _ => [path, b"/album"].concat(),
        };
        return if dir.len() < PATH_MAX {
            CString::new(dir).ok()
        } else {
            None
        };
    }
    None
}

// Transpose in short strips so successive columns reuse the same cache lines.
// The caller accepts only 720p and 1080p, so all products are bounded.
fn rotate(src: &[Pixel], w: usize, h: usize, orientation: i32) -> Option<Vec<Pixel>> {
    let mut out = Vec::new();
    out.try_reserve_exact(src.len()).ok()?;
    if orientation == 2 {
        out.extend(src.iter().rev().copied());
    } else {
        const STRIP: usize = 32;
        out.resize(src.len(), [0; 4]);
        for (i, strip) in src.chunks(w * STRIP).enumerate() {
            let y0 = i * STRIP;
            let rows = strip.len() / w;
            for (x, column) in out.chunks_exact_mut(h).enumerate() {
                if orientation == 1 {
                    for (pixel, row) in column[h - y0 - rows..h - y0]
                        .iter_mut()
                        .rev()
                        .zip(strip.chunks_exact(w))
                    {
                        *pixel = row[x];
                    }
                } else {
                    for (pixel, row) in column[y0..y0 + rows].iter_mut().zip(strip.chunks_exact(w))
                    {
                        *pixel = row[w - 1 - x];
                    }
                }
            }
        }
    }
    Some(out)
}

fn encode(file: &mut File, pixels: &[Pixel], w: usize, h: usize) -> Result<(), i32> {
    const RGBX: u32 = 5; // kCGImageAlphaNoneSkipLast, default byte order
    const UTF8: u32 = 0x0800_0100;
    // The provider borrows pixels until finalization and release. Use a
    // mutable CFData destination so writing never reopens a temporary path.
    unsafe {
        *__error() = 0;
        let space = Owned::new(CGColorSpaceCreateWithName(kCGColorSpaceSRGB))?;
        let provider = Owned::new(CGDataProviderCreateWithData(
            null_mut(),
            pixels.as_ptr().cast(),
            size_of_val(pixels),
            None,
        ))?;
        let image = Owned::new(CGImageCreate(
            w,
            h,
            8,
            32,
            w * 4,
            space.0,
            RGBX,
            provider.0,
            null(),
            false,
            0,
        ))?;
        let data = Owned::new(CFDataCreateMutable(null(), 0))?;
        let format = Owned::new(CFStringCreateWithCString(
            null(),
            c"public.png".as_ptr(),
            UTF8,
        ))?;
        let dst = Owned::new(CGImageDestinationCreateWithData(
            data.0,
            format.0,
            1,
            null(),
        ))?;
        CGImageDestinationAddImage(dst.0, image.0, null());
        if !CGImageDestinationFinalize(dst.0) {
            return Err(errno());
        }
        drop(dst);
        let len = CFDataGetLength(data.0);
        let bytes = CFDataGetBytePtr(data.0);
        if len <= 0 || bytes.is_null() {
            return Err(errno());
        }
        file.write_all(slice::from_raw_parts(bytes, len as usize))
            .map_err(io_code)
    }
}

struct Temporary {
    name: CString,
    renamed: bool,
}

impl Temporary {
    fn create(dir: &CStr) -> Result<(Self, File), i32> {
        let mut name = [dir.to_bytes(), b"/.album-XXXXXX.tmp\0"].concat();
        if name.len() > PATH_MAX {
            return Err(ENAMETOOLONG);
        }
        let fd = unsafe { mkstemps(name.as_mut_ptr().cast(), 4) };
        if fd < 0 {
            return Err(errno());
        }
        // mkstemps replaces the six placeholders, leaving a terminated path
        // and returning the sole owned descriptor of the new file.
        let name = unsafe { CString::from_vec_with_nul_unchecked(name) };
        let file = unsafe { File::from_raw_fd(fd) };
        let _ = file.set_permissions(Permissions::from_mode(0o644));
        Ok((
            Self {
                name,
                renamed: false,
            },
            file,
        ))
    }

    fn publish(mut self, dir: &CStr) -> Result<CString, i32> {
        let mut stamp = [0u8; 32];
        let mut tm = LocalTime::default();
        let now = unsafe { time(null_mut()) };
        let title = unsafe { dm_game_app_title_id() };
        if title.is_null() || unsafe { localtime_r(&now, (&raw mut tm).cast()) }.is_null() {
            return Err(errno());
        }
        let title = unsafe { CStr::from_ptr(title) }.to_bytes();
        if title.contains(&b'/') {
            return Err(ENAMETOOLONG);
        }
        let n = unsafe {
            strftime(
                stamp.as_mut_ptr().cast(),
                stamp.len(),
                c"%Y%m%d_%H%M%S".as_ptr(),
                (&raw const tm).cast(),
            )
        };
        if n == 0 {
            return Err(ENAMETOOLONG);
        }
        let mut path = [dir.to_bytes(), b"/", &stamp[..n], b"_", title].concat();
        let base = path.len();
        // Both operations publish atomically and reject any existing name,
        // including a name just created by another host process.
        for seq in 0..10_000 {
            path.truncate(base);
            if seq > 0 {
                let _ = write!(path, "_{seq:02}");
            }
            path.extend_from_slice(b".png");
            if path.len() >= PATH_MAX {
                return Err(ENAMETOOLONG);
            }
            path.push(0);
            let target = path.as_ptr().cast();
            if unsafe { link(self.name.as_ptr(), target) } != 0 {
                match errno() {
                    EEXIST => continue,
                    EPERM | EACCES | ENOTSUP => {
                        if unsafe { renamex_np(self.name.as_ptr(), target, RENAME_EXCL) } != 0 {
                            let err = errno();
                            if err == EEXIST {
                                continue;
                            }
                            return Err(err);
                        }
                        self.renamed = true;
                    }
                    err => return Err(err),
                }
            }
            // All components came from C strings or numeric suffixes.
            return Ok(unsafe { CString::from_vec_with_nul_unchecked(path) });
        }
        Err(EEXIST)
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        if !self.renamed && unsafe { unlink(self.name.as_ptr()) } != 0 {
            unsafe {
                dm_log(
                    c"[dm] album: could not remove temp file %s (errno=%d)".as_ptr(),
                    self.name.as_ptr(),
                    errno(),
                )
            };
        }
    }
}

unsafe extern "C" fn save(p: Ref, n: usize, size: i32, orient: i32, _: i32) -> u32 {
    let (w, h) = match size {
        0 if !p.is_null() => (1280, 720),
        1 if !p.is_null() => (1920, 1080),
        _ => {
            unsafe {
                dm_log(c"[dm] [RED] album::SaveScreenshot invalid image (ptr=%p size=%zu image_size=%d)".as_ptr(), p,n,size)
            };
            return INVALID;
        }
    };
    let need = w * h * 4;
    if n < need {
        unsafe {
            dm_log(
                c"[dm] [RED] album::SaveScreenshot buffer too small (%zu < %zu for %zux%zu)"
                    .as_ptr(),
                n,
                need,
                w,
                h,
            )
        };
        return INVALID;
    }
    if !(0..=3).contains(&orient) {
        unsafe {
            dm_log(
                c"[dm] [RED] album::SaveScreenshot invalid orientation %d".as_ptr(),
                orient,
            )
        };
        return INVALID;
    }
    let Some(dir) = directory() else {
        unsafe {
            dm_log(c"[dm] [RED] album::SaveScreenshot no album folder configured (set DM_ALBUM_DIR, DM_ROOT or DM_SAVE)".as_ptr())
        };
        return INVALID;
    };
    let path = Path::new(OsStr::from_bytes(dir.to_bytes()));
    if let Err(err) = DirBuilder::new().recursive(true).mode(0o755).create(path) {
        let e = io_code(err);
        unsafe {
            dm_log(
                c"[dm] [RED] album::SaveScreenshot cannot create %s (errno=%d: %s)".as_ptr(),
                dir.as_ptr(),
                e,
                strerror(e),
            )
        };
        return code(e);
    }
    // The synchronous SDK call lends this readable frame. Pixel is
    // byte-aligned; any padding beyond the full frame is ignored.
    let supplied = unsafe { slice::from_raw_parts(p.cast::<Pixel>(), w * h) };
    let rotated;
    let pixels = if orient == 0 {
        supplied
    } else {
        let Some(image) = rotate(supplied, w, h, orient) else {
            unsafe {
                dm_log(
                    c"[dm] [RED] album::SaveScreenshot out of memory rotating %zux%zu".as_ptr(),
                    w,
                    h,
                )
            };
            return UNKNOWN;
        };
        rotated = image;
        rotated.as_slice()
    };
    let (w, h) = if orient & 1 == 0 { (w, h) } else { (h, w) };
    let (temp, mut file) = match Temporary::create(&dir) {
        Ok(pair) => pair,
        Err(ENAMETOOLONG) => {
            unsafe {
                dm_log(
                    c"[dm] [RED] album::SaveScreenshot album path too long: %s".as_ptr(),
                    dir.as_ptr(),
                )
            };
            return UNKNOWN;
        }
        Err(e) => {
            unsafe {
                dm_log(c"[dm] [RED] album::SaveScreenshot cannot create temp file in %s (errno=%d: %s)".as_ptr(),dir.as_ptr(),e,strerror(e))
            };
            return code(e);
        }
    };
    if let Err(e) = encode(&mut file, pixels, w, h) {
        unsafe {
            dm_log(
                c"[dm] [RED] album::SaveScreenshot PNG encode failed for %s (errno=%d)".as_ptr(),
                temp.name.as_ptr(),
                e,
            )
        };
        return code(e);
    }
    // Delayed storage failures can surface on close. Transfer ownership to
    // close exactly once so an error cannot publish an incomplete PNG.
    if unsafe { close(file.into_raw_fd()) } != 0 {
        let e = errno();
        unsafe {
            dm_log(
                c"[dm] [RED] album::SaveScreenshot PNG close failed for %s (errno=%d)".as_ptr(),
                temp.name.as_ptr(),
                e,
            )
        };
        return code(e);
    }
    match temp.publish(&dir) {
        Ok(path) => {
            unsafe {
                dm_log(
                    c"[dm] album::SaveScreenshot %zux%zu (orient=%d) -> %s".as_ptr(),
                    w,
                    h,
                    orient,
                    path.as_ptr(),
                )
            };
            0
        }
        Err(e) => {
            unsafe {
                dm_log(
                    c"[dm] [RED] album::SaveScreenshot cannot publish %s (errno=%d: %s)".as_ptr(),
                    dir.as_ptr(),
                    e,
                    strerror(e),
                )
            };
            code(e)
        }
    }
}

extern "C" fn noop() {}
unsafe extern "C" fn plain(p: Ref, n: usize, size: i32, report: i32) -> u32 {
    unsafe { save(p, n, size, 0, report) }
}
unsafe extern "C" fn users(
    p: Ref,
    n: usize,
    size: i32,
    orient: i32,
    report: i32,
    _: Ref,
    _: i32,
) -> u32 {
    unsafe { save(p, n, size, orient, report) }
}
extern "C" fn share(_: Ref, _: usize, _: i32, _: i32, _: i32, _: Ref, _: Text) -> u32 {
    FAIL
}
extern "C" fn share_id(_: *mut c_void, _: Ref, _: usize, _: i32, _: i32, _: Ref, _: Text) -> u32 {
    FAIL
}
unsafe extern "C" fn share_url(url: *mut c_char, n: usize, _: Ref) -> u32 {
    if !url.is_null() && n != 0 {
        unsafe { url.write(0) };
    }
    FAIL
}
extern "C" fn show() -> u32 {
    FAIL
}
extern "C" fn current(_: i32) -> u32 {
    unsafe { dm_log(c"[dm] album::SaveCurrentScreenshot (not implemented)".as_ptr()) };
    FAIL
}

#[unsafe(link_section = "__DATA,swforce")]
#[unsafe(no_mangle)]
static feo_album_services: [Entry;10] = [
    service!(c"_ZN2nn5album10InitializeEv", c"local capture album init (replaces capsrv connection)", noop()),
    service!(c"_ZN2nn5album8FinalizeEv", c"local capture album finalize", noop()),
    service!(c"_ZN2nn5album14SaveScreenshotEPKvmNS0_9ImageSizeENS0_16ImageOrientationENS0_17AlbumReportOptionE",
        c"save an RGBA8888 screenshot buffer to the local album folder as PNG", save(Ref,usize,i32,i32,i32) -> u32),
    service!(c"_ZN2nn5album14SaveScreenshotEPKvmNS0_9ImageSizeENS0_17AlbumReportOptionE",
        c"save an RGBA8888 screenshot buffer (no orientation) to the local album folder as PNG", plain(Ref,usize,i32,i32) -> u32),
    service!(c"_ZN2nn5album14SaveScreenshotEPKvmNS0_9ImageSizeENS0_16ImageOrientationENS0_17AlbumReportOptionEPKNS_7account3UidEi",
        c"save an RGBA8888 screenshot buffer (with user list) to the local album folder as PNG", users(Ref,usize,i32,i32,i32,Ref,i32) -> u32),
    service!(c"_ZN2nn5album22SaveAndShareScreenshotEPKvmNS0_9ImageSizeENS0_16ImageOrientationENS0_17AlbumReportOptionERKNS_7account3UidEPKc",
        c"save and share a picture: offline, fails", share(Ref,usize,i32,i32,i32,Ref,Text) -> u32),
    service!(c"_ZN2nn5album22SaveAndShareScreenshotEPNS0_7ShareIdEPKvmNS0_9ImageSizeENS0_17AlbumReportOptionERKNS_7account3UidEPKc",
        c"save and share a picture: offline, fails", share_id(*mut c_void,Ref,usize,i32,i32,Ref,Text) -> u32),
    service!(c"_ZN2nn5album21GetSharePostedLastUrlEPcmRKNS0_7ShareIdE",
        c"URL of the last shared post: nothing was shared, fails", share_url(*mut c_char,usize,Ref) -> u32),
    service!(c"_ZN2nn5album14ShowAlbumFilesEv", c"album applet: not shown", show() -> u32),
    service!(c"_ZN2nn5album21SaveCurrentScreenshotENS0_17AlbumReportOptionE",
        c"screenshot of the current compositor frame (capsrv): not implemented, fails", current(i32) -> u32),
];
