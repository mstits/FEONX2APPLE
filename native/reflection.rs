//! Consume the shader compiler's reflection dictionary once at library load.
//! The renderer reads the C records directly. All pointed-to output uses the
//! system allocator, matching nvn_refl_reset and nvn_refl_free in nvn_refl.h.
use std::{
    borrow::Cow,
    ffi::{c_char, c_void},
    marker::PhantomData,
    ptr,
    sync::OnceLock,
};

type Id = *const c_void;
type Result<T> = std::result::Result<T, String>;
const UTF8: u32 = 0x08000100;

// CoreFoundation toll-free bridging lets us borrow the immutable Foundation
// graph in place. In particular, avoid serializing it to a second JSON buffer.
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFGetTypeID(x: Id) -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFBooleanGetTypeID() -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFArrayGetTypeID() -> usize;
    fn CFDictionaryGetTypeID() -> usize;
    fn CFDictionaryGetCount(x: Id) -> isize;
    fn CFDictionaryGetValue(x: Id, key: Id) -> Id;
    fn CFDictionaryGetKeysAndValues(x: Id, keys: *mut Id, values: *mut Id);
    fn CFArrayGetValueAtIndex(x: Id, index: isize) -> Id;
    fn CFArrayGetCount(x: Id) -> isize;
    fn CFBooleanGetValue(x: Id) -> u8;
    fn CFNumberGetValue(x: Id, ty: isize, dst: *mut c_void) -> u8;
    fn CFStringGetIntValue(x: Id) -> i32;
    fn CFStringGetLength(x: Id) -> isize;
    fn CFStringGetCStringPtr(x: Id, enc: u32) -> *const c_char;
    fn CFStringGetCString(x: Id, buf: *mut c_char, len: isize, enc: u32) -> u8;
    fn CFStringCreateWithBytes(
        alloc: Id,
        bytes: *const u8,
        len: isize,
        enc: u32,
        external: u8,
    ) -> Id;
}
unsafe extern "C" {
    fn calloc(n: usize, size: usize) -> *mut u8;
    fn free(x: *mut c_void);
}

// One immutable CFString per literal call site for the process lifetime.
macro_rules! field {
    ($value:expr, $name:literal) => {{
        static KEY: OnceLock<usize> = OnceLock::new();
        let key = *KEY.get_or_init(|| unsafe {
            CFStringCreateWithBytes(ptr::null(), $name.as_ptr(), $name.len() as isize, UTF8, 0)
                as usize
        });
        $value.get(key as Id)
    }};
}
#[derive(Clone, Copy)]
struct Value<'a>(Id, PhantomData<&'a c_void>);
impl<'a> Value<'a> {
    fn child(self, id: Id) -> Self {
        Self(id, PhantomData)
    }
    fn present(self) -> bool {
        !self.0.is_null()
    }
    fn ty(self) -> usize {
        if self.present() {
            unsafe { CFGetTypeID(self.0) }
        } else {
            0
        }
    }
    fn array(self) -> bool {
        self.ty() == unsafe { CFArrayGetTypeID() }
    }
    fn dict(self) -> bool {
        self.ty() == unsafe { CFDictionaryGetTypeID() }
    }
    fn number(self) -> bool {
        let t = self.ty();
        unsafe { t == CFNumberGetTypeID() || t == CFBooleanGetTypeID() }
    }
    fn string(self) -> bool {
        self.ty() == unsafe { CFStringGetTypeID() }
    }
    fn get(self, key: Id) -> Self {
        if !key.is_null() && self.dict() {
            self.child(unsafe { CFDictionaryGetValue(self.0, key) })
        } else {
            self.child(ptr::null())
        }
    }
    fn len(self) -> usize {
        if self.array() {
            unsafe { CFArrayGetCount(self.0) as usize }
        } else if self.dict() {
            unsafe { CFDictionaryGetCount(self.0) as usize }
        } else {
            0
        }
    }
    fn at(self, i: usize) -> Self {
        if self.array() && i < self.len() {
            self.child(unsafe { CFArrayGetValueAtIndex(self.0, i as isize) })
        } else {
            self.child(ptr::null())
        }
    }
    fn items(self) -> impl Iterator<Item = Self> {
        let count = if self.array() { self.len() } else { 0 };
        (0..count).map(move |i| self.child(unsafe { CFArrayGetValueAtIndex(self.0, i as isize) }))
    }
    fn entries(self) -> impl Iterator<Item = (Self, Self)> {
        let n = if self.dict() { self.len() } else { 0 };
        let mut keys = vec![ptr::null(); n];
        let mut values = vec![ptr::null(); n];
        if n != 0 {
            unsafe { CFDictionaryGetKeysAndValues(self.0, keys.as_mut_ptr(), values.as_mut_ptr()) }
        }
        keys.into_iter()
            .zip(values)
            .map(move |(k, v)| (self.child(k), self.child(v)))
    }
    fn int(self) -> i32 {
        if !self.present() {
            return 0;
        }
        let t = self.ty();
        unsafe {
            if t == CFNumberGetTypeID() {
                // Read at full width before narrowing. Unsigned masks may have bit 31 set.
                let mut v = 0i64;
                CFNumberGetValue(self.0, 4, ptr::from_mut(&mut v).cast());
                v as i32
            } else if t == CFBooleanGetTypeID() {
                i32::from(CFBooleanGetValue(self.0))
            } else if t == CFStringGetTypeID() {
                CFStringGetIntValue(self.0)
            } else {
                0
            }
        }
    }
    fn float(self) -> f32 {
        if self.ty() != unsafe { CFNumberGetTypeID() } {
            return self.int() as f32;
        }
        let mut v = 0.0f32;
        unsafe {
            CFNumberGetValue(self.0, 5, ptr::from_mut(&mut v).cast());
        }
        v
    }
    fn flag(self) -> u8 {
        if self.string() {
            return u8::from(
                self.text().trim_start().starts_with(['Y', 'y', 'T', 't']) || self.int() != 0,
            );
        }
        u8::from(self.int() != 0)
    }
    fn text(self) -> Cow<'a, str> {
        if !self.string() {
            return Cow::Borrowed("");
        }
        // SAFETY: CF owns the direct pointer until the immutable string dies,
        // which cannot occur before the containing graph is released.
        unsafe {
            let p = CFStringGetCStringPtr(self.0, UTF8);
            if !p.is_null() {
                return std::ffi::CStr::from_ptr(p).to_string_lossy();
            }
            let n = CFStringGetLength(self.0) as usize;
            let mut buf = vec![0u8; n.saturating_mul(3).saturating_add(1)];
            if CFStringGetCString(self.0, buf.as_mut_ptr().cast(), buf.len() as isize, UTF8) == 0 {
                return Cow::Borrowed("");
            }
            buf.truncate(buf.iter().position(|&x| x == 0).unwrap_or(buf.len()));
            Cow::Owned(String::from_utf8(buf).unwrap_or_default())
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Op {
    op: u8,
    reg: u8,
    off: u16,
    val: f32,
}
#[repr(C)]
#[derive(Default)]
struct Position {
    attr: u8,
    z_remap: u8,
    nops: [u8; 4],
    ops: [[Op; 16]; 4],
}
#[repr(C)]
struct Binding {
    kind: u8,
    rw: u8,
    dtt: u8,
    dpf: u8,
    reg: u16,
    aid: u16,
    off: u16,
    n: u16,
    soff: u16,
    sreg: u8,
    f1d: u8,
    atom: u8,
    fixw: u16,
    bw: u8,
    raw_id: u8,
    tbx: u16,
    sbx: u8,
    img_rd: u8,
    ptex: u8,
}
#[repr(C)]
struct Vertex {
    loc: u8,
    ct: u8,
    nvn: u8,
    sh: [u8; 3],
}
#[repr(C)]
struct Store {
    reg: u8,
    word: u16,
    value: u32,
}
#[repr(C)]
struct Fetch {
    reg: [u8; 32],
    locn: [u8; 32],
    color: [u8; 8],
    mixed: [u64; 4],
    uv: [i8; 32],
    affine: [i8; 32],
    refs: [[u32; 4]; 32],
    scale: [[u32; 2]; 32],
}
#[repr(C)]
struct Source {
    reg: u8,
    off: u16,
}
#[repr(C)]
pub(crate) struct Reflection {
    nb: i32,
    abi: i32,
    nv: i32,
    b: *mut Binding,
    b_cap: u16,
    v: [Vertex; 32],
    has_vin: u8,
    tg: [u16; 3],
    tg_spill: u32,
    loop_sites: u32,
    mesh_spill: u8,
    first: [Store; 4],
    nfirst: u8,
    route_b: u8,
    has_c1: u8,
    bindless: u8,
    border: u8,
    dynamic: u8,
    tbias_n: u16,
    sblen: u8,
    has_as: u8,
    sblen_fits: u8,
    pool: u8,
    tex_pool: u8,
    img_pool_rw: u8,
    htab: u8,
    drv_read: [u8; 3],
    c1_len: u16,
    pos_attr: i8,
    pos_w1: u8,
    may_discard: u8,
    writes_smask: u8,
    color_mask: u8,
    color_known: u8,
    fcols: u8,
    ucols: u8,
    scols: u8,
    fcols_known: u8,
    reads_prim_id: u8,
    early_z: u8,
    writes_depth: u8,
    pos_far: u8,
    fs_tri: u8,
    fs_tri_z_ubo: u8,
    fs_tri_z_slot: u8,
    fs_tri_z_off: u16,
    fs_tri_z_w: f32,
    pos_expr: *mut Position,
    pos_expr_owned: u8,
    omap: u32,
    omap_known: u8,
    nfc: u8,
    nfo: u8,
    fc_proj: u32,
    scr_locn: u32,
    fc_fpos: u32,
    fc_tiled: u32,
    bf: *mut Fetch,
    bf_owned: u8,
    ngptr: u8,
    gptr_cap: u8,
    gptr: *mut Source,
    pv_mask: u32,
    pvm_mask: u32,
    pv_lib: u8,
    pvm_prims: u8,
    pvm_pull: u8,
    c1: *mut u8,
}

// Numeric tags are part of the pinned nvn_refl.h ABI, including the two
// driver-bank variants and the push-constant form of a driver binding.
mod kind {
    pub const SAMP: u8 = 2;
    pub const TEX: u8 = 3;
    pub const IMG: u8 = 4;
    pub const TBUF: u8 = 5;
    pub const SBUFP: u8 = 6;
    pub const SUPPORT: u8 = 7;
    pub const C1: u8 = 8;
    pub const DRV0: u8 = 9;
    pub const DRV2: u8 = 10;
    pub const SAMPT: u8 = 11;
    pub const UBOP: u8 = 12;
    pub const TEXU: u8 = 13;
    pub const SAMPU: u8 = 14;
    pub const SAMPI: u8 = 15;
    pub const SBUFU: u8 = 16;
    pub const TEXD: u8 = 17;
    pub const SAMPD: u8 = 18;
    pub const TEXA: u8 = 19;
    pub const SAMPA: u8 = 20;
    pub const GEOMETRY: u8 = 21;
    pub const TEXP: u8 = 22;
    pub const SAMPP: u8 = 23;
    pub const TEXH: u8 = 24;
    pub const SAMPH: u8 = 25;
    pub const BORDER: u8 = 26;
    pub const PUSH: u8 = 27;
    pub const GMEM: u8 = 28;
    pub const GMEML: u8 = 29;
    pub const IMGU: u8 = 30;
    pub const TBUFU: u8 = 31;
    pub const CBSIZE: u8 = 32;
    pub const SBUFQ: u8 = 33;
    pub const TBIAS: u8 = 34;
    pub const SBLEN: u8 = 35;
    pub const RT_SCENE: u8 = 36;
    pub const RT_PARAMETERS: u8 = 37;
    pub const RT_ERRORS: u8 = 38;
    pub const RT_INSTANCE_SBT: u8 = 39;
    pub const RT_BANK0: u8 = 40;
    pub const RT_BANK3: u8 = 41;
    pub const RT_VFT: u8 = 42;
    pub const IMGP: u8 = 43;
    pub const TEXQUERY: u8 = 44;
    pub const IMGQ: u8 = 45;
    pub const AS: u8 = 46;
    pub const TEXMETA: u8 = 47;
    pub const CBUF: u8 = 1;
}
use kind::*;

const _: () = {
    assert!(size_of::<Reflection>() == 408 && size_of::<Binding>() == 28);
    assert!(size_of::<Position>() == 520 && size_of::<Op>() == 8);
    assert!(size_of::<Fetch>() == 936 && size_of::<Source>() == 4);
    assert!(std::mem::offset_of!(Reflection, pos_expr) == 320);
    assert!(std::mem::offset_of!(Reflection, c1) == 400);
};

// SAFETY: only used for nonempty bounded arrays of zero-valid C records.
// The returned slice is the sole mutable view during conversion.
unsafe fn allocate<T>(dst: &mut *mut T, n: usize) -> Result<&mut [T]> {
    let p = unsafe { calloc(n, size_of::<T>()) }.cast::<T>();
    if p.is_null() {
        return Err("out of memory".to_owned());
    }
    *dst = p;
    Ok(unsafe { std::slice::from_raw_parts_mut(p, n) })
}

const TEX_2D: u8 = 2;
const TEX_BUFFER: u8 = 9;
const C2_SAMPLERS: i32 = 0x568;
const C2_END: i32 = C2_SAMPLERS + 8 * 128;
const BIAS_LIMIT: i32 = 512;
const TABLE_SLOTS: i32 = 32;

impl Binding {
    fn texture(&mut self, ty: &str) {
        // MTLTextureType. Test the longer prefixes first.
        self.dtt = if ty.starts_with("texture2d_ms_array") || ty.starts_with("depth2d_ms_array") {
            8
        } else if ty.starts_with("texture2d_ms") || ty.starts_with("depth2d_ms") {
            4
        } else if ty.starts_with("texture2d_array") || ty.starts_with("depth2d_array") {
            3
        } else if ty.starts_with("texturecube_array") || ty.starts_with("depthcube_array") {
            6
        } else if ty.starts_with("texturecube") || ty.starts_with("depthcube") {
            5
        } else if ty.starts_with("texture3d") {
            7
        } else if ty.starts_with("texture1d_array") {
            1
        } else if ty.starts_with("texture1d") {
            0
        } else if ty.starts_with("texture_buffer") {
            TEX_BUFFER
        } else {
            TEX_2D
        };
        self.dpf = if ty.starts_with("depth") {
            3
        } else if ty.contains("<uint") || ty.contains("<ulong") {
            1
        } else if ty.contains("<int") {
            2
        } else {
            0
        };
    }
    fn image(&mut self, b: Value<'_>, ty: &str) {
        self.texture(ty);
        self.img_rd = u8::from(ty.contains("access::read_write"));
        self.atom = field!(b, "atomic").flag() * (1 + u8::from(ty.contains("<ulong")));
        self.rw = u8::from(
            self.img_rd != 0
                || ty.contains("access::write")
                || (self.kind == IMGP && self.atom != 0),
        );
    }
    fn handle(&mut self, b: Value<'_>) {
        self.off = field!(b, "off").int() as u16;
        let extra = field!(b, "soff");
        if extra.present() {
            self.soff = (extra.int() as u16).wrapping_add(1);
            self.sreg = field!(b, "sreg").int() as u8;
        }
    }
    fn rows(&self) -> bool {
        self.f1d != 0 && self.dtt == TEX_2D
    }
    fn entries(&self) -> i32 {
        i32::from(self.n.max(1)) * if self.rows() { 2 } else { 1 }
    }

    fn tables(&mut self, b: Value<'_>, name: &str) -> Result<()> {
        let bias = field!(b, "tbx");
        if bias.present() {
            let x = bias.int();
            let ok = matches!(self.kind, IMG | IMGU | IMGQ | TBUF | TBUFU)
                || (matches!(self.kind, TEXA | TEXD) && self.dtt == TEX_BUFFER)
                || self.rows();
            if !ok || x < 0 || x > BIAS_LIMIT - self.entries() {
                return Err(format!(
                    "B binding {name}: offset table index {x} of a binding that is not an image or buffer texture, nor buffer rows"
                ));
            }
            self.tbx = (x + 1) as u16;
        }
        let length = field!(b, "sbx");
        if length.present() {
            let x = length.int();
            if !(0..TABLE_SLOTS).contains(&x) || !matches!(self.kind, SBUFP | UBOP | SBUFU | SBUFQ)
            {
                return Err(format!(
                    "B binding {name}: length table slot {x} of a binding that is not a storage buffer"
                ));
            }
            self.sbx = (x + 1) as u8;
        }
        let border = field!(b, "border_bit");
        if border.present() {
            let bit = border.int();
            if !(0..TABLE_SLOTS).contains(&bit)
                || !matches!(self.kind, SAMP | SAMPT | SAMPU | SAMPI)
                || self.n != 0
            {
                return Err(format!(
                    "B binding {name}: border colour twin {bit} of a binding that is not one sampler"
                ));
            }
            self.bw = (bit + 1) as u8;
        }
        Ok(())
    }
}

fn array_type(ty: &str) -> Option<(&str, i32)> {
    // Zero denotes a scalar. Never use it for an invalid or overflowing length.
    let Some(array) = ty.trim().strip_prefix("array<") else {
        return Some((ty, 0));
    };
    let (elem, size) = array.strip_suffix('>')?.rsplit_once(',')?;
    let n = size.trim().parse::<i32>().ok()?;
    (n > 0).then_some((elem.trim(), n))
}
fn diagnostic_name(v: Value<'_>) -> Cow<'_, str> {
    if v.string() {
        v.text()
    } else {
        Cow::Borrowed("(null)")
    }
}

impl Reflection {
    fn pointers(&mut self, sources: Value<'_>, name: &str) -> Result<()> {
        if !sources.present() {
            return Ok(());
        }
        if !sources.array() || sources.len() > 64 || !self.gptr.is_null() {
            return Err(format!(
                "B binding {name}: invalid or duplicate raw pointer sources"
            ));
        }
        if sources.len() == 0 {
            return Ok(());
        }
        let rows = unsafe { allocate(&mut self.gptr, sources.len())? };
        self.gptr_cap = rows.len() as u8;
        for (row, e) in rows.iter_mut().zip(sources.items()) {
            if !e.array() || e.len() != 2 || !e.items().all(|x| x.number()) {
                return Err(format!(
                    "B binding {name}: a raw pointer source is not [slot, byte]"
                ));
            }
            let (slot, byte) = (e.at(0).int(), e.at(1).int());
            if !(0..16).contains(&slot) || !(0..=0xfff8).contains(&byte) {
                return Err(format!(
                    "B binding {name}: raw pointer slot {slot} byte {byte} out of range"
                ));
            }
            row.reg = slot as u8;
            row.off = byte as u16;
            self.ngptr += 1;
        }
        Ok(())
    }

    fn binding(&mut self, b: Value<'_>, r: &mut Binding, name: &str) -> Result<()> {
        let k = diagnostic_name(field!(b, "kind"));
        let reg = field!(b, "reg");
        let slot = if reg.number() { reg.int() } else { -1 };
        r.reg = slot.max(0) as u16;
        r.aid = field!(b, "arg_id").int() as u16;
        r.raw_id = field!(b, "raw_id").flag();
        let ty = field!(b, "msl_type").text();
        let (el, mut n) =
            array_type(&ty).ok_or_else(|| format!("B binding {name}: invalid array length"))?;
        r.kind = match k.as_ref() {
            "cbuf" => CBUF,
            "c1" => C1,
            "support" => SUPPORT,
            "cbsize" => CBSIZE,
            "samp" => SAMP,
            "samp_tex" => SAMPT,
            "samp_id" => SAMPI,
            "tex" => TEX,
            "tex_ubo" => TEXU,
            "samp_ubo" => SAMPU,
            "tex_pool" => TEXP,
            "tex_query" => TEXQUERY,
            "tex_meta" => TEXMETA,
            "samp_pool" => SAMPP,
            "img_pool" => IMGP,
            "tex_htab" => TEXH,
            "samp_htab" => SAMPH,
            "tex_c2d" => TEXD,
            "samp_c2d" => SAMPD,
            "tex_c2a" => TEXA,
            "samp_c2a" => SAMPA,
            "img" => IMG,
            "img_ubo" => IMGU,
            "img_push" => IMGQ,
            "tbuf" => TBUF,
            "tbuf_ubo" => TBUFU,
            "sbuf" => SBUFP,
            "sbuf_ubo" => SBUFU,
            "sbuf_push" => SBUFQ,
            "ubo_ptr" => UBOP,
            "geometry" => GEOMETRY,
            "gmem_map" => GMEM,
            "gmem_log" => GMEML,
            "as_slot" => AS,
            "rt_scene" => RT_SCENE,
            "rt_parameters" => RT_PARAMETERS,
            "rt_errors" => RT_ERRORS,
            "rt_instance_sbt" => RT_INSTANCE_SBT,
            "rt_bank0" => RT_BANK0,
            "rt_bank3" => RT_BANK3,
            "rt_vft" => RT_VFT,
            "sblen" => SBLEN,
            "tbias" => TBIAS,
            "border" => BORDER,
            "drvcb" => match field!(b, "bank").int() {
                24 => PUSH,
                2 => DRV2,
                _ => DRV0,
            },
            _ => return Err(format!("B binding kind {k} not implemented ({name})")),
        };
        match r.kind {
            CBUF => {
                let fixed = field!(b, "fixed").int();
                if !(0..=65536).contains(&fixed) || fixed % 4 != 0 {
                    return Err(format!(
                        "B binding {name}: {fixed} bytes read at fixed offsets"
                    ));
                }
                r.fixw = (fixed / 4) as u16;
            }
            TEX => r.texture(&ty),
            TEXU | SAMPU => {
                if r.kind == TEXU {
                    r.texture(el);
                }
                r.handle(b);
                self.bindless = 1;
                if !(0..=32).contains(&n) {
                    return Err(format!("B binding {name}: array of {n}"));
                }
                r.n = n as u16;
            }
            TEXP | SAMPP | IMGP => {
                self.bindless = 1;
                self.pool = 1;
                if r.kind == TEXP {
                    r.texture(&field!(b, "elem").text());
                    self.tex_pool = 1;
                } else if r.kind == IMGP {
                    r.image(b, &field!(b, "elem").text());
                    if r.rw != 0 && r.dtt != TEX_BUFFER {
                        self.img_pool_rw = 1;
                    }
                }
            }
            TEXMETA if !(0..256).contains(&slot) => {
                return Err(format!(
                    "B binding {name}: texture metadata slot {slot} out of range"
                ));
            }
            TEXH | SAMPH => {
                if r.kind == TEXH {
                    r.texture(&field!(b, "elem").text());
                }
                r.handle(b);
                self.bindless = 1;
                self.htab = 1;
            }
            TEXD | SAMPD => {
                if !(1..=32).contains(&n) {
                    return Err(format!("B binding {name}: array of {n}"));
                }
                if r.kind == SAMPD {
                    if !el.starts_with("sampler") {
                        return Err(format!(
                            "B binding {name}: dynamic slot sampler array of {el}"
                        ));
                    }
                } else if el.starts_with("texture") || el.starts_with("depth") {
                    r.texture(el);
                } else {
                    return Err(format!(
                        "B binding {name}: dynamic slot texture array of {el}"
                    ));
                }
                r.n = n as u16;
                self.dynamic = 1;
            }
            TEXA | SAMPA => {
                let off = field!(b, "off").int();
                let soff = field!(b, "soff").int();
                if n == 0
                    && r.kind == TEXA
                    && (ty.starts_with("texture") || ty.starts_with("depth"))
                    && (C2_SAMPLERS..C2_END).contains(&off)
                    && off % 8 == 0
                {
                    n = 1;
                }
                if !(1..=C2_END / 8).contains(&n) {
                    return Err(format!("B binding {name}: array of {n}"));
                }
                if !(0..C2_END).contains(&soff) || soff % 8 != 0 {
                    return Err(format!(
                        "B binding {name}: sampler word at c2 byte {:#x}",
                        soff as u32
                    ));
                }
                r.n = n as u16;
                r.off = off as u16;
                r.soff = soff as u16;
                if r.kind == TEXA {
                    r.texture(el);
                }
            }
            IMG | IMGU | IMGQ => {
                if r.kind != IMG {
                    let off = field!(b, "off").int();
                    if r.kind == IMGQ && !(0..=2044).contains(&off) {
                        return Err(format!(
                            "B binding {name}: push constant image offset {:#x} out of range",
                            off as u32
                        ));
                    }
                    r.off = off as u16;
                    self.bindless = 1;
                }
                r.image(b, &ty);
            }
            TBUF | TBUFU => {
                r.texture(&ty);
                r.dtt = 0;
                if r.kind == TBUFU {
                    r.handle(b);
                    self.bindless = 1;
                }
            }
            SBUFP | SBUFU | SBUFQ => {
                let rw = field!(b, "rw");
                r.rw = if rw.present() {
                    rw.flag()
                } else {
                    u8::from(!ty.starts_with("const "))
                };
                if r.kind != SBUFP {
                    r.off = field!(b, "off").int() as u16;
                }
            }
            GEOMETRY if !(0..=4).contains(&slot) => {
                return Err("invalid geometry helper slot".into());
            }
            GMEM => {
                r.rw = field!(b, "rw").flag();
                self.pointers(field!(b, "pointers"), name)?;
            }
            GMEML => r.rw = 1,
            AS => {
                if !(0..32).contains(&slot) {
                    return Err(format!(
                        "B binding {name}: acceleration structure slot {slot} out of range"
                    ));
                }
                self.has_as = 1;
            }
            SBLEN => {
                if self.sblen != 0 {
                    return Err(format!("B binding {name}: a second length table"));
                }
                self.sblen = 1;
            }
            TBIAS => {
                let len = field!(b, "n").int();
                if !(4..=BIAS_LIMIT).contains(&len) || len % 4 != 0 || self.tbias_n != 0 {
                    return Err(format!("B binding {name}: offset table of {len} entries"));
                }
                self.tbias_n = len as u16;
            }
            BORDER => {
                if self.border != 0 {
                    return Err("two border colour blocks".into());
                }
                self.border = (self.nb + 1) as u8;
            }
            _ => {}
        }
        if matches!(r.kind, TEX | TEXP | TEXU | TEXA | TEXD | SAMPD) {
            r.f1d = field!(b, "fetch1d").flag();
        }
        r.tables(b, name)?;
        if slot < 0
            && matches!(
                r.kind,
                CBUF | SAMP
                    | SAMPT
                    | TEX
                    | IMG
                    | TBUF
                    | SBUFP
                    | UBOP
                    | SBUFU
                    | TEXU
                    | SAMPU
                    | SAMPI
                    | IMGU
                    | TBUFU
                    | TEXH
                    | SAMPH
                    | TEXMETA
            )
        {
            return Err(format!("B binding {name} has no resolved slot number"));
        }
        Ok(())
    }

    fn bindings(&mut self, j: Value<'_>) -> Result<()> {
        let list = field!(j, "bindings");
        if !list.array() {
            return Err("missing bindings".into());
        }
        let n = list.len();
        if n > 255 {
            return Err(format!("{n} bindings, over the limit 255"));
        }
        if n != 0 {
            unsafe { allocate(&mut self.b, n)? };
            self.b_cap = n as u16;
        }
        self.route_b = 1;
        // The binding array is separately allocated. self.binding updates
        // flags and optional side tables, without mutating self.b.
        let rows: &mut [Binding] = if n == 0 {
            &mut []
        } else {
            unsafe { std::slice::from_raw_parts_mut(self.b, n) }
        };
        let mut names = Vec::with_capacity(n);
        for (b, row) in list.items().zip(rows.iter_mut()) {
            let name = diagnostic_name(field!(b, "msl_name"));
            self.binding(b, row, &name)?;
            self.nb += 1;
            names.push(name);
        }
        self.sblen_fits = u8::from(self.sblen != 0 && rows.iter().any(|r| r.sbx != 0));
        // The table is capped at 255 rows. Preserve the first matching
        // texture for a sampler, including the optional border twin.
        for i in 0..n {
            let r = &rows[i];
            if !matches!(r.kind, SAMP | SAMPU | SAMPI) {
                continue;
            }
            let mut name = names[i].as_ref();
            if r.bw != 0 {
                name = name.strip_suffix("_w").unwrap_or(name);
            }
            if let Some(target) = name.strip_suffix("Smplr")
                && let Some(index) = rows.iter().zip(&names).position(|(t, k)| {
                    ((t.kind == TEX && r.n == 0)
                        || (t.kind == TEXU && r.n == t.n)
                        || (t.kind == TEXA && r.n == 0 && t.n == 1))
                        && k == target
                })
            {
                rows[i].ptex = (index + 1) as u8;
            }
        }
        for (i, r) in rows.iter().enumerate() {
            if r.tbx != 0 && i32::from(r.tbx) - 1 + r.entries() > i32::from(self.tbias_n) {
                return Err(format!(
                    "B binding {i}: offset table entries {} + {} past the table's {}",
                    r.tbx - 1,
                    r.entries(),
                    self.tbias_n
                ));
            }
            if r.sbx != 0 && self.sblen == 0 {
                return Err(format!(
                    "B binding {i}: a bounded storage buffer in a shader with no length table"
                ));
            }
        }
        if self.dynamic != 0 && rows.iter().any(|r| matches!(r.kind, TEXP | SAMPP)) {
            return Err("dynamic c2 slot array conflicts with pooled texture/sampler handles in the same shader".into());
        }
        let reads = field!(j, "drv_reads");
        self.drv_read[0] =
            u8::from(field!(reads, "0").present() || rows.iter().any(|r| r.kind == DRV0));
        self.drv_read[2] =
            u8::from(field!(reads, "2").present() || rows.iter().any(|r| r.kind == DRV2));
        let missing = field!(j, "drv_unfillable");
        if missing.array() && missing.len() > 0 {
            let words = missing
                .items()
                .map(|x| x.text())
                .collect::<Vec<_>>()
                .join(" ");
            return Err(format!(
                "reads driver-bank locations at run time that the replay layer cannot fill: {words}"
            ));
        }
        Ok(())
    }

    fn constants(&mut self, c1: Value<'_>) -> Result<()> {
        if !c1.string() {
            return Ok(());
        }
        let len = unsafe { CFStringGetLength(c1.0) } as usize;
        let n = len / 2;
        if n > 65535 || !len.is_multiple_of(2) {
            return Err(format!(
                "c1 is {n} bytes: over the limit or an odd hex length"
            ));
        }
        if n == 0 {
            return Ok(());
        }
        let s = c1.text();
        if s.len() != len || !s.is_ascii() {
            return Err("c1 is not an ASCII hex string".into());
        }
        let dst = unsafe { allocate(&mut self.c1, n) }?;
        self.has_c1 = 1;
        self.c1_len = n as u16;
        // Convert pairs directly, avoiding an autoreleased NSString per byte.
        for (out, pair) in dst.iter_mut().zip(s.as_bytes().as_chunks::<2>().0.iter()) {
            let digit = |x: u8| (x as char).to_digit(16).map(|d| d as u8);
            *out = match (digit(pair[0]), digit(pair[1])) {
                (Some(hi), Some(lo)) => hi * 16 + lo,
                (Some(hi), None) => hi,
                (None, Some(lo)) if pair[0] == b'-' => lo.wrapping_neg(),
                (None, Some(lo)) if pair[0] == b'+' || pair[0].is_ascii_whitespace() => lo,
                _ => 0,
            };
        }
        Ok(())
    }

    fn vertices(&mut self, j: Value<'_>) -> Result<()> {
        let mut used = 0u32;
        for x in field!(j, "vertex_inputs").items() {
            let loc = field!(x, "location").int();
            if !(0..32).contains(&loc) || self.nv >= 32 {
                return Err(format!("B vertex input {loc} out of range"));
            }
            let ty = field!(x, "msl_type").text();
            let ct = if ty.starts_with("uint") {
                1
            } else if ty.starts_with("int") {
                2
            } else {
                0
            };
            self.v[self.nv as usize] = Vertex {
                loc: loc as u8,
                nvn: loc as u8,
                ct,
                sh: [255; 3],
            };
            self.nv += 1;
            used |= 1 << loc;
        }
        let vin = field!(j, "vin");
        for x in field!(vin, "shadow").items() {
            let loc = field!(x, "location").int();
            let Some(v) = self.v[..self.nv as usize]
                .iter_mut()
                .find(|v| i32::from(v.loc) == loc && loc < 31)
            else {
                return Err(format!(
                    "shadow input for location {loc}, which is not a 0-30 input"
                ));
            };
            for (name, ct, value) in [
                ("float", 0, field!(x, "float")),
                ("sint", 2, field!(x, "sint")),
                ("uint", 1, field!(x, "uint")),
            ] {
                if !value.present() {
                    continue;
                }
                let i = value.int();
                if !(0..31).contains(&i) || used & (1 << i) != 0 || v.ct == ct {
                    return Err(format!(
                        "shadow input {name} of location {loc} at attribute {i}: out of 0-30, collides or of the input's own type"
                    ));
                }
                used |= 1 << i;
                self.has_vin = 1;
                v.sh[ct as usize] = i as u8;
            }
        }
        Ok(())
    }
    fn raster(&mut self, ra: Value<'_>) {
        self.pos_attr = -1;
        self.may_discard = 1;
        self.writes_smask = 1;
        if !ra.dict() {
            return;
        }
        let pos = field!(ra, "pos_attr");
        if pos.present() {
            let i = pos.int();
            if (0..16).contains(&i) {
                self.pos_attr = i as i8;
            }
            self.pos_w1 = u8::from(field!(ra, "pos_w").text() == "one");
        }
        let discard = field!(ra, "discard");
        let mask = field!(ra, "sample_mask");
        self.may_discard = u8::from(!discard.present() || discard.int() != 0);
        self.writes_smask = u8::from(!mask.present() || mask.int() != 0);
        self.reads_prim_id = u8::from(field!(ra, "primitive_id").int() != 0);
        self.early_z = u8::from(field!(ra, "early_z").int() != 0);
        self.writes_depth = u8::from(field!(ra, "writes_depth").int() != 0);
        self.pos_far = u8::from(field!(ra, "far").int() != 0);
        self.fs_tri = field!(ra, "fs_tri").int() as u8;
        let z = field!(ra, "fs_tri_z_ubo");
        if z.array() && z.len() == 4 && z.items().all(Value::number) {
            let (slot, byte, w) = (z.at(0).int(), z.at(1).int(), z.at(2).float());
            if valid_uniform(slot, byte) && w.is_finite() && w > 0.0 {
                self.fs_tri_z_ubo = 1 | u8::from(z.at(3).int() != 0) << 1;
                self.fs_tri_z_slot = slot as u8;
                self.fs_tri_z_off = byte as u16;
                self.fs_tri_z_w = w;
            }
        }
        let expr = field!(ra, "pos_expr");
        if expr.dict()
            && let Ok(dst) = unsafe { allocate(&mut self.pos_expr, 1) }
        {
            if position(expr, &mut dst[0]) {
                self.pos_expr_owned = 1;
            } else {
                // Position proofs are optional. Bad proofs must not mask
                // otherwise valid shaders or survive a partial decode.
                unsafe { free(self.pos_expr.cast()) }
                self.pos_expr = ptr::null_mut();
            }
        }
        let colors = field!(ra, "colors");
        self.color_mask = mask32(colors) as u8;
        self.color_known = u8::from(colors.array());
        let floats = field!(ra, "float_colors");
        if floats.number() {
            self.fcols = floats.int() as u8;
            self.fcols_known = 1;
            self.ucols = field!(ra, "uint_colors").int() as u8;
            self.scols = field!(ra, "sint_colors").int() as u8;
        }
        let omap = field!(ra, "omap");
        if omap.number() {
            self.omap = omap.int() as u32;
            self.omap_known = 1;
        }
        self.scr_locn = mask32(field!(ra, "screen"));
    }

    fn fetch(&mut self, ra: Value<'_>, fe: Value<'_>) -> Result<()> {
        let affine = field!(ra, "uv_affine");
        let uv = field!(ra, "uv_from_attr");
        let needed = fe.dict() || affine.dict() && affine.len() > 0 || uv.dict() && uv.len() > 0;
        if !needed {
            return Ok(());
        }
        let bf = &mut unsafe { allocate(&mut self.bf, 1)? }[0];
        self.bf_owned = 1;
        bf.uv.fill(-1);
        bf.affine.fill(-1);
        'varying: for (key, x) in affine.entries() {
            let (l, a) = (key.int(), field!(x, "attr").int());
            if !(0..32).contains(&l) || !(0..16).contains(&a) {
                continue;
            }
            let refs = [
                field!(x, "sx"),
                field!(x, "ox"),
                field!(x, "sy"),
                field!(x, "oy"),
            ];
            for (dst, r) in bf.refs[l as usize].iter_mut().zip(refs) {
                let Some(v) = uniform_ref(r) else {
                    continue 'varying;
                };
                *dst = v;
            }
            bf.affine[l as usize] = a as i8;
        }
        for (key, x) in uv.entries() {
            let (l, a) = (key.int(), x.int());
            if (0..32).contains(&l) && (0..16).contains(&a) {
                bf.uv[l as usize] = a as i8;
            }
        }
        for c in field!(fe, "calls").items() {
            let i = field!(c, "fc").int();
            let reg = field!(c, "tex_reg").int();
            let mut location = field!(c, "varying_locn").int();
            let pos = field!(c, "frag_pos");
            if pos.array() {
                if pos.len() != 2 || !(0..32).contains(&i) {
                    return Err(format!(
                        "fetch call {i}: frag_pos is not two uniform references"
                    ));
                }
                for (dst, r) in bf.scale[i as usize].iter_mut().zip(pos.items()) {
                    *dst = uniform_ref(r).ok_or_else(|| {
                        format!("fetch call {i}: frag_pos uniform reference out of range")
                    })?;
                }
                self.fc_fpos |= 1 << i;
                location = 255;
            } else if field!(c, "tiled").int() != 0 {
                if !(0..32).contains(&i) {
                    return Err(format!("fetch call {i} out of range"));
                }
                self.fc_tiled |= 1 << i;
                location = 254;
            } else if !(0..32).contains(&location) {
                location = -1;
            }
            if i != i32::from(self.nfc) || i >= 32 || !(0..256).contains(&reg) || location < 0 {
                return Err(format!(
                    "fetch call table not contiguous or out of range (entry {i})"
                ));
            }
            if field!(c, "proj").int() != 0 {
                self.fc_proj |= 1 << i;
            }
            bf.reg[i as usize] = reg as u8;
            bf.locn[i as usize] = location as u8;
            self.nfc += 1;
        }
        for x in field!(fe, "mixed_regs").items() {
            let reg = x.int();
            if (0..256).contains(&reg) {
                bf.mixed[reg as usize / 64] |= 1 << (reg % 64);
            }
        }
        for u in field!(fe, "outputs").items() {
            if self.nfo >= 8 {
                return Err("more than 8 fetch outputs".into());
            }
            bf.color[self.nfo as usize] = field!(u, "color").int() as u8;
            self.nfo += 1;
        }
        Ok(())
    }

    fn decode(&mut self, j: Value<'_>) -> Result<()> {
        if field!(j, "route").text() != "B" {
            return Err(
                "not a B reflection (route ≠ B; route A / PC-chain reflection is retired)".into(),
            );
        }
        self.bindings(j)?;
        self.constants(field!(j, "c1"))?;
        self.vertices(j)?;
        let ra = field!(j, "raster");
        self.raster(ra);
        self.fetch(ra, field!(j, "fetch"))?;
        let tg = field!(j, "threadgroup_size");
        if tg.array() && tg.len() == 3 {
            for (dst, x) in self.tg.iter_mut().zip(tg.items()) {
                *dst = x.int() as u16;
            }
        }
        self.tg_spill = field!(j, "tg_spill").int() as u32;
        self.loop_sites = field!(j, "loop_sites").len() as u32;
        self.mesh_spill = field!(j, "mesh_spill").flag();
        self.pv_mask = mask32(field!(j, "per_vertex"));
        self.pv_lib = field!(j, "per_vertex_lib").flag();
        let pvm = field!(j, "pvm");
        self.pvm_mask = mask32(field!(pvm, "locs"));
        let prims = field!(pvm, "prims").int();
        if (1..=32).contains(&prims) {
            self.pvm_prims = prims as u8;
        }
        self.pvm_pull = field!(pvm, "pull").flag();
        for store in field!(j, "first_store").items() {
            if self.nfirst >= 4 {
                return Err("more than 4 first-invocation stores".into());
            }
            let reg = field!(store, "reg").int();
            if !(0..16).contains(&reg) {
                return Err(format!("first-invocation store to storage slot {reg}"));
            }
            let dst = &mut self.first[self.nfirst as usize];
            dst.reg = reg as u8;
            dst.word = field!(store, "word").int() as u16;
            dst.value = field!(store, "value").int() as u32;
            self.nfirst += 1;
        }
        Ok(())
    }
}

fn mask32(v: Value<'_>) -> u32 {
    v.items()
        .map(Value::int)
        .filter(|n| (0..32).contains(n))
        .fold(0, |m, n| m | 1 << n)
}
fn valid_uniform(slot: i32, off: i32) -> bool {
    (0..16).contains(&slot) && (0..=65532).contains(&off) && off % 4 == 0
}
fn uniform_ref(r: Value<'_>) -> Option<u32> {
    if !r.array() || r.len() != 3 {
        return None;
    }
    let (slot, vec, comp) = (r.at(0).int(), r.at(1).int(), r.at(2).int());
    if !(0..16).contains(&slot) || !(0..4096).contains(&vec) || !(0..4).contains(&comp) {
        return None;
    }
    Some((slot << 16 | vec << 2 | comp) as u32)
}

// The optional position proof is four bounded RPN programs. Validate every
// operand and the stack depth before publishing it to the draw code.
fn position(expr: Value<'_>, dst: &mut Position) -> bool {
    let attr = field!(expr, "attr");
    let ops = field!(expr, "ops");
    if !attr.number() || !(0..16).contains(&attr.int()) || !ops.array() || ops.len() != 4 {
        return false;
    }
    dst.attr = attr.int() as u8;
    dst.z_remap = u8::from(field!(expr, "z_remap").int() != 0);
    for (c, channel) in ops.items().enumerate() {
        if !channel.array() || !(1..=16).contains(&channel.len()) {
            return false;
        }
        let mut depth = 0;
        for (inst, op) in channel.items().zip(&mut dst.ops[c]) {
            if !inst.array() || !inst.at(0).string() {
                return false;
            }
            let arg = inst.at(1);
            let index = arg.int();
            op.op = match (inst.at(0).text().as_ref(), inst.len()) {
                ("c", 2) if arg.number() => {
                    depth += 1;
                    op.val = arg.float();
                    1
                }
                ("a", 2) if arg.number() && (0..4).contains(&index) => {
                    depth += 1;
                    op.reg = index as u8;
                    2
                }
                ("u", 3)
                    if arg.number()
                        && inst.at(2).number()
                        && valid_uniform(index, inst.at(2).int()) =>
                {
                    depth += 1;
                    op.reg = index as u8;
                    op.off = inst.at(2).int() as u16;
                    3
                }
                ("n", 1) if depth >= 1 => 4,
                ("+", 1) if depth >= 2 => {
                    depth -= 1;
                    5
                }
                ("-", 1) if depth >= 2 => {
                    depth -= 1;
                    6
                }
                ("*", 1) if depth >= 2 => {
                    depth -= 1;
                    7
                }
                ("f", 1) if depth >= 3 => {
                    depth -= 2;
                    8
                }
                _ => return false,
            };
            if depth > 8 {
                return false;
            }
        }
        if depth != 1 {
            return false;
        }
        dst.nops[c] = channel.len() as u8;
    }
    true
}

// NvShader's ordinary initializer reserves reusable storage for synthetic
// and manually built shaders. Compact shaders let the JSON reader allocate
// exactly the arrays they need. The renderer zeroes all ivars before init.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_shader_init(r: &mut Reflection) {
    unsafe {
        r.b = calloc(255, size_of::<Binding>()).cast();
        if !r.b.is_null() {
            r.b_cap = 255;
        }
        r.bf = calloc(1, size_of::<Fetch>()).cast();
        if let Some(fetch) = r.bf.as_mut() {
            r.bf_owned = 1;
            fetch.uv.fill(-1);
            fetch.affine.fill(-1);
        }
        r.gptr = calloc(64, size_of::<Source>()).cast();
        if !r.gptr.is_null() {
            r.gptr_cap = 64;
        }
    }
}

// The caller holds a live reflection with nb bindings. Each argument slot
// is one GPU address, including the implicit element of a scalar binding.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_shader_arguments(r: &Reflection) -> usize {
    if r.nb <= 0 {
        return 0;
    }
    let bindings = unsafe { std::slice::from_raw_parts(r.b, r.nb as usize) };
    bindings
        .iter()
        .map(|b| usize::from(b.aid) + usize::from(b.n.max(1)))
        .max()
        .unwrap_or_default()
        * size_of::<u64>()
}

/// # Safety
/// The caller borrows an immutable Foundation JSON graph for this call, a fresh
/// writable nvn_refl and an optional disjoint error buffer of the stated size.
/// On success release the reflection exactly once with nvn_refl_free.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn nvn_refl_from_json(
    j: Id,
    out: *mut Reflection,
    err: *mut c_char,
    len: i32,
) -> i32 {
    if out.is_null() {
        return 1;
    }
    // This record has only primitive numeric fields and nullable pointers.
    let r = unsafe {
        out.write_bytes(0, 1);
        &mut *out
    };
    let Err(reason) = r.decode(Value(j, PhantomData)) else {
        return 0;
    };
    // All non-null pointers in this fresh output were allocated by this
    // invocation. Match the header's cleanup before returning an error.
    unsafe {
        free(r.b.cast());
        r.b = ptr::null_mut();
        r.b_cap = 0;
        free(r.gptr.cast());
        r.gptr = ptr::null_mut();
        r.gptr_cap = 0;
        free(r.bf.cast());
        r.bf = ptr::null_mut();
        r.bf_owned = 0;
        free(r.pos_expr.cast());
        r.pos_expr = ptr::null_mut();
        r.pos_expr_owned = 0;
        free(r.c1.cast());
        r.c1 = ptr::null_mut();
        if !err.is_null() && len > 0 {
            let n = reason.len().min(len as usize - 1);
            ptr::copy_nonoverlapping(reason.as_ptr(), err.cast(), n);
            *err.add(n) = 0;
        }
    }
    1
}
