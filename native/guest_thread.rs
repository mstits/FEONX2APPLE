//! Guest TLS and service-call gate stacks for Apple silicon. Derived from
//! nxnative host/thread.c (see LICENSE and NOTICE). The host can reset
//! game state in-process, so key ownership and stacks live in __dm_keep.
use core::{
    arch::asm,
    ffi::{c_char, c_void},
    ptr,
};
use std::sync::{Mutex, OnceLock};

type Key = usize; // Darwin pthread_key_t
type Ptr = *mut c_void;
type Destructor = unsafe extern "C" fn(Ptr);

const TLS_BYTES: usize = 8192;
const TLR_BYTES: usize = 0x200;
const OBJECT_BYTES: usize = 0x400;
const HANDLE: usize = 0x110;
const CURRENT_OBJECT: usize = 0x1f8;

// entry.S has one 16-byte stub per slot and checks for nesting within
// the 1 MiB immediately below the published top.
const SLOTS: usize = 1024;
const STACK: usize = 1 << 20;
const GUARD: usize = 16384;

unsafe extern "C" {
    // The host loader initializes the pthread keys at runtime before
    // starting guest threads. Only read them after that publication.
    static mut g_key18: Key;
    static mut g_keytls: Key;
    static mut g_keytlr: Key;
    static mut g_keygate: Key;
    static mut dm_gate_top: [u64; SLOTS];
    static dm_gate_stubs: [u8; 16 * SLOTS];
    fn dm_log(format: *const c_char, ...);

    fn pthread_key_create(out: *mut Key, destructor: Option<Destructor>) -> i32;
    fn pthread_getspecific(key: Key) -> Ptr;
    fn pthread_setspecific(key: Key, value: *const c_void) -> i32;
    #[cfg_attr(test, link_name = "fixture_calloc")]
    fn calloc(n: usize, size: usize) -> *mut u8;
    #[cfg_attr(test, link_name = "fixture_free")]
    fn free(p: Ptr);
    fn mmap(base: Ptr, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> Ptr;
    fn mprotect(base: Ptr, len: usize, prot: i32) -> i32;
    fn __error() -> *mut i32;
}

macro_rules! fatal {
    ($format:expr $(, $value:expr)*) => {{
        unsafe { dm_log($format.as_ptr() $(, $value)*) };
        std::process::abort()
    }};
}

fn key(destructor: Destructor, error: &core::ffi::CStr) -> Key {
    let mut result = 0;
    if unsafe { pthread_key_create(&mut result, Some(destructor)) } != 0 {
        fatal!(error);
    }
    result
}

fn install(key: Key, value: Ptr) {
    if unsafe { pthread_setspecific(key, value) } != 0 {
        fatal!(c"[dm] FATAL cannot install a guest thread key");
    }
}

#[unsafe(link_section = "__DATA,__dm_keep")]
static OWNER: OnceLock<Key> = OnceLock::new();

// Only this private key owns memory. Rewritten guest code can replace
// either public key and the current-object pointer without changing what
// gets freed on reinitialization or pthread_exit.
unsafe extern "C" fn release_blocks(p: Ptr) {
    unsafe {
        let blocks = p.cast::<Ptr>();
        free(*blocks);
        free(*blocks.add(1));
        free(p);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn guest_thread_init() {
    install(unsafe { g_key18 }, ptr::null_mut());
    let owner = *OWNER.get_or_init(|| {
        key(
            release_blocks,
            c"[dm] FATAL cannot create the free key for thread-local blocks",
        )
    });
    let blocks = unsafe { calloc(2, size_of::<Ptr>()) }.cast::<Ptr>();
    let tlr = unsafe { calloc(1, TLR_BYTES + OBJECT_BYTES) };
    if blocks.is_null() || tlr.is_null() {
        fatal!(c"[dm] FATAL guest thread-local block allocation failed");
    }
    let tls = unsafe { calloc(1, TLS_BYTES) };
    if tls.is_null() {
        fatal!(c"[dm] FATAL guest thread TLS block allocation failed");
    }
    unsafe {
        blocks.write(tls.cast());
        blocks.add(1).write(tlr.cast());
        tlr.add(CURRENT_OBJECT)
            .cast::<*mut u8>()
            .write(tlr.add(TLR_BYTES));
        install(g_keytls, tls.cast());
        install(g_keytlr, tlr.cast());
        let previous = pthread_getspecific(owner);
        install(owner, blocks.cast());
        if !previous.is_null() {
            release_blocks(previous);
        }
    }
}

/// # Safety
/// The current guest thread must have a writable TLR, as installed by
/// guest_thread_init. The handle is the scheduler's mutex owner word.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guest_thread_set_handle(handle: u32) {
    unsafe {
        let tlr = pthread_getspecific(g_keytlr).cast::<u8>();
        tlr.add(HANDLE).cast::<u32>().write_unaligned(handle);
    }
}

struct Slots {
    used: usize,
    order: [u16; SLOTS],
}
impl Slots {
    const fn new() -> Self {
        let mut order = [0; SLOTS];
        let mut n = 0;
        while n < SLOTS {
            order[n] = n as u16;
            n += 1;
        }
        Self { used: 0, order }
    }

    fn take(&mut self) -> Option<usize> {
        let slot = *self.order.get(self.used)?;
        self.used += 1;
        Some(slot as usize)
    }

    fn release(&mut self, slot: usize) {
        self.used -= 1;
        self.order[self.used] = slot as u16;
    }
}

#[unsafe(link_section = "__DATA,__dm_keep")]
static FREE: Mutex<Slots> = Mutex::new(Slots::new());
#[unsafe(link_section = "__DATA,__dm_keep")]
static SLOT_KEY: OnceLock<Key> = OnceLock::new();
#[unsafe(link_section = "__DATA,__dm_keep")]
static MAIN_TOP: OnceLock<usize> = OnceLock::new();

unsafe extern "C" fn release_slot(p: Ptr) {
    // A null pthread value has no destructor. Encode every slot as k + 1.
    FREE.lock()
        .unwrap_or_else(|e| e.into_inner())
        .release(p as usize - 1);
}

fn gate_key() -> Key {
    let table = &raw mut dm_gate_top;
    if table.addr() & 0xfff != 0 {
        fatal!(c"[dm] FATAL gate stack table %p is not page-aligned (entry.S stubs address it with adrp alone)",table);
    }
    key(release_slot, c"[dm] FATAL cannot create the gate slot key")
}

// The pause signal handler reads the active slot. It cannot wait for a
// lock or initialize any keys. Only this thread writes its own entry.
#[unsafe(no_mangle)]
pub extern "C" fn guest_gate_top_self() -> u64 {
    let Some(&key) = SLOT_KEY.get() else {
        return 0;
    };
    let encoded = unsafe { pthread_getspecific(key) } as usize;
    if !(1..=SLOTS).contains(&encoded) {
        return 0;
    }
    unsafe {
        (&raw const dm_gate_top)
            .cast::<u64>()
            .add(encoded - 1)
            .read_volatile()
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_gate_nested(sp: u64) -> ! {
    fatal!(c"[dm] FATAL SVC gate entered on its own gate stack (sp %#llx): a gate handler ran guest code",sp);
}

fn main_top() -> usize {
    // MAP_PRIVATE | MAP_ANON on Darwin, initially PROT_READ | PROT_WRITE.
    let base = unsafe { mmap(ptr::null_mut(), STACK + GUARD, 3, 0x1002, -1, 0) };
    if base.addr() == usize::MAX || unsafe { mprotect(base, GUARD, 0) } != 0 {
        let errno = unsafe { *__error() };
        fatal!(c"[dm] FATAL cannot map a gate stack (errno %d)", errno);
    }
    base.addr() + GUARD + STACK
}

#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn guest_gate_stack(own_stack: i32) {
    let key = *SLOT_KEY.get_or_init(gate_key);
    let top = if own_stack == 0 {
        *MAIN_TOP.get_or_init(main_top)
    } else {
        // A worker switches to a guest stack before invoking any gate.
        // Use the low end of this non-inlined frame as the high-water
        // mark, independent of the compiler's frame-pointer choices.
        let sp: usize;
        unsafe {
            asm!("mov {}, sp",out(reg) sp,options(nomem,nostack,preserves_flags));
        }
        sp
    };
    let previous = unsafe { pthread_getspecific(key) } as usize;
    let slot = if previous != 0 {
        previous - 1
    } else {
        let slot = FREE.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(slot) = slot else {
            fatal!(
                c"[dm] FATAL more than %d threads with a gate stack",
                SLOTS as i32
            );
        };
        install(key, ptr::without_provenance_mut(slot + 1));
        slot
    };
    unsafe {
        (&raw mut dm_gate_top)
            .cast::<u64>()
            .add(slot)
            .write_volatile((top & !15) as u64);
        let stub = (&raw const dm_gate_stubs).cast::<u8>().add(16 * slot);
        install(g_keygate, stub.cast_mut().cast());
    }
}
