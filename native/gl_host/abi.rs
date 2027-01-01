// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Shared layouts used by the renderer and the Rust GL policy modules.
// The callback tables use the Apple arm64 C ABI. Metal handles in these
// records are owned only by the renderer.

type MTLTextureSwizzleChannels = u32;
type MTLViewport = [f64; 6];
type MTLScissorRect = [usize; 4];
#[repr(C)]
#[derive(Clone, Copy)]
struct MTLOrigin {
    x: usize,
    y: usize,
    z: usize,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct MTLSize {
    width: usize,
    height: usize,
    depth: usize,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct MTLRegion {
    origin: MTLOrigin,
    size: MTLSize,
}
#[repr(C)]
#[derive(Clone, Copy)]
union ShaderOrProgram {
    s: shader_t,
    p: prog_t,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct sp_t {
    is_prog: i32,
    object: ShaderOrProgram,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct GlUbo {
    buf: buf_bind_t,
    off: isize,
    size: isize,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_texture_unit {
    t2d: tex_bind_t,
    tcube: tex_bind_t,
    t3d: tex_bind_t,
    t2da: tex_bind_t,
    tbuf: tex_bind_t,
    samp: so_bind_t,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct shattr {
    name: [c_char; 48],
    slot: u8,
    r#type: u8,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct shuni {
    name: [c_char; 48],
    off: u16,
    count: u16,
    stride: u16,
    r#type: u8,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct shsamp {
    name: [c_char; 48],
    slot: u16,
    count: u16,
    r#type: u8,
    sampler: i32,
    unit: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct shblk {
    name: [c_char; 48],
    slot: u16,
    size: u32,
    binding: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct shbm {
    name: [c_char; 96],
    slot: u16,
    count: u16,
    stride: u16,
    mstride: u16,
    off: u32,
    r#type: u8,
    row_major: u8,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct shinfo {
    key: [c_char; 17],
    frag: i32,
    depth_output: i32,
    clip: i32,
    ub_slot: i32,
    ub_size: i32,
    arg_slot: i32,
    nargs: i32,
    na: i32,
    nu: i32,
    nt: i32,
    nb: i32,
    nm: i32,
    a: *mut shattr,
    u: *mut shuni,
    t: *mut shsamp,
    b: *mut shblk,
    m: *mut shbm,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct arena_t {
    buf: Id,
    used: usize,
    serial: u64,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct buf_t {
    mb: Id,
    size: usize,
    r#use: u64,
    write_use: u64,
    immutable: i32,
    usage: u32,
    dynamic_storage: u8,
    created: u8,
    mapped: u8,
    map_ptr: *mut c_void,
    refs: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct buf_bind_t {
    name: u32,
    obj: *mut buf_t,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct samp_p {
    minf: i32,
    magf: i32,
    ws: i32,
    wt: i32,
    wr: i32,
    cmode: i32,
    cfunc: i32,
    aniso: f32,
    lodbias: f32,
    minlod: f32,
    maxlod: f32,
    border: [f32; 4],
}
#[repr(C)]
#[derive(Clone, Copy)]
struct level_t {
    data: *mut c_void,
    pitch: usize,
    size: usize,
    w: u32,
    h: u32,
    d: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct tex_t {
    target: u32,
    made: i32,
    fmt: i32,
    levels: i32,
    slevels: i32,
    w: u32,
    h: u32,
    d: u32,
    r#use: u64,
    r#gen: u64,
    pend: [[level_t; 16]; 6],
    defined: i32,
    tex: Id,
    linear_rt: Id,
    smp: Id,
    sp: samp_p,
    maxlv: i32,
    swz: [i32; 4],
    smp_dirty: i32,
    gen_mip: i32,
    ifmt: i32,
    buffer: *mut buf_t,
    refs: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct tex_bind_t {
    name: u32,
    obj: *mut tex_t,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct so_t {
    sp: samp_p,
    refs: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct so_bind_t {
    name: u32,
    obj: *mut so_t,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct rb_t {
    fmt: i32,
    ifmt: i32,
    w: u32,
    h: u32,
    tex: Id,
    linear_rt: Id,
    r#gen: u64,
    bound: u8,
    refs: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct rb_bind_t {
    name: u32,
    obj: *mut rb_t,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct att_t {
    kind: i32,
    name: u32,
    level: i32,
    face: i32,
    tex: *mut tex_t,
    rb: *mut rb_t,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct fb_t {
    col: [att_t; 8],
    depth: att_t,
    stencil: att_t,
    r#gen: u64,
    draw: [u8; 8],
    read: u8,
    bound: u8,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct vattr_t {
    on: u8,
    size: u8,
    norm: u8,
    bind: u8,
    r#type: u32,
    rel: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct vbind_t {
    buf: buf_bind_t,
    stride: i32,
    div: u8,
    client: u8,
    off: u64,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct vao_t {
    a: [vattr_t; 16],
    b: [vbind_t; 16],
    ebo: buf_bind_t,
    bound: u8,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct shader_t {
    r#type: u32,
    src: *mut c_char,
    len: usize,
    key: [c_char; 17],
    si: *const shinfo,
    r#fn: Id,
    no_depth: Id,
    compiled: i32,
    refs: i32,
    deleted: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct puni_t {
    name: [c_char; 48],
    r#type: u8,
    count: u16,
    off: [i32; 2],
    stride: [u16; 2],
    slot: [i32; 2],
    sampler: [i32; 2],
    samp_count: [u16; 2],
    unit: i32,
    array_units: *mut i32,
    loc: i32,
}
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct pkey_t {
    vf: [u32; 16],
    stride: [u16; 16],
    div: [u8; 16],
    cpf: [u32; 8],
    dpf: u32,
    spf: u32,
    mask: [u8; 8],
    blend: u8,
    bsrc: u8,
    bdst: u8,
    bsa: u8,
    bda: u8,
    eqc: u8,
    eqa: u8,
    reserved: u8,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct pent_t {
    k: pkey_t,
    pso: *mut c_void,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct abind_t {
    name: *mut c_char,
    index: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct pblk_t {
    name: [c_char; 48],
    slot: [i32; 2],
    size: u32,
    binding: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct pbm_t {
    name: [c_char; 96],
    blk: i32,
    off: u32,
    count: u16,
    stride: u16,
    mstride: u16,
    r#type: u8,
    row_major: u8,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct prog_t {
    vs: u32,
    fs: u32,
    other: u32,
    linked: i32,
    deleted: i32,
    validated: i32,
    validation_log: [c_char; 160],
    si: [*const shinfo; 2],
    r#fn: [Id; 2],
    no_depth: Id,
    nu: i32,
    u: *mut puni_t,
    ub: [*mut u8; 2],
    ub_gen: [u64; 2],
    serial: u32,
    ae: [Id; 2],
    ub_buf: [Id; 2],
    ub_off: [usize; 2],
    ub_serial: [u64; 2],
    ub_written_gen: [u64; 2],
    pc: *mut pent_t,
    npc: i32,
    cappc: i32,
    bind: *mut abind_t,
    nbind: i32,
    capbind: i32,
    amap: [i8; 16],
    blk: *mut pblk_t,
    nblk: i32,
    bm: *mut pbm_t,
    nbm: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct stface_t {
    func: u32,
    fail: u32,
    zfail: u32,
    pass: u32,
    r#ref: i32,
    mask: u32,
    wmask: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_store {
    unpack_align: i32,
    unpack_row: i32,
    unpack_skip_rows: i32,
    unpack_skip_pixels: i32,
    pack_align: i32,
    unpack_swap: i32,
    palette: [u32; 256],
    npalette: i32,
    color_table: i32,
    index_shift: i32,
    index_offset: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct gl_state {
    array_buf: buf_bind_t,
    uniform_buf: buf_bind_t,
    texture_buf: buf_bind_t,
    pack_buf: buf_bind_t,
    unpack_buf: buf_bind_t,
    rb: rb_bind_t,
    fb: u32,
    read_fb: u32,
    prog: u32,
    vao: u32,
    unit: i32,
    ubo: [GlUbo; 72],
    units: [feo_gl_texture_unit; 96],
    clear_c: [f32; 4],
    blend_c: [f32; 4],
    clear_d: f64,
    clear_s: i32,
    cmask: [u8; 8],
    default_read: u8,
    default_draw: u32,
    dmask: u8,
    depth: u8,
    blend: u8,
    cull: u8,
    scissor: u8,
    stencil: u8,
    poffset: u8,
    poffset_line: u8,
    lines: u8,
    srgb: u8,
    clip: [u8; 8],
    clip_origin: u32,
    clip_depth: u32,
    dfunc: u32,
    cull_face: u32,
    front: u32,
    bsrc: u32,
    bdst: u32,
    bsa: u32,
    bda: u32,
    eqc: u32,
    eqa: u32,
    sample_mask_on: u8,
    sample_mask: u32,
    restart: u8,
    restart_fixed: u8,
    restart_index: u32,
    st: [stface_t; 2],
    vp: [i32; 4],
    sc: [i32; 4],
    pfactor: f32,
    punits: f32,
    psize: f32,
    dnear: f32,
    dfar: f32,
    va: [[f32; 4]; 16],
    transfer: feo_gl_store,
    swap_interval: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct fmt_t {
    pf: usize,
    bytes: u8,
    bw: u8,
    bh: u8,
    kind: u8,
    swz: MTLTextureSwizzleChannels,
    name: *const c_char,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_image {
    w: u32,
    h: u32,
    format: u32,
    r#type: u32,
    f: i32,
    cv: i32,
    bytes: u8,
    bw: u8,
    bh: u8,
    kind: u8,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_sampler_cache {
    keys: [[u32; 11]; 256],
    index: [u16; 512],
    count: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_sampler_plan {
    slot: i32,
    create: i32,
    attach: i32,
    min_filter: u32,
    mag_filter: u32,
    mip_filter: u32,
    address: [u32; 3],
    border: u32,
    anisotropy: u32,
    compare_enabled: i32,
    compare_func: i32,
    lo: f32,
    hi: f32,
    bias: f32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_texture_desc {
    r#type: u32,
    height: u32,
    depth: u32,
    layers: u32,
    levels: i32,
    usage: u32,
    is_private: i32,
    swizzled: i32,
    channels: MTLTextureSwizzleChannels,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_texture_level {
    target: u32,
    level: i32,
    ifmt: i32,
    f: i32,
    w: u32,
    h: u32,
    d: u32,
    data: *mut c_void,
    pitch: usize,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct gl_query_t {
    target: u32,
    deleted: i32,
    serial: u64,
    result: u64,
    passes: Id,
    timestamp: Id,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_fb_host {
    frames: *mut *mut *mut fb_t,
    nf: *mut u32,
    cf: *mut u32,
    buffers: *mut *mut *mut rb_t,
    nr: *mut u32,
    cr: *mut u32,
    draw: *mut u32,
    read: *mut u32,
    render: *mut rb_bind_t,
    pending: *const i32,
    pending_frame: *const u32,
    open: *const i32,
    pass_frame: *const u32,
    create: unsafe extern "C" fn(*mut *mut *mut c_void, *mut u32, *mut u32, usize) -> u32,
    ensure:
        unsafe extern "C" fn(*mut *mut *mut c_void, *mut u32, *mut u32, u32, usize) -> *mut c_void,
    texture: unsafe extern "C" fn(u32) -> *mut tex_t,
    init_texture: unsafe extern "C" fn(*mut tex_t, u32),
    assign: unsafe extern "C" fn(*mut rb_bind_t, u32, *mut rb_t),
    release: unsafe extern "C" fn(*mut rb_t),
    set: unsafe extern "C" fn(*mut att_t, att_t),
    destroy: unsafe extern "C" fn(*mut fb_t),
    flush: unsafe extern "C" fn(),
    end: unsafe extern "C" fn(),
    trace: unsafe extern "C" fn(u32),
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_vertex_layout {
    format: u32,
    stride: u16,
    step: u8,
    rate: u8,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_pipeline {
    layout: [feo_gl_vertex_layout; 16],
    masks: [u8; 8],
    blend: [u8; 8],
    factors: [u8; 4],
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_clear_quad {
    pipeline: u64,
    depth_key: u32,
    depth: u8,
    stencil: u8,
    scissor: MTLScissorRect,
}
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct dface {
    sf: u32,
    s1: u32,
    s2: u32,
    s3: u32,
    rm: u32,
    wm: u32,
}
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct dkey {
    dt: u8,
    dm: u8,
    st: u8,
    reserved: u8,
    df: u32,
    f: [dface; 2],
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_changes {
    viewport: MTLViewport,
    scissor: MTLScissorRect,
    depth: dkey,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct ff_stack {
    m: [[f32; 16]; 32],
    top: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct ff_vu {
    mvp: [f32; 16],
    tm: [f32; 16],
    point_size: f32,
    pad: [f32; 3],
}
#[repr(C)]
#[derive(Clone, Copy)]
struct ff_fu {
    tex: i32,
    env: i32,
    has_c: i32,
    has_a: i32,
    atest: i32,
    afunc: i32,
    aref: f32,
    pad: f32,
    envc: [f32; 4],
}
#[repr(C)]
#[derive(Clone, Copy)]
struct gl_es_version {
    major: i32,
    minor: i32,
    version: *const c_char,
    glsl: *const c_char,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_fixed_image {
    fmt: i32,
    w: u32,
    h: u32,
    defined: u32,
    slevels: i32,
    made: i32,
    levels: i32,
    maxlv: i32,
    minf: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_request {
    indices: *const u8,
    contents: *const u8,
    length: usize,
    mode: u32,
    base: i32,
    count: i32,
    instances: i32,
    r#type: u32,
    restart_index: u32,
    indexed: u8,
    buffered: u8,
    restart: u8,
    fixed: u8,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_span {
    src: *const u8,
    offset: usize,
    allocation: usize,
    lo: i64,
    hi: i64,
    mode: u32,
    base: i32,
    count: u32,
    instances: i32,
    primitive: u32,
    conversion: u32,
    width: usize,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_copy {
    lo: i64,
    hi: i64,
    len: usize,
    src: *const u8,
    src_stride: usize,
    dst_stride: usize,
    element: usize,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_clear {
    bits: u32,
    colors: u8,
    action: u8,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_query_ops {
    destroy: unsafe extern "C" fn(*mut gl_query_t),
    end: unsafe extern "C" fn(),
    reset: unsafe extern "C" fn(*mut gl_query_t),
    stamp: unsafe extern "C" fn(*mut gl_query_t) -> u64,
    wait: unsafe extern "C" fn(*mut gl_query_t, *mut f64) -> i32,
    submit: unsafe extern "C" fn(),
    drain: unsafe extern "C" fn(),
    samples: unsafe extern "C" fn(*mut gl_query_t) -> u64,
    done: &'static AtomicU64,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_query_table {
    slots: *mut *mut gl_query_t,
    active: *mut *mut gl_query_t,
    ops: *const feo_query_ops,
    count: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_names {
    state: *mut gl_state,
    buffers: *mut *mut *mut buf_t,
    nb: *mut u32,
    cb: *mut u32,
    arrays: *mut *mut *mut vao_t,
    nv: *mut u32,
    cv: *mut u32,
    zero: *mut vao_t,
    texture_objects: *const c_void,
    unit_stride: usize,
    buffer_field: usize,
    detach: unsafe extern "C" fn(*mut tex_t, *mut buf_t),
    destroy: unsafe extern "C" fn(*mut buf_t),
    error: unsafe extern "C" fn(u32, *const c_char, u32, isize),
    transfer: unsafe extern "C" fn(
        *mut buf_t,
        u32,
        isize,
        isize,
        u32,
        *const c_void,
        *const c_char,
        u32,
    ) -> i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_buffer_host {
    contents: *mut c_void,
    capacity: usize,
    done: u64,
    current: u64,
    wait_serial: u64,
    pending: *mut c_void,
    allocate: unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void,
    wait: unsafe extern "C" fn(u64, i32) -> i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct sync_t {
    serial: u64,
    from_nvn: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_wait_plan {
    serial: u64,
    result: u32,
    commit: u8,
    wait: u8,
}
type feo_signal_fn = unsafe extern "C" fn(*mut c_void, i32) -> u64;
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_fixed_pointer {
    index: i32,
    norm: u32,
    bgra: i32,
    doubles: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_texture_objects {
    names: *mut *mut tex_t,
    count: u32,
    first: *mut tex_bind_t,
    stride: usize,
    assign: unsafe extern "C" fn(*mut tex_bind_t, u32, *mut tex_t),
    release: unsafe extern "C" fn(*mut tex_t),
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_sampler_texture {
    maxlv: *mut i32,
    swz: *mut i32,
    dirty: *mut i32,
    generate: *mut i32,
    made: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_sampler_objects {
    names: *mut *mut so_t,
    count: u32,
    first: *mut so_bind_t,
    stride: usize,
    assign: unsafe extern "C" fn(*mut so_bind_t, u32, *mut so_t),
    release: unsafe extern "C" fn(*mut so_t),
}
#[repr(C)]
#[derive(Clone, Copy)]
struct teximg_args {
    target: u32,
    level: i32,
    ifmt: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    format: u32,
    r#type: u32,
    pixels: *const c_void,
    size: i32,
    sub: i32,
    compressed: i32,
    dsa: i32,
    tex_name: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_texture_ops {
    formats: *const fmt_t,
    named: unsafe extern "C" fn(u32) -> *mut tex_t,
    bound: unsafe extern "C" fn(u32) -> *mut tex_t,
    image_bound: unsafe extern "C" fn(u32) -> *mut tex_t,
    format: unsafe extern "C" fn(i32, u32, u32, *mut i32) -> i32,
    sub_format: unsafe extern "C" fn(i32, u32, u32) -> i32,
    layout: unsafe extern "C" fn(u32, u32, u32, u32, i32, i32) -> usize,
    resolve: unsafe extern "C" fn(*const c_void, usize, *mut *const c_void) -> i32,
    convert: unsafe extern "C" fn(
        *const c_void,
        u32,
        u32,
        u32,
        u32,
        i32,
        i32,
        *mut usize,
    ) -> *mut c_void,
    flush: unsafe extern "C" fn(*const tex_t),
    make: unsafe extern "C" fn(*mut tex_t, i32) -> i32,
    write:
        unsafe extern "C" fn(*mut tex_t, i32, i32, u32, u32, u32, u32, u32, *const c_void, usize),
    image: unsafe extern "C" fn(*mut tex_t, u32, i32, i32, i32, u32, u32, u32, *mut c_void, usize),
    mips: unsafe extern "C" fn(*mut tex_t),
    warn: unsafe extern "C" fn(i32, i32, u32, u32, i32, i32, i32, i32, usize),
}
#[repr(C)]
#[derive(Clone, Copy)]
struct tex3d_args {
    target: u32,
    level: i32,
    ifmt: i32,
    x: i32,
    y: i32,
    z: i32,
    w: i32,
    h: i32,
    d: i32,
    format: u32,
    r#type: u32,
    pixels: *const c_void,
    sub: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct compressed_args {
    target: u32,
    format: u32,
    level: i32,
    x: i32,
    y: i32,
    z: i32,
    border: i32,
    w: i32,
    h: i32,
    d: i32,
    size: i32,
    data: *const c_void,
    sub: i32,
    dims: i32,
    dsa: i32,
    tex_name: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct blit_args {
    s: [i32; 4],
    d: [i32; 4],
    mask: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct copy_image_t {
    name: u32,
    target: u32,
    level: i32,
    x: i32,
    y: i32,
    z: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct copy_image_args {
    src: copy_image_t,
    dst: copy_image_t,
    w: i32,
    h: i32,
    d: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_block {
    bw: u8,
    bh: u8,
    bytes: u8,
    kind: u8,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_surface {
    layers: usize,
    samples: usize,
    format: usize,
    w: u32,
    h: u32,
    d: u32,
    block: feo_gl_block,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_copy_plan {
    source: MTLSize,
    destination: MTLSize,
    pitch: usize,
    image_bytes: usize,
    layers: i32,
    src_volume: i32,
    dst_volume: i32,
    staged: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct copy_slice_args {
    target: u32,
    lv: i32,
    xo: i32,
    yo: i32,
    zo: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct readpix_args {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    format: u32,
    r#type: u32,
    data: *mut c_void,
    target: u32,
    level: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_read_layout {
    pitch: usize,
    stride: usize,
    length: usize,
    offset: usize,
    mode: u32,
    rows: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_texture_info {
    w: u32,
    h: u32,
    d: u32,
    levels: i32,
    storage: i32,
    defined: u32,
    internal: i32,
    block: feo_gl_block,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_compressed {
    w: u32,
    h: u32,
    face: usize,
    layers: usize,
    pitch: usize,
    image: usize,
    length: usize,
    offset: usize,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct capture_stage {
    info: shinfo,
    r#fn: Id,
    no_depth: Id,
    next: *mut capture_stage,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_capture_args {
    directory: *const c_char,
    compiler: *const c_char,
    head: *mut capture_stage,
    temp_dir: unsafe extern "C" fn() -> *const c_char,
    load: unsafe extern "C" fn(*const c_char, *const c_char, *const c_char, i32) -> *mut c_void,
}
type feo_gl_program_alloc = unsafe extern "C" fn(usize) -> *mut c_void;
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_program_view {
    stages: [*const shinfo; 2],
    u: *mut puni_t,
    blocks: *mut pblk_t,
    members: *mut pbm_t,
    bindings: *mut abind_t,
    map: *mut i8,
    log: *const c_char,
    nu: i32,
    nb: i32,
    nm: i32,
    nbind: i32,
    linked: i32,
    validated: i32,
    deleted: i32,
    attached: [u32; 3],
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_objects {
    entries: *mut *mut sp_t,
    count: u32,
    verbose: i32,
    free_shader: unsafe extern "C" fn(u32),
    free_program: unsafe extern "C" fn(u32),
    is_current: unsafe extern "C" fn(u32) -> i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_gl_uniform_view {
    u: *mut puni_t,
    blocks: *mut pblk_t,
    members: *const pbm_t,
    types: *const u32,
    buffers: [*mut u8; 2],
    generation: *mut u64,
    linked: i32,
    nu: i32,
    nb: i32,
    nm: i32,
    size: [i32; 2],
}
#[repr(C)]
#[derive(Clone, Copy)]
struct egl_surface {
    handle: Id,
    kind: i32,
    destroyed: i32,
    config_id: i32,
    w: u32,
    h: u32,
    next: *mut egl_surface,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct gl_share {
    g_texs: *mut *mut tex_t,
    g_ntexs: u32,
    g_captexs: u32,
    g_bufs: *mut *mut buf_t,
    g_nbufs: u32,
    g_capbufs: u32,
    g_sos: *mut *mut so_t,
    g_nsos: u32,
    g_capsos: u32,
    g_rbs: *mut *mut rb_t,
    g_nrbs: u32,
    g_caprbs: u32,
    g_sps: *mut *mut sp_t,
    g_nsps: u32,
    g_capsps: u32,
    g_syncs: Id,
    users: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct gl_context {
    use_fixed: i32,
    profile: i32,
    sized: i32,
    destroyed: i32,
    es: *const gl_es_version,
    handle: Id,
    draw: *mut egl_surface,
    read: *mut egl_surface,
    owner: Id,
    share: *mut gl_share,
    next: *mut gl_context,
    g_fbs: *mut *mut fb_t,
    g_nfbs: u32,
    g_capfbs: u32,
    g_vaos: *mut *mut vao_t,
    g_nvaos: u32,
    g_capvaos: u32,
    g_queries: *mut *mut gl_query_t,
    g_nqueries: u32,
    g_capqueries: u32,
    state: gl_state,
    fixed: feo_fixed,
    vao0: vao_t,
    active_query: [*mut gl_query_t; 3],
    error: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_egl_state {
    contexts: *mut *mut gl_context,
    surfaces: *mut *mut egl_surface,
    current: *mut Current,
    next_handle: *mut usize,
    next_surface: *mut usize,
    error: *mut i32,
    api: u32,
    made: i32,
    width: u32,
    height: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct feo_egl_binding {
    key_ok: i32,
    owner: Id,
    loaded: *mut gl_context,
    fallback: *mut gl_context,
    viewport: *mut i32,
    scissor: *mut i32,
    set_thread: unsafe extern "C" fn(*mut gl_context) -> i32,
    activate: unsafe extern "C" fn(*mut gl_context),
    flush: unsafe extern "C" fn(),
    destroy: unsafe extern "C" fn(*mut gl_context),
}
#[repr(C)]
struct feo_gl_history {
    misses: [*const c_char; 512],
    names: [AtomicPtr<c_char>; 4096],
    seen: [AtomicU8; 4096],
    asked: i32,
    found: i32,
    nmiss: i32,
    nstub: i32,
    enabled: i32,
}
unsafe extern "C" {
    fn feo_gl_shader_table(_: *mut c_void, _: *mut *mut shinfo, _: *mut i32) -> i32;
    fn feo_gl_shader_capture(_: *mut c_void, _: *mut shinfo) -> i32;
    fn feo_gl_names_new(_: *mut *mut *mut c_void, _: *mut u32, _: *mut u32, _: usize) -> u32;
    fn feo_gl_names_at(
        _: *mut *mut *mut c_void,
        _: *mut u32,
        _: *mut u32,
        _: u32,
        _: usize,
    ) -> *mut c_void;
    fn feo_gl_names_replace(
        _: *mut buf_bind_t,
        _: u32,
        _: *mut buf_t,
        _: unsafe extern "C" fn(*mut buf_t),
    );
    fn feo_gl_names_release_array(_: *mut vao_t, _: unsafe extern "C" fn(*mut buf_t));
    fn feo_gl_format(_: i32, _: u32, _: u32, _: *mut i32) -> i32;
    fn feo_gl_sub_format(_: i32, _: u32, _: u32) -> i32;
    fn feo_gl_pixel(_: i32, _: u32, _: u32, _: *const c_void, _: *mut u8, _: usize) -> u32;
    fn feo_gl_layout(_: *const feo_gl_store, _: feo_gl_image) -> usize;
    fn feo_gl_pixels(
        _: *const feo_gl_store,
        _: feo_gl_image,
        _: *const c_void,
        _: *mut u8,
        _: usize,
    ) -> i32;
    fn feo_gl_sampler_swizzle(_: MTLTextureSwizzleChannels, _: *const i32) -> u32;
    fn feo_gl_sampler_select(
        _: *mut feo_gl_sampler_cache,
        _: *const samp_p,
        _: *const samp_p,
        _: u32,
        _: i32,
        _: i32,
        _: i32,
        _: i32,
        _: *mut feo_gl_sampler_plan,
    ) -> i32;
    fn feo_gl_texture_drop(_: *mut tex_t);
    fn feo_gl_texture_make(
        _: *mut tex_t,
        _: i32,
        _: *const fmt_t,
        _: unsafe extern "C" fn(*const tex_t) -> MTLTextureSwizzleChannels,
        _: unsafe extern "C" fn(*mut tex_t, *const feo_gl_texture_desc, i32) -> i32,
        _: unsafe extern "C" fn(
            *mut tex_t,
            i32,
            i32,
            u32,
            u32,
            u32,
            u32,
            u32,
            *const c_void,
            usize,
        ),
    ) -> i32;
    fn feo_gl_texture_image(
        _: *mut tex_t,
        _: *const feo_gl_texture_level,
        _: *const fmt_t,
        _: unsafe extern "C" fn(*const tex_t),
        _: unsafe extern "C" fn(*mut tex_t),
        _: unsafe extern "C" fn(
            *mut tex_t,
            i32,
            i32,
            u32,
            u32,
            u32,
            u32,
            u32,
            *const c_void,
            usize,
        ),
    ) -> i32;
    fn feo_gl_fb_generate(_: *const feo_gl_fb_host, _: u32, _: i32, _: *mut u32) -> i32;
    fn feo_gl_fb_bind(_: *const feo_gl_fb_host, _: u32, _: u32) -> i32;
    fn feo_gl_rb_bind(_: *const feo_gl_fb_host, _: u32) -> i32;
    fn feo_gl_fb_delete(_: *const feo_gl_fb_host, _: i32, _: i32, _: *const u32);
    fn feo_gl_fb_detach(_: *const feo_gl_fb_host, _: u32, _: i32, _: *const c_void);
    fn feo_gl_fb_attach(
        _: *const feo_gl_fb_host,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
        _: i32,
        _: i32,
    ) -> i32;
    fn feo_gl_fb_bits(_: *const feo_gl_fb_host, _: u32) -> i32;
    fn feo_gl_fb_query(_: *const feo_gl_fb_host, _: u32, _: u32, _: u32, _: *mut i32) -> i32;
    fn feo_gl_rb_query(_: *const rb_t, _: u32, _: i32, _: *mut i32) -> i32;
    fn feo_gl_fb_active(_: *const feo_gl_fb_host, _: u32) -> u8;
    fn feo_gl_fb_color(
        _: *const feo_gl_fb_host,
        _: u32,
        _: i32,
        _: *mut i32,
        _: *mut i32,
    ) -> *const att_t;
    fn feo_gl_encoder_key(
        _: *mut pkey_t,
        _: *const gl_state,
        _: *const GlPass,
        _: *const vao_t,
        _: *const i8,
        _: *const shattr,
        _: i32,
        _: i32,
    ) -> i32;
    fn feo_gl_encoder_pipeline(_: *const pkey_t, _: i32, _: *mut feo_gl_pipeline);
    fn feo_gl_encoder_mask(_: u32) -> usize;
    fn feo_gl_encoder_uint(_: usize) -> i32;
    fn feo_gl_encoder_quad(
        _: *const gl_state,
        _: *const GlPass,
        _: u32,
        _: u32,
    ) -> feo_gl_clear_quad;
    fn feo_gl_encoder_changes(
        _: *const gl_state,
        _: *const GlPass,
        _: *mut GlEncoder,
        _: *mut feo_gl_changes,
    ) -> u32;
    fn feo_gl_encoder_depth(_: *mut dkey);
    fn feo_gl_fixed_init(_: *mut feo_fixed);
    fn feo_gl_fixed_complete(_: feo_fixed_image) -> i32;
    fn feo_gl_fixed_bind(_: *const feo_fixed, _: f32, _: i32, _: i32, _: *mut ff_vu, _: *mut ff_fu);
    fn feo_gl_draw_submit(
        _: *const feo_gl_request,
        _: *mut c_void,
        _: unsafe extern "C" fn(*mut c_void, *mut feo_gl_span),
    ) -> i32;
    fn feo_gl_draw_write(_: *const feo_gl_span, _: *mut u32) -> u32;
    fn feo_gl_draw_layout(
        _: *mut feo_gl_span,
        _: *const vattr_t,
        _: *const vbind_t,
        _: u16,
        _: *mut feo_gl_copy,
    ) -> i32;
    fn feo_gl_draw_copy(_: *const feo_gl_copy, _: *mut u8);
    fn feo_gl_encoder_clear(
        _: *const gl_state,
        _: u32,
        _: u32,
        _: u32,
        _: u8,
        _: u8,
    ) -> feo_gl_clear;
    fn feo_gl_encoder_merge(
        _: *mut GlClear,
        _: *const gl_state,
        _: u32,
        _: feo_gl_clear,
        _: *const f32,
    );
    fn feo_gl_raster_clear_color(_: *mut gl_state, _: f32, _: f32, _: f32, _: f32);
    fn feo_gl_raster_clear_depth(_: *mut gl_state, _: f64);
    fn feo_gl_raster_clear_stencil(_: *mut gl_state, _: i32);
    fn feo_gl_raster_range(_: *mut gl_state, _: f64, _: f64);
    fn feo_gl_raster_enable(_: *mut gl_state, _: u32, _: i32, _: *mut u32, _: *mut u8) -> i32;
    fn feo_gl_raster_restart(_: *mut gl_state, _: u32);
    fn feo_gl_raster_mask(_: *mut gl_state, _: i32, _: u32, _: u32, _: u32, _: u32, _: u32) -> u32;
    fn feo_gl_raster_depth_mask(_: *mut gl_state, _: u32);
    fn feo_gl_raster_depth_function(_: *mut gl_state, _: u32);
    fn feo_gl_raster_blend(_: *mut gl_state, _: u32, _: u32, _: u32, _: u32);
    fn feo_gl_raster_equation(_: *mut gl_state, _: u32, _: u32);
    fn feo_gl_raster_color(_: *mut gl_state, _: f32, _: f32, _: f32, _: f32);
    fn feo_gl_raster_sample_mask(_: *mut gl_state, _: u32, _: u32) -> u32;
    fn feo_gl_raster_cull(_: *mut gl_state, _: u32);
    fn feo_gl_raster_front(_: *mut gl_state, _: u32);
    fn feo_gl_raster_clip(_: *mut gl_state, _: u32, _: u32) -> u32;
    fn feo_gl_raster_point(_: *mut gl_state, _: f32);
    fn feo_gl_raster_polygon(_: *mut gl_state, _: u32) -> i32;
    fn feo_gl_raster_stencil_func(_: *mut gl_state, _: u32, _: u32, _: i32, _: u32) -> i32;
    fn feo_gl_raster_stencil_op(_: *mut gl_state, _: u32, _: u32, _: u32, _: u32) -> i32;
    fn feo_gl_raster_stencil_mask(_: *mut gl_state, _: u32, _: u32) -> i32;
    fn feo_gl_raster_offset(_: *mut gl_state, _: f32, _: f32);
    fn feo_gl_raster_viewport(_: *mut gl_state, _: i32, _: i32, _: i32, _: i32);
    fn feo_gl_raster_scissor(_: *mut gl_state, _: i32, _: i32, _: i32, _: i32);
    fn feo_gl_store_param(_: *mut feo_gl_store, _: u32, _: i32) -> i32;
    fn feo_gl_transfer_param(_: *mut feo_gl_store, _: u32, _: i32) -> i32;
    fn feo_gl_color_table(
        _: *mut feo_gl_store,
        _: u32,
        _: i32,
        _: u32,
        _: u32,
        _: *const c_void,
    ) -> i32;
    fn feo_gl_query_generate(_: i32, _: *mut u32, _: unsafe extern "C" fn() -> u32) -> u32;
    fn feo_gl_query_delete(_: feo_query_table, _: i32, _: *const u32) -> u32;
    fn feo_gl_query_boundary(_: feo_query_table, _: u32, _: u32, _: i32) -> u32;
    fn feo_gl_query_counter(_: feo_query_table, _: u32, _: u32) -> u32;
    fn feo_gl_query_get(_: feo_query_table, _: u64, _: u32, _: u32, _: *mut c_void, _: i32) -> u32;
    fn feo_gl_query_count() -> i32;
    fn feo_gl_query_extension(_: u32, _: u32) -> *const c_char;
    fn feo_gl_query_string(_: u32, _: *const c_char, _: *const c_char) -> *const c_char;
    fn feo_gl_raster_enabled(_: *const gl_state, _: u32, _: u32, _: u8) -> i32;
    fn feo_gl_raster_integer(_: *const gl_state, _: u32, _: *mut i32) -> i32;
    fn feo_gl_raster_indexed(_: *const gl_state, _: u32, _: u32, _: *mut i32) -> u32;
    fn feo_gl_raster_boolean(_: *const gl_state, _: u32, _: *mut u8) -> i32;
    fn feo_gl_raster_float(_: *const gl_state, _: u32, _: *mut f32) -> i32;
    fn feo_gl_names_generate(_: *const feo_names, _: u32, _: i32, _: *mut u32) -> u32;
    fn feo_gl_names_delete(_: *const feo_names, _: u32, _: i32, _: *const u32);
    fn feo_gl_names_is(_: *const feo_names, _: u32, _: u32) -> u32;
    fn feo_gl_names_bind(_: *const feo_names, _: u32, _: u32) -> u32;
    fn feo_gl_names_range(_: *const feo_names, _: u32, _: u32, _: u32, _: isize, _: isize) -> u32;
    fn feo_gl_names_bound(_: *const feo_names, _: u32) -> *mut buf_t;
    fn feo_gl_names_query(_: *const buf_t, _: u32, _: *mut c_void, _: i32) -> u32;
    fn feo_gl_names_array(_: *const feo_names, _: u32);
    fn feo_gl_names_enable(_: *const feo_names, _: u32, _: u32, _: u8);
    fn feo_gl_buffer_run(
        _: *mut buf_t,
        _: *mut feo_buffer_host,
        _: u32,
        _: isize,
        _: isize,
        _: u32,
        _: *mut c_void,
    ) -> u32;
    fn feo_gl_names_io(
        _: *const feo_names,
        _: u32,
        _: u32,
        _: isize,
        _: isize,
        _: u32,
        _: *const c_void,
        _: *const c_char,
    ) -> *mut c_void;
    fn feo_gl_names_unmap(_: *const feo_names, _: u32, _: i32, _: i32) -> u32;
    fn feo_gl_buffer_sync_export(_: *const sync_t, _: u64, _: *mut u64, _: *mut i32) -> i32;
    fn feo_gl_buffer_sync_value(
        _: *const sync_t,
        _: u32,
        _: i32,
        _: *mut i32,
        _: *mut i32,
        _: feo_signal_fn,
    ) -> u32;
    fn feo_gl_buffer_sync_plan(
        _: *const sync_t,
        _: i32,
        _: u32,
        _: u64,
        _: u64,
        _: *mut c_void,
        _: feo_signal_fn,
    ) -> feo_wait_plan;
    fn feo_gl_buffer_wait_ms(_: u64, _: u64, _: u64, _: i32) -> u64;
    fn feo_gl_draw_format(_: *mut vattr_t, _: i32, _: u32, _: u32, _: u32);
    fn feo_gl_draw_pointer(
        _: *mut vao_t,
        _: u32,
        _: i32,
        _: u32,
        _: u32,
        _: i32,
        _: *const c_void,
        _: u32,
    ) -> i32;
    fn feo_gl_draw_divisor(_: *mut vao_t, _: u32, _: u32, _: i32) -> i32;
    fn feo_gl_draw_binding(_: *mut vao_t, _: u32, _: u32) -> i32;
    fn feo_gl_draw_buffer(_: *mut vao_t, _: u32, _: isize, _: i32) -> i32;
    fn feo_gl_fixed_pointer(
        _: *const feo_fixed,
        _: u32,
        _: i32,
        _: u32,
        _: i32,
    ) -> feo_fixed_pointer;
    fn feo_gl_fixed_client(_: *mut feo_fixed, _: u32) -> i32;
    fn feo_gl_fixed_array(_: *const feo_fixed, _: u32) -> i32;
    fn feo_gl_fixed_color(_: *mut feo_fixed, _: *const f32);
    fn feo_gl_fixed_color_bytes(_: *mut feo_fixed, _: u32, _: u32, _: u32, _: u32);
    fn feo_gl_fixed_mode(_: *mut feo_fixed, _: u32) -> i32;
    fn feo_gl_fixed_matrix(_: *mut feo_fixed, _: i32, _: u32, _: *const f32) -> i32;
    fn feo_gl_fixed_projection(
        _: *mut feo_fixed,
        _: i32,
        _: i32,
        _: f64,
        _: f64,
        _: f64,
        _: f64,
        _: f64,
        _: f64,
    ) -> i32;
    fn feo_gl_fixed_env(
        _: *mut feo_fixed,
        _: i32,
        _: u32,
        _: u32,
        _: i32,
        _: u32,
        _: *const c_void,
    ) -> i32;
    fn feo_gl_fixed_alpha(_: *mut feo_fixed, _: u32, _: f32) -> i32;
    fn feo_gl_texture_create(_: u32, _: i32) -> i32;
    fn feo_gl_texture_delete(
        _: feo_gl_texture_objects,
        _: i32,
        _: *const u32,
        _: u32,
        _: u32,
        _: unsafe extern "C" fn(u32, i32, *const c_void),
    );
    fn feo_gl_texture_bind(
        _: feo_gl_texture_objects,
        _: u32,
        _: u32,
        _: u32,
        _: unsafe extern "C" fn(u32) -> *mut tex_t,
        _: unsafe extern "C" fn(*mut tex_t, u32),
    ) -> i32;
    fn feo_gl_texture_bind_many(
        _: feo_gl_texture_objects,
        _: u32,
        _: i32,
        _: *const u32,
        _: unsafe extern "C" fn(i32, u32, *const c_char),
        _: *const c_char,
    );
    fn feo_gl_texture_buffer(_: i32, _: u32, _: u32, _: i32) -> i32;
    fn feo_gl_sampler_param(
        _: *mut samp_p,
        _: *const feo_gl_sampler_texture,
        _: u32,
        _: u32,
        _: *const c_void,
    ) -> i32;
    fn feo_gl_sampler_bind(_: feo_gl_sampler_objects, _: u32, _: u32) -> i32;
    fn feo_gl_sampler_delete(_: feo_gl_sampler_objects, _: i32, _: *const u32);
    fn feo_gl_texture_upload2(
        _: *const feo_gl_texture_ops,
        _: *const teximg_args,
        _: i32,
        _: i32,
    ) -> u32;
    fn feo_gl_upload_storage(_: u32, _: i32, _: i32, _: u32, _: i32, _: i32) -> u32;
    fn feo_gl_texture_storage_set(
        _: *mut tex_t,
        _: i32,
        _: u32,
        _: i32,
        _: i32,
        _: i32,
        _: i32,
        _: unsafe extern "C" fn(*mut tex_t),
    );
    fn feo_gl_texture_clear(
        _: *const feo_gl_texture_ops,
        _: u32,
        _: i32,
        _: u32,
        _: u32,
        _: *const c_void,
        _: i32,
        _: unsafe extern "C" fn(i32, u32, u32, *const c_void, *mut u8) -> u32,
        _: unsafe extern "C" fn(),
    ) -> u32;
    fn feo_gl_texture_upload3(_: *const feo_gl_texture_ops, _: *const tex3d_args, _: i32) -> u32;
    fn feo_gl_texture_compressed(
        _: *const feo_gl_texture_ops,
        _: *const compressed_args,
        _: i32,
    ) -> u32;
    fn feo_gl_texture_mipmap(
        _: *mut tex_t,
        _: *const fmt_t,
        _: *const u64,
        _: unsafe extern "C" fn(*const tex_t),
        _: unsafe extern "C" fn(*mut tex_t, i32) -> i32,
        _: *mut u32,
    ) -> i32;
    fn feo_gl_texture_expand(
        _: *mut tex_t,
        _: i32,
        _: unsafe extern "C" fn(*mut tex_t, i32) -> i32,
    ) -> i32;
    fn feo_gl_fb_status(
        _: u32,
        _: *const fb_t,
        _: u32,
        _: i32,
        _: unsafe extern "C" fn(*const att_t) -> u32,
    ) -> i32;
    fn feo_gl_fb_draw(
        _: u32,
        _: *mut fb_t,
        _: *mut u32,
        _: i32,
        _: *const u32,
        _: unsafe extern "C" fn(u32),
    ) -> u32;
    fn feo_gl_fb_read(_: u32, _: *mut fb_t, _: *mut u8, _: u32) -> i32;
    fn feo_gl_transfer_copy(
        _: *const copy_image_args,
        _: *const feo_gl_surface,
        _: *const feo_gl_surface,
        _: *mut feo_gl_copy_plan,
    ) -> u32;
    fn feo_gl_transfer_clip(
        _: *mut copy_slice_args,
        _: u32,
        _: u32,
        _: i32,
        _: u32,
        _: u32,
        _: u32,
    ) -> i32;
    fn feo_gl_transfer_read(
        _: *const readpix_args,
        _: usize,
        _: i32,
        _: i32,
        _: i32,
        _: usize,
        _: *mut feo_gl_read_layout,
    ) -> u32;
    fn feo_gl_transfer_pixels(_: *const feo_gl_read_layout, _: *const u8, _: *mut u8) -> u32;
    fn feo_gl_transfer_level(
        _: *const feo_gl_texture_info,
        _: u32,
        _: i32,
        _: u32,
        _: *mut i32,
    ) -> u32;
    fn feo_gl_transfer_compressed(
        _: *const feo_gl_texture_info,
        _: u32,
        _: i32,
        _: usize,
        _: usize,
        _: *mut feo_gl_compressed,
    ) -> u32;
    fn feo_gl_capture(
        _: feo_gl_capture_args,
        _: *const c_char,
        _: *const c_char,
        _: usize,
        _: u32,
    ) -> *mut c_void;
    fn feo_gl_program_source(
        _: i32,
        _: *const *const c_char,
        _: *const i32,
        _: *mut usize,
        _: feo_gl_program_alloc,
    ) -> *mut c_char;
    fn feo_gl_program_text(_: *const c_char, _: i32, _: *mut i32, _: *mut c_char) -> u32;
    fn feo_gl_program_shader_query(
        _: u32,
        _: usize,
        _: i32,
        _: i32,
        _: i32,
        _: u32,
        _: *mut i32,
    ) -> i32;
    fn feo_gl_program_build(
        _: *mut feo_gl_program_view,
        _: *mut *mut u8,
        _: *mut c_void,
        _: unsafe extern "C" fn(*mut c_void, usize, i32) -> i32,
        _: feo_gl_program_alloc,
        _: *mut *const c_char,
    ) -> i32;
    fn feo_gl_program_bind(
        _: *mut *mut abind_t,
        _: *mut i32,
        _: *mut i32,
        _: u32,
        _: *const c_char,
    ) -> u32;
    fn feo_gl_program_validate(_: feo_gl_program_view) -> *const c_char;
    fn feo_gl_program_query(_: feo_gl_program_view, _: i32, _: u32, _: *mut i32) -> i32;
    fn feo_gl_program_location(_: feo_gl_program_view, _: *const c_char) -> i32;
    fn feo_gl_program_attribute(
        _: feo_gl_program_view,
        _: u32,
        _: i32,
        _: *mut i32,
        _: *mut i32,
        _: *mut u32,
        _: *mut c_char,
        _: *const u32,
    ) -> u32;
    fn feo_gl_delete_shader(_: feo_gl_objects, _: u32) -> u32;
    fn feo_gl_shader_attachment(_: feo_gl_objects, _: u32, _: u32, _: i32) -> u32;
    fn feo_gl_release_attachments(_: feo_gl_objects, _: u32);
    fn feo_gl_delete_program(_: feo_gl_objects, _: u32) -> u32;
    fn feo_gl_use_program(_: feo_gl_objects, _: *mut u32, _: u32) -> u32;
    fn feo_gl_uniform_active(
        _: feo_gl_uniform_view,
        _: u32,
        _: i32,
        _: *mut i32,
        _: *mut i32,
        _: *mut u32,
        _: *mut c_char,
        _: i32,
    ) -> u32;
    fn feo_gl_uniform_indices(
        _: feo_gl_uniform_view,
        _: i32,
        _: *const *const c_char,
        _: *mut u32,
    ) -> u32;
    fn feo_gl_uniform_properties(
        _: feo_gl_uniform_view,
        _: i32,
        _: *const u32,
        _: u32,
        _: *mut i32,
    ) -> u32;
    fn feo_gl_uniform_precision(_: u32, _: *mut i32, _: *mut i32);
    fn feo_gl_uniform_location(_: feo_gl_uniform_view, _: *const c_char) -> i32;
    fn feo_gl_uniform_block_index(_: feo_gl_uniform_view, _: *const c_char) -> u32;
    fn feo_gl_uniform_bind(_: feo_gl_uniform_view, _: u32, _: u32) -> u32;
    fn feo_gl_uniform_block_name(
        _: feo_gl_uniform_view,
        _: u32,
        _: i32,
        _: *mut i32,
        _: *mut c_char,
    ) -> u32;
    fn feo_gl_uniform_block_property(_: feo_gl_uniform_view, _: u32, _: u32, _: *mut i32) -> u32;
    fn feo_gl_uniform_write(
        _: feo_gl_uniform_view,
        _: i32,
        _: i32,
        _: *const c_void,
        _: usize,
        _: u32,
        _: i32,
        _: usize,
        _: i32,
    ) -> u32;
    fn feo_gl_uniform_read(_: feo_gl_uniform_view, _: i32, _: *mut c_void, _: i32);
    fn feo_gl_egl_api(_: u32, _: *mut u32, _: *mut i32) -> u32;
    fn feo_gl_egl_choose(_: u32, _: *const i32, _: *mut Id, _: i32, _: *mut i32) -> u32;
    fn feo_gl_egl_configs(_: *mut Id, _: i32, _: *mut i32, _: *mut i32) -> u32;
    fn feo_gl_egl_config(_: Id, _: i32, _: *mut i32) -> i32;
    fn feo_gl_egl_string(_: i32) -> *const c_char;
    fn feo_gl_egl_release(_: feo_egl_state, _: feo_egl_binding, _: *mut gl_context);
    fn feo_gl_egl_make(_: feo_egl_state, _: feo_egl_binding, _: Id, _: Id, _: Id, _: Id) -> u32;
    fn feo_gl_egl_context(
        _: feo_egl_state,
        _: Id,
        _: Id,
        _: *const i32,
        _: *const gl_es_version,
        _: usize,
        _: unsafe extern "C" fn(
            *mut gl_context,
            i32,
            i32,
            i32,
            *const gl_es_version,
        ) -> *mut gl_context,
    ) -> Id;
    fn feo_gl_egl_destroy_context(
        _: feo_egl_state,
        _: Id,
        _: unsafe extern "C" fn(*mut gl_context),
    ) -> u32;
    fn feo_gl_egl_surface(
        _: feo_egl_state,
        _: i32,
        _: Id,
        _: *const i32,
        _: i32,
        _: i32,
        _: unsafe extern "C" fn(usize) -> *mut c_void,
    ) -> Id;
    fn feo_gl_egl_query(_: feo_egl_state, _: Id, _: i32, _: *mut i32) -> u32;
    fn feo_gl_egl_destroy_surface(_: feo_egl_state, _: Id) -> u32;
    fn feo_gl_lookup_stub(_: *const feo_gl_history, _: u64) -> *const c_char;
    fn feo_gl_lookup(
        _: *mut feo_gl_history,
        _: *const c_char,
        _: *const hle_ent,
        _: usize,
        _: *const GlAlias,
        _: usize,
        _: *const c_char,
        _: i32,
        _: unsafe extern "C" fn(*const c_char, i32, i32, i32, i32),
    ) -> *mut c_void;
}
