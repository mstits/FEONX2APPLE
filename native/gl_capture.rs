// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! OpenGL shader capture and object lifetimes. The renderer serializes GL
//! calls and selects the current context and share group before dispatch.
//! Metal functions and linked executables stay owned by Objective-C.
use std::{
    ffi::{CStr, CString, c_char, c_void},
    mem::offset_of,
    ptr::{null, null_mut},
    sync::Once,
};

type Text = *const c_char;
type Ptr = *mut c_void;
const PATH_MAX: usize = 1024;
const VERTEX: u32 = 0x8b31;
const FRAGMENT: u32 = 0x8b30;
const INVALID_VALUE: u32 = 0x501;
const INVALID_OPERATION: u32 = 0x502;

unsafe extern "C" {
    fn dm_log(format: Text, ...);
    fn getenv(name: Text) -> *mut c_char;
    fn access(path: Text, mode: i32) -> i32;
    fn fopen(path: Text, mode: Text) -> Ptr;
    fn fwrite(bytes: *const c_void, size: usize, count: usize, stream: Ptr) -> usize;
    fn fclose(stream: Ptr) -> i32;
    fn unlink(path: Text) -> i32;
    fn rename(from: Text, to: Text) -> i32;
    fn mkdtemp(template: *mut c_char) -> *mut c_char;
    fn rmdir(dir: Text) -> i32;
    fn __error() -> *mut i32;
    fn strerror(code: i32) -> *mut c_char;
    fn _NSGetEnviron() -> *mut *mut *mut c_char;
    fn posix_spawnattr_init(attr: *mut Ptr) -> i32;
    fn posix_spawnattr_setsigdefault(attr: *mut Ptr, mask: *const u32) -> i32;
    fn posix_spawnattr_setflags(attr: *mut Ptr, flags: i16) -> i32;
    fn posix_spawnattr_destroy(attr: *mut Ptr) -> i32;
    #[cfg_attr(test, link_name = "fixture_gl_spawn")]
    fn posix_spawnp(
        pid: *mut i32,
        file: Text,
        actions: *const Ptr,
        attr: *const Ptr,
        args: *const Text,
        env: *mut *mut c_char,
    ) -> i32;
    #[cfg_attr(test, link_name = "fixture_gl_wait")]
    fn waitpid(pid: i32, status: *mut i32, flags: i32) -> i32;
}

// The host ignores ordinary SIGTERM while using its GCD handler. Restore
// SIGTERM in the compiler only, so stopping a capture also stops its child.
unsafe fn compile(compiler: Text, stage: Text, source: Text, work: Text) -> bool {
    const SIGTERM: u32 = 15;
    const SET_SIG_DEFAULT: i16 = 4;
    const EINTR: i32 = 4;
    let python = unsafe { getenv(c"DM_GL_CAPTURE_PYTHON".as_ptr()) };
    let python = if python.is_null() {
        c"python3".as_ptr()
    } else {
        python.cast_const()
    };
    let argv = [
        python,
        compiler,
        c"--capture-shader".as_ptr(),
        stage,
        source,
        work,
        null(),
    ];
    let mut attr = null_mut();
    let mut child = 0;
    unsafe {
        let mut error = posix_spawnattr_init(&mut attr);
        if error == 0 {
            error = posix_spawnattr_setsigdefault(&mut attr, &(1 << (SIGTERM - 1)));
            if error == 0 {
                error = posix_spawnattr_setflags(&mut attr, SET_SIG_DEFAULT);
            }
            if error == 0 {
                error = posix_spawnp(
                    &mut child,
                    python,
                    null(),
                    &attr,
                    argv.as_ptr(),
                    *_NSGetEnviron(),
                );
            }
            posix_spawnattr_destroy(&mut attr);
        }
        if error != 0 {
            dm_log(
                c"[dm] [gl] [RED] cannot start the GL capture compiler: %s".as_ptr(),
                strerror(error),
            );
            return false;
        }
        let mut status = 0;
        loop {
            let waited = waitpid(child, &mut status, 0);
            if waited >= 0 || *__error() != EINTR {
                // Darwin WIFEXITED(status) and WEXITSTATUS(status) == 0.
                return waited == child && status & 0x7f == 0 && status & 0xff00 == 0;
            }
        }
    }
}

// Call sites join C string bytes (excluding NUL), literal suffixes and
// decimal digits. Paths need not be UTF-8.
fn join(parts: &[&[u8]]) -> CString {
    unsafe { CString::from_vec_unchecked(parts.concat()) }
}

// A linked program can outlive the shader object. Cache the stable, retained
// renderer handles by stage and source key across recompilations.
#[repr(C)]
struct Captured {
    key: [u8; 17],
    frag: i32,
    renderer_owned: [u8; 104],
    next: *mut Captured,
}
const _: () = {
    assert!(offset_of!(Captured, frag) == 20 && offset_of!(Captured, next) == 128);
};
#[repr(C)]
struct Capture {
    directory: Text,
    compiler: Text,
    head: *mut Captured,
    temp_dir: unsafe extern "C" fn() -> Text,
    load: unsafe extern "C" fn(Text, Text, Text, i32) -> Ptr,
}

impl Capture {
    unsafe fn stage(&self, key: &CStr, fragment: bool, stage: &CStr, source: &CStr) -> Ptr {
        let mut item = self.head;
        while !item.is_null() {
            unsafe {
                if (*item).frag == i32::from(fragment) && (*item).key == key.to_bytes_with_nul() {
                    return item.cast();
                }
                item = (*item).next;
            }
        }
        let mut tmp = unsafe { getenv(c"DM_TEMP".as_ptr()).cast_const() };
        if tmp.is_null() || unsafe { *tmp } == 0 {
            tmp = unsafe { (self.temp_dir)() };
        }
        let tmp = unsafe { CStr::from_ptr(tmp) };
        let mut template = join(&[tmp.to_bytes(), b"/gl-shader.XXXXXX"]).into_bytes_with_nul();
        if template.len() > PATH_MAX || unsafe { mkdtemp(template.as_mut_ptr().cast()) }.is_null() {
            unsafe {
                dm_log(
                    c"[dm] [gl] [RED] cannot create GL capture compiler directory in %s".as_ptr(),
                    tmp.as_ptr(),
                )
            };
            return null_mut();
        }
        let work = unsafe { CStr::from_bytes_with_nul_unchecked(&template) };
        let table = join(&[work.to_bytes(), b"/gl_shaders.tsv"]);
        let library = join(&[work.to_bytes(), b"/gl_shaders.metallib"]);
        let mut handle = null_mut();
        unsafe {
            if compile(
                self.compiler,
                stage.as_ptr(),
                source.as_ptr(),
                work.as_ptr(),
            ) {
                handle = (self.load)(
                    table.as_ptr(),
                    library.as_ptr(),
                    key.as_ptr(),
                    i32::from(fragment),
                );
            }
            if handle.is_null() {
                dm_log(
                    c"[dm] [gl] [RED] failed to compile capture shader %s.%s".as_ptr(),
                    key.as_ptr(),
                    stage.as_ptr(),
                );
            } else {
                dm_log(
                    c"[dm] [gl] compiled capture shader %s.%s".as_ptr(),
                    key.as_ptr(),
                    stage.as_ptr(),
                );
            }
            unlink(table.as_ptr());
            unlink(library.as_ptr());
            rmdir(work.as_ptr());
        }
        handle
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_capture(
    request: Capture,
    key: Text,
    source: Text,
    len: usize,
    kind: u32,
) -> Ptr {
    static LONG: Once = Once::new();
    static OPEN: Once = Once::new();
    static WRITE: Once = Once::new();
    static RENAME: Once = Once::new();
    if len == 0 {
        return null_mut();
    }
    let directory = unsafe { CStr::from_ptr(request.directory) };
    let key = unsafe { CStr::from_ptr(key) };
    let fragment = kind == FRAGMENT;
    let stage = if fragment { c"frag" } else { c"vert" };
    let path = join(&[
        directory.to_bytes(),
        b"/",
        key.to_bytes(),
        b".",
        stage.to_bytes(),
    ]);
    if path.to_bytes().len() >= PATH_MAX {
        LONG.call_once(|| unsafe {
            dm_log(
                c"[dm] [gl] [RED] shader capture path too long: %s".as_ptr(),
                request.directory,
            )
        });
        return null_mut();
    }
    let fresh = unsafe { access(path.as_ptr(), 0) } != 0;
    let temp;
    let input = if fresh {
        temp = join(&[
            path.to_bytes(),
            b".",
            std::process::id().to_string().as_bytes(),
            b".tmp",
        ]);
        let file = unsafe { fopen(temp.as_ptr(), c"wb".as_ptr()) };
        let report = || unsafe {
            dm_log(
                c"[dm] [gl] [RED] shader capture cannot write to %s".as_ptr(),
                request.directory,
            )
        };
        if file.is_null() {
            OPEN.call_once(report);
            return null_mut();
        }
        let n = unsafe { fwrite(source.cast(), 1, len, file) };
        if unsafe { fclose(file) } != 0 || n != len {
            unsafe { unlink(temp.as_ptr()) };
            WRITE.call_once(report);
            return null_mut();
        }
        &temp
    } else {
        &path
    };
    let result = if request.compiler.is_null() {
        null_mut()
    } else {
        unsafe { request.stage(key, fragment, stage, input) }
    };
    // The packer can end a run as soon as the last complete file appears.
    // Publish after the compiler has finished, even when compilation failed.
    if fresh && unsafe { rename(input.as_ptr(), path.as_ptr()) } != 0 {
        unsafe { unlink(input.as_ptr()) };
        RENAME.call_once(|| unsafe {
            dm_log(
                c"[dm] [gl] [RED] shader capture cannot rename %s".as_ptr(),
                path.as_ptr(),
            )
        });
    }
    result
}

// Read only the indicated plain fields of sp_t. All accesses to the ARC
// objects between shader type and reference count stay in Objective-C.
// The adapter checks these offsets against the actual declarations.
#[repr(C)]
struct Entry {
    is_program: i32,
}
#[repr(C)]
struct Shader {
    tag: Entry,
    alignment: u32,
    kind: u32,
    opaque: [u8; 72],
    refs: i32,
    deleted: i32,
}
#[repr(C)]
struct Program {
    tag: Entry,
    alignment: u32,
    stages: [u32; 3],
    linked: i32,
    deleted: i32,
}
#[repr(C)]
struct Objects {
    entries: *const *mut Entry,
    count: u32,
    verbose: i32,
    free_shader: unsafe extern "C" fn(u32),
    free_program: unsafe extern "C" fn(u32),
    is_current: unsafe extern "C" fn(u32) -> i32,
}
const _: () = {
    assert!(offset_of!(Shader, kind) == 8 && offset_of!(Shader, refs) == 84);
    assert!(offset_of!(Shader, deleted) == 88);
    assert!(offset_of!(Program, stages) == 8 && offset_of!(Program, deleted) == 24);
    assert!(size_of::<Objects>() == 40);
};

impl Objects {
    fn lookup(&self, id: u32, program: bool) -> Result<*mut Entry, u32> {
        if id == 0 || id >= self.count {
            return Err(INVALID_VALUE);
        }
        let entry = unsafe { self.entries.add(id as usize).read() };
        if entry.is_null() {
            return Err(INVALID_VALUE);
        }
        if (unsafe { (*entry).is_program } != 0) != program {
            return Err(INVALID_OPERATION);
        }
        Ok(entry)
    }

    fn release(&self, id: u32) {
        let Ok(entry) = self.lookup(id, false) else {
            return;
        };
        let shader = entry.cast::<Shader>();
        unsafe {
            (*shader).refs -= 1;
            if (*shader).refs <= 0 && (*shader).deleted != 0 {
                (self.free_shader)(id);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_delete_shader(objects: Objects, id: u32) -> u32 {
    if id == 0 {
        return 0;
    }
    let shader = match objects.lookup(id, false) {
        Ok(entry) => entry.cast::<Shader>(),
        Err(e) => return e,
    };
    unsafe {
        let attached = (*shader).refs != 0;
        if objects.verbose != 0 {
            let note = if attached {
                c" (attached: flagged)"
            } else {
                c""
            };
            dm_log(c"[dm] [gl] DeleteShader %u%s".as_ptr(), id, note.as_ptr());
        }
        if attached {
            (*shader).deleted = 1;
        } else {
            (objects.free_shader)(id);
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_shader_attachment(
    objects: Objects,
    program: u32,
    shader: u32,
    attach: i32,
) -> u32 {
    static REPLACED: Once = Once::new();
    let p = match objects.lookup(program, true) {
        Ok(entry) => entry.cast::<Program>(),
        Err(e) => return e,
    };
    let s = match objects.lookup(shader, false) {
        Ok(entry) => entry.cast::<Shader>(),
        Err(e) => return e,
    };
    let stages = unsafe { &mut (*p).stages };
    if attach == 0 {
        if objects.verbose != 0 {
            unsafe {
                dm_log(
                    c"[dm] [gl] DetachShader %u from %u".as_ptr(),
                    shader,
                    program,
                )
            };
        }
        let Some(slot) = stages.iter_mut().find(|slot| **slot == shader) else {
            return INVALID_OPERATION;
        };
        *slot = 0;
        objects.release(shader);
        return 0;
    }
    let stage = match unsafe { (*s).kind } {
        VERTEX => 0,
        FRAGMENT => 1,
        _ => 2,
    };
    let old = stages[stage];
    if old == shader {
        return INVALID_OPERATION;
    }
    if old != 0 && stage != 2 {
        let label = if stage == 0 { c"vertex" } else { c"fragment" };
        REPLACED.call_once(|| unsafe {
            dm_log(c"[dm] [gl] [RED] program %u: a second %s shader (%u) replaces the first (%u): desktop GL links both, the shader tables have one per stage".as_ptr(),
                program, label.as_ptr(), shader, old);
        });
    }
    stages[stage] = 0;
    objects.release(old);
    stages[stage] = shader;
    unsafe { (*s).refs += 1 };
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_release_attachments(objects: Objects, id: u32) {
    if let Ok(entry) = objects.lookup(id, true) {
        let p = entry.cast::<Program>();
        for slot in unsafe { &mut (*p).stages } {
            objects.release(std::mem::take(slot));
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_delete_program(objects: Objects, id: u32) -> u32 {
    if id == 0 {
        return 0;
    }
    let program = match objects.lookup(id, true) {
        Ok(entry) => entry.cast::<Program>(),
        Err(e) => return e,
    };
    unsafe {
        let current = (objects.is_current)(id) != 0;
        if objects.verbose != 0 {
            let note = if current { c" (current: flagged)" } else { c"" };
            dm_log(c"[dm] [gl] DeleteProgram %u%s".as_ptr(), id, note.as_ptr());
        }
        if current {
            (*program).deleted = 1;
        } else {
            (objects.free_program)(id);
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_use_program(objects: Objects, current: *mut u32, id: u32) -> u32 {
    if id != 0
        && let Err(e) = objects.lookup(id, true)
    {
        return e;
    }
    // Update this context before checking whether another context in the
    // same share group still refers to the pending deletion.
    let old = unsafe { current.replace(id) };
    if old != id
        && let Ok(entry) = objects.lookup(old, true)
    {
        unsafe {
            if (*entry.cast::<Program>()).deleted != 0 && (objects.is_current)(old) == 0 {
                (objects.free_program)(old);
            }
        }
    }
    0
}
