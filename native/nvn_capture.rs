// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! NVN command relocation for the live submission queue, capture and replay.
//! The file ABI is shared with nvn_capture.h, including malloc-owned results.
//! No Rust references to a payload survive a relocation callback. In particular,
//! the host may walk an embedded texture recursively while changing its address.

use core::{
    ffi::{CStr, c_char, c_void},
    ptr::{self, null, null_mut},
    sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed},
};
use std::{
    ffi::OsStr,
    fs::File,
    os::{
        fd::IntoRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{FileExt, OpenOptionsExt},
        },
    },
};

// Keep autolinking Apple Compression when this object is consumed via clang.
core::arch::global_asm!(".linker_option \"-lcompression\"");

const LAYOUT: &CStr = c"format 2 relative descriptor handles
ops 54
tex_t 128 mem 88 pool 96 serial 120
pool_t 40
dpool_t 24
prog_t 112
sync_t 16
samp_par 40
view_t 16
p_set_rt 240 color 8 depth 208
p_bind_program 16
p_bind_vbuf 264 r 8
p_bind_vbuf1 16 addr 8
p_bind_buf 24 addr 8
p_bind_ubo_small 16 addr 8
p_bind_handles 280 src 16
p_bind_tex1 16
p_bind_state short
p_draw 48 ind 24 mdi_cnt 32
p_draw_idx 56 ibuf 24 ind 32 mdi_cnt 40
p_dispatch 32 ind 24
p_set_pool 8
p_copy_b2t 64 src 0 tex 8
p_copy_t2t 104 src 0 dst 8
p_clear_tex 72 tex 0
p_clear_buf 24 addr 0
p_tf_bind 24 addr 8
p_tf_state 16 ctl 8
p_render_cond 16 addr 8
signal_event 16 val 0
report_counter 16 addr 8
copy_b2b 24 src 0 dst 8
update_ub dst 0
fence_sync 8 sync 0
jump 8
call 8
op 55 p_multi_draw 48 ind 0 cnt 8 ibuf 16 stride 24 max 32 prim 36 itype 40
p_copy_strides 16 at 192
p_viewports 392 v 8 stride 24 origin 24 bias 1
nvn_texdesc 40 pkg_layout u16 36 gob_order u16 38
";

#[unsafe(no_mangle)]
extern "C" fn cap_layout() -> *const c_char {
    LAYOUT.as_ptr()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cap_layout_matches(layout: *const c_char, n: usize) -> i32 {
    let full = LAYOUT.to_bytes();
    // Format 2 gained two optional suffixes, with zero-valued legacy defaults.
    let no_gob = full.len() - b"nvn_texdesc 40 pkg_layout u16 36 gob_order u16 38\n".len();
    let no_origin = no_gob - b"p_viewports 392 v 8 stride 24 origin 24 bias 1\n".len();
    if layout.is_null() || ![full.len(), no_gob, no_origin].contains(&n) {
        return 0;
    }
    i32::from(unsafe { core::slice::from_raw_parts(layout.cast::<u8>(), n) } == &full[..n])
}

// The NVN wire numbers are positional. Fail closed on an unknown command,
// without writing any of its potential pointers into the capture.
macro_rules! commands {
    ($($name:ident),* $(,)?)=>{
        #[derive(Clone,Copy,PartialEq,Eq)]
        enum Op { $($name),* }
        const COMMANDS:[Op;66]=[$(Op::$name),*];
    };
}
commands! {
    End,Jump,Begin,Call,SignalEvent,ReportCounter,CopyB2b,UpdateUb,
    SetRt,ClearColor,ClearDepth,Viewports,Scissor,DepthRange,
    BindProgram,BindState,BindVattr,BindVstream,BindVbuf,BindUbo,BindSsbo,BindTex,BindSamp,
    Stencil,PolyOffset,Draw,DrawIdx,Dispatch,Barrier,
    SetTexPool,SetSampPool,CopyB2t,CopyStride,BlendColor,CopyT2b,BindImg,CopyT2t,
    ResetCounter,ClearTex,ClearBuf,DepthClamp,RenderCond,FenceSync,TfBind,TfState,
    RastDiscard,VpSwizzle,BindTex1,PrimRestart,BindUboSmall,BindVbuf1,DrawTex,
    AlphaRef,PushConst,Dlss,MultiDraw,WaitEvent,WaitSync,PatchSize,LineWidth,
    AsBuild,AsCopy,BindAs,RtDispatch,DepthBounds,ReportValue,
}
const _: () = assert!(Op::MultiDraw as usize == 55 && Op::ReportValue as usize == 65);

#[unsafe(no_mangle)]
extern "C" fn cap_record_unsupported(op: u32) -> *const c_char {
    use Op::*;
    match COMMANDS.get(op as usize) {
        Some(RtDispatch) => {
            c"capture cannot retain RT catalogs and immutable acceleration-structure bindings"
        }
        Some(AsBuild | AsCopy | BindAs) => {
            c"format 1 cannot capture acceleration-structure objects and deferred build inputs"
        }
        Some(WaitEvent) => c"format 1 cannot replay event waits",
        Some(WaitSync) => c"format 1 cannot replay sync receipt waits",
        _ => return null(),
    }
    .as_ptr()
}

#[repr(C)]
struct Queue {
    first: AtomicU64,
    unsupported: AtomicU32,
}
const MULTIPLE: u32 = 1;
const WAIT: u32 = 2;
#[unsafe(no_mangle)]
unsafe extern "C" fn cap_queue_note(state: *const Queue, serial: u64, waits: i32) {
    let Some(state) = (unsafe { state.as_ref() }) else {
        return;
    };
    let mut flags = if waits != 0 { WAIT } else { 0 };
    if let Err(first) = state.first.compare_exchange(0, serial, Relaxed, Relaxed)
        && first != serial
    {
        flags |= MULTIPLE;
    }
    if flags != 0 {
        state.unsupported.fetch_or(flags, Relaxed);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cap_queue_unsupported(state: *const Queue) -> *const c_char {
    let Some(state) = (unsafe { state.as_ref() }) else {
        return null();
    };
    let flags = state.unsupported.load(Relaxed);
    if flags & WAIT != 0 {
        c"format 1 cannot capture logical event or sync waits".as_ptr()
    } else if flags & MULTIPLE != 0 {
        c"format 1 cannot capture multiple logical NVN queues".as_ptr()
    } else {
        null()
    }
}

type Address = unsafe extern "C" fn(*mut c_void, *mut u64, u64, i32) -> i32;
type Object = unsafe extern "C" fn(*mut c_void, i32, *mut u64, *mut u8, u32) -> i32;
#[repr(C)]
#[derive(Clone, Copy)]
struct Ops {
    addr: Option<Address>,
    obj: Option<Object>,
}
#[repr(i32)]
#[derive(Clone, Copy)]
enum Kind {
    Texture = 1,
    Program = 3,
    DescriptorPool = 4,
    Sync = 5,
    Segment = 6,
    Pool = 7,
}

struct Record {
    payload: *mut u8,
    len: usize,
    ops: Ops,
    ctx: *mut c_void,
}

impl Record {
    // The host guarantees len bytes and valid callbacks. Check all offsets
    // independently before invoking the C callbacks on a writable field.
    fn field(&self, at: usize) -> Option<*mut u64> {
        (at + 8 <= self.len).then(|| unsafe { self.payload.add(at).cast() })
    }
    fn word(&self, at: usize) -> Option<u64> {
        Some(unsafe { self.field(at)?.read_unaligned() })
    }
    fn int(&self, at: usize) -> Option<i32> {
        (at + 4 <= self.len).then(|| unsafe { self.payload.add(at).cast::<i32>().read_unaligned() })
    }
    fn addr(&self, at: usize, n: u64, write: bool) -> Option<bool> {
        Some(unsafe { (self.ops.addr?)(self.ctx, self.field(at)?, n, i32::from(write)) != 0 })
    }
    fn obj(&self, at: usize, kind: Kind) -> Option<bool> {
        Some(unsafe {
            (self.ops.obj?)(
                self.ctx,
                kind as i32,
                self.field(at)?,
                self.payload,
                self.len as u32,
            ) != 0
        })
    }
    fn multi_draw(&self) -> Option<bool> {
        if self.len < 48 {
            return None;
        }
        let stride = self.word(24)? as i64;
        let count = self.int(32)?;
        let kind = self.int(40)?;
        if count <= 0 || !(-1..=2).contains(&kind) {
            return None;
        }
        let span = stride.unsigned_abs().checked_mul((count - 1) as u64)?;
        let len = span.checked_add(if kind < 0 { 16 } else { 20 })?;
        let back = if stride < 0 { span } else { 0 };
        let first = self.field(0)?;
        let low = self.word(0)?.checked_sub(back)?;
        // A backwards draw is relocated from the lowest byte. Restore the
        // displacement even when the relocation callback reports failure.
        unsafe {
            first.write_unaligned(low);
        }
        let ok = self.addr(0, len, false);
        unsafe {
            first.write_unaligned(first.read_unaligned().wrapping_add(back));
        }
        let mut ok = ok? & self.addr(8, 4, false)?;
        if kind >= 0 {
            ok &= self.addr(16, 0, false)?;
        }
        Some(ok)
    }
    fn walk(&self, op: Op) -> Option<bool> {
        use Op::*;
        let mut ok = true;
        match op {
            // These descriptors are snapshotted separately by the scheduler.
            AsBuild => ok = self.len >= 32,
            AsCopy => ok = self.len >= 24,
            BindAs => ok = self.len >= 16,
            RtDispatch => ok = self.len >= 96,
            End | Begin | ClearColor | ClearDepth | Viewports | Scissor | DepthRange
            | BindState | BindVattr | BindVstream | BindTex1 | Stencil | PolyOffset | Barrier
            | CopyStride | BlendColor | ResetCounter | DepthClamp | DepthBounds | PatchSize
            | LineWidth | RastDiscard | VpSwizzle | PrimRestart | AlphaRef | PushConst
            | DrawTex => {}
            Jump | Call => return self.obj(0, Kind::Segment),
            SignalEvent | WaitEvent => return self.addr(0, 4, op == SignalEvent),
            ReportCounter => return self.addr(8, 16, true),
            ReportValue => return self.addr(0, 16, true),
            CopyB2b => {
                let size = self.word(16)?;
                ok = self.addr(0, size, false)? & self.addr(8, size, true)?;
            }
            UpdateUb | ClearBuf => return self.addr(0, self.word(8)?, true),
            FenceSync | WaitSync => return self.obj(0, Kind::Sync),
            SetRt => {
                let n = self.int(0)?;
                if !(0..=8).contains(&n) || self.len < 216 {
                    return None;
                }
                for i in 0..n as usize {
                    ok &= self.obj(8 + i * 8, Kind::Texture)?;
                }
                ok &= self.obj(208, Kind::Texture)?;
            }
            BindProgram => return self.obj(0, Kind::Program),
            BindVbuf => {
                let n = self.int(4)?;
                if !(0..=16).contains(&n) {
                    return None;
                }
                for i in 0..n as usize {
                    let at = 8 + 16 * i;
                    ok &= self.addr(at, self.word(at + 8)?, false)?;
                }
            }
            BindVbuf1 | BindUboSmall => return self.addr(8, self.int(4)? as u32 as u64, false),
            BindUbo | BindSsbo | TfBind => return self.addr(8, self.word(16)?, op != BindUbo),
            BindTex | BindSamp | BindImg => {
                let src = self.word(16)?;
                if self.int(12)? != 0 && src != 0 {
                    let n = self.int(8)?;
                    let bytes = if (1..=32).contains(&n) {
                        8 * n as u64
                    } else {
                        0
                    };
                    return self.addr(16, bytes, false);
                }
            }
            MultiDraw => return self.multi_draw(),
            Draw => {
                if self.len >= 32 {
                    ok &= self.addr(24, 16, false)?;
                }
                if self.len >= 40 {
                    ok &= self.addr(32, 4, false)?;
                }
            }
            DrawIdx => {
                ok &= self.addr(24, 0, false)?;
                if self.len >= 40 {
                    ok &= self.addr(32, 20, false)?;
                }
                if self.len >= 48 {
                    ok &= self.addr(40, 4, false)?;
                }
            }
            Dispatch => {
                if self.len >= 32 {
                    return self.addr(24, 12, false);
                }
            }
            SetTexPool | SetSampPool => return self.obj(0, Kind::DescriptorPool),
            CopyB2t | CopyT2b => {
                self.field(8)?;
                ok = self.addr(0, 0, op == CopyT2b)? & self.obj(8, Kind::Texture)?;
            }
            CopyT2t => {
                self.field(8)?;
                ok = self.obj(0, Kind::Texture)? & self.obj(8, Kind::Texture)?;
            }
            ClearTex => return self.obj(0, Kind::Texture),
            Dlss => {
                self.field(48)?;
                for i in 0..6 {
                    ok &= self.obj(8 * i, Kind::Texture)?;
                }
            }
            TfState => return self.addr(8, 32, true),
            RenderCond => {
                self.field(8)?;
                if self.int(0)? < 2 {
                    return self.addr(8, 32, false);
                }
            }
        }
        Some(ok)
    }
}

// SAFETY: a tex_t is 128 bytes and supplied by the host. The two pointers
// reside at offsets 88/96 and the extent is tex_t.L.size at offset 48.
#[unsafe(no_mangle)]
unsafe extern "C" fn cap_tex_fields(tex: *mut u8, ops: *const Ops, ctx: *mut c_void) -> i32 {
    let Some(ops) = (unsafe { ops.as_ref() }) else {
        return 0;
    };
    let (Some(addr), Some(obj)) = (ops.addr, ops.obj) else {
        return 0;
    };
    if tex.is_null() {
        return 0;
    }
    unsafe {
        let n = tex.add(48).cast::<u64>().read_unaligned();
        let ok = addr(ctx, tex.add(88).cast(), n, 0);
        i32::from(obj(ctx, Kind::Pool as i32, tex.add(96).cast(), null_mut(), 0) != 0 && ok != 0)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cap_rec_fields(
    op: u32,
    payload: *mut u8,
    size: u32,
    ops: *const Ops,
    ctx: *mut c_void,
) -> i32 {
    let Some(&command) = COMMANDS.get(op as usize) else {
        return 0;
    };
    let len = size.saturating_sub(8) as usize;
    if len != 0 && payload.is_null() {
        return 0;
    }
    let ops = unsafe { ops.as_ref() }.copied().unwrap_or(Ops {
        addr: None,
        obj: None,
    });
    let rec = Record {
        payload,
        len,
        ops,
        ctx,
    };
    i32::from(rec.walk(command).unwrap_or(false))
}

// Chunk file. Preserve FILE* ownership and the C allocator across the ABI.
const HEADER: &[u8; 16] = b"NVNCAP\0\0\x01\0\0\0\0\0\0\0";
const END: u32 = u32::from_le_bytes(*b"END ");
const LZFSE: u32 = 0x801;
#[repr(C)]
#[derive(Default)]
struct Writer {
    stream: *mut c_void,
    raw: u64,
    stored: u64,
    error: i32,
}
#[repr(C)]
#[derive(Default)]
struct Reader {
    buf: *mut u8,
    len: usize,
    pos: usize,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Chunk {
    tag: u32,
    codec: u32,
    raw: usize,
    stored: usize,
    submit: u32,
    pad: u32,
}
#[repr(C)]
struct Buffer {
    data: *mut u8,
    len: usize,
    capacity: usize,
}
const _: () = assert!(
    size_of::<Chunk>() == 32
        && size_of::<Reader>() == 24
        && size_of::<Writer>() == 32
        && size_of::<Queue>() == 16
        && size_of::<Buffer>() == 24
);

unsafe extern "C" {
    fn fdopen(fd: i32, mode: *const c_char) -> *mut c_void;
    fn close(fd: i32) -> i32;
    fn fclose(stream: *mut c_void) -> i32;
    fn fwrite(p: *const c_void, size: usize, n: usize, stream: *mut c_void) -> usize;
    fn malloc(n: usize) -> *mut c_void;
    fn calloc(n: usize, size: usize) -> *mut u8;
    fn realloc(p: *mut c_void, n: usize) -> *mut c_void;
    fn free(p: *mut c_void);
    fn compression_encode_buffer(
        dst: *mut u8,
        capacity: usize,
        src: *const u8,
        len: usize,
        scratch: *mut c_void,
        algorithm: u32,
    ) -> usize;
    fn compression_decode_buffer(
        dst: *mut u8,
        capacity: usize,
        src: *const u8,
        len: usize,
        scratch: *mut c_void,
        algorithm: u32,
    ) -> usize;
}

// Restrict captures to regular files and refuse final-component symlinks.
// O_NONBLOCK avoids waiting for a pipe before discovering its type.
unsafe fn file(path: *const c_char, write: bool) -> Option<File> {
    if path.is_null() {
        return None;
    }
    let path = OsStr::from_bytes(unsafe { CStr::from_ptr(path) }.to_bytes());
    const NOFOLLOW: i32 = 0x100;
    const NONBLOCK: i32 = 4;
    let file = File::options()
        .read(!write)
        .write(write)
        .create(write)
        .truncate(false)
        .mode(0o600)
        .custom_flags(NOFOLLOW | NONBLOCK)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    if write {
        file.set_len(0).ok()?;
    }
    Some(file)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cap_open(writer: *mut Writer, path: *const c_char) -> i32 {
    if writer.is_null() {
        return 0;
    }
    // SAFETY: caller provides a writable, possibly uninitialized cap_writer.
    unsafe {
        writer.write(Writer::default());
        let Some(f) = file(path, true) else {
            return 0;
        };
        let fd = f.into_raw_fd();
        let stream = fdopen(fd, c"wb".as_ptr());
        if stream.is_null() {
            close(fd);
            return 0;
        }
        if fwrite(HEADER.as_ptr().cast(), 1, HEADER.len(), stream) != HEADER.len() {
            fclose(stream);
            return 0;
        }
        (*writer).stream = stream;
        1
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cap_put(
    writer: *mut Writer,
    tag: u32,
    submit: u32,
    data: *const u8,
    n: usize,
    compress: i32,
) {
    let Some(w) = (unsafe { writer.as_mut() }) else {
        return;
    };
    if w.stream.is_null() || w.error != 0 {
        return;
    }
    if (n != 0 && data.is_null()) || n > isize::MAX as usize {
        w.error = 1;
        return;
    }
    let mut header = Chunk {
        tag,
        codec: 0,
        raw: n,
        stored: n,
        submit,
        pad: 0,
    };
    let mut temp = null_mut();
    let mut payload = data;
    // SAFETY: data points to n readable bytes or is null for a zero-length
    // chunk. The scratch buffer is separate and never escapes this call.
    unsafe {
        if compress != 0 && n >= 256 {
            let cap = n + n / 16 + 4096;
            temp = malloc(cap).cast::<u8>();
            if !temp.is_null() {
                let len = compression_encode_buffer(temp, cap, data, n, null_mut(), LZFSE);
                if len > 0 && len < n {
                    payload = temp;
                    header.codec = 1;
                    header.stored = len;
                }
            }
        }
        if fwrite(
            ptr::from_ref(&header).cast(),
            size_of::<Chunk>(),
            1,
            w.stream,
        ) != 1
            || (header.stored != 0
                && fwrite(payload.cast(), 1, header.stored, w.stream) != header.stored)
        {
            w.error = 1;
        }
        free(temp.cast());
    }
    w.raw = w.raw.saturating_add(n as u64);
    w.stored = w
        .stored
        .saturating_add((header.stored + size_of::<Chunk>()) as u64);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cap_close(writer: *mut Writer) -> i32 {
    if writer.is_null() {
        return 0;
    }
    unsafe {
        if (*writer).stream.is_null() {
            return 0;
        }
        cap_put(writer, END, 0, null(), 0, 0);
        let w = &mut *writer;
        // Close even on a failed write. Do not leak a descriptor on error.
        let stream = core::mem::replace(&mut w.stream, null_mut());
        i32::from(fclose(stream) == 0 && w.error == 0)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cap_load(reader: *mut Reader, path: *const c_char) -> i32 {
    if reader.is_null() {
        return 0;
    }
    // SAFETY: the caller supplies a fresh, writable reader. The file size
    // bounds every read. Release the C allocation before any failed return.
    unsafe {
        reader.write(Reader::default());
        let Some(f) = file(path, false) else {
            return 0;
        };
        let Ok(meta) = f.metadata() else {
            return 0;
        };
        let len = meta.len() as usize;
        if !(HEADER.len()..=isize::MAX as usize).contains(&len) {
            return 0;
        }
        let buf = calloc(len, 1);
        if buf.is_null() {
            return 0;
        }
        let bytes = core::slice::from_raw_parts_mut(buf, len);
        if f.read_exact_at(bytes, 0).is_err() {
            free(buf.cast());
            return 0;
        }
        // Ignore the reserved word in old headers.
        if bytes[..12] != HEADER[..12] {
            free(buf.cast());
            return -1;
        }
        reader.write(Reader {
            buf,
            len,
            pos: HEADER.len(),
        });
        1
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cap_next(reader: *mut Reader, chunk: *mut Chunk, data: *mut *mut u8) -> i32 {
    if data.is_null() {
        return -1;
    }
    unsafe {
        data.write(null_mut());
    }
    let Some(r) = (unsafe { reader.as_mut() }) else {
        return -1;
    };
    if chunk.is_null()
        || r.buf.is_null()
        || r.len > isize::MAX as usize
        || r.len.saturating_sub(r.pos) < size_of::<Chunk>()
    {
        return -1;
    }
    // SAFETY: cap_load owns r.len initialized bytes. Payloads may have odd
    // lengths, so chunk headers following them need unaligned reads.
    let c = unsafe { r.buf.add(r.pos).cast::<Chunk>().read_unaligned() };
    unsafe {
        chunk.write(c);
    }
    r.pos += size_of::<Chunk>();
    if c.stored > r.len - r.pos {
        return -1;
    }
    if c.tag == END {
        return 0;
    }
    if c.codec > 1 || (c.codec == 0 && c.raw != c.stored) || c.raw >= isize::MAX as usize {
        return -1;
    }
    // A destination one byte larger than reported distinguishes an exact
    // LZFSE decode from one truncated at the untrusted declared length.
    unsafe {
        let capacity = if c.codec == 1 {
            c.raw + 1
        } else {
            c.raw.max(1)
        };
        let dst = malloc(capacity).cast::<u8>();
        if dst.is_null() {
            return -1;
        }
        let src = r.buf.add(r.pos);
        if c.codec == 0 {
            dst.copy_from_nonoverlapping(src, c.raw);
        } else if c.raw == 0
            || c.stored == 0
            || compression_decode_buffer(dst, capacity, src, c.stored, null_mut(), LZFSE) != c.raw
        {
            free(dst.cast());
            return -1;
        }
        r.pos += c.stored;
        data.write(dst);
    }
    1
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cap_unload(reader: *mut Reader) {
    if let Some(r) = unsafe { reader.as_mut() } {
        unsafe {
            free(r.buf.cast());
        }
        *r = Reader::default();
    }
}

// Caller owns a zero-initialized or previously grown buffer and a disjoint
// source. The void ABI requires a successful append: callers patch the just-
// appended span header in place. Fail on OOM before returning an invalid span.
#[unsafe(no_mangle)]
unsafe extern "C" fn cap_buf_put(buf: *mut Buffer, data: *const u8, n: usize) {
    let Some(b) = (unsafe { buf.as_mut() }) else {
        return;
    };
    if n == 0 || data.is_null() || b.len > b.capacity || (b.capacity != 0 && b.data.is_null()) {
        return;
    }
    let Some(end) = b.len.checked_add(n).filter(|x| *x <= isize::MAX as usize) else {
        return;
    };
    if b.capacity < end {
        let capacity = end.max(4096).next_power_of_two().min(isize::MAX as usize);
        let p = unsafe { realloc(b.data.cast(), capacity).cast::<u8>() };
        if p.is_null() {
            std::alloc::handle_alloc_error(std::alloc::Layout::array::<u8>(capacity).unwrap());
        }
        b.data = p;
        b.capacity = capacity;
    }
    unsafe {
        b.data.add(b.len).copy_from_nonoverlapping(data, n);
    }
    b.len = end;
}
