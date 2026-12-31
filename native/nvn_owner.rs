// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// NVN resource ownership (nxnative nvn_owner.h). The renderer owns the GPU
// fence and retains each object handed to own_hook_drop until completion.
// This module tracks the independent CPU condition for leaving residency.
use crate::layout::{TexDesc, TexLayout, nvn_tex_layout};
use crate::metal_helpers::{Map, nvn_hm_clear, nvn_hm_del, nvn_hm_get, nvn_hm_put};
use core::{
    cell::{Cell, RefCell, UnsafeCell},
    ffi::{c_char, c_void},
    marker::PhantomData,
    mem::{MaybeUninit, offset_of},
    ptr::{self, null_mut},
};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        LazyLock, Mutex,
        atomic::{
            AtomicPtr, AtomicU32, AtomicU64,
            Ordering::{Acquire, Relaxed, Release, SeqCst},
        },
    },
};

type Id = *mut c_void;
type Ref = *const c_void;
const NIL: Id = null_mut();
const GHOST_CAP: u32 = 512;
const BUFFER: i32 = 10;
const SPARSE: i32 = 0x20;
const ALIAS_IDLE: u32 = 8;
const ALIAS_IDLE_SUBS: u32 = 512;
const GONE_MAX: usize = 65536;
const LOG: usize = 32768;

#[repr(C)]
#[derive(Copy, Clone)]
struct Key {
    pool: u64,
    off: i64,
    d: TexDesc,
}
impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        // alias_key is a fully initialized 56 byte key with no padding.
        unsafe {
            *ptr::from_ref(self).cast::<[u64; 7]>() == *ptr::from_ref(other).cast::<[u64; 7]>()
        }
    }
}
impl Key {
    fn end(&self) -> i64 {
        let mut layout = TexLayout::default();
        unsafe { nvn_tex_layout(&self.d, &mut layout) };
        self.off.wrapping_add(layout.size as i64)
    }
    fn buf(&self) -> bool {
        self.d.target == BUFFER
    }
    fn cells(&self, end: i64) -> impl Iterator<Item = (u64, i64)> {
        let last = if end > self.off { end - 1 } else { self.off };
        (self.off >> 16..=last >> 16).map(move |c| (self.pool, c))
    }
}
#[repr(C)]
struct Texture {
    magic: u32,
    prefix: [MaybeUninit<u8>; 92],
    pool: Id,
    rest: [MaybeUninit<u8>; 16],
    serial: u64,
}
#[repr(C)]
#[derive(Copy, Clone)]
struct Program {
    magic: u32,
    stages: u8,
    depth: u8,
    padding: [MaybeUninit<u8>; 2],
    shaders: [u64; 12],
    serial: u64,
}
impl Program {
    const ZERO: Self = Self {
        magic: 0,
        stages: 0,
        depth: 0,
        padding: [MaybeUninit::new(0); 2],
        shaders: [0; 12],
        serial: 0,
    };
    fn same(&self, p: &Self) -> bool {
        self.serial == p.serial
            && self.magic == p.magic
            && self.depth == p.depth
            && self.stages == p.stages
            && self.shaders == p.shaders
    }
}
#[repr(C)]
#[derive(Default)]
struct Usage {
    used: u32,
    write: u32,
    shared: Ref,
    unheld_only: u8,
}
#[repr(C)]
#[derive(Default)]
struct Dead {
    n: u32,
    serials: u32,
    pinned: u32,
    bytes: u64,
}
#[repr(C)]
#[derive(Default)]
struct Unheld {
    entries: u32,
    heaps: u32,
    heap_entries: u32,
    sparse_entries: u32,
    plain_entries: u32,
    buf_entries: u32,
    bytes: u64,
    writable_bytes: u64,
    heap_bytes: u64,
    sparse_bytes: u64,
    plain_bytes: u64,
    oldest_idle: u64,
}
#[repr(C)]
#[derive(Default, Copy, Clone)]
struct AliasStats {
    n: u32,
    cap: u32,
    cells: u32,
    evicted: u64,
    taken: u64,
    pool_entries: u64,
    looks: u64,
}
#[repr(C)]
struct Stats {
    live: u32,
    live_cap: u32,
    ghost: u32,
    retire_wait: u32,
    ghost_puts: u64,
}
const _: () = {
    assert!(
        size_of::<Key>() == 56 && size_of::<Texture>() == 128 && offset_of!(Texture, serial) == 120
    );
    assert!(size_of::<Program>() == 112 && offset_of!(Program, serial) == 104);
    assert!(size_of::<Usage>() == 24 && size_of::<Dead>() == 24 && size_of::<Unheld>() == 72);
    assert!(size_of::<AliasStats>() == 48 && size_of::<Stats>() == 24);
};

unsafe extern "C" {
    fn own_hook_frame() -> u64;
    fn own_hook_submission() -> u64;
    fn own_hook_drop(o: Id, keep: i32);
    fn own_hook_parts(o: Id, add: *const Block);
    static mach_task_self_: u32;
    fn vm_read_overwrite(task: u32, address: usize, len: usize, out: usize, got: *mut usize)
    -> i32;
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn malloc(size: usize) -> Id;
    fn free(p: Id);
    fn objc_msgSend();
    fn sel_registerName(name: *const c_char) -> Id;
    fn objc_getProtocol(name: *const c_char) -> Id;
    fn objc_retain(o: Id) -> Id;
    fn objc_release(o: Id);
    fn objc_autorelease(o: Id) -> Id;
    fn objc_setAssociatedObject(o: Id, key: Ref, value: Id, policy: usize);
    fn objc_getAssociatedObject(o: Id, key: Ref) -> Id;
    static kCFBooleanTrue: Ref;
    fn CFRelease(o: Ref);
    fn CFSetCreateMutable(allocator: Ref, cap: isize, callbacks: Ref) -> Id;
    fn CFSetGetCount(set: Ref) -> isize;
    fn CFSetGetValues(set: Ref, values: *mut Id);
    fn CFSetAddValue(set: Id, v: Ref);
    fn CFSetRemoveValue(set: Id, v: Ref);
    fn CFSetContainsValue(set: Ref, v: Ref) -> u8;
    fn CFSetApplyFunction(set: Ref, apply: extern "C" fn(Ref, Id), context: Id);
    static _NSConcreteStackBlock: [Id; 32];
}

// Share the renderer's replay map and bucket order for budgeted eviction.
struct Table<K>(Map, PhantomData<K>);
impl<K> Default for Table<K> {
    fn default() -> Self {
        Self(
            Map {
                keys: null_mut(),
                vals: null_mut(),
                klen: size_of::<K>() as u32,
                cap: 0,
                n: 0,
            },
            PhantomData,
        )
    }
}
impl<K> Drop for Table<K> {
    fn drop(&mut self) {
        unsafe {
            free(self.0.keys.cast());
            free(self.0.vals.cast())
        }
    }
}
// Non-owning pointer table. K is u64 or Key, both have no padding.
impl<K: Copy> Table<K> {
    fn get(&self, k: &K) -> Id {
        unsafe { nvn_hm_get(&self.0, ptr::from_ref(k).cast()) }
    }
    fn insert(&mut self, k: &K, v: Id) -> Id {
        unsafe { nvn_hm_put(&mut self.0, ptr::from_ref(k).cast(), v) }
    }
    fn remove(&mut self, k: &K) -> Id {
        unsafe { nvn_hm_del(&mut self.0, ptr::from_ref(k).cast()) }
    }
    fn entries(&self) -> impl Iterator<Item = (K, Id)> {
        (0..self.0.cap as usize).filter_map(|i| unsafe {
            let v = *self.0.vals.add(i);
            (!v.is_null()).then(|| (*self.0.keys.cast::<K>().add(i), v))
        })
    }
    fn clear_objects(&mut self) {
        unsafe { nvn_hm_clear(&mut self.0, Some(objc_release)) }
    }
}

// Serial sets use the replay layer's pointer-identity enumeration order.
// The values are opaque bits and are never messaged or retained.
struct Set(Id);
impl Default for Set {
    fn default() -> Self {
        Self(unsafe { CFSetCreateMutable(NIL, 0, NIL) })
    }
}
impl Drop for Set {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) }
    }
}
fn values(set: Ref) -> Vec<Id> {
    if set.is_null() {
        return vec![];
    }
    unsafe {
        let n = CFSetGetCount(set) as usize;
        let mut v = Vec::with_capacity(n);
        if n > 0 {
            CFSetGetValues(set, v.as_mut_ptr());
            v.set_len(n)
        }
        v
    }
}
impl Set {
    fn add(&self, v: Id) {
        unsafe { CFSetAddValue(self.0, v) }
    }
    fn remove(&self, v: Id) {
        unsafe { CFSetRemoveValue(self.0, v) }
    }
    fn len(&self) -> usize {
        unsafe { CFSetGetCount(self.0) as usize }
    }
    fn has(&self, v: Id) -> bool {
        unsafe { CFSetContainsValue(self.0, v) != 0 }
    }
    fn each(&self, mut f: impl FnMut(Id)) {
        extern "C" fn apply(v: Ref, c: Id) {
            unsafe { (*c.cast::<&mut dyn FnMut(Id)>())(v.cast_mut()) }
        }
        let mut call: &mut dyn FnMut(Id) = &mut f;
        unsafe { CFSetApplyFunction(self.0, apply, ptr::from_mut(&mut call).cast()) }
    }
    fn parts(&self, o: Id) {
        if o.is_null() {
            return;
        }
        self.add(o);
        extern "C" fn append(block: *const Block, v: Id) {
            if !v.is_null() {
                unsafe { CFSetAddValue((*block).capture, v) }
            }
        }
        // own_hook_parts invokes the stack block synchronously.
        static DESC: [usize; 2] = [0, size_of::<Block>()];
        let block = Block {
            isa: (&raw const _NSConcreteStackBlock).cast(),
            flags: 0,
            reserved: 0,
            invoke: append as *const (),
            desc: &DESC,
            capture: self.0,
        };
        unsafe { own_hook_parts(o, &block) }
    }
}
#[repr(C)]
struct Block {
    isa: *const u8,
    flags: u32,
    reserved: u32,
    invoke: *const (),
    desc: *const [usize; 2],
    capture: Id,
}
// Incoming blocks may have no captures. Only read their common ABI prefix.
macro_rules! invoke {
    ($b:expr,$($t:ty=>$v:expr),*;$r:ty)=>{{
        let f:extern "C" fn(*const Block,$($t),*)->$r=unsafe{core::mem::transmute((*$b).invoke)};
        f($b,$($v),*)
    }}
}

fn retain(o: Id) -> Id {
    unsafe { objc_retain(o) }
}
fn release(o: Id) {
    unsafe { objc_release(o) }
}
fn returned(o: Id) -> Id {
    unsafe { objc_autorelease(retain(o)) }
}

// A selector is immutable. Cache each hot call site independently.
macro_rules! sel {
    ($name:literal) => {{
        static S: AtomicPtr<c_void> = AtomicPtr::new(NIL);
        let mut s = S.load(Relaxed);
        if s.is_null() {
            s = unsafe { sel_registerName($name.as_ptr()) };
            S.store(s, Relaxed)
        }
        s
    }};
}
macro_rules! send {
    ($o:expr,$s:literal $(,$t:ty=>$arg:expr)*;$r:ty)=>{{
        let f:extern "C" fn(Id,Id $(,$t)*)->$r=unsafe{core::mem::transmute(objc_msgSend as unsafe extern "C" fn())};
        f($o,sel!($s) $(,$arg)*)
    }}
}
macro_rules! responds {
    ($o:expr, $name:literal) => { send!($o, c"respondsToSelector:", Id => sel!($name); bool) }
}
macro_rules! property {
    ($o:expr, $name:literal; $r:ty) => {
        if responds!($o, $name){send!($o, $name; $r)}
        else{<$r>::default()}
    }
}
fn parent(o: Id) -> Id {
    property!(o,c"parentTexture";Id)
}
fn chain(o: Id) -> impl Iterator<Item = Id> {
    std::iter::successors((!o.is_null()).then_some(o), |&v| {
        let p = parent(v);
        (!p.is_null()).then_some(p)
    })
}
fn texture(o: Id) -> bool {
    static TEXTURE: AtomicPtr<c_void> = AtomicPtr::new(NIL);
    let mut protocol = TEXTURE.load(Acquire);
    if protocol.is_null() {
        protocol = unsafe { objc_getProtocol(c"MTLTexture".as_ptr()) };
        TEXTURE.store(protocol, Release);
    }
    !protocol.is_null() && send!(o,c"conformsToProtocol:",Id=>protocol;bool)
}
fn heap(o: Id) -> Id {
    if texture(o) { send!(o,c"heap";Id) } else { NIL }
}

static DIRECT: u8 = 0;
#[unsafe(no_mangle)]
extern "C" fn own_view_mark_direct(o: Id) {
    if !o.is_null() {
        unsafe {
            objc_setAssociatedObject(
                o,
                ptr::from_ref(&DIRECT).cast(),
                kCFBooleanTrue.cast_mut(),
                1,
            )
        }
    }
}
#[unsafe(no_mangle)]
extern "C" fn own_view_is_direct(o: Id) -> i32 {
    (!o.is_null()
        && !unsafe { objc_getAssociatedObject(o, ptr::from_ref(&DIRECT).cast()) }.is_null())
        as i32
}

#[repr(transparent)]
struct Lock(UnsafeCell<u32>);
// SAFETY: the lock word is accessed exclusively via Darwin's lock API.
unsafe impl Sync for Lock {}
#[unsafe(no_mangle)]
static g_smu: Lock = Lock(UnsafeCell::new(0));
struct Guard;
impl Drop for Guard {
    fn drop(&mut self) {
        unsafe { os_unfair_lock_unlock(g_smu.0.get()) }
    }
}
fn lock() -> Guard {
    unsafe { os_unfair_lock_lock(g_smu.0.get()) };
    Guard
}

#[unsafe(no_mangle)]
static g_ser_gen: AtomicU64 = AtomicU64::new(1);
#[unsafe(no_mangle)]
static g_prog_ser_gen: AtomicU64 = AtomicU64::new(1);
thread_local! { static SELF_NOTES: Cell<u64> = const { Cell::new(0) } }
#[derive(Copy, Clone)]
struct Note(u64, u64, u8);
static NOTES: Mutex<[Note; LOG]> = Mutex::new([Note(0, 0, 0); LOG]);
fn bump() -> u64 {
    SELF_NOTES.set(SELF_NOTES.get().wrapping_add(1));
    g_ser_gen.fetch_add(1, SeqCst).wrapping_add(1)
}
fn note(serial: u64, flags: u8) {
    let mut log = NOTES.lock().unwrap();
    let g = bump();
    log[g as usize % LOG] = Note(g, serial, flags)
}
#[unsafe(no_mangle)]
extern "C" fn own_self_notes() -> u64 {
    SELF_NOTES.get()
}
#[unsafe(no_mangle)]
extern "C" fn own_epoch() {
    bump();
}
#[unsafe(no_mangle)]
extern "C" fn own_note(serial: u64) {
    note(serial, 0)
}
#[unsafe(no_mangle)]
extern "C" fn own_note_info_at(g: u64, serial: *mut u64, flags: *mut u8) -> i32 {
    let Note(stamp, k, f) = NOTES.lock().unwrap()[g as usize % LOG];
    if stamp != g {
        return 0;
    }
    unsafe {
        *serial = k;
        if !flags.is_null() {
            *flags = f
        }
    }
    1
}
#[unsafe(no_mangle)]
extern "C" fn own_note_at(g: u64, serial: *mut u64) -> i32 {
    own_note_info_at(g, serial, null_mut())
}

// Every entry accounts for its parent chain and the root texture's buffer.
// Direct counts determine which owner has retirement responsibility.
const LIVE: usize = 0;
const GHOST: usize = 1;
const ALIAS: usize = 2;
#[derive(Default, PartialEq)]
struct Counts {
    holds: [u32; 3],
    shared: u32,
    pins: u32,
    direct: u32,
}
impl Counts {
    fn held(&self) -> bool {
        self.holds != [0; 3]
    }
    fn entry(&self) -> bool {
        self.holds[LIVE] != 0 || self.holds[GHOST] != 0
    }
    fn keeps(&self) -> bool {
        self.shared != 0 || self.pins != 0
    }
}
#[derive(Default)]
struct Resource {
    count: Counts,
    treg: u32,
    waiting: bool,
    names: Option<Set>,
}
impl Resource {
    fn empty(&self) -> bool {
        self.count == Counts::default() && self.treg == 0 && !self.waiting && self.names.is_none()
    }
}
#[derive(Default)]
struct Resources {
    map: HashMap<Id, Resource>,
    waiting: u32,
    gone: Vec<Id>,
    gone_count: usize,
    overflow: bool,
}
impl Resources {
    fn gone(&mut self, o: Id) {
        if self.overflow || o.is_null() || self.map.get(&o).is_some_and(|r| r.count.held()) {
            return;
        }
        if self.gone_count == GONE_MAX {
            self.overflow = true;
            return;
        }
        if self.gone_count == self.gone.len() {
            self.gone.push(o)
        } else {
            self.gone[self.gone_count] = o
        }
        self.gone_count += 1;
    }
    fn clear_wait(&mut self, o: Id) {
        if let Some(r) = self.map.get_mut(&o)
            && r.waiting
        {
            r.waiting = false;
            self.waiting -= 1;
            release(o);
        }
    }
    fn park(&mut self, o: Id) {
        if let Some(r) = self.map.get_mut(&o)
            && !r.waiting
            && r.count.shared == 0
        {
            r.waiting = true;
            self.waiting += 1;
            retain(o);
        }
    }
}

#[derive(Default)]
struct Pin {
    refs: u32,
    object: Id,
}
#[derive(Default, Clone, Copy)]
struct Stamp {
    frame: u64,
    sub: u64,
}
impl Stamp {
    fn now() -> Self {
        unsafe {
            Self {
                frame: own_hook_frame(),
                sub: own_hook_submission(),
            }
        }
    }
    fn recent(self, prior: Self, frames: u32, subs: u32) -> bool {
        self.frame.wrapping_sub(prior.frame) < frames as u64
            && self.sub.wrapping_sub(prior.sub) < subs as u64
    }
}
#[derive(Default, Clone, Copy)]
struct Place {
    prev: Option<u64>,
    next: Option<u64>,
    when: Stamp,
    touched: bool,
}
#[derive(Default)]
struct Lru {
    places: HashMap<u64, Place>,
    head: Option<u64>,
    tail: Option<u64>,
}
impl Lru {
    fn unlink(&mut self, p: Place) {
        if let Some(k) = p.prev {
            self.places.get_mut(&k).unwrap().next = p.next
        } else {
            self.head = p.next
        }
        if let Some(k) = p.next {
            self.places.get_mut(&k).unwrap().prev = p.prev
        } else {
            self.tail = p.prev
        }
    }
    fn remove(&mut self, k: u64) {
        if let Some(p) = self.places.remove(&k) {
            self.unlink(p)
        }
    }
    fn used(&mut self, k: u64, touched: bool) {
        let when = Stamp::now();
        if let Some(p) = self.places.get_mut(&k) {
            if self.tail == Some(k) {
                p.when = when;
                p.touched = touched;
                return;
            }
            let old = *p;
            self.unlink(old);
        }
        if let Some(last) = self.tail {
            self.places.get_mut(&last).unwrap().next = Some(k)
        } else {
            self.head = Some(k)
        }
        self.places.insert(
            k,
            Place {
                prev: self.tail,
                next: None,
                when,
                touched,
            },
        );
        self.tail = Some(k);
    }
}
#[derive(Default)]
struct Data {
    live: Table<u64>,
    ghost: Table<u64>,
    puts: u64,
    lru: Lru,
    tex: HashMap<u64, (*const Texture, Id)>,
    pools: HashMap<Id, Set>,
    pins: HashMap<u64, Pin>,
    aliases: Aliases,
}
#[derive(Default)]
struct Owner {
    data: RefCell<Data>,
    resources: RefCell<Resources>,
}
// SAFETY: all access is serialized by g_smu. Every *_locked export and
// the four renderer hooks are called while it is held. Keep resource counts
// separate so the drop hook can re-enter own_holds_locked synchronously.
unsafe impl Send for Owner {}
unsafe impl Sync for Owner {}
static OWNER: LazyLock<Owner> = LazyLock::new(Owner::default);
static GHOST_N: AtomicU32 = AtomicU32::new(0);
static ALIAS_N: AtomicU32 = AtomicU32::new(0);
static BUFFER_N: AtomicU32 = AtomicU32::new(0);

fn test(o: Id, predicate: impl FnOnce(&Resource) -> bool) -> bool {
    OWNER.resources.borrow().map.get(&o).is_some_and(predicate)
}
#[unsafe(no_mangle)]
extern "C" fn own_holds_locked(o: Id) -> i32 {
    test(o, |r| r.count.held()) as i32
}
#[unsafe(no_mangle)]
extern "C" fn entry_holds(o: Id) -> i32 {
    test(o, |r| r.count.entry()) as i32
}
#[unsafe(no_mangle)]
extern "C" fn serial_table_holds(o: Id) -> i32 {
    test(o, |r| r.count.holds[LIVE] != 0) as i32
}
#[unsafe(no_mangle)]
extern "C" fn own_object_free(o: Id) -> i32 {
    let _guard = lock();
    1 - entry_holds(o)
}
#[unsafe(no_mangle)]
extern "C" fn tex_object_pinned(o: Id) -> i32 {
    test(o, |r| r.count.pins != 0) as i32
}
#[unsafe(no_mangle)]
extern "C" fn own_shared_locked(o: Id) -> i32 {
    test(o, |r| r.count.shared != 0) as i32
}
#[unsafe(no_mangle)]
extern "C" fn own_keeps_locked(o: Id) -> i32 {
    test(o, |r| r.count.keeps()) as i32
}
#[unsafe(no_mangle)]
extern "C" fn own_retire_locked(o: Id) -> i32 {
    if own_holds_locked(o) == 0 {
        return 1;
    }
    OWNER.resources.borrow_mut().park(o);
    0
}
#[unsafe(no_mangle)]
extern "C" fn own_gone_take_locked(list: *mut *const Id, n: *mut u32) -> i32 {
    let mut res = OWNER.resources.borrow_mut();
    unsafe {
        *list = if res.gone.capacity() == 0 {
            ptr::null()
        } else {
            res.gone.as_ptr()
        };
        *n = res.gone_count as u32
    }
    // The renderer borrows these elements while it holds g_smu.
    res.gone_count = 0;
    core::mem::take(&mut res.overflow) as i32
}
#[unsafe(no_mangle)]
extern "C" fn own_treg_hold(o: Id, d: i32) {
    if o.is_null() || d == 0 {
        return;
    }
    let _guard = lock();
    let mut res = OWNER.resources.borrow_mut();
    if d > 0 {
        res.map.entry(o).or_default().treg += 1
    } else if let Some(r) = res.map.get_mut(&o) {
        r.treg = r.treg.saturating_sub(1);
        if r.empty() {
            res.map.remove(&o);
        }
    }
}

fn objects(o: Id, mut f: impl FnMut(Id)) {
    let mut root = NIL;
    for v in chain(o) {
        root = v;
        f(v)
    }
    if !root.is_null() && responds!(root, c"parentTexture") {
        let b = property!(root,c"buffer";Id);
        if !b.is_null() {
            f(b)
        }
    }
}
fn ghost_names(k: u64, o: Id, add: bool) {
    for v in chain(o) {
        let mut res = OWNER.resources.borrow_mut();
        let r = res.map.get_mut(&v).unwrap();
        if add {
            r.names.get_or_insert_with(Set::default).add(k as Id)
        } else if let Some(names) = &r.names {
            names.remove(k as Id);
            if names.len() == 0 {
                r.names = None
            }
        }
    }
}
fn attach(o: Id, kind: usize) {
    objects(o, |v| {
        let mut res = OWNER.resources.borrow_mut();
        let r = res.map.entry(v).or_default();
        r.count.holds[kind] += 1;
        if v == o {
            r.count.direct += 1;
            if kind == ALIAS {
                r.count.shared += 1;
                res.clear_wait(v)
            }
        }
    });
}
// Consume an entry's +1 reference after the renderer has a chance to
// retain it. On rename / external take the caller handles the direct drop.
fn detach(o: Id, kind: usize, defer: bool) {
    if o.is_null() {
        return;
    }
    objects(o, |v| {
        let mut res = OWNER.resources.borrow_mut();
        let r = res.map.get_mut(&v).unwrap();
        if v == o {
            r.count.direct -= 1;
            if kind == ALIAS {
                r.count.shared -= 1
            }
        }
        r.count.holds[kind] -= 1;
        if !(r.count.held() || v == o && defer) {
            let resume = core::mem::take(&mut r.waiting);
            if r.empty() {
                res.map.remove(&v);
            }
            if resume {
                res.waiting -= 1
            }
            res.gone(v);
            drop(res);
            if resume {
                unsafe { own_hook_drop(v, 0) };
                release(v)
            }
        }
    });
    if defer {
        let held = own_holds_locked(o);
        if held == 0 {
            let mut res = OWNER.resources.borrow_mut();
            res.clear_wait(o);
            res.gone(o);
            if res.map.get(&o).is_some_and(Resource::empty) {
                res.map.remove(&o);
            }
        }
        unsafe { own_hook_drop(o, held) };
        if held != 0 && test(o, |r| r.count.direct == 0) {
            OWNER.resources.borrow_mut().park(o)
        }
    }
}
fn drop_entry(o: Id, kind: usize) {
    if !o.is_null() {
        detach(o, kind, true);
        release(o)
    }
}
fn change_pin(pin: &mut Pin, o: Id) {
    if pin.object == o {
        return;
    }
    let old = core::mem::replace(&mut pin.object, retain(o));
    if !o.is_null() {
        attach(o, LIVE);
        OWNER
            .resources
            .borrow_mut()
            .map
            .get_mut(&o)
            .unwrap()
            .count
            .pins += 1
    }
    if !old.is_null() {
        OWNER
            .resources
            .borrow_mut()
            .map
            .get_mut(&old)
            .unwrap()
            .count
            .pins -= 1;
        drop_entry(old, LIVE)
    }
}
#[unsafe(no_mangle)]
extern "C" fn mtl_tex_pin(serial: u64) {
    if serial == 0 {
        return;
    }
    let _guard = lock();
    let mut d = OWNER.data.borrow_mut();
    let pin = d.pins.entry(serial).or_default();
    pin.refs += 1;
    if pin.object.is_null() {
        let o = d.peek(serial);
        change_pin(d.pins.get_mut(&serial).unwrap(), o)
    }
}
#[unsafe(no_mangle)]
extern "C" fn mtl_tex_unpin(serial: u64) {
    if serial == 0 {
        return;
    }
    let _guard = lock();
    let mut d = OWNER.data.borrow_mut();
    if let Some(pin) = d.pins.get_mut(&serial) {
        pin.refs -= 1;
        if pin.refs == 0 {
            change_pin(&mut d.pins.remove(&serial).unwrap(), NIL)
        }
    }
}
impl Data {
    fn peek(&self, k: u64) -> Id {
        let o = self.live.get(&k);
        if !o.is_null() {
            return o;
        }
        let o = self.ghost.get(&k);
        if !o.is_null() {
            return o;
        }
        self.pins.get(&k).map_or(NIL, |p| p.object)
    }
    fn live_del(&mut self, k: u64, program: bool) {
        let o = self.live.get(&k);
        if !o.is_null() {
            drop_entry(o, LIVE);
            self.live.remove(&k);
            if !program {
                own_note(k)
            }
            g_prog_ser_gen.fetch_add(1, SeqCst);
        }
    }
    fn ghost_del(&mut self, k: u64, evicted: bool) {
        self.lru.remove(k);
        let o = self.ghost.get(&k);
        if o.is_null() {
            return;
        }
        ghost_names(k, o, false);
        drop_entry(o, GHOST);
        self.ghost.remove(&k);
        GHOST_N.store(self.ghost.0.n, Relaxed);
        note(k, evicted as u8)
    }
    fn trim(&mut self, budget: usize) {
        let now = Stamp::now();
        for _ in 0..budget {
            if self.ghost.0.n <= GHOST_CAP {
                break;
            }
            let k = self.lru.head.unwrap();
            if now.recent(self.lru.places[&k].when, 16, 1024) {
                break;
            }
            self.ghost_del(k, true);
        }
    }
    fn put(&mut self, k: u64, o: Id) {
        let ghost = k < 1 << 62 && !self.tex.contains_key(&k);
        let kind = if ghost { GHOST } else { LIVE };
        let map = if ghost {
            &mut self.ghost
        } else {
            &mut self.live
        };
        let old = map.insert(&k, retain(o));
        if ghost {
            if old.is_null() {
                self.puts += 1
            } else {
                ghost_names(k, old, false)
            }
        }
        attach(o, kind);
        if ghost {
            ghost_names(k, o, true)
        }
        if let Some(pin) = self.pins.get_mut(&k) {
            change_pin(pin, o)
        }
        drop_entry(old, kind);
        own_note(k);
        if ghost {
            GHOST_N.store(self.ghost.0.n, Relaxed);
            self.lru.used(k, false);
            self.trim(2)
        }
    }
    fn tex_remove(&mut self, k: u64) -> bool {
        let Some((_, pool)) = self.tex.remove(&k) else {
            return false;
        };
        if let Some(set) = self.pools.get(&pool) {
            set.remove(k as Id);
            if set.len() == 0 {
                self.pools.remove(&pool);
            }
        }
        true
    }
}
#[unsafe(no_mangle)]
extern "C" fn own_tex_live_put_locked(t: *const Texture) {
    let (k, pool) = unsafe { ((*t).serial, (*t).pool) };
    let mut d = OWNER.data.borrow_mut();
    d.tex_remove(k);
    d.tex.insert(k, (t, pool));
    if !pool.is_null() {
        d.pools.entry(pool).or_default().add(k as Id)
    }
}
#[unsafe(no_mangle)]
extern "C" fn own_tex_live_locked(k: u64) -> i32 {
    OWNER.data.borrow().tex.contains_key(&k) as i32
}
#[unsafe(no_mangle)]
extern "C" fn own_tex_live(k: u64) -> i32 {
    let _guard = lock();
    own_tex_live_locked(k)
}
#[unsafe(no_mangle)]
extern "C" fn own_tex_end_locked(t: *mut Texture) -> i32 {
    let k = unsafe { (*t).serial };
    let mut d = OWNER.data.borrow_mut();
    if let Some(&(original, _)) = d.tex.get(&k)
        && !ptr::eq(t, original)
    {
        // The original guest object may already have been unmapped.
        let mut bytes = [0u8; 128];
        let mut got = 0;
        if unsafe {
            vm_read_overwrite(
                mach_task_self_,
                original as usize,
                bytes.len(),
                bytes.as_mut_ptr() as usize,
                &mut got,
            )
        } == 0
            && got == bytes.len()
            && bytes[..4] == *b"TEX\0"
            && bytes[120..] == k.to_ne_bytes()
        {
            return -1;
        }
    }
    d.tex_remove(k) as i32
}

fn serial_insert(k: u64, o: Id, program: bool) {
    {
        let _guard = lock();
        attach(o, LIVE);
        let old = OWNER.data.borrow_mut().live.insert(&k, retain(o));
        drop_entry(old, LIVE);
        if !program {
            own_note(k)
        }
        g_prog_ser_gen.fetch_add(1, SeqCst);
    }
    if RETIRED.load(Relaxed) != 0 {
        let mut pins = PROGRAM_PINS.lock().unwrap();
        if !pins.refs.contains_key(&k) && pins.retired.remove(&k) {
            RETIRED.fetch_sub(1, Relaxed);
        }
    }
}
#[unsafe(no_mangle)]
extern "C" fn serial_put(k: u64, o: Id) {
    serial_insert(k, o, false)
}
#[unsafe(no_mangle)]
extern "C" fn prog_serial_put(k: u64, o: Id) {
    serial_insert(k, o, true)
}
#[unsafe(no_mangle)]
extern "C" fn serial_del(k: u64) {
    let _guard = lock();
    OWNER.data.borrow_mut().live_del(k, false)
}
#[unsafe(no_mangle)]
extern "C" fn prog_serial_del(k: u64) {
    let _guard = lock();
    OWNER.data.borrow_mut().live_del(k, true)
}
#[unsafe(no_mangle)]
extern "C" fn own_ext_take(k: u64) -> Id {
    let _guard = lock();
    let o = OWNER.data.borrow_mut().live.remove(&k);
    if !o.is_null() {
        OWNER.resources.borrow_mut().clear_wait(o);
        detach(o, LIVE, false);
        own_note(k)
    }
    unsafe { objc_autorelease(o) }
}
#[unsafe(no_mangle)]
extern "C" fn tex_put(k: u64, o: Id) {
    let _guard = lock();
    OWNER.data.borrow_mut().put(k, o)
}
#[unsafe(no_mangle)]
extern "C" fn own_live_ref_locked(k: u64) -> Id {
    OWNER.data.borrow().live.get(&k)
}
#[unsafe(no_mangle)]
extern "C" fn own_live_ref(k: u64) -> Id {
    let _guard = lock();
    own_live_ref_locked(k)
}
#[unsafe(no_mangle)]
extern "C" fn own_ghost_ref_locked(k: u64) -> Id {
    OWNER.data.borrow().ghost.get(&k)
}
#[unsafe(no_mangle)]
extern "C" fn own_ghost_trim() {
    let _guard = lock();
    OWNER.data.borrow_mut().trim(32)
}
#[unsafe(no_mangle)]
extern "C" fn own_ghost_any() -> i32 {
    (GHOST_N.load(Relaxed) != 0) as i32
}
#[unsafe(no_mangle)]
extern "C" fn own_ghost_over_cap() -> i32 {
    (GHOST_N.load(Relaxed) > GHOST_CAP) as i32
}
#[unsafe(no_mangle)]
extern "C" fn own_ghost_touch_batch(keys: *const u64, n: usize) {
    if n == 0 || own_ghost_any() == 0 {
        return;
    }
    let _guard = lock();
    let mut d = OWNER.data.borrow_mut();
    for &k in unsafe { core::slice::from_raw_parts(keys, n) } {
        if k != 0 && !d.ghost.get(&k).is_null() {
            d.lru.used(k, true)
        }
    }
}
#[unsafe(no_mangle)]
extern "C" fn own_peek_ref_locked(k: u64) -> Id {
    OWNER.data.borrow().peek(k)
}
#[unsafe(no_mangle)]
extern "C" fn own_peek_ref(k: u64) -> Id {
    let _guard = lock();
    own_peek_ref_locked(k)
}
#[unsafe(no_mangle)]
extern "C" fn own_resolve_ref(k: u64) -> Id {
    let _guard = lock();
    let mut d = OWNER.data.borrow_mut();
    let o = d.live.get(&k);
    if !o.is_null() {
        return o;
    }
    let o = d.ghost.get(&k);
    if !o.is_null() {
        d.lru.used(k, true);
        return o;
    }
    d.pins.get(&k).map_or(NIL, |p| p.object)
}

// Every key belongs to its pool and each 64 KiB cell it touches. A scan
// visits a multi-cell overlap once, in the first shared cell.
#[derive(Default)]
struct Aliases {
    map: Table<Key>,
    seen: Table<Key>,
    pools: HashMap<u64, Table<Key>>,
    cells: HashMap<(u64, i64), Vec<(Key, i64)>>,
    buffers: u32,
    stats: AliasStats,
}
impl Aliases {
    fn mark(&mut self, k: &Key, now: Stamp) {
        let packed = (1 << 63) | ((now.frame & 0x7fffffff) << 32) | (now.sub & 0xffffffff);
        self.seen.insert(k, packed as Id);
    }
    fn recent(&self, k: &Key, now: Stamp, f: u32, s: u32) -> bool {
        let stamp = self.seen.get(k) as u64;
        stamp != 0
            && ((now.frame as u32).wrapping_sub((stamp >> 32) as u32) & 0x7fffffff) < f
            && (now.sub as u32).wrapping_sub(stamp as u32) < s
    }
    fn publish_counts(&self) {
        ALIAS_N.store(self.map.0.n, Relaxed);
        BUFFER_N.store(self.buffers, Relaxed)
    }
    fn put(&mut self, k: Key, o: Id, now: Stamp) {
        let prev = self.map.get(&k);
        if prev != o {
            attach(o, ALIAS);
            if !prev.is_null() {
                self.delete(&[k]);
            }
            self.map.insert(&k, retain(o));
            self.buffers += k.buf() as u32;
            self.publish_counts();
            let end = k.end();
            for cell in k.cells(end) {
                self.cells.entry(cell).or_default().push((k, end))
            }
            self.pools
                .entry(k.pool)
                .or_default()
                .insert(&k, ptr::dangling_mut::<u8>().cast());
        }
        if now.sub != 0 {
            self.mark(&k, now)
        }
    }
    fn compact(&mut self, cell: (u64, i64), key: Option<&Key>) {
        let Some(v) = self.cells.get_mut(&cell) else {
            return;
        };
        if let Some(k) = key {
            if let Some(i) = v.iter().position(|(a, _)| a == k) {
                v.swap_remove(i);
            }
        } else {
            v.retain(|(k, _)| !self.map.get(k).is_null())
        }
        if v.is_empty() {
            self.cells.remove(&cell);
        } else if v.capacity() >= 64 && v.len() <= v.capacity() / 4 {
            v.shrink_to((v.len() * 2).max(16))
        }
    }
    fn delete(&mut self, keys: &[Key]) -> u32 {
        let batch = keys.len() > 4;
        let mut old = Vec::new();
        let mut dirty = HashSet::new();
        let mut n = 0;
        for k in keys {
            let o = self.map.remove(k);
            if o.is_null() {
                continue;
            }
            n += 1;
            self.buffers -= k.buf() as u32;
            let pool = self.pools.get_mut(&k.pool).unwrap();
            pool.remove(k);
            if pool.0.n == 0 {
                self.pools.remove(&k.pool);
            }
            self.seen.remove(k);
            if batch {
                dirty.extend(k.cells(k.end()));
                old.push(o)
            } else {
                for cell in k.cells(k.end()) {
                    self.compact(cell, Some(k))
                }
                self.publish_counts();
                drop_entry(o, ALIAS)
            }
        }
        if batch {
            self.publish_counts();
            for cell in dirty {
                self.compact(cell, None)
            }
            for o in old {
                drop_entry(o, ALIAS)
            }
        }
        n
    }
    fn span(&self, pool: u64, lo: i64, hi: i64) -> impl Iterator<Item = &Key> {
        let last = if hi > lo {
            (hi - 1) >> 16
        } else {
            (lo >> 16) - 1
        };
        (lo >> 16..=last).flat_map(move |c| {
            self.cells
                .get(&(pool, c))
                .into_iter()
                .flatten()
                .filter_map(move |(k, end)| {
                    (k.off < hi && *end > lo && k.off.max(lo) >> 16 == c).then_some(k)
                })
        })
    }
    fn find(&self, mut k: Key, twins: *const u8, root: Id) -> Option<Key> {
        let matches = |k: &Key| {
            let o = self.map.get(k);
            !o.is_null() && (root.is_null() || o == root)
        };
        if matches(&k) {
            return Some(k);
        }
        if !twins.is_null() {
            for i in 0..4 {
                let f = unsafe { *twins.add(i) };
                if f == 0 {
                    break;
                }
                k.d.format = f as i32;
                if matches(&k) {
                    return Some(k);
                }
            }
        }
        None
    }
}
impl Data {
    fn drop_names(&mut self, gone: &Set, live: bool) -> Vec<u64> {
        let mut keys = Vec::new();
        {
            let resources = OWNER.resources.borrow();
            let mut remaining = 0usize;
            let mut ghosts = None;
            gone.each(|o| {
                if let Some(r) = resources.map.get(&o) {
                    remaining += r.count.holds[LIVE] as usize;
                    if let Some(names) = &r.names {
                        let set = ghosts.get_or_insert_with(Set::default);
                        names.each(|v| set.add(v));
                    }
                }
            });
            if live && remaining > 0 {
                for (k, o) in self.live.entries() {
                    let n = chain(o).filter(|&v| gone.has(v)).count();
                    if n > 0 {
                        keys.push(k);
                        remaining = remaining.saturating_sub(n);
                        if remaining == 0 {
                            break;
                        }
                    }
                }
            }
            let nlive = keys.len();
            if let Some(names) = ghosts {
                keys.extend(values(names.0).into_iter().map(|v| v as u64))
            }
            drop(resources);
            for (i, &k) in keys.iter().enumerate() {
                if i < nlive {
                    self.live_del(k, false)
                } else {
                    self.ghost_del(k, false)
                }
            }
        }
        keys
    }
    fn takeover(
        &mut self,
        pool: u64,
        range: core::ops::Range<i64>,
        skip: Option<&Key>,
        same_heap: Id,
        now: Stamp,
    ) -> u32 {
        if self.aliases.map.0.n == 0 {
            return 0;
        }
        let mut keys = Vec::new();
        let mut held_buf = false;
        let mut has_ghost = false;
        let mut kept = 0;
        let mut looks = 0;
        for k in self.aliases.span(pool, range.start, range.end) {
            if Some(k) == skip {
                continue;
            }
            looks += 1;
            let o = self.aliases.map.get(k);
            if !same_heap.is_null() && kept < 32 && heap(o) == same_heap {
                kept += 1;
                continue;
            }
            let res = OWNER.resources.borrow();
            let r = &res.map[&o];
            if r.count.holds[LIVE] > 0 || self.aliases.recent(k, now, ALIAS_IDLE, ALIAS_IDLE_SUBS) {
                continue;
            }
            if let Some(names) = &r.names {
                let mut recent = false;
                names.each(|s| {
                    if !recent && let Some(p) = self.lru.places.get(&(s as u64)) {
                        recent = p.touched && now.recent(p.when, ALIAS_IDLE, ALIAS_IDLE_SUBS)
                    }
                });
                if recent {
                    continue;
                }
            }
            if k.buf() && r.treg > 0 {
                if skip.is_none_or(Key::buf) {
                    continue;
                }
                held_buf = true
            }
            has_ghost |= r.names.is_some();
            keys.push(*k)
        }
        self.aliases.stats.looks += looks;
        if keys.is_empty() {
            return 0;
        }
        let mut noted = false;
        if has_ghost {
            let gone = Set::default();
            for k in &keys {
                gone.add(self.aliases.map.get(k))
            }
            noted = !self.drop_names(&gone, false).is_empty()
        }
        let n = self.aliases.delete(&keys);
        if held_buf {
            own_epoch()
        } else if !noted {
            own_note(0)
        }
        self.aliases.stats.taken += n as u64;
        n
    }
}
#[unsafe(no_mangle)]
extern "C" fn own_alias_buf_any() -> i32 {
    (BUFFER_N.load(Relaxed) != 0) as i32
}
#[unsafe(no_mangle)]
extern "C" fn own_alias_put_locked(k: *const Key, o: Id, seen: u64) {
    OWNER.data.borrow_mut().aliases.put(
        unsafe { *k },
        o,
        Stamp {
            frame: unsafe { own_hook_frame() },
            sub: seen,
        },
    )
}
#[unsafe(no_mangle)]
extern "C" fn own_alias_del_locked(k: *const Key) -> i32 {
    OWNER.data.borrow_mut().aliases.delete(&[unsafe { *k }]) as i32
}
#[unsafe(no_mangle)]
extern "C" fn own_alias_get_locked(k: *const Key) -> Id {
    returned(OWNER.data.borrow().aliases.map.get(unsafe { &*k }))
}
#[unsafe(no_mangle)]
extern "C" fn own_alias_peek(k: *const Key) -> Id {
    let _guard = lock();
    own_alias_get_locked(k)
}
#[unsafe(no_mangle)]
extern "C" fn own_alias_has_any_locked(k: *const Key, twins: *const u8) -> i32 {
    unsafe { k.as_ref() }
        .is_some_and(|k| k.pool != 0 && OWNER.data.borrow().aliases.find(*k, twins, NIL).is_some())
        as i32
}
#[unsafe(no_mangle)]
extern "C" fn own_alias_has_any(k: *const Key, twins: *const u8) -> i32 {
    let _guard = lock();
    own_alias_has_any_locked(k, twins)
}
#[unsafe(no_mangle)]
extern "C" fn own_alias_overlaps_locked(k: *const Key) -> i32 {
    unsafe { k.as_ref() }.is_some_and(|k| {
        k.pool != 0
            && k.off >= 0
            && OWNER
                .data
                .borrow()
                .aliases
                .span(k.pool, k.off, k.end())
                .any(|x| x != k)
    }) as i32
}
#[unsafe(no_mangle)]
extern "C" fn own_alias_overlaps(k: *const Key) -> i32 {
    let _guard = lock();
    own_alias_overlaps_locked(k)
}
#[unsafe(no_mangle)]
extern "C" fn own_alias_take_over_locked(k: *const Key) -> u32 {
    let k = unsafe { &*k };
    OWNER
        .data
        .borrow_mut()
        .takeover(k.pool, k.off..k.end(), Some(k), NIL, Stamp::now())
}
#[unsafe(no_mangle)]
extern "C" fn own_alias_take_over_range(pool: Ref, lo: i64, hi: i64) -> u32 {
    if pool.is_null() || lo >= hi || ALIAS_N.load(Relaxed) == 0 {
        return 0;
    }
    let _guard = lock();
    OWNER
        .data
        .borrow_mut()
        .takeover(pool as u64, lo..hi, None, NIL, Stamp::now())
}
#[unsafe(no_mangle)]
extern "C" fn own_alias_touch_serial_locked(serial: u64, key: *const Key, twins: *const u8) -> i32 {
    let Some(k) = (unsafe { key.as_ref() }) else {
        return 0;
    };
    let mut d = OWNER.data.borrow_mut();
    let Some(root) = chain(d.live.get(&serial)).last() else {
        return 0;
    };
    if let Some(found) = d.aliases.find(*k, twins, root) {
        d.aliases.mark(&found, Stamp::now());
        return 1;
    }
    0
}
fn resolve_alias(serial: Option<u64>, k: Key, new: Id) -> Id {
    let h = if new.is_null() { NIL } else { heap(new) };
    let _guard = lock();
    let mut d = OWNER.data.borrow_mut();
    let mut o = d.aliases.map.get(&k);
    if !o.is_null() {
        d.aliases.mark(&k, Stamp::now())
    } else if !new.is_null() {
        let now = Stamp::now();
        d.takeover(k.pool, k.off..k.end(), Some(&k), h, now);
        d.aliases.put(k, new, now);
        o = new
    } else {
        return NIL;
    }
    if let Some(key) = serial {
        d.put(key, o)
    }
    returned(o)
}
#[unsafe(no_mangle)]
extern "C" fn own_alias_take(k: u64, a: *const Key) -> Id {
    resolve_alias(Some(k), unsafe { *a }, NIL)
}
#[unsafe(no_mangle)]
extern "C" fn own_alias_publish(k: u64, a: *const Key, o: Id) -> Id {
    resolve_alias(Some(k), unsafe { *a }, o)
}
#[unsafe(no_mangle)]
extern "C" fn own_alias_take_retired(a: *const Key) -> Id {
    resolve_alias(None, unsafe { *a }, NIL)
}
#[unsafe(no_mangle)]
extern "C" fn own_alias_publish_retired(a: *const Key, o: Id) -> Id {
    resolve_alias(None, unsafe { *a }, o)
}
#[unsafe(no_mangle)]
extern "C" fn own_view_put(k: u64, key: *const Key, o: Id) -> i32 {
    let _guard = lock();
    let mut d = OWNER.data.borrow_mut();
    let p = parent(o);
    if p.is_null() || d.aliases.map.get(unsafe { &*key }) != p {
        return 0;
    }
    d.aliases.mark(unsafe { &*key }, Stamp::now());
    d.put(k, o);
    1
}
#[unsafe(no_mangle)]
extern "C" fn own_view_drop_stale(k: u64, view: Id) -> i32 {
    if own_view_is_direct(view) != 0 {
        return 0;
    }
    let _guard = lock();
    let p = parent(view);
    if p.is_null() || own_keeps_locked(view) != 0 || own_keeps_locked(p) != 0 {
        return 0;
    }
    let mut d = OWNER.data.borrow_mut();
    let o = d.live.get(&k);
    if o == view {
        d.live_del(k, false)
    } else if o.is_null() && d.ghost.get(&k) == view {
        d.ghost_del(k, false)
    }
    1
}

#[repr(C)]
struct Range(usize, usize);
#[repr(C)]
struct Swizzle([u8; 4]);
fn rebuild_view(view: Id, from: Id, to: Id) -> Id {
    if !texture(view) || !texture(to) || parent(view) != from {
        return NIL;
    }
    let ty = send!(view,c"textureType";usize);
    let slices = match ty {
        7 => 1,
        5 | 6 => send!(view,c"arrayLength";usize) * 6,
        _ => send!(view,c"arrayLength";usize),
    };
    let levels = Range(
        send!(view,c"parentRelativeLevel";usize),
        send!(view,c"mipmapLevelCount";usize),
    );
    let slices = Range(send!(view,c"parentRelativeSlice";usize), slices);
    let format = send!(view,c"pixelFormat";usize);
    let swizzle = send!(view,c"swizzle";Swizzle);
    let new = send!(to,c"newTextureViewWithPixelFormat:textureType:levels:slices:swizzle:",
        usize=>format,usize=>ty,Range=>levels,Range=>slices,Swizzle=>swizzle;Id);
    if !new.is_null() && own_view_is_direct(view) != 0 {
        own_view_mark_direct(new)
    }
    new
}
#[unsafe(no_mangle)]
extern "C" fn own_rename_locked(from: Id, to: Id, serial: u64) -> i32 {
    let mut state = OWNER.data.borrow_mut();
    let d = &mut *state;
    let mut named = false;
    for (kind, table) in [(LIVE, &mut d.live), (GHOST, &mut d.ghost)] {
        for i in 0..table.0.cap as usize {
            let slot = unsafe { table.0.vals.add(i) };
            let old = unsafe { *slot };
            if old.is_null() {
                continue;
            }
            let new = if old == from {
                retain(to)
            } else {
                rebuild_view(old, from, to)
            };
            if new.is_null() {
                continue;
            }
            let k = unsafe { *table.0.keys.cast::<u64>().add(i) };
            unsafe { *slot = new }
            if kind == GHOST {
                ghost_names(k, old, false)
            }
            attach(new, kind);
            if kind == GHOST {
                ghost_names(k, new, true)
            }
            detach(old, kind, false);
            if old != from {
                unsafe { own_hook_drop(old, 1) }
            }
            named |= k == serial && old == from;
            release(old)
        }
    }
    for pin in d.pins.values_mut() {
        if pin.object == from {
            change_pin(pin, to)
        }
    }
    let map = &mut d.aliases.map;
    for i in 0..map.0.cap as usize {
        let slot = unsafe { map.0.vals.add(i) };
        if unsafe { *slot } == from {
            attach(to, ALIAS);
            unsafe { *slot = retain(to) }
            detach(from, ALIAS, false);
            release(from)
        }
    }
    OWNER.resources.borrow_mut().gone(from);
    named as i32
}
#[unsafe(no_mangle)]
extern "C" fn own_upgrade(from: Id, to: Id, serial: u64, put: Id) -> i32 {
    let _guard = lock();
    let named = own_rename_locked(from, to, serial);
    own_epoch();
    if !put.is_null() && (named == 0 || put != to) {
        OWNER.data.borrow_mut().put(serial, put)
    }
    named
}

#[unsafe(no_mangle)]
extern "C" fn own_pool_finalize_locked(pool: Id, also: Ref) -> u32 {
    let mut d = OWNER.data.borrow_mut();
    let keys: Vec<_> = d
        .aliases
        .pools
        .get(&(pool as u64))
        .into_iter()
        .flat_map(Table::entries)
        .map(|(k, _)| k)
        .collect();
    let gone = Set::default();
    for k in &keys {
        gone.parts(d.aliases.map.get(k))
    }
    for v in values(also) {
        gone.parts(v)
    }
    let mut dropped = 0;
    if let Some(mine) = d.pools.remove(&pool) {
        for v in values(mine.0) {
            let k = v as u64;
            if let Some(t) = d.tex.get_mut(&k) {
                t.1 = NIL
            }
            let o = d.live.get(&k);
            if !o.is_null() {
                gone.parts(o);
                d.live_del(k, false);
                dropped += 1
            }
        }
    }
    dropped += d.drop_names(&gone, true).len() as u64;
    let n = d.aliases.delete(&keys);
    d.aliases.stats.evicted += n as u64;
    d.aliases.stats.pool_entries += dropped;
    if n != 0 {
        own_epoch()
    }
    n
}
fn output(serials: *mut *mut u64, count: *mut u32, keys: &[u64]) {
    unsafe {
        if !count.is_null() {
            *count = 0
        }
        if serials.is_null() {
            return;
        }
        *serials = null_mut();
        if !keys.is_empty() && !count.is_null() {
            let out = malloc(size_of_val(keys)).cast::<u64>();
            if out.is_null() {
                std::process::abort()
            }
            ptr::copy_nonoverlapping(keys.as_ptr(), out, keys.len());
            *serials = out;
            *count = keys.len() as u32
        }
    }
}
#[unsafe(no_mangle)]
extern "C" fn own_pool_unmap_range_locked(
    pool: Ref,
    lo: i64,
    hi: i64,
    serials: *mut *mut u64,
    count: *mut u32,
) -> u32 {
    output(serials, count, &[]);
    let mut d = OWNER.data.borrow_mut();
    if pool.is_null() || lo >= hi || d.aliases.map.0.n == 0 {
        return 0;
    }
    let mut keys = Vec::new();
    let gone = Set::default();
    let mut bump = false;
    for k in d.aliases.span(pool as u64, lo, hi) {
        let o = d.aliases.map.get(k);
        if k.d.flags & SPARSE != 0 && serial_table_holds(o) != 0 {
            continue;
        }
        keys.push(*k);
        bump |= k.buf() && test(o, |r| r.treg > 0);
        gone.parts(o)
    }
    if keys.is_empty() {
        return 0;
    }
    let dropped = d.drop_names(&gone, true);
    let n = d.aliases.delete(&keys);
    d.aliases.stats.evicted += n as u64;
    d.aliases.stats.pool_entries += dropped.len() as u64;
    if bump {
        own_epoch()
    }
    output(serials, count, &dropped);
    n
}
#[unsafe(no_mangle)]
extern "C" fn own_drop_object(o: Id) {
    if o.is_null() {
        return;
    }
    let _guard = lock();
    let mut d = OWNER.data.borrow_mut();
    let gone = Set::default();
    gone.add(o);
    d.drop_names(&gone, true);
    let keys: Vec<_> = d
        .aliases
        .map
        .entries()
        .filter_map(|(k, v)| (v == o).then_some(k))
        .collect();
    let bump = keys.iter().any(Key::buf) && test(o, |r| r.treg > 0);
    d.aliases.delete(&keys);
    if bump {
        own_epoch()
    }
}

type UseFn = extern "C" fn(Id, *mut Usage) -> i32;
#[unsafe(no_mangle)]
extern "C" fn own_alias_dead_locked(
    now: u32,
    idle: u32,
    alias_idle: u32,
    use_of: UseFn,
    max: u32,
    serials: *mut *mut u64,
    count: *mut u32,
) -> Dead {
    let mut stats = Dead::default();
    output(serials, count, &[]);
    let stamp = Stamp::now();
    let mut keys = Vec::new();
    let dead = Set::default();
    {
        let d = OWNER.data.borrow();
        let pinned: HashSet<_> = d.pins.values().flat_map(|p| chain(p.object)).collect();
        for (k, o) in d.aliases.map.entries() {
            if k.buf() {
                continue;
            }
            // Ask about every non-buffer entry even after the budget runs out.
            let mut u = Usage::default();
            if use_of(o, &mut u) == 0
                || keys.len() >= max as usize
                || u.used == 0
                || now < u.used
                || now - u.used < idle
            {
                continue;
            }
            if u.unheld_only != 0 && test(o, |r| r.count.holds[LIVE] > 0 || r.treg > 0) {
                continue;
            }
            if d.aliases.recent(&k, stamp, alias_idle, ALIAS_IDLE_SUBS) {
                continue;
            }
            let over = d.aliases.span(k.pool, k.off, k.end()).any(|x| {
                if x.buf() {
                    return false;
                }
                let v = d.aliases.map.get(x);
                let mut other = Usage::default();
                v != o
                    && use_of(v, &mut other) != 0
                    && other.write > u.used
                    && (u.shared.is_null() || u.shared != other.shared)
            });
            if !over {
                continue;
            }
            if pinned.contains(&o) {
                stats.pinned += 1;
                continue;
            }
            keys.push(k);
            dead.add(o);
        }
    }
    if !keys.is_empty() {
        let mut d = OWNER.data.borrow_mut();
        let dropped = d.drop_names(&dead, true);
        for k in &keys {
            let o = d.aliases.map.get(k);
            stats.bytes += property!(o,c"allocatedSize";u64)
        }
        stats.n = d.aliases.delete(&keys);
        stats.serials = dropped.len() as u32;
        output(serials, count, &dropped)
    }
    stats
}
#[unsafe(no_mangle)]
extern "C" fn own_alias_trim_buf_locked(frames: u32, subs: u32, max: u32) -> u32 {
    let mut d = OWNER.data.borrow_mut();
    let a = &mut d.aliases;
    if a.buffers == 0 || max == 0 {
        return 0;
    }
    let now = Stamp::now();
    let keys: Vec<_> = a
        .map
        .entries()
        .filter_map(|(k, o)| {
            (k.buf()
                && !test(o, |r| r.count.entry() || r.count.pins > 0 || r.treg > 0)
                && !a.recent(&k, now, frames, subs))
            .then_some(k)
        })
        .take(max as usize)
        .collect();
    a.delete(&keys)
}
#[unsafe(no_mangle)]
extern "C" fn own_alias_unheld_locked() -> Unheld {
    let d = OWNER.data.borrow();
    let mut s = Unheld::default();
    let now = unsafe { own_hook_submission() } as u32;
    let mut heaps = HashSet::new();
    let mut writable_heaps = HashSet::new();
    let mut sized = HashSet::new();
    for (k, o) in d.aliases.map.entries() {
        if test(o, |r| r.count.entry() || r.count.pins > 0 || r.treg > 0) {
            continue;
        }
        s.entries += 1;
        let stamp = d.aliases.seen.get(&k);
        if !stamp.is_null() {
            let idle = now.wrapping_sub(stamp as u32);
            if idle < 0x80000000 {
                s.oldest_idle = s.oldest_idle.max(idle as u64)
            }
        }
        if !property!(o,c"buffer";Id).is_null() {
            s.buf_entries += 1;
            continue;
        }
        let sparse = property!(o,c"isSparse";bool);
        let heap = if sparse { NIL } else { property!(o,c"heap";Id) };
        let writable = property!(o,c"usage";u64) & 6 != 0;
        if !heap.is_null() {
            s.heap_entries += 1;
            let mut bytes = send!(heap,c"allocatedSize";u64);
            if bytes == 0 {
                bytes = send!(heap,c"size";u64)
            }
            if heaps.insert(heap) {
                s.heaps += 1;
                s.bytes += bytes;
                s.heap_bytes += bytes
            }
            if writable && writable_heaps.insert(heap) {
                s.writable_bytes += bytes
            }
        } else {
            if sparse {
                s.sparse_entries += 1
            } else {
                s.plain_entries += 1
            }
            if !sized.insert(o) {
                continue;
            }
            let bytes = property!(o,c"allocatedSize";u64);
            s.bytes += bytes;
            if sparse {
                s.sparse_bytes += bytes
            } else {
                s.plain_bytes += bytes
            }
            if writable {
                s.writable_bytes += bytes
            }
        }
    }
    s
}
#[unsafe(no_mangle)]
extern "C" fn own_alias_stats_locked() -> AliasStats {
    let d = OWNER.data.borrow();
    let a = &d.aliases;
    AliasStats {
        n: a.map.0.n,
        cap: a.map.0.cap,
        cells: a.cells.len() as u32,
        ..a.stats
    }
}
#[unsafe(no_mangle)]
extern "C" fn own_stats_locked() -> Stats {
    let d = OWNER.data.borrow();
    Stats {
        live: d.live.0.n,
        live_cap: d.live.0.cap,
        ghost: d.ghost.0.n,
        retire_wait: OWNER.resources.borrow().waiting,
        ghost_puts: d.puts,
    }
}
#[unsafe(no_mangle)]
extern "C" fn own_alias_at_locked(pool: Ref, off: i64, block: *const Block) {
    let d = OWNER.data.borrow();
    if let Some(cell) = d.aliases.cells.get(&(pool as u64, off >> 16)) {
        for (k, _) in cell {
            if k.off == off {
                invoke!(block,*const Key=>k,Id=>d.aliases.map.get(k);())
            }
        }
    }
}
#[unsafe(no_mangle)]
extern "C" fn own_alias_each_locked(block: *const Block) {
    for (k, o) in OWNER.data.borrow().aliases.map.entries() {
        invoke!(block,*const Key=>&k,Id=>o;())
    }
}
#[unsafe(no_mangle)]
extern "C" fn own_ghost_each_locked(block: *const Block) {
    for (k, o) in OWNER.data.borrow().ghost.entries() {
        invoke!(block,u64=>k,Id=>o;())
    }
}
#[unsafe(no_mangle)]
extern "C" fn own_each_locked(block: *const Block) {
    let d = OWNER.data.borrow();
    for (j, t) in [(0, &d.live), (1, &d.ghost)] {
        for (k, o) in t.entries() {
            invoke!(block,u64=>k,Id=>o,i32=>j;())
        }
    }
}
#[unsafe(no_mangle)]
extern "C" fn own_drop_where_locked(gone: *const Block, each: *const Block) -> u32 {
    let mut n = 0;
    for ghost in [false, true] {
        let keys: Vec<_> = {
            let d = OWNER.data.borrow();
            let t = if ghost { &d.ghost } else { &d.live };
            t.entries()
                .filter_map(|(k, o)| (invoke!(gone,Id=>o;i32) != 0).then_some(k))
                .collect()
        };
        for k in keys {
            if ghost {
                OWNER.data.borrow_mut().ghost_del(k, false)
            } else {
                OWNER.data.borrow_mut().live_del(k, false)
            }
            if !each.is_null() {
                invoke!(each,u64=>k;())
            }
            n += 1;
        }
    }
    n
}

// Immutable program snapshots live to host teardown. Slabs keep addresses
// stable when the index grows. A cache hit needs one acquire load.
#[derive(Default)]
struct Programs {
    slabs: Vec<Vec<Program>>,
    index: HashMap<u64, usize>,
}
impl Programs {
    fn copy(&mut self, p: Program) -> *mut Program {
        if self.slabs.last().is_none_or(|v| v.len() == 256) {
            self.slabs.push(Vec::with_capacity(256))
        }
        let slab = self.slabs.last_mut().unwrap();
        slab.push(p);
        // Never form a mutable slice over earlier entries while readers
        // can still hold pointers to them.
        unsafe { slab.as_mut_ptr().add(slab.len() - 1) }
    }
}
static PROGRAMS: LazyLock<Mutex<Programs>> = LazyLock::new(Mutex::default);
static CACHE: [AtomicPtr<Program>; 4096] = [const { AtomicPtr::new(null_mut()) }; 4096];
fn slot(k: u64) -> &'static AtomicPtr<Program> {
    &CACHE[(k.wrapping_mul(0x9e3779b97f4a7c15) >> 52) as usize]
}
#[unsafe(no_mangle)]
extern "C" fn own_prog_record(p: *const Program) -> *const Program {
    static ZERO: Program = Program::ZERO;
    static EMPTY: Program = Program {
        magic: u32::from_le_bytes(*b"PROG"),
        ..Program::ZERO
    };
    let Some(p) = (unsafe { p.as_ref() }) else {
        return ptr::null();
    };
    let k = p.serial;
    if k == 0 {
        if p.same(&EMPTY) {
            return &EMPTY;
        }
        if p.same(&ZERO) {
            return &ZERO;
        }
        return PROGRAMS.lock().unwrap().copy(*p);
    }
    let cache = slot(k);
    let cached = cache.load(Acquire);
    if let Some(c) = unsafe { cached.as_ref() }
        && c.serial == k
        && c.stages == p.stages
        && c.magic == p.magic
    {
        return cached;
    }
    let mut records = PROGRAMS.lock().unwrap();
    let copy = if let Some(&address) = records.index.get(&k) {
        let have = address as *mut Program;
        if !unsafe { &*have }.same(p) {
            return records.copy(*p);
        }
        have
    } else {
        let copy = records.copy(*p);
        records.index.insert(k, copy as usize);
        copy
    };
    cache.store(copy, Release);
    copy
}
#[unsafe(no_mangle)]
extern "C" fn own_prog_find(k: u64) -> *const Program {
    if k == 0 {
        return ptr::null();
    }
    let p = slot(k).load(Acquire);
    if !p.is_null() && unsafe { (*p).serial } == k {
        return p;
    }
    PROGRAMS
        .lock()
        .unwrap()
        .index
        .get(&k)
        .copied()
        .unwrap_or_default() as *const Program
}
#[derive(Default)]
struct ProgramPins {
    refs: HashMap<u64, u32>,
    retired: HashSet<u64>,
}
static PROGRAM_PINS: LazyLock<Mutex<ProgramPins>> = LazyLock::new(Mutex::default);
static RETIRED: AtomicU32 = AtomicU32::new(0);
#[unsafe(no_mangle)]
extern "C" fn own_prog_pin(k: u64) {
    *PROGRAM_PINS.lock().unwrap().refs.entry(k).or_default() += 1
}
#[unsafe(no_mangle)]
extern "C" fn mtl_prog_release(p: *mut Program) {
    let k = unsafe { (*p).serial };
    if k == 0 {
        return;
    }
    let mut pins = PROGRAM_PINS.lock().unwrap();
    if pins.retired.insert(k) {
        RETIRED.fetch_add(1, Relaxed);
    }
    if !pins.refs.contains_key(&k) {
        drop(pins);
        prog_serial_del(k)
    }
}
#[unsafe(no_mangle)]
extern "C" fn mtl_prog_unpin(p: *mut Program) {
    let k = unsafe { (*p).serial };
    let mut pins = PROGRAM_PINS.lock().unwrap();
    if let Some(n) = pins.refs.get_mut(&k) {
        *n -= 1;
        if *n == 0 {
            pins.refs.remove(&k);
            if pins.retired.contains(&k) {
                drop(pins);
                prog_serial_del(k)
            }
        }
    }
}

// Rebuild expected ownership independently of the mutation paths. Also
// cross-check both directions of every secondary index.
fn check(d: &Data, res: &Resources) -> Result<(), String> {
    let mut want = HashMap::<Id, Counts>::new();
    let mut names = 0;
    let mut record = |o: Id, kind: usize, pin: bool| {
        if o.is_null() {
            return;
        }
        let c = want.entry(o).or_default();
        c.pins += pin as u32;
        c.direct += 1;
        c.shared += (kind == ALIAS) as u32;
        objects(o, |v| want.entry(v).or_default().holds[kind] += 1);
    };
    for (_, o) in d.live.entries() {
        record(o, LIVE, false)
    }
    for p in d.pins.values() {
        record(p.object, LIVE, true)
    }
    for (k, o) in d.ghost.entries() {
        record(o, GHOST, false);
        for v in chain(o) {
            if !res
                .map
                .get(&v)
                .and_then(|r| r.names.as_ref())
                .is_some_and(|set| set.has(k as Id))
            {
                return Err(format!("ghost serial {k} missing under {v:p}"));
            }
            names += 1;
        }
    }
    let mut cells = 0;
    let mut buffers = 0;
    let a = &d.aliases;
    for (k, o) in a.map.entries() {
        record(o, ALIAS, false);
        buffers += k.buf() as u32;
        if a.pools
            .get(&k.pool)
            .is_none_or(|pool| pool.get(&k).is_null())
        {
            return Err("missing alias pool key".into());
        }
        let end = k.end();
        for cell in k.cells(end) {
            if !a.cells.get(&cell).is_some_and(|v| v.contains(&(k, end))) {
                return Err(format!("alias missing from cell {cell:?}"));
            }
            cells += 1;
        }
    }
    if a.cells.values().map(Vec::len).sum::<usize>() != cells
        || a.pools.values().any(|m| m.0.n == 0)
        || a.pools.values().map(|m| m.0.n).sum::<u32>() != a.map.0.n
        || a.seen.entries().any(|(k, _)| a.map.get(&k).is_null())
        || buffers != a.buffers
        || buffers != BUFFER_N.load(Relaxed)
        || a.map.0.n != ALIAS_N.load(Relaxed)
    {
        return Err("sharing table index or count mismatch".into());
    }
    let mut waiting = 0;
    let mut indexed = 0;
    for (&o, r) in &res.map {
        if r.empty() || r.count != want.remove(&o).unwrap_or_default() {
            return Err(format!("ownership count mismatch for {o:p}"));
        }
        if r.waiting {
            if !r.count.held() || r.count.shared != 0 {
                return Err(format!("invalid retirement for {o:p}"));
            }
            waiting += 1;
        }
        if let Some(set) = &r.names {
            if set.len() == 0 {
                return Err("empty ghost index".into());
            }
            indexed += set.len();
        }
    }
    if !want.is_empty() || names != indexed || waiting != res.waiting {
        return Err("resource index count mismatch".into());
    }
    let mut next = d.lru.head;
    let mut prev = None;
    let mut stamp = Stamp::default();
    let mut n = 0;
    while let Some(k) = next {
        let p = d.lru.places.get(&k).ok_or("ghost use missing")?;
        n += 1;
        if n > d.ghost.0.n
            || p.prev != prev
            || d.ghost.get(&k).is_null()
            || stamp.frame > p.when.frame
            || stamp.sub > p.when.sub
        {
            return Err(format!("invalid ghost LRU link or date at {k}"));
        }
        prev = Some(k);
        next = p.next;
        stamp = p.when
    }
    if n != d.ghost.0.n
        || prev != d.lru.tail
        || n as usize != d.lru.places.len()
        || n != GHOST_N.load(Relaxed)
    {
        return Err("ghost LRU size mismatch".into());
    }
    let mut in_pools = 0;
    for (&k, &(_, pool)) in &d.tex {
        if pool.is_null() {
            continue;
        }
        if !d.pools.get(&pool).is_some_and(|s| s.has(k as Id)) {
            return Err(format!("texture {k} missing from pool"));
        }
        in_pools += 1
    }
    if d.pools.values().any(|s| s.len() == 0)
        || d.pools.values().map(Set::len).sum::<usize>() != in_pools
    {
        return Err("pool index size mismatch".into());
    }
    Ok(())
}
#[unsafe(no_mangle)]
extern "C" fn own_check_locked(why: *mut c_char, len: usize) -> i32 {
    if let Err(e) = check(&OWNER.data.borrow(), &OWNER.resources.borrow()) {
        if len != 0 && !why.is_null() {
            let n = e.len().min(len - 1);
            unsafe {
                ptr::copy_nonoverlapping(e.as_ptr(), why.cast(), n);
                *why.add(n) = 0
            }
        }
        return 0;
    }
    1
}
#[unsafe(no_mangle)]
extern "C" fn own_teardown() {
    {
        let _guard = lock();
        let mut d = OWNER.data.borrow_mut();
        d.live.clear_objects();
        d.ghost.clear_objects();
        d.aliases.map.clear_objects();
        for (_, pin) in d.pins.drain() {
            release(pin.object)
        }
        // The underlying NVN maps keep their high-water capacities.
        let mut empty = Data {
            live: core::mem::take(&mut d.live),
            ghost: core::mem::take(&mut d.ghost),
            ..Data::default()
        };
        empty.aliases.map = core::mem::take(&mut d.aliases.map);
        *d = empty;
        for (o, r) in OWNER.resources.take().map {
            if r.waiting {
                release(o)
            }
        }
        d.aliases.publish_counts();
        GHOST_N.store(0, Relaxed);
        let mut notes = NOTES.lock().unwrap();
        notes.fill(Note(0, 0, 0));
        g_ser_gen.store(1, SeqCst)
    }
    {
        let mut pins = PROGRAM_PINS.lock().unwrap();
        *pins = ProgramPins::default();
        RETIRED.store(0, Relaxed)
    }
    let mut records = PROGRAMS.lock().unwrap();
    for slot in &CACHE {
        slot.store(null_mut(), Relaxed)
    }
    *records = Programs::default()
}
