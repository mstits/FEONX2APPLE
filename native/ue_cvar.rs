// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Resolve the loader's named Unreal console variables and reapply the
//! configured streaming pool when a device profile lowers either copy.
use crate::profile::Game;
use std::{
    ffi::{CStr, c_char, c_void},
    mem::{MaybeUninit, offset_of},
    sync::{
        OnceLock,
        atomic::{AtomicI32, AtomicU8, Ordering::Relaxed},
    },
};

#[repr(C)]
struct Variable {
    name: [u8; 32],
    offset: u64,
}

// Only access the immutable loader fields of the pinned dm.h module_t.
// Other fields include runtime state that can change during presentation.
#[repr(C)]
struct Module {
    name: [u8; 16],
    _dir: MaybeUninit<usize>,
    base: usize,
    _image: MaybeUninit<[u8; 112]>,
    variables: [Variable; 8],
    count: i32,
    _runtime: MaybeUninit<[u8; 2148]>,
}

const _: () = {
    assert!(size_of::<Variable>() == 40 && offset_of!(Variable, offset) == 32);
    assert!(size_of::<Module>() == 2616 && align_of::<Module>() == 8);
    assert!(offset_of!(Module, base) == 24);
    assert!(offset_of!(Module, variables) == 144);
    assert!(offset_of!(Module, count) == 464);
    assert!(offset_of!(Game, ue_texture_pool) == 2388);
};

unsafe extern "C" {
    static mut g_mod: *const Module;
    static mut g_nmod: i32;
    static mach_task_self_: u32;
    fn vm_read_overwrite(task: u32, address: usize, len: usize, out: usize, got: *mut usize)
    -> i32;
    fn dm_guest_write_prepare(address: *mut c_void, len: usize);
    fn dm_log(format: *const c_char, ...);
    fn dm_game_cur() -> *const Game;
    fn getenv(name: *const c_char) -> *mut c_char;
    fn atoi(value: *const c_char) -> i32;
}

fn mains() -> impl DoubleEndedIterator<Item = *const Module> {
    // SAFETY: the loader publishes a stable table before the first present.
    // Never borrow an entire module, including its concurrently mutable tail.
    let (modules, count) = unsafe { (g_mod, g_nmod) };
    (0..if modules.is_null() { 0 } else { count }).filter_map(move |i| unsafe {
        let m = modules.add(i as usize);
        (*m).name.starts_with(b"main\0").then_some(m)
    })
}

fn lookup(name: &CStr) -> u64 {
    let key = name.to_bytes_with_nul();
    for m in mains() {
        // SAFETY: the loader initializes up to eight fixed-size descriptors.
        let vars = unsafe { &(*m).variables };
        let count = unsafe { (*m).count }.max(0) as usize;
        if let Some(var) = vars.iter().take(count).find(|v| v.name.starts_with(key)) {
            return var.offset;
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ue_cvar(name: *const c_char) -> u64 {
    if name.is_null() {
        return 0;
    }
    // SAFETY: the C caller passes a terminated variable name.
    lookup(unsafe { CStr::from_ptr(name) })
}

struct Pool {
    target: i32,
    offset: usize,
    source: &'static CStr,
    logged: AtomicU8,
}

#[cold]
fn configure() -> Option<Pool> {
    // SAFETY: profile and startup environment are stable for the session.
    let profile = || unsafe { (*dm_game_cur()).ue_texture_pool };
    let value = unsafe { getenv(c"DM_UE_TEXTURE_POOL".as_ptr()) };
    let (target, source) = if value.is_null() {
        (profile(), c"game profile ue_texture_pool")
    } else {
        (unsafe { atoi(value) }, c"DM_UE_TEXTURE_POOL")
    };
    if target <= 0 {
        if profile() != 0 {
            let reason = if value.is_null() {
                c"iOS without DM_UE_TEXTURE_POOL"
            } else {
                source
            };
            unsafe {
                dm_log(
                    c"[dm] main: Unreal r.Streaming.PoolSize left as the game sets it (%s)"
                        .as_ptr(),
                    reason.as_ptr(),
                );
            }
        }
        return None;
    }
    let offset = lookup(c"r.Streaming.PoolSize") as usize;
    if offset == 0 {
        unsafe {
            dm_log(c"[dm] [RED] main: Unreal r.Streaming.PoolSize not found in main by the rewriter (ue_cvar.py; %s %d MB not applied)".as_ptr(), source.as_ptr(), target);
        }
        return None;
    }
    unsafe {
        dm_log(
            c"[dm] main: Unreal r.Streaming.PoolSize at main+%#llx, raised to %d MB (%s)".as_ptr(),
            offset as u64,
            target,
            source.as_ptr(),
        );
    }
    Some(Pool {
        target,
        source,
        offset,
        logged: AtomicU8::new(0),
    })
}

// The variable may not exist yet. Only use a complete read of guest memory.
#[inline]
fn read<const N: usize>(address: usize) -> Option<[u8; N]> {
    if address < 0x1000 || address.checked_add(N).is_none() {
        return None;
    }
    let mut out = [0; N];
    let mut got = 0;
    // SAFETY: Mach validates the source and writes only to the N-byte array.
    let result = unsafe {
        vm_read_overwrite(
            mach_task_self_,
            address,
            N,
            out.as_mut_ptr() as usize,
            &mut got,
        )
    };
    (result == 0 && got == N).then_some(out)
}

impl Pool {
    // Keep the Mach scratch space and callee saves off the disabled path.
    #[inline(never)]
    fn tick(&self) -> Option<()> {
        let main = mains().next_back()?;
        // SAFETY: the module base belongs to the stable loader fields.
        let base = unsafe { (*main).base };
        if base == 0 {
            return None;
        }
        let slot = base.checked_add(self.offset)?.checked_add(0x10)?;
        let value = usize::from_ne_bytes(read(slot)?);
        if value == 0 || !value.is_multiple_of(align_of::<AtomicI32>()) {
            return None;
        }
        // One Mach call for both adjacent thread copies in the steady state.
        // Fall back to individual reads at a page boundary, and refresh the
        // render copy after a game-thread write invokes guest callbacks.
        let mut pair = read::<8>(value);
        for (index, thread) in [c"game", c"render"].into_iter().enumerate() {
            let address = value.checked_add(index * 4)?;
            let word = match pair {
                Some(bytes) => bytes[index * 4..][..4].try_into().unwrap(),
                None => match read(address) {
                    Some(word) => word,
                    None => continue,
                },
            };
            let current = i32::from_ne_bytes(word);
            if current <= 0 || current >= self.target {
                continue;
            }
            pair = None;
            // SAFETY: the registered variable owns two aligned i32 slots.
            // Prepare the guest mapping for this write before the atomic store.
            let dest = address as *mut i32;
            unsafe {
                dm_guest_write_prepare(dest.cast(), size_of::<i32>());
                AtomicI32::from_ptr(dest).store(self.target, Relaxed);
            }
            if self
                .logged
                .fetch_update(Relaxed, Relaxed, |n| (n < 8).then_some(n + 1))
                .is_ok()
            {
                unsafe {
                    dm_log(
                        c"[dm] main: Unreal r.Streaming.PoolSize (%s thread) %d → %d MB (%s)"
                            .as_ptr(),
                        thread.as_ptr(),
                        current,
                        self.target,
                        self.source.as_ptr(),
                    );
                }
            }
        }
        Some(())
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_ue_cvar_tick() {
    // Session data must reset with the game, outside __dm_keep.
    static POOL: OnceLock<Option<Pool>> = OnceLock::new();
    if let Some(pool) = POOL.get_or_init(configure) {
        pool.tick();
    }
}
