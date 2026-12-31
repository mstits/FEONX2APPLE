// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! A host callback can need more space than the entire guest thread stack.
//! Allocate a guarded host stack per pthread. Calls already on a host stack
//! (including nested callbacks) take the direct path and keep their own LR.
use core::{
    arch::{asm, global_asm},
    ffi::{c_char, c_void},
    ptr,
};
use std::sync::{Mutex, OnceLock};

type Ptr = *mut c_void;
type Key = usize; // Darwin pthread_key_t
const GUARD: usize = 16 << 10;
const MAPPING: usize = GUARD + (512 << 10);

unsafe extern "C" {
    fn dm_guest_as_contains(address: usize) -> i32;
    static dm_bigstack_ret: u8;
    fn pthread_key_create(out: *mut Key, destructor: Option<unsafe extern "C" fn(Ptr)>) -> i32;
    fn pthread_getspecific(key: Key) -> Ptr;
    fn pthread_setspecific(key: Key, value: *const c_void) -> i32;
    fn mmap(base: Ptr, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> Ptr;
    fn mprotect(base: Ptr, len: usize, prot: i32) -> i32;
    fn munmap(base: Ptr, len: usize) -> i32;
    static mach_task_self_: u32;
    fn mach_thread_self() -> u32;
    fn mach_port_type(task: u32, name: u32, kind: *mut u32) -> i32;
    fn mach_port_deallocate(task: u32, name: u32) -> i32;
    static __stderrp: Ptr;
    fn flockfile(stream: Ptr);
    fn funlockfile(stream: Ptr);
    fn vfprintf(stream: Ptr, fmt: *const c_char, args: Ptr) -> i32;
    fn fputc(byte: i32, stream: Ptr) -> i32;
    fn write(fd: i32, buf: *const c_void, len: usize) -> isize;
}

// The shell can reset guest state in-process. Pthread keys and pending
// destructor work belong to the lifetime of the host.
#[unsafe(link_section = "__DATA,__dm_keep")]
static KEY: OnceLock<Key> = OnceLock::new();
#[unsafe(link_section = "__DATA,__dm_keep")]
static RETIRED: Mutex<Vec<Retired>> = Mutex::new(Vec::new());

struct Retired {
    base: usize,
    thread: u32,
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_bigstack_teardown() {
    // A different worker may exit while the original TLS destructor still
    // runs on its stack. Keep the thread port until the kernel reports death.
    const DEAD_NAME: u32 = 1 << 20; // MACH_PORT_TYPE_DEAD_NAME
    let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
    retired.retain(|stack| {
        let mut kind = 0;
        // SAFETY: Each node owns one mapping and one send right. No other
        // thread can release either one while this list is locked.
        unsafe {
            if mach_port_type(mach_task_self_, stack.thread, &mut kind) != 0
                || kind & DEAD_NAME == 0
            {
                return true;
            }
            munmap(stack.base as Ptr, MAPPING);
            mach_port_deallocate(mach_task_self_, stack.thread);
        }
        false
    });
}

unsafe extern "C" fn release(top: Ptr) {
    if top.is_null() {
        return;
    }
    let sp: usize;
    unsafe { asm!("mov {}, sp", out(reg) sp, options(nomem, nostack, preserves_flags)) };
    // SAFETY: pthreads passes the one-past pointer installed below.
    let base = unsafe { top.byte_sub(MAPPING) };
    if (base.addr()..top.addr()).contains(&sp) {
        // pthread_exit from within a callback cannot unmap its own stack.
        // If allocation fails, leave the mapping in place until process exit.
        let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
        if retired.try_reserve(1).is_ok() {
            retired.push(Retired {
                base: base as usize,
                thread: unsafe { mach_thread_self() },
            });
        }
    } else {
        unsafe { munmap(base, MAPPING) };
        dm_bigstack_teardown();
    }
}

// Never recurse through dm_log on an allocation failure. This path may be
// entered with only a few hundred bytes left on the caller's stack.
#[cold]
fn diagnostic(message: &[u8]) {
    unsafe { write(2, message.as_ptr().cast(), message.len()) };
}

fn new_key() -> Key {
    let mut key = 0;
    if unsafe { pthread_key_create(&mut key, Some(release)) } != 0 {
        diagnostic(b"[dm] FATAL big stack pthread_key_create\n");
        std::process::abort();
    }
    key
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_bigstack_top(sp: usize) -> usize {
    if unsafe { dm_guest_as_contains(sp) } == 0 {
        return 0;
    }
    let key = *KEY.get_or_init(new_key);
    let top = unsafe { pthread_getspecific(key) };
    if !top.is_null() {
        return top as usize;
    }
    // Darwin MAP_PRIVATE | MAP_ANON, read/write with an inaccessible low page.
    let base = unsafe { mmap(ptr::null_mut(), MAPPING, 3, 0x1002, -1, 0) };
    if base.addr() != usize::MAX {
        let top = unsafe { base.byte_add(MAPPING) };
        if unsafe { mprotect(base, GUARD, 0) == 0 && pthread_setspecific(key, top) == 0 } {
            return top as usize;
        }
        unsafe { munmap(base, MAPPING) };
    }
    diagnostic(b"[dm] [RED] big stack mapping failed, staying on the guest stack this time\n");
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_bigstack_caller(ra: Ptr) -> Ptr {
    if ptr::eq(ra.cast_const(), (&raw const dm_bigstack_ret).cast())
        && let Some(&key) = KEY.get()
    {
        let top = unsafe { pthread_getspecific(key) };
        if !top.is_null() {
            // Only a switched call has this return address. Its original
            // LR is in the final word of the current thread's stack.
            return unsafe { top.cast::<Ptr>().sub(1).read() };
        }
    }
    ra
}

unsafe extern "C" fn emit(fmt: *const c_char, args: Ptr) {
    // SAFETY: The Darwin caller's argument area remains live through this
    // call. Serialize the entire line so concurrent writers cannot split it.
    unsafe {
        let stream = __stderrp;
        flockfile(stream);
        vfprintf(stream, fmt, args);
        fputc(10, stream);
        funlockfile(stream);
    }
}

// Darwin arm64 passes unnamed arguments on the stack. Capture that va_list
// before touching SP. Only the formatting work needs to switch stacks.
// The callback ABI passes the implementation in x16. The _n variant also
// passes 16..64 bytes of caller arguments in x17. These labels must remain
// in one linker atom, including the return PC immediately following blr.
global_asm!(
    r#"
    .text
    .p2align 2
    .globl _dm_log
_dm_log:
    mov x1, sp
    adrp x16, {emit}@PAGE
    add x16, x16, {emit}@PAGEOFF
    b _dm_bigstack_enter

    .globl _dm_bigstack_enter
    .private_extern _dm_bigstack_enter
_dm_bigstack_enter:
    mov x17, #0
    .globl _dm_bigstack_enter_n
    .private_extern _dm_bigstack_enter_n
    .alt_entry _dm_bigstack_enter_n
_dm_bigstack_enter_n:
    sub sp, sp, #176
    stp x29, x30, [sp, #160]
    add x29, sp, #160
    stp x0, x1, [sp, #0]
    stp x2, x3, [sp, #16]
    stp x4, x5, [sp, #32]
    stp x6, x7, [sp, #48]
    stp x8, x16, [sp, #64]
    stp d0, d1, [sp, #80]
    stp d2, d3, [sp, #96]
    stp d4, d5, [sp, #112]
    stp d6, d7, [sp, #128]
    stp x17, x19, [sp, #144]
    mov x0, sp
    bl {top}
    mov x9, x0
    ldp x0, x1, [sp, #0]
    ldp x2, x3, [sp, #16]
    ldp x4, x5, [sp, #32]
    ldp x6, x7, [sp, #48]
    ldp x8, x16, [sp, #64]
    ldp d0, d1, [sp, #80]
    ldp d2, d3, [sp, #96]
    ldp d4, d5, [sp, #112]
    ldp d6, d7, [sp, #128]
    cbz x9, 4f
    mov x10, sp
    ldr x11, [sp, #168]
    ldr x12, [sp, #144]
    sub x19, x9, #16
    mov sp, x19
    stp x10, x11, [sp]
    cbz x12, 3f
    add x10, x10, #176
    sub sp, sp, x12
    mov x11, sp
2:
    ldp x13, x14, [x10], #16
    stp x13, x14, [x11], #16
    subs x12, x12, #16
    b.ne 2b
3:
    blr x16
    .globl _dm_bigstack_ret
    .private_extern _dm_bigstack_ret
    .alt_entry _dm_bigstack_ret
_dm_bigstack_ret:
    ldr x9, [x19]
    mov sp, x9
    ldr x19, [sp, #152]
    ldp x29, x30, [sp, #160]
    add sp, sp, #176
    ret
4:
    ldp x29, x30, [sp, #160]
    add sp, sp, #176
    br x16
"#,
    emit = sym emit,
    top = sym dm_bigstack_top,
);
