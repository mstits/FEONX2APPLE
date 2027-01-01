// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Metal capture and frame transitions on the submit thread.
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use std::{fs, io};

type Text = *const c_char;

unsafe extern "C" {
    fn localtime_r(time: *const i64, local: *mut c_void) -> *mut c_void;
    fn strftime(buf: *mut c_char, cap: usize, fmt: Text, local: *const c_void) -> usize;
    fn atol(value: Text) -> i64;
}

fn trace_name(now: i64, frame: u64) -> Option<String> {
    // Darwin's struct tm is 56 bytes with pointer alignment on arm64.
    let mut local = [0_u64; 8];
    let mut timestamp = [0_u8; 32];
    let len = unsafe {
        if localtime_r(&now, local.as_mut_ptr().cast()).is_null() {
            return None;
        }
        strftime(
            timestamp.as_mut_ptr().cast(),
            timestamp.len(),
            c"%Y%m%d-%H%M%S".as_ptr(),
            local.as_ptr().cast(),
        )
    };
    if len == 0 {
        return None;
    }
    let stamp = std::str::from_utf8(&timestamp[..len]).ok()?;
    Some(format!("dm_{stamp}_f{frame}.gputrace"))
}

fn keep_previous(setting: Option<&CStr>) -> usize {
    // The requested limit counts the trace that is about to be added.
    let total = setting.map_or(2, |s| unsafe { atol(s.as_ptr()) });
    total.max(1) as usize - 1
}

struct Trace {
    date: Option<SystemTime>,
    order: usize,
    path: PathBuf,
}

fn expired(traces: &mut [Trace], keep: usize) -> &mut [Trace] {
    if keep >= traces.len() {
        return &mut [];
    }
    // Only the boundary matters. Retain the original enumeration order
    // when two packages have the same modification time.
    if keep != 0 {
        traces.select_nth_unstable_by(keep, |a, b| b.date.cmp(&a.date).then(a.order.cmp(&b.order)));
    }
    &mut traces[keep..]
}

fn prune(dir: &Path, keep: usize, mut removed: impl FnMut(&Path)) -> io::Result<()> {
    let mut traces = Vec::new();
    for entry in fs::read_dir(dir)?.flatten() {
        let file = entry.file_name();
        if !file.as_encoded_bytes().starts_with(b"dm_")
            || !file.as_encoded_bytes().ends_with(b".gputrace")
        {
            continue;
        }
        traces.push(Trace {
            order: traces.len(),
            path: entry.path(),
            date: entry.metadata().and_then(|m| m.modified()).ok(),
        });
    }
    for trace in expired(&mut traces, keep) {
        let path = &trace.path;
        // A trace can be a package directory. Never follow a symlink to a
        // directory when deciding whether to remove a package or a link.
        let Ok(ty) = fs::symlink_metadata(path) else {
            continue;
        };
        let result = if ty.is_dir() {
            fs::remove_dir_all(path)
        } else {
            fs::remove_file(path)
        };
        if result.is_ok() {
            removed(path);
        }
    }
    Ok(())
}

fn capture_target<T: Copy>(queue: Option<T>, device: T, presentation: bool, upscaling: bool) -> T {
    if presentation || upscaling {
        device
    } else {
        queue.unwrap_or(device)
    }
}

#[cfg(feo_host_msl)]
mod metal {
    use super::*;
    use crate::metal_library::{
        Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
    };
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicI32, AtomicU64, Ordering::SeqCst};

    #[repr(C)]
    struct Frame {
        device: *const Id,
        queue: *const Id,
        present: *const Id,
        upscaling: *const AtomicI32,
        current: *const AtomicU64,
        groups: *mut i32,
        ab_len: unsafe extern "C" fn() -> i64,
        ab_frame: unsafe extern "C" fn(u64),
    }
    unsafe extern "C" {
        static feo_submit_frame: Frame;
        fn dm_log(fmt: Text, ...);
        fn time(out: *mut i64) -> i64;
        fn feo_m1_alternate(frame: u64) -> i32;
        fn feo_m1_capture_frame(frame: u64);
    }
    const TRACE_DOCUMENT: isize = 2;

    unsafe fn manager() -> Id {
        unsafe { send!(objc_getClass(c"MTLCaptureManager".as_ptr()), c"sharedCaptureManager"; Id) }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn feo_m1_capture_end() {
        unsafe {
            send!(manager(),c"stopCapture"; ());
        }
    }

    fn report(message: impl std::fmt::Display) {
        if let Ok(text) = CString::new(message.to_string()) {
            unsafe {
                dm_log(c"[dm] [nvn-mtl] DM_GPU_CAPTURE: %s".as_ptr(), text.as_ptr());
            }
        }
    }

    fn destination(frame: u64) -> io::Result<CString> {
        let dir = match std::env::var_os("DM_GPU_CAPTURE_DIR").filter(|v| !v.is_empty()) {
            Some(path) => PathBuf::from(path),
            None => std::env::current_dir()?.join("gpu_captures"),
        };
        let name = trace_name(unsafe { time(null_mut()) }, frame)
            .ok_or_else(|| io::Error::other("invalid capture time"))?;
        let file = dir.join(name);
        let path = CString::new(
            file.to_str()
                .ok_or_else(|| io::Error::other("invalid capture path"))?,
        )?;
        fs::create_dir_all(&dir)?;
        let setting = std::env::var_os("DM_GPU_CAPTURE_KEEP")
            .and_then(|s| CString::new(s.as_encoded_bytes()).ok());
        let keep = keep_previous(setting.as_deref());
        // A directory may be writable even if listing it is disallowed.
        if let Err(e) = prune(&dir, keep, |old| {
            report(format_args!(
                "removed {} (limit {})",
                old.display(),
                keep + 1
            ))
        }) {
            report(format_args!("cannot enumerate {} ({e})", dir.display()));
        }
        Ok(path)
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn feo_m1_capture_begin(frame: u64, count: u64) -> i32 {
        // SAFETY: The submitter owns the live queues and device until
        // completion. The descriptor retains its capture object and URL.
        unsafe {
            let manager = manager();
            if !send!(manager,c"supportsDestination:",isize => TRACE_DOCUMENT; bool) {
                report("[RED] GPU traces require MTL_CAPTURE_ENABLED=1");
                return 0;
            }
            let path = match destination(frame) {
                Ok(path) => path,
                Err(e) => {
                    report(format_args!("[RED] cannot prepare the trace ({e})"));
                    return 0;
                }
            };
            let f = &feo_submit_frame;
            let queue = *f.queue;
            let target = capture_target(
                (!queue.is_null()).then_some(queue),
                *f.device,
                !(*f.present).is_null(),
                (*f.upscaling).load(SeqCst) != 0,
            );
            let url =
                send!(objc_getClass(c"NSURL".as_ptr()),c"fileURLWithPath:",Id=>string(&path); Id);
            let d = Owned(send!(objc_getClass(c"MTLCaptureDescriptor".as_ptr()),c"new";Id));
            send!(d.0,c"setCaptureObject:",Id=>target;());
            send!(d.0,c"setDestination:",isize=>TRACE_DOCUMENT;());
            send!(d.0,c"setOutputURL:",Id=>url;());
            let mut err: Id = null_mut();
            if !send!(manager,c"startCaptureWithDescriptor:error:",Id=>d.0, *mut Id=>&raw mut err; bool)
            {
                let msg = send!(send!(err,c"localizedDescription";Id), c"UTF8String";Text);
                let reason = if msg.is_null() {
                    c"unknown error"
                } else {
                    CStr::from_ptr(msg)
                };
                report(format_args!(
                    "[RED] capture failed ({})",
                    reason.to_string_lossy()
                ));
                return 0;
            }
            report(format_args!(
                "capturing frames {frame} to {} into {}",
                frame.wrapping_add(count).wrapping_sub(1),
                path.to_string_lossy()
            ));
            1
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn mtl_set_frame(frame: u64) {
        unsafe {
            let f = &feo_submit_frame;
            (*f.current).store(frame, SeqCst);
            if *f.groups != 0 {
                *f.groups = feo_m1_alternate(frame);
            }
            if (f.ab_len)() != 0 {
                (f.ab_frame)(frame);
            }
            feo_m1_capture_frame(frame);
        }
    }
}

#[cfg(test)]
#[path = "checks/metal_next_capture.rs"]
mod tests;
