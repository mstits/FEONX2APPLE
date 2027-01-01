// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Vulkan render pass planning for the Metal replay loop. The queue mutex
//! serializes replay. The current command, framebuffers, pipeline and descriptor
//! sets keep borrowed textures alive until the host applies the attachment plan.
//! Never write an ARC slot here, including when changing a deferred resolve.

use std::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr::{self, null, null_mut},
    sync::OnceLock,
};

type Handle = *mut c_void;
type Input = *const c_void;
type Opaque<const N: usize> = MaybeUninit<[u8; N]>;
type Clear = MaybeUninit<[u32; 4]>;

const DEPTH: usize = 8;
const STENCIL: usize = 9;
const LOAD_CLEAR: u32 = 1;
const STORE_DONT_CARE: u32 = 1;
const STORE: usize = 1;
const RESOLVE: usize = 2;
const STORE_RESOLVE: usize = 3;

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Extent {
    pub(crate) width: u32,
    pub(crate) height: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Rect {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) size: Extent,
}

impl Rect {
    fn end(self) -> (i64, i64) {
        (
            self.x as i64 + self.size.width as i64,
            self.y as i64 + self.size.height as i64,
        )
    }

    fn covers(self, texture: Handle, extent: Extent) -> bool {
        let (right, bottom) = self.end();
        texture.is_null()
            || (self.x <= 0
                && self.y <= 0
                && right >= extent.width.max(1) as i64
                && bottom >= extent.height.max(1) as i64)
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_vk_pass_clip(
    rect: Rect,
    w: u32,
    h: u32,
    out: *mut [usize; 4],
) -> i32 {
    let (x, y) = (rect.x.max(0) as i64, rect.y.max(0) as i64);
    let (right, bottom) = rect.end();
    let (width, height) = (right.min(w as i64) - x, bottom.min(h as i64) - y);
    if width <= 0 || height <= 0 {
        return 0;
    }
    unsafe { out.write([x as usize, y as usize, width as usize, height as usize]) };
    1
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn feo_vk_pass_keep(action: usize) -> usize {
    // A split encoder can still be the last one if the pass never draws again.
    match action {
        RESOLVE | STORE_RESOLVE => STORE_RESOLVE,
        _ => STORE,
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_vk_pass_sets_state(op: u32) -> i32 {
    // Pipeline, sets, vertex/index buffers, viewport/scissor, push constants,
    // stencil, dynamic state and the extended dynamic-state commands.
    matches!(op, 4..=9 | 14 | 22 | 24 | 35..=37) as i32
}

#[repr(C)]
struct QueryWrite {
    pool: Handle,
    index: u32,
    slot: u32,
    kind: u8,
}

#[repr(C)]
struct Submission {
    counters: Opaque<44>,
    count: u32,
    capacity: u32,
    writes: *mut QueryWrite,
}

unsafe extern "C" {
    fn realloc(ptr: Handle, bytes: usize) -> Handle;
    fn feo_vk_pass_oom() -> !;
    fn getenv(name: *const c_char) -> *mut c_char;
    fn atoi(text: *const c_char) -> i32;
    fn feo_vk_fmt_of(format: u32) -> Input;
    fn feo_vk_fmt_has_depth(format: Input) -> i32;
    fn feo_vk_fmt_has_stencil(format: Input) -> i32;
}

unsafe extern "C-unwind" {
    fn feo_vk_pass_extent(texture: Handle) -> Extent;
    fn feo_vk_pass_stencil_view(texture: Handle) -> i32;
    fn feo_vk_pass_root(texture: Handle) -> Handle;
    fn feo_vk_pass_linear(texture: Handle) -> i32;
    fn feo_vk_pass_same(a: Handle, b: Handle) -> i32;
    fn feo_vk_pass_texture(s: *mut Replay, slot: u32) -> Handle;
    fn feo_vk_pass_resolving(s: *mut Replay, slot: u32) -> i32;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_pass_query(
    s: *mut Submission,
    pool: Handle,
    index: u32,
    slot: u32,
    kind: u8,
) {
    unsafe {
        if (*s).count == (*s).capacity {
            let cap = if (*s).capacity == 0 {
                16
            } else {
                (*s).capacity
                    .checked_mul(2)
                    .unwrap_or_else(|| feo_vk_pass_oom())
            };
            let writes = realloc((*s).writes.cast(), cap as usize * size_of::<QueryWrite>());
            if writes.is_null() {
                feo_vk_pass_oom();
            }
            (*s).writes = writes.cast();
            (*s).capacity = cap;
        }
        (*s).writes.add((*s).count as usize).write(QueryWrite {
            pool,
            index,
            slot,
            kind,
        });
        (*s).count += 1;
    }
}

#[repr(C)]
struct Replay {
    cb: Handle,
    encoder: Handle,
    commands: Opaque<104>,
    width: u32,
    height: u32,
    layers: u32,
    depth_state: Opaque<12>,
    sets: [ReplaySet; 8],
    bindings: Opaque<3480>,
    descriptor: Handle,
    formats: [Input; 8],
    stores: [usize; 10],
    cut: i32,
    area: Rect,
    deferred: [Handle; 8],
    held: i32,
    joined: i32,
    check: i32,
    stored: i32,
    roots: [Handle; 10],
    nroots: u32,
    query: Handle,
}

#[repr(C)]
struct View {
    texture: Handle,
    image: *const Handle, // The first field of VkImage is its texture.
    format: u32,
}

#[repr(C)]
struct Attachment {
    format: u32,
    load: u32,
    stencil_load: u32,
    store: u32,
    stencil_store: u32,
}

#[repr(C)]
struct RenderPass {
    count: u32,
    colors: u32,
    attachments: [Attachment; 16],
    color: [i32; 8],
    resolve: [i32; 8],
    depth: i32,
}

#[repr(C)]
struct Framebuffer {
    count: u32,
    width: u32,
    height: u32,
    layers: u32,
    views: [*const View; 16],
}

#[repr(C)]
struct Begin {
    pass: *const RenderPass,
    framebuffer: *const Framebuffer,
    area: Rect,
    count: u32,
    clears: [Clear; 0],
}

#[repr(C)]
struct DynamicAttachment {
    view: *const View,
    // vk_record copies ignored fields without requiring initialized bits.
    resolve: MaybeUninit<*const View>,
    resolve_mode: MaybeUninit<u32>,
    load: MaybeUninit<u32>,
    store: MaybeUninit<u32>,
    clear: Clear,
}

#[repr(C)]
struct Rendering {
    flags: u32,
    area: Rect,
    layers: u32,
    colors: u32,
    depth: i32,
    stencil: i32,
    attachments: [DynamicAttachment; 10],
}

#[repr(C)]
pub(crate) struct Slot {
    pub(crate) texture: Handle,
    pub(crate) resolve: Handle,
    pub(crate) clear: *const Clear,
    pub(crate) filter: u32,
    pub(crate) deferred: u32,
}

#[repr(C)]
pub(crate) struct Partial {
    pub(crate) aspects: u32,
    pub(crate) index: u32,
    pub(crate) value: Clear,
}

#[repr(C)]
pub(crate) struct Plan {
    pub(crate) slots: [Slot; 10],
    pub(crate) mask: u32,
    pub(crate) explicit_size: u32,
    pub(crate) array_length: u32,
    pub(crate) unsupported: u32,
    pub(crate) count: u32,
    pub(crate) clears: [Partial; 10],
}

fn store(op: u32, full: bool) -> usize {
    if full && op == STORE_DONT_CARE {
        0
    } else {
        STORE
    }
}

struct Target {
    texture: Handle,
    full: bool,
    clear: *const Clear,
    store: u32,
    resolve: Option<(Handle, u32)>,
}

impl Plan {
    // A partially covered attachment must load and store the surrounding
    // pixels. Clear just the requested rectangle with a separate encoder.
    unsafe fn partial(&mut self, aspects: u32, index: usize, value: *const Clear) {
        unsafe {
            let out = &mut self.clears[self.count as usize];
            out.aspects = aspects;
            out.index = index as u32;
            // Depth/stencil initializes only the first eight bytes of the union.
            ptr::copy_nonoverlapping(
                value.cast::<MaybeUninit<u8>>(),
                (&raw mut out.value).cast(),
                if aspects == 1 { 16 } else { 8 },
            );
            self.count += 1;
        }
    }

    // A DONT_CARE load also preserves the previous contents on this driver.
    // Only an explicit full clear permits a Metal load action other than Load.
    unsafe fn attach(&mut self, s: *mut Replay, slot: usize, target: Target) -> bool {
        unsafe {
            self.mask |= 1 << slot;
            let a = &mut self.slots[slot];
            a.texture = target.texture;
            if target.full {
                a.clear = target.clear;
            }
            let mut action = store(target.store, target.full);
            if let Some((resolve, mode)) = target.resolve {
                if slot == STENCIL {
                    self.unsupported |= 2;
                } else if target.full && (*s).area.covers(resolve, feo_vk_pass_extent(resolve)) {
                    a.resolve = resolve;
                    if slot == DEPTH {
                        a.filter = match mode {
                            4 => 1,
                            8 => 2,
                            _ => 0,
                        };
                    }
                    action = if target.store == STORE_DONT_CARE {
                        RESOLVE
                    } else {
                        STORE_RESOLVE
                    };
                } else if slot == DEPTH {
                    self.unsupported |= 1;
                } else {
                    a.resolve = resolve;
                    a.deferred = 1;
                    action = STORE;
                }
            }
            (*s).stores[slot] = action;
            !target.full && !target.clear.is_null()
        }
    }
}

unsafe fn include_target(s: *mut Replay, texture: Handle) -> bool {
    unsafe {
        let size = feo_vk_pass_extent(texture);
        (*s).width = (*s).width.min(size.width);
        (*s).height = (*s).height.min(size.height);
        (*s).layers == 1 && (*s).area.covers(texture, size)
    }
}

unsafe fn classic(s: *mut Replay, cmd: *const Begin, plan: &mut Plan) {
    unsafe {
        let rp = &*(*cmd).pass;
        let fb = &*(*cmd).framebuffer;
        (*s).area = (*cmd).area;
        (*s).width = fb.width;
        (*s).height = fb.height;
        (*s).layers = fb.layers;
        plan.explicit_size = (rp.colors == 0 && rp.depth < 0) as u32;
        let clear = |i: usize, load| {
            if load == LOAD_CLEAR && i < (*cmd).count as usize {
                (&raw const (*cmd).clears).cast::<Clear>().add(i)
            } else {
                null()
            }
        };
        for slot in 0..rp.colors as usize {
            let i = rp.color[slot] as usize;
            if i >= fb.count as usize {
                continue;
            }
            let a = &rp.attachments[i];
            let texture = (*fb.views[i]).texture;
            let full = include_target(s, texture);
            (*s).formats[slot] = feo_vk_fmt_of(a.format);
            let r = rp.resolve[slot] as usize;
            let resolve = (r < fb.count as usize).then(|| ((*fb.views[r]).texture, 0));
            let value = clear(i, a.load);
            if plan.attach(
                s,
                slot,
                Target {
                    texture,
                    full,
                    clear: value,
                    store: a.store,
                    resolve,
                },
            ) {
                plan.partial(1, slot, value);
            }
        }
        let i = rp.depth as usize;
        if i >= fb.count as usize {
            return;
        }
        let a = &rp.attachments[i];
        let format = feo_vk_fmt_of(a.format);
        let texture = (*fb.views[i]).texture;
        let full = include_target(s, texture);
        let mut aspects = 0;
        for (slot, enabled, load, store, mask) in [
            (DEPTH, feo_vk_fmt_has_depth(format), a.load, a.store, 2),
            (
                STENCIL,
                feo_vk_fmt_has_stencil(format),
                a.stencil_load,
                a.stencil_store,
                4,
            ),
        ] {
            if enabled != 0
                && plan.attach(
                    s,
                    slot,
                    Target {
                        texture,
                        full,
                        clear: clear(i, load),
                        store,
                        resolve: None,
                    },
                )
            {
                aspects |= mask;
            }
        }
        if aspects != 0 {
            plan.partial(aspects, 0, clear(i, LOAD_CLEAR));
        }
    }
}

unsafe fn dynamic(s: *mut Replay, cmd: &Rendering, plan: &mut Plan) {
    unsafe {
        (*s).area = cmd.area;
        (*s).width = u32::MAX;
        (*s).height = u32::MAX;
        (*s).layers = cmd.layers;
        (*s).formats = [null(); 8];
        let suspending = cmd.flags & 2 != 0;
        let resuming = cmd.flags & 4 != 0;
        for (slot, a) in cmd.attachments.iter().enumerate() {
            let enabled = match slot {
                DEPTH => cmd.depth != 0,
                STENCIL => cmd.stencil != 0,
                _ => slot < cmd.colors as usize,
            };
            if !enabled || a.view.is_null() {
                continue;
            }
            let view = &*a.view;
            let mut texture = view.texture;
            if texture.is_null() {
                continue;
            }
            let format = feo_vk_fmt_of(view.format);
            match slot {
                DEPTH if feo_vk_fmt_has_depth(format) == 0 => continue,
                DEPTH => (),
                STENCIL => {
                    if feo_vk_fmt_has_stencil(format) == 0 {
                        continue;
                    }
                    if feo_vk_pass_stencil_view(texture) != 0 {
                        let d = cmd.attachments[DEPTH].view;
                        if cmd.depth != 0
                            && !d.is_null()
                            && (*d).image == view.image
                            && !(*d).texture.is_null()
                        {
                            texture = (*d).texture;
                        } else if !view.image.is_null() && !(*view.image).is_null() {
                            texture = *view.image;
                        }
                    }
                }
                _ => (*s).formats[slot] = format,
            }
            let full = include_target(s, texture);
            let mode = if suspending {
                0
            } else {
                a.resolve_mode.assume_init()
            };
            let resolve = if mode == 0 {
                None
            } else {
                a.resolve
                    .assume_init()
                    .as_ref()
                    .filter(|v| !v.texture.is_null())
                    .map(|v| (v.texture, mode))
            };
            let target = Target {
                texture,
                full,
                clear: if !resuming && a.load.assume_init() == LOAD_CLEAR {
                    &a.clear
                } else {
                    null()
                },
                store: if suspending || !full {
                    0
                } else {
                    a.store.assume_init()
                },
                resolve,
            };
            if plan.attach(s, slot, target) {
                let (mask, index) = match slot {
                    DEPTH => (2, 0),
                    STENCIL => (4, 0),
                    _ => (1, slot),
                };
                plan.partial(mask, index, &a.clear);
            }
        }
        if plan.mask == 0 {
            let dimension =
                |offset: i32, size: u32| (offset.max(0) as u32).wrapping_add(size).max(1);
            (*s).width = dimension(cmd.area.x, cmd.area.size.width);
            (*s).height = dimension(cmd.area.y, cmd.area.size.height);
            plan.explicit_size = 1;
        }
        if cmd.layers > 1 {
            plan.array_length = cmd.layers;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_pass_plan(
    s: *mut Replay,
    command: Input,
    rendering: i32,
    plan: *mut Plan,
) {
    unsafe {
        (*s).cut = 0;
        if rendering != 0 {
            dynamic(s, &*command.cast(), &mut *plan);
        } else {
            classic(s, command.cast(), &mut *plan);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_pass_hold(s: *mut Replay) -> i32 {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    unsafe {
        let on = *ENABLED.get_or_init(|| {
            let e = getenv(c"DM_VK_PASS_JOIN".as_ptr());
            e.is_null() || atoi(e) != 0
        });
        if !on
            || (*s).encoder.is_null()
            || (*s).stored != 0
            || !(*s).query.is_null()
            || (*s).layers != 1
            || feo_vk_pass_resolving(s, DEPTH as u32) != 0
        {
            return 0;
        }
        for i in 0..8 {
            if !(*s).deferred[i].is_null() || feo_vk_pass_resolving(s, i as u32) != 0 {
                return 0;
            }
        }
        1
    }
}

// Validate every attachment before committing any state to the live encoder.
// Texture views can share the same level and slice of one root texture.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_pass_join(s: *mut Replay, cmd: *const Begin) -> i32 {
    unsafe {
        let fb = &*(*cmd).framebuffer;
        if fb.layers != 1 {
            return 0;
        }
        let rp = &*(*cmd).pass;
        let mut stores = (*s).stores;
        let mut roots = [null_mut(); 10];
        let mut count = 0;
        let mut width = fb.width;
        let mut height = fb.height;
        let area = (*cmd).area;
        let mut add = |texture| {
            let size = feo_vk_pass_extent(texture);
            width = width.min(size.width);
            height = height.min(size.height);
            roots[count] = feo_vk_pass_root(texture);
            count += 1;
            area.covers(texture, size)
        };
        for (slot, action) in stores[..8].iter_mut().enumerate() {
            let index = rp.color[slot] as usize;
            let texture = if slot < rp.colors as usize && index < fb.count as usize {
                (*fb.views[index]).texture
            } else {
                null_mut()
            };
            let old = feo_vk_pass_texture(s, slot as u32);
            if texture.is_null() && old.is_null() {
                continue;
            }
            if texture.is_null()
                || old.is_null()
                || (texture != old && feo_vk_pass_same(texture, old) == 0)
            {
                return 0;
            }
            let a = &rp.attachments[index];
            if a.load == LOAD_CLEAR
                || rp.resolve[slot] >= 0
                || feo_vk_fmt_of(a.format) != (*s).formats[slot]
            {
                return 0;
            }
            *action = store(a.store, add(texture));
        }
        let depth = feo_vk_pass_texture(s, DEPTH as u32);
        let stencil = feo_vk_pass_texture(s, STENCIL as u32);
        let i = rp.depth as usize;
        if i < fb.count as usize {
            let a = &rp.attachments[i];
            let format = feo_vk_fmt_of(a.format);
            let texture = (*fb.views[i]).texture;
            let has_depth = !format.is_null() && feo_vk_fmt_has_depth(format) != 0;
            let has_stencil = !format.is_null() && feo_vk_fmt_has_stencil(format) != 0;
            if has_depth == depth.is_null()
                || has_stencil == stencil.is_null()
                || (has_depth && (a.load == LOAD_CLEAR || feo_vk_pass_same(texture, depth) == 0))
                || (has_stencil
                    && (a.stencil_load == LOAD_CLEAR || feo_vk_pass_same(texture, stencil) == 0))
            {
                return 0;
            }
            if !texture.is_null() {
                let full = add(texture);
                stores[DEPTH] = store(a.store, full);
                stores[STENCIL] = store(a.stencil_store, full);
            }
        } else if !depth.is_null() || !stencil.is_null() {
            return 0;
        }
        // Linear images can also be read through the underlying buffer.
        if count == 0
            || width != (*s).width
            || height != (*s).height
            || roots[..count]
                .iter()
                .any(|&root| feo_vk_pass_linear(root) != 0)
        {
            return 0;
        }
        ptr::copy_nonoverlapping(roots.as_ptr(), (&raw mut (*s).roots).cast(), count);
        (*s).stores = stores;
        (*s).nroots = count as u32;
        (*s).area = area;
        (*s).joined = 1;
        (*s).check = 1;
        1
    }
}

#[repr(C)]
struct ReplaySet {
    set: *const DescriptorSet,
    compat: u64,
    offsets: [u32; 16],
}

#[repr(C)]
struct DescriptorSet {
    layout: *const Layout,
    pool: Handle,
    prev: Handle,
    next: Handle,
    data: *const Descriptor,
}

#[repr(C)]
struct Descriptor {
    buffer: Handle,
    offset: u64,
    texture: Handle,
    sampler: Handle,
}

#[repr(C)]
struct Layout {
    header: Opaque<32>,
    bindings: [Binding; 64],
    index: [i8; 128],
}

#[repr(C)]
struct Binding {
    binding: u32,
    count: u32,
    base: u32,
    kind: u32,
    stages: u32,
    dynamic: i32,
    immutable: i32,
}

#[repr(C)]
struct Pipeline {
    states: Opaque<16>,
    vertex: *const Shader,
    fragment: *const Shader,
    buffers: Opaque<152>,
    control: *const Shader,
    evaluation: *const Shader,
    geometry: *const Shader,
    sizes: Opaque<12>,
    set_count: u32,
    layouts: [*const Layout; 8],
    compat: [u64; 8],
    fixed: Opaque<128>,
    stores: i32,
}

#[repr(C)]
struct Shader {
    header: Opaque<96>,
    count: i32,
    workgroup: Opaque<12>,
    resources: *const Resource,
}

#[repr(C)]
struct Resource {
    kind: u8,
    set: u8,
    slot: u8,
    count: u16,
    binding: u16,
    arg: u16,
}

unsafe fn any_resource(p: *const Pipeline, mut check: impl FnMut(&Resource) -> bool) -> bool {
    unsafe {
        for shader in [
            (*p).vertex,
            (*p).control,
            (*p).evaluation,
            (*p).geometry,
            (*p).fragment,
        ] {
            if shader.is_null() {
                continue;
            }
            for i in 0..(*shader).count {
                if check(&*(*shader).resources.add(i as usize)) {
                    return true;
                }
            }
        }
        false
    }
}

unsafe fn binding(layout: *const Layout, index: u16) -> Option<*const Binding> {
    if layout.is_null() || index >= 128 {
        return None;
    }
    unsafe {
        let i = (*layout).index[index as usize];
        (i >= 0).then(|| &raw const (*layout).bindings[i as usize])
    }
}

// Cache the result with the pipeline. A missing layout conservatively counts
// as a writable binding, since Metal orders these writes between encoders.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_pass_pipe_stores(p: Handle) -> i32 {
    let p = p.cast::<Pipeline>();
    unsafe {
        if (*p).stores != 0 {
            return ((*p).stores == 2) as i32;
        }
        let stores = any_resource(p, |r| {
            if !matches!(r.kind, b'b' | b't' | b'c' | b'B' | b'T') {
                return false;
            }
            if u32::from(r.set) >= (*p).set_count {
                return true;
            }
            let layout = (*p).layouts[r.set as usize];
            // Storage image, storage texel buffer, storage buffer or dynamic storage buffer.
            binding(layout, r.binding).is_none_or(|b| matches!((*b).kind, 3 | 5 | 7 | 9))
        });
        (*p).stores = 1 + stores as i32;
        stores as i32
    }
}

// A joined encoder still has the previous passes' results in tile memory.
// Split before sampling those targets, or if a texture array is too large
// to justify inspecting every element on the draw path.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_pass_samples_target(s: Handle, p: Handle) -> i32 {
    let s = s.cast::<Replay>();
    let p = p.cast::<Pipeline>();
    let mut inspected = 0u32;
    unsafe {
        any_resource(p, |r| {
            if !matches!(r.kind, b't' | b'c' | b'T') || r.set >= 8 {
                return false;
            }
            let i = r.set as usize;
            let set = (*s).sets[i].set;
            if set.is_null() || ((*set).pool.is_null() && (*s).sets[i].compat != (*p).compat[i]) {
                return false;
            }
            let Some(b) = binding((*set).layout, r.binding) else {
                return false;
            };
            let count = u32::from(r.count).min((*b).count);
            inspected += count;
            if inspected > 256 {
                return true;
            }
            for j in 0..count {
                let t = (*(*set).data.add(((*b).base + j) as usize)).texture;
                if !t.is_null() {
                    let root = feo_vk_pass_root(t);
                    if (0..(*s).nroots as usize).any(|k| (*s).roots[k] == root) {
                        return true;
                    }
                }
            }
            false
        }) as i32
    }
}

const _: () = {
    assert!(size_of::<Plan>() == 584 && size_of::<Slot>() == 32 && size_of::<Partial>() == 24);
    assert!(size_of::<Rendering>() == 520 && offset_of!(Rendering, attachments) == 40);
    assert!(size_of::<DynamicAttachment>() == 48 && offset_of!(DynamicAttachment, clear) == 28);
    assert!(
        offset_of!(Begin, clears) == 36
            && size_of::<RenderPass>() == 396
            && size_of::<Framebuffer>() == 144
    );
    assert!(offset_of!(Replay, width) == 120 && offset_of!(Replay, sets) == 144);
    assert!(offset_of!(Replay, stores) == 4336 && offset_of!(Replay, area) == 4420);
    assert!(offset_of!(Replay, deferred) == 4440 && offset_of!(Replay, roots) == 4520);
    assert!(offset_of!(Replay, query) == 4608 && size_of::<ReplaySet>() == 80);
    assert!(size_of::<QueryWrite>() == 24 && offset_of!(Submission, writes) == 56);
    assert!(offset_of!(Pipeline, control) == 184 && offset_of!(Pipeline, layouts) == 224);
    assert!(offset_of!(Pipeline, stores) == 480 && offset_of!(Shader, resources) == 112);
    assert!(size_of::<Resource>() == 10 && offset_of!(Layout, index) == 1824);
    assert!(offset_of!(DescriptorSet, data) == 32 && size_of::<Descriptor>() == 32);
};
