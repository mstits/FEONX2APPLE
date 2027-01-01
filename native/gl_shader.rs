// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! OpenGL reflection tables shared by the offline loader and capture compiler.
//! Read the original FILE stream (which may come from a memory-backed trailer).
//! Names and keys are bytes. No UTF-8 conversion or per-token allocation.
use std::{
    ffi::{CStr, c_char, c_void},
    mem::offset_of,
    ptr,
};

type File = *mut c_void;
unsafe extern "C" {
    fn fgets(line: *mut c_char, size: i32, file: File) -> *mut c_char;
    fn ferror(file: File) -> i32;
    fn __error() -> *mut i32;
    fn strerror(code: i32) -> *mut c_char;
    fn dm_log(fmt: *const c_char, ...);
    fn calloc(n: usize, size: usize) -> *mut u8;
    fn realloc(p: *mut c_void, size: usize) -> *mut c_void;
}

const UNITS: i32 = 96;
const BINDINGS: i32 = 72;

// Order matches the renderer's T_FLOAT .. T_OTHER enum.
fn type_code(name: &[u8]) -> u8 {
    match name {
        b"float" => 0,
        b"vec2" => 1,
        b"vec3" => 2,
        b"vec4" => 3,
        b"int" => 4,
        b"ivec2" => 5,
        b"ivec3" => 6,
        b"ivec4" => 7,
        b"uint" => 8,
        b"uvec2" => 9,
        b"uvec3" => 10,
        b"uvec4" => 11,
        b"bool" => 12,
        b"mat2" => 13,
        b"mat3" => 14,
        b"mat4" => 15,
        b"mat2x3" => 16,
        b"mat2x4" => 17,
        b"mat3x2" => 18,
        b"mat3x4" => 19,
        b"mat4x2" => 20,
        b"mat4x3" => 21,
        b"sampler2D" => 22,
        b"samplerCube" => 23,
        b"sampler3D" => 24,
        b"sampler2DArray" => 25,
        b"sampler2DShadow" => 26,
        b"samplerBuffer" => 27,
        b"usampler2D" => 28,
        _ => 29,
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Attr {
    pub(crate) name: [u8; 48],
    pub(crate) slot: u8,
    pub(crate) ty: u8,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Uniform {
    pub(crate) name: [u8; 48],
    pub(crate) off: u16,
    pub(crate) count: u16,
    pub(crate) stride: u16,
    pub(crate) ty: u8,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Sampler {
    pub(crate) name: [u8; 48],
    pub(crate) slot: u16,
    pub(crate) count: u16,
    pub(crate) ty: u8,
    pub(crate) sampler: i32,
    pub(crate) unit: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Block {
    pub(crate) name: [u8; 48],
    pub(crate) slot: u16,
    pub(crate) size: u32,
    pub(crate) binding: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Member {
    pub(crate) name: [u8; 96],
    pub(crate) slot: u16,
    pub(crate) count: u16,
    pub(crate) stride: u16,
    pub(crate) matrix_stride: u16,
    pub(crate) off: u32,
    pub(crate) ty: u8,
    pub(crate) row_major: u8,
}
#[repr(C)]
#[derive(Default)]
pub(crate) struct Shader {
    pub(crate) key: [u8; 17],
    frag: i32,
    depth_output: i32,
    clip: i32,
    ub_slot: i32,
    pub(crate) ub_size: i32,
    pub(crate) arg_slot: i32,
    pub(crate) nargs: i32,
    pub(crate) na: i32,
    pub(crate) nu: i32,
    pub(crate) nt: i32,
    pub(crate) nb: i32,
    pub(crate) nm: i32,
    pub(crate) a: *mut Attr,
    pub(crate) u: *mut Uniform,
    pub(crate) t: *mut Sampler,
    pub(crate) b: *mut Block,
    pub(crate) m: *mut Member,
}
const _: () = {
    assert!(size_of::<Attr>() == 50 && size_of::<Uniform>() == 56);
    assert!(size_of::<Sampler>() == 64 && size_of::<Block>() == 60);
    assert!(size_of::<Member>() == 112 && size_of::<Shader>() == 112);
    assert!(offset_of!(Sampler, sampler) == 56 && offset_of!(Block, size) == 52);
    assert!(offset_of!(Member, off) == 104 && offset_of!(Shader, a) == 72);
};

fn space(b: &u8) -> bool {
    matches!(b, b' ' | b'\t'..=b'\r')
}

// Preserve the table's decimal scanner grammar. Darwin scanf reads at most
// 512 bytes, saturates at the 64-bit limit, then narrows to a 32-bit field.
// Some legacy records accept a numeric prefix, others require an exact end.
struct Fields<'a>(&'a [u8]);
impl Fields<'_> {
    fn colon(&mut self) -> Option<()> {
        self.0 = self.0.strip_prefix(b":")?;
        Some(())
    }
    fn number(&mut self, signed: bool) -> Option<u32> {
        while self.0.first().is_some_and(space) {
            self.0 = &self.0[1..];
        }
        let input = &self.0[..self.0.len().min(512)];
        let negative = input.first() == Some(&b'-');
        let start = usize::from(matches!(input.first(), Some(b'+' | b'-')));
        let mut end = start;
        let mut magnitude = 0u64;
        let mut overflow = false;
        for &b in &input[start..] {
            if !b.is_ascii_digit() {
                break;
            }
            let (m, carry) = magnitude.overflowing_mul(10);
            let (n, add) = m.overflowing_add((b - b'0') as u64);
            magnitude = n;
            overflow |= carry || add;
            end += 1;
        }
        if end == start {
            return None;
        }
        self.0 = &self.0[end..];
        Some(if signed && (overflow || magnitude > i64::MAX as u64) {
            if negative { 0 } else { u32::MAX }
        } else if overflow {
            u32::MAX
        } else if negative {
            magnitude.wrapping_neg() as u32
        } else {
            magnitude as u32
        })
    }
    fn unsigned(&mut self) -> Option<u32> {
        self.colon()?;
        self.number(false)
    }
    fn int(&mut self) -> Option<i32> {
        self.colon()?;
        Some(self.number(true)? as i32)
    }
    fn name<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.colon()?;
        let n = self.0.iter().position(|&b| b == b'=')?;
        // The short names accept 63 bytes before truncation to the ABI's 47.
        let limit = if N == 96 { 95 } else { 63 };
        if !(1..=limit).contains(&n) {
            return None;
        }
        let mut name = [0; N];
        let len = n.min(N - 1);
        name[..len].copy_from_slice(&self.0[..len]);
        self.0 = &self.0[n + 1..];
        Some(name)
    }
    fn ty(&mut self) -> Option<u8> {
        self.colon()?;
        let n = self
            .0
            .iter()
            .position(|&b| b == b':')
            .unwrap_or(self.0.len());
        if !(1..=31).contains(&n) {
            return None;
        }
        let code = type_code(&self.0[..n]);
        self.0 = &self.0[n..];
        Some(code)
    }
    fn attr(&mut self) -> Option<Attr> {
        let name = self.name()?;
        let slot = self.number(false)?;
        self.colon()?;
        // Attribute types use a whitespace-delimited word, unlike uniforms.
        while self.0.first().is_some_and(space) {
            self.0 = &self.0[1..];
        }
        let n = self.0.iter().position(space).unwrap_or(self.0.len());
        (slot < 16 && n != 0).then(|| Attr {
            name,
            slot: slot as u8,
            ty: type_code(&self.0[..n.min(31)]),
        })
    }
    fn uniform(&mut self) -> Option<Uniform> {
        Some(Uniform {
            name: self.name()?,
            off: self.number(false)? as u16,
            ty: self.ty()?,
            count: self.unsigned()? as u16,
            stride: self.unsigned()? as u16,
        })
    }
    fn sampler(&mut self) -> Option<([u8; 48], u32, i32, u8, i32, u32)> {
        let name = self.name()?;
        let slot = self.number(false)?;
        let sampler = self.int()?;
        let ty = self.ty()?;
        let unit = if self.0.is_empty() { -1 } else { self.int()? };
        let count = if self.0.is_empty() {
            0
        } else {
            self.unsigned()?
        };
        self.0
            .is_empty()
            .then_some((name, slot, sampler, ty, unit, count))
    }
    fn block(&mut self, nargs: u32) -> Option<Block> {
        let name = self.name()?;
        let slot = self.number(false)?;
        let size = self.unsigned()?;
        let binding = if self.0.is_empty() {
            -1
        } else {
            self.int().filter(|b| (0..BINDINGS).contains(b))?
        };
        (slot < nargs && self.0.is_empty()).then_some(Block {
            name,
            slot: slot as u16,
            size,
            binding,
        })
    }
    fn member(&mut self) -> Option<(Member, u32, u32)> {
        let name = self.name()?;
        let slot = self.number(false)?;
        let off = self.unsigned()?;
        let ty = self.ty()?;
        let count = self.unsigned()? as u16;
        let stride = self.unsigned()? as u16;
        let matrix_stride = self.unsigned()? as u16;
        let row_major = self.unsigned()?;
        self.0.is_empty().then_some((
            Member {
                name,
                slot: slot as u16,
                off,
                ty,
                count,
                stride,
                matrix_stride,
                row_major: row_major as u8,
            },
            slot,
            row_major,
        ))
    }
}

#[cold]
fn oom(size: usize) -> ! {
    unsafe { dm_log(c"[dm] FATAL [gl] out of memory %zu".as_ptr(), size) }
    std::process::abort()
}

// C owns each returned array and calls free(), including for empty arrays.
// Keep a zero sentinel after the last resource, as in the original table.
fn export<T: Copy>(v: &[T]) -> *mut T {
    let n = v.len() + 1;
    let p = unsafe { calloc(n, size_of::<T>()).cast::<T>() };
    if p.is_null() {
        oom(n * size_of::<T>());
    }
    unsafe { ptr::copy_nonoverlapping(v.as_ptr(), p, v.len()) };
    p
}

// Reuse staging vectors across rows. Commit only after all argument IDs
// have been checked, so a rejected row never transfers ownership to C.
#[derive(Default)]
struct Resources {
    attrs: Vec<Attr>,
    uniforms: Vec<Uniform>,
    samplers: Vec<Sampler>,
    blocks: Vec<Block>,
    members: Vec<Member>,
}
impl Resources {
    fn parse(&mut self, res: &[u8], s: &mut Shader) -> Option<()> {
        self.attrs.clear();
        self.uniforms.clear();
        self.samplers.clear();
        self.blocks.clear();
        self.members.clear();
        let nargs = s.nargs as u32;
        for token in res.split(|&b| b == b' ') {
            let Some((&tag, tail)) = token.split_first() else {
                continue;
            };
            let mut f = Fields(tail);
            match tag {
                b'd' if tail == b":1" => s.depth_output = s.frag,
                b'c' if tail == b":1" && s.frag == 0 => s.clip = 1,
                b'a' => self.attrs.extend(f.attr()),
                b'u' => self.uniforms.extend(f.uniform()),
                b't' => {
                    let Some((name, slot, sampler, ty, unit, count)) = f.sampler() else {
                        continue;
                    };
                    let span = count.max(1);
                    if span > UNITS as u32
                        || slot >= nargs
                        || span > nargs - slot
                        || !(-1..=s.nargs - span as i32).contains(&sampler)
                        || !(-1..=UNITS - span as i32).contains(&unit)
                    {
                        return None;
                    }
                    self.samplers.push(Sampler {
                        name,
                        slot: slot as u16,
                        sampler,
                        ty,
                        unit,
                        count: count as u16,
                    });
                }
                b'b' => {
                    if let (Some(slot), Some(size)) = (f.unsigned(), f.unsigned()) {
                        if slot >= nargs {
                            return None;
                        }
                        s.ub_slot = slot as i32;
                        s.ub_size = size as i32;
                    }
                }
                // A malformed named block invalidates the row. Other malformed
                // records are ignored unless well-formed with invalid IDs.
                b'n' => self.blocks.push(f.block(nargs)?),
                b'm' => {
                    if let Some((m, slot, row_major)) = f.member() {
                        if slot >= nargs || row_major > 1 {
                            return None;
                        }
                        self.members.push(m);
                    }
                }
                _ => {}
            }
        }
        Some(())
    }
    fn row(&mut self, line: &[u8]) -> Option<Shader> {
        let mut fields = line.split(|&b| b == b'\t');
        let key = fields.next().filter(|k| k.len() == 16)?;
        let frag = match fields.next()? {
            b"frag" => 1,
            b"vert" => 0,
            _ => return None,
        };
        let mut s = Shader {
            frag,
            ub_slot: -1,
            ..Shader::default()
        };
        s.key[..16].copy_from_slice(key);
        let res = fields.next().unwrap_or_default();
        let mut r = Fields(res.strip_prefix(b"r").unwrap_or_default());
        let args = r
            .int()
            .zip(r.int())
            .filter(|&(slot, n)| (0..=512).contains(&n) && slot == if n == 0 { -1 } else { 0 });
        let Some((slot, n)) = args else {
            unsafe {
                dm_log(
                    c"[dm] [gl] [RED] shader %s: invalid argument buffer in the GL shader table"
                        .as_ptr(),
                    s.key.as_ptr().cast::<c_char>(),
                )
            };
            return None;
        };
        s.arg_slot = slot;
        s.nargs = n;
        if self.parse(res, &mut s).is_none() {
            unsafe {
                dm_log(
                    c"[dm] [gl] [RED] shader %s: invalid argument IDs in the GL shader table"
                        .as_ptr(),
                    s.key.as_ptr().cast::<c_char>(),
                )
            };
            return None;
        }
        (s.na, s.a) = (self.attrs.len() as i32, export(&self.attrs));
        (s.nu, s.u) = (self.uniforms.len() as i32, export(&self.uniforms));
        (s.nt, s.t) = (self.samplers.len() as i32, export(&self.samplers));
        (s.nb, s.b) = (self.blocks.len() as i32, export(&self.blocks));
        (s.nm, s.m) = (self.members.len() as i32, export(&self.members));
        Some(s)
    }
}

fn read_line(file: File, buf: &mut [u8]) -> Option<&[u8]> {
    // Both entry points borrow an open stream. A successful fgets always
    // terminates this buffer, including when a long record was split.
    let p = unsafe { fgets(buf.as_mut_ptr().cast(), buf.len() as i32, file) };
    if p.is_null() {
        return None;
    }
    let line = unsafe { CStr::from_ptr(p).to_bytes() };
    Some(
        line.strip_suffix(b"\r\n")
            .or_else(|| line.strip_suffix(b"\n"))
            .unwrap_or(line),
    )
}

fn read_abi(file: File) -> bool {
    let mut header = [0; 64];
    let Some(line) = read_line(file, &mut header) else {
        unsafe {
            if ferror(file) != 0 {
                dm_log(
                    c"[dm] [gl] [RED] cannot read GL shader table header: %s".as_ptr(),
                    strerror(*__error()),
                );
            }
        }
        return false;
    };
    matches!(
        line,
        b"# GL shader ABI 2" | b"# GL shader ABI 3" | b"# GL shader ABI 4" | b"# GL shader ABI 5"
    )
}

// Capture consumes exactly one record, even if it is blank or a comment.
// The caller provides a valid FILE and writable shinfo. On success it owns
// the arrays and may release them through sh_free.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_shader_capture(file: File, out: *mut Shader) -> i32 {
    if !read_abi(file) {
        return 0;
    }
    let mut buf = vec![0; 65536];
    let Some(s) = read_line(file, &mut buf).and_then(|line| Resources::default().row(line)) else {
        return 0;
    };
    unsafe { out.write(s) };
    1
}

// The caller supplies a valid FILE, exclusive access to a malloc-backed
// table (or null when empty) and its nonnegative count. It sorts and searches
// with the original comparator, preserving duplicate-key lookup behavior.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_shader_table(
    file: File,
    table: *mut *mut Shader,
    count: *mut i32,
) -> i32 {
    if !read_abi(file) {
        return 0;
    }
    let mut buf = vec![0; 65536];
    let mut resources = Resources::default();
    let (table, count) = unsafe { (&mut *table, &mut *count) };
    let mut cap = *count as usize;
    while let Some(line) = read_line(file, &mut buf) {
        if line.starts_with(b"#") || line.is_empty() {
            continue;
        }
        let Some(s) = resources.row(line) else {
            continue;
        };
        let i = *count as usize;
        if i == i32::MAX as usize {
            oom((i + 1) * size_of::<Shader>());
        }
        if i == cap {
            cap = if cap == 0 { 1024 } else { cap * 2 };
            let bytes = cap * size_of::<Shader>();
            let p = unsafe { realloc((*table).cast(), bytes) };
            if p.is_null() {
                oom(bytes);
            }
            *table = p.cast();
        }
        unsafe {
            table.add(i).write(s);
        }
        *count += 1;
    }
    1
}
