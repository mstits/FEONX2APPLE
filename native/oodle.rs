// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Offline shader tools submit batches (DMOJ → DMOR) or stream individual
//! requests over pipes. The loaded main module supplies the decoder.
use std::{
    env,
    ffi::{c_char, c_void},
    fs::File,
    io::{BufReader, BufWriter, Read, Write},
    mem::{MaybeUninit, offset_of, transmute},
    os::fd::FromRawFd,
    ptr::null_mut,
    slice,
};

type Ptr = *mut c_void;
type Arg = *const c_void;

// Only the stable prefix of dm.h's module_t is used during startup.
#[repr(C)]
struct Module {
    name: [u8; 16],
    dir: MaybeUninit<usize>,
    base: *mut u8,
    size: usize,
    guest_size: usize,
    span: MaybeUninit<[usize; 2]>,
    text_end: usize,
    ro_off: usize,
    data_off: usize,
    rest: MaybeUninit<[u8; 2528]>,
}

const _: () = {
    assert!(size_of::<Module>() == 2616 && align_of::<Module>() == 8);
    assert!(offset_of!(Module, base) == 24 && offset_of!(Module, guest_size) == 40);
    assert!(offset_of!(Module, text_end) == 64 && offset_of!(Module, data_off) == 80);
};

unsafe extern "C" {
    static mut g_mod: *mut Module;
    static mut g_nmod: i32;
    static __stderrp: Ptr;
    fn module_sym(module: Ptr, name: *const c_char) -> Ptr;
    fn memmem(start: Arg, len: usize, key: Arg, count: usize) -> Ptr;
    fn dm_log(format: *const c_char, ...);
    fn fflush(file: Ptr) -> i32;
    fn _exit(status: i32) -> !;
}

fn log(message: &str) {
    // SAFETY: the precision limits the read to this live byte string.
    unsafe {
        dm_log(
            c"[dm] %.*s".as_ptr(),
            message.len() as i32,
            message.as_ptr(),
        )
    };
}

#[cold]
fn fatal(message: &str) -> ! {
    log(&format!("FATAL {message}"));
    std::process::abort()
}

fn finish(failed: u64) -> ! {
    // Match tool-mode termination without running the guest's exit handlers.
    unsafe {
        fflush(__stderrp);
        _exit((failed != 0).into())
    }
}

const SOURCE: &[u8] = b"oodlelzcompressors.cpp";
const LEGACY: &[u8] = b"OODLE ERROR : OodleLZ_Decompress: asked to decode Legacy compressor";

enum Sites {
    Missing,
    Conflict,
    Unique { offset: usize, count: usize },
}

struct Image<'a> {
    base: *mut u8,
    code: &'a [u32],
    ro: &'a [u8],
    ro_off: usize,
    end: usize,
    starts: Vec<usize>,
}

impl Image<'_> {
    // SAFETY: the loader keeps the image mapped and the text and read-only
    // segments immutable throughout tool-mode discovery on the main thread.
    unsafe fn load(m: *const Module) -> Self {
        let (base, size, guest, text, ro, data) = unsafe {
            (
                (*m).base,
                (*m).size,
                (*m).guest_size,
                (*m).text_end,
                (*m).ro_off,
                (*m).data_off,
            )
        };
        let end = if guest == 0 { size } else { guest };
        if base.is_null()
            || !(base as usize).is_multiple_of(8)
            || !text.is_multiple_of(4)
            || text > ro
            || ro > data
            || data > end
            || end > size
            || size > isize::MAX as usize
        {
            fatal("DM_OODLE_JOB: invalid main module bounds");
        }
        let mut image = Self {
            base,
            code: unsafe { slice::from_raw_parts(base.cast(), text / 4) },
            ro: unsafe { slice::from_raw_parts(base.add(ro), data - ro) },
            ro_off: ro,
            end,
            starts: Vec::new(),
        };
        image.read_starts();
        image
    }

    // The MOD0 header and unwind records may be unaligned. Decode once per
    // image, including signed, PC-relative and table-relative offsets.
    fn read_starts(&mut self) {
        let read = |off: usize, width: usize| {
            if off > self.end.saturating_sub(width) || width > self.end {
                fatal("DM_OODLE_JOB: truncated main unwind table");
            }
            // SAFETY: each field fits in the loader's mapping.
            unsafe {
                let p = self.base.add(off);
                match width {
                    1 => *p as usize,
                    4 => p.cast::<u32>().read_unaligned() as usize,
                    _ => p.cast::<usize>().read_unaligned(),
                }
            }
        };
        let m = read(4, 4);
        if read(m, 4) != u32::from_le_bytes(*b"MOD0") as usize {
            fatal("DM_OODLE_JOB: main has no MOD0");
        }
        let eh = m.wrapping_add_signed(read(m + 16, 4) as i32 as isize);
        read(eh, 4);
        let mut next = eh + 4;
        let mut field = |enc: usize| {
            let at = next;
            let value = match enc & 15 {
                3 => read(at, 4),
                11 => read(at, 4) as i32 as usize,
                4 => read(at, 8),
                _ => fatal(&format!(
                    "DM_OODLE_JOB: .eh_frame_hdr encoding {enc:#x} not handled"
                )),
            };
            next += if enc & 15 == 4 { 8 } else { 4 };
            match enc & 0x70 {
                0x10 => value.wrapping_add(at),
                0x30 => value.wrapping_add(eh),
                _ => value,
            }
        };
        field(read(eh + 1, 1));
        let count = field(read(eh + 2, 1));
        let enc = read(eh + 3, 1);
        for _ in 0..count {
            self.starts.push(field(enc));
            field(enc);
        }
        if !self.starts.is_sorted() {
            self.starts.sort_unstable();
        }
    }

    fn next(&self, offset: usize) -> usize {
        let end = self.code.len() * 4;
        let index = self.starts.partition_point(|&s| s <= offset);
        self.starts.get(index).copied().unwrap_or(end).min(end)
    }

    fn strings(&self, needle: &[u8], whole: bool) -> Vec<usize> {
        let mut hits = Vec::new();
        let mut pos = 0;
        while hits.len() < 16 && self.ro.len() - pos >= needle.len() {
            let rest = &self.ro[pos..];
            // SAFETY: both byte ranges are valid for their stated lengths.
            let p = unsafe {
                memmem(
                    rest.as_ptr().cast(),
                    rest.len(),
                    needle.as_ptr().cast(),
                    needle.len(),
                )
            };
            if p.is_null() {
                break;
            }
            let at = p as usize - self.ro.as_ptr() as usize;
            let start = self.ro[..at]
                .iter()
                .rposition(|&b| b == 0)
                .map_or(0, |i| i + 1);
            pos = at + needle.len();
            if !whole || (start == at && self.ro.get(pos) == Some(&0)) {
                hits.push(self.ro_off + start);
            }
        }
        hits
    }

    // Return the ADRP and ADD offsets for each reference to a selected string.
    fn references(
        &self,
        lo: usize,
        hi: usize,
        strings: &[usize],
    ) -> impl Iterator<Item = (usize, usize)> {
        (lo / 4..hi / 4).filter_map(move |i| {
            let w = self.code[i];
            if !adrp(w) {
                return None;
            }
            let end = (i + 8).min(hi / 4);
            let add = (i + 1..end).find(|&k| {
                let a = self.code[k];
                a & 0xff80_0000 == 0x9100_0000 && src(a) == w & 31
            })?;
            let addr = page(i * 4, w).wrapping_add(imm(self.code[add]));
            strings.contains(&addr).then_some((i * 4, add * 4))
        })
    }

    fn functions(&self, strings: &[usize]) -> Vec<usize> {
        let mut found = Vec::new();
        if strings.is_empty() {
            return found;
        }
        for (_, pc) in self.references(0, self.code.len() * 4, strings) {
            let index = self.starts.partition_point(|&s| s <= pc);
            let start = self.starts[..index].last().copied().unwrap_or(0);
            if !found.contains(&start) {
                found.push(start);
                if found.len() == 4 {
                    break;
                }
            }
        }
        found.sort_unstable();
        found
    }

    // Search up to seven preceding instructions, staying in one basic block.
    fn prior(&self, lo: usize, pc: usize, test: impl Fn(u32) -> bool) -> Option<(usize, u32)> {
        for p in (lo / 4..pc / 4).rev().take(7) {
            let w = self.code[p];
            if matches!(w & 0x7c00_0000, 0x1400_0000 | 0x3400_0000)
                || w & 0xff00_0010 == 0x5400_0000
                || w & 0xfe00_0000 == 0xd600_0000
            {
                break;
            }
            if test(w) {
                return Some((p * 4, w));
            }
        }
        None
    }

    // A cbz guarding an error log tests the codec's printf callback. Its
    // pointer can be loaded directly, through an ADD, or through the GOT.
    fn printf_slot(&self, lo: usize, cbz: usize, reg: u32) -> Option<usize> {
        let ldr = |w: u32| w & 0xffc0_0000 == 0xf940_0000;
        let (load, insn) = self.prior(lo, cbz, |w| ldr(w) && w & 31 == reg)?;
        let base = src(insn);
        if base == 31 {
            return None;
        }
        let offset = imm(insn) * 8;
        let (p, op) = self.prior(lo, load, |w| {
            w & 31 == base
                && (adrp(w) || (offset == 0 && (ldr(w) || w & 0xffc0_0000 == 0x9100_0000)))
        })?;
        let data = self.ro_off + self.ro.len();
        let aligned =
            |at: usize, min| at >= min && at.is_multiple_of(8) && at <= self.end.saturating_sub(8);
        // SAFETY: every read below is checked for range and alignment.
        let word = |at: usize| unsafe { self.base.add(at).cast::<usize>().read() };
        let slot = if adrp(op) {
            page(p, op).wrapping_add(offset)
        } else {
            if src(op) == 31 {
                return None;
            }
            let (pc, w) = self.prior(lo, p, |w| adrp(w) && w & 31 == src(op))?;
            if ldr(op) {
                let got = page(pc, w).wrapping_add(imm(op) * 8);
                if !aligned(got, self.ro_off) {
                    return None;
                }
                word(got).checked_sub(self.base as usize)?
            } else {
                page(pc, w).wrapping_add(imm(op))
            }
        };
        if !aligned(slot, data) {
            return None;
        }
        let current = word(slot);
        let target = current.wrapping_sub(self.base as usize);
        (current == 0 || (target.is_multiple_of(4) && target < self.code.len() * 4)).then_some(slot)
    }

    fn printf_sites(&self, lo: usize, hi: usize, strings: &[usize]) -> Sites {
        let mut found = None;
        let mut count = 0;
        for (pc, _) in self.references(lo, hi, strings) {
            for i in (lo / 4..pc / 4).rev().take(9) {
                let w = self.code[i];
                if w & 0xff00_0000 != 0xb400_0000 {
                    continue;
                }
                let delta = ((w << 8) as i32 >> 13) as isize * 4;
                let skip = (i * 4).wrapping_add_signed(delta);
                if skip <= pc || skip > hi {
                    continue;
                }
                if let Some(slot) = self.printf_slot(lo, i * 4, w & 31) {
                    if found.is_some_and(|other| other != slot) {
                        return Sites::Conflict;
                    }
                    count += 1;
                    found = Some(slot);
                }
                break;
            }
        }
        match found {
            Some(offset) => Sites::Unique { offset, count },
            None => Sites::Missing,
        }
    }

    // Before SDK initialization even a diagnostic printf can abort in its
    // stdout lock. Clear only a unique validated writable callback slot.
    fn silence(&self, start: usize, strings: &[usize]) -> bool {
        if strings.is_empty() {
            return false;
        }
        let sites = match self.printf_sites(start, self.next(start), strings) {
            Sites::Missing => self.printf_sites(0, self.code.len() * 4, strings),
            result => result,
        };
        let (offset, n) = match sites {
            Sites::Unique { offset, count } => (offset, count),
            Sites::Missing => {
                log("DM_OODLE: Oodle printf plugin pointer not silenced (not found)");
                return false;
            }
            Sites::Conflict => {
                log("DM_OODLE: Oodle printf plugin pointer not silenced (disagreeing sites)");
                return false;
            }
        };
        // SAFETY: printf_slot checked alignment, writable segment, and value.
        let prev = unsafe { self.base.add(offset).cast::<usize>().replace(0) };
        let prev = if prev == 0 {
            "0".to_owned()
        } else {
            format!("{:#x}", prev - self.base as usize)
        };
        log(&format!(
            "DM_OODLE: silenced Oodle printf plugin at main+{offset:#x} (was main+{prev}, {n} site{})",
            if n == 1 { "" } else { "s" }
        ));
        true
    }
}

fn adrp(w: u32) -> bool {
    w & 0x9f00_0000 == 0x9000_0000
}
fn src(w: u32) -> u32 {
    (w >> 5) & 31
}
fn imm(w: u32) -> usize {
    ((w >> 10) & 4095) as usize
}
fn page(pc: usize, w: u32) -> usize {
    let pages = ((w << 8) as i32 >> 11) & !3 | ((w >> 29) & 3) as i32;
    (pc & !4095).wrapping_add_signed((pages as isize) << 12)
}

// Stack arguments use 64-bit slots to match the guest ABI on Apple silicon.
type Lz5 = unsafe extern "C" fn(Arg, Ptr, i32, i32) -> i32;
type Oodle = unsafe extern "C" fn(
    Arg,
    i64,
    Ptr,
    i64,
    i64,
    i64,
    i64,
    Ptr,
    i64,
    Ptr,
    Ptr,
    Ptr,
    i64,
    i64,
) -> i64;
type Size = unsafe extern "C" fn(i32, i64) -> i32;
type Create = unsafe extern "C" fn(i32, i64, Ptr, i64) -> Ptr;
type Destroy = unsafe extern "C" fn(Ptr);
type DecodeSome =
    unsafe extern "C" fn(Ptr, *mut i32, Ptr, i64, i64, i64, Arg, i64, i64, i64, i64, i64) -> i32;

enum Decoder {
    Lz5(Lz5),
    Oodle(Oodle),
    Stream(Size, Create, Destroy, DecodeSome),
}

impl Decoder {
    fn find(mode: &str) -> (Self, usize) {
        // SAFETY: the module list is stable during both startup hooks. The
        // loader resolves LZ5 by export; other entry points must be aligned
        // function starts inside text, with the expected SDK references.
        unsafe {
            for i in 0..g_nmod {
                let m = g_mod.add(i as usize);
                if !(*m).name.starts_with(b"main\0") {
                    continue;
                }
                let p = module_sym(m.cast(), c"LZ5_decompress_safe".as_ptr());
                if !p.is_null() {
                    return (
                        Self::Lz5(transmute::<Ptr, Lz5>(p)),
                        (p as usize).wrapping_sub((*m).base as usize),
                    );
                }
                let image = Image::load(m);
                let entry = |off: usize| {
                    if off >= image.code.len() * 4 || !off.is_multiple_of(4) {
                        fatal("DM_OODLE_JOB: invalid decoder address");
                    }
                    image.base.add(off)
                };
                let name = image.strings(b"OodleLZ_Decompress", true);
                let direct = image.functions(&name);
                if direct.len() > 1 {
                    fatal(&format!(
                        "DM_OODLE_JOB: {} functions reference \"OodleLZ_Decompress\" in main (expected exactly 1)",
                        direct.len()
                    ));
                }
                let source = image.strings(SOURCE, false);
                if let Some(&off) = direct.first().filter(|&&s| s != 0) {
                    let decoder = Self::Oodle(transmute::<*mut u8, Oodle>(entry(off)));
                    image.silence(off, &source);
                    return (decoder, off);
                }
                let sites = image.functions(&source);
                let legacy = image.functions(&image.strings(LEGACY, false));
                if sites.len() != 2 || legacy.len() != 1 || sites[0] != legacy[0] {
                    fatal(&format!(
                        "DM_OODLE_JOB: main has no \"OodleLZ_Decompress\" name and no streaming decoder to find ({} functions reference oodlelzcompressors.cpp, {} the legacy compressor message)",
                        sites.len(),
                        legacy.len()
                    ));
                }
                let (size, some) = (sites[0], sites[1]);
                let create = image.next(size);
                let destroy = image.next(create);
                if image.next(destroy) != some {
                    fatal(&format!(
                        "DM_OODLE_JOB: Oodle's streaming decoder at main+{size:#x} / +{some:#x}: not two functions between them"
                    ));
                }
                let decoder = Self::Stream(
                    transmute::<*mut u8, Size>(entry(size)),
                    transmute::<*mut u8, Create>(entry(create)),
                    transmute::<*mut u8, Destroy>(entry(destroy)),
                    transmute::<*mut u8, DecodeSome>(entry(some)),
                );
                image.silence(some, &source);
                return (decoder, some);
            }
        }
        fatal(&format!("{mode}: no main module"))
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Oodle(_) => "OodleLZ_Decompress",
            Self::Lz5(_) => "LZ5_decompress_safe",
            Self::Stream(..) => "OodleLZDecoder_DecodeSome",
        }
    }

    fn run(&self, input: &[u8], output: &mut [u8], scratch: &mut [u8], legacy: bool) -> i64 {
        let header = match input {
            [a, b, ..] if a & 15 == 12 => b & 127,
            _ => 0,
        };
        if legacy && (!matches!(self, Self::Oodle(_)) || header != 5) {
            return -1;
        }
        let (cl, rl) = (input.len() as i64, output.len() as i64);
        let (c, r) = (input.as_ptr().cast(), output.as_mut_ptr().cast());
        // SAFETY: the selected codec owns no buffers after the call. Lengths
        // come from the live slices. Streaming progress is validated before
        // advancing either pointer, even for a broken guest callback.
        unsafe {
            match *self {
                Self::Lz5(f) => {
                    if cl > i32::MAX as i64 || rl > i32::MAX as i64 {
                        return -1;
                    }
                    f(c, r, cl as i32, rl as i32) as i64
                }
                Self::Oodle(f) => f(
                    c,
                    cl,
                    r,
                    rl,
                    (!legacy).into(),
                    0,
                    0,
                    null_mut(),
                    0,
                    null_mut(),
                    null_mut(),
                    scratch.as_mut_ptr().cast(),
                    scratch.len() as i64,
                    3,
                ),
                Self::Stream(size, create, destroy, some) => {
                    let comp = match header {
                        6 => 8,
                        10 => 9,
                        12 => 13,
                        _ => return -1,
                    };
                    let need = size(comp, rl);
                    if need <= 0 {
                        return -1;
                    }
                    let n = need as usize + 64;
                    let mut own = Vec::new();
                    let mem = if n > scratch.len() {
                        if own.try_reserve_exact(n).is_err() {
                            return -1;
                        }
                        own.resize(n, 0u8);
                        own.as_mut_ptr()
                    } else {
                        scratch.as_mut_ptr()
                    };
                    let dec = create(comp, rl, mem.cast(), n as i64);
                    if dec.is_null() {
                        return -1;
                    }
                    let (mut pos, mut used) = (0, 0);
                    while pos < rl {
                        let mut out = [0; 4];
                        let ok = some(
                            dec,
                            out.as_mut_ptr(),
                            r,
                            pos,
                            rl,
                            rl - pos,
                            input.as_ptr().add(used as usize).cast(),
                            cl - used,
                            1,
                            0,
                            0,
                            3,
                        );
                        let (raw, consumed) = (out[0] as i64, out[1] as i64);
                        if ok == 0 || (raw == 0 && consumed == 0) {
                            break;
                        }
                        if !(0..=rl - pos).contains(&raw) || !(0..=cl - used).contains(&consumed) {
                            pos = -1;
                            break;
                        }
                        pos += raw;
                        used += consumed;
                    }
                    destroy(dec);
                    pos
                }
            }
        }
    }
}

fn buffer(bytes: &mut Vec<u8>, n: usize, reason: &str) {
    if n > bytes.len() {
        bytes
            .try_reserve_exact(n - bytes.len())
            .unwrap_or_else(|_| fatal(reason));
        bytes.resize(n, 0);
    }
}

fn word(input: &mut impl Read) -> u32 {
    let mut b = [0; 4];
    input
        .read_exact(&mut b)
        .unwrap_or_else(|_| fatal("DM_OODLE_JOB: the job file ends early"));
    u32::from_le_bytes(b)
}

// Supply aligned work memory so early Oodle calls never need the guest heap.
const SCRATCH: usize = 16 << 20;

#[unsafe(no_mangle)]
extern "C" fn dm_oodle_job_maybe() {
    let Some(job) = env::var_os("DM_OODLE_JOB").filter(|s| !s.is_empty()) else {
        return;
    };
    let (decoder, off) = Decoder::find("DM_OODLE_JOB");
    let name = decoder.name();
    log(&format!("DM_OODLE_JOB: {name} at main+{off:#x}"));
    let mut input = BufReader::new(
        File::open(&job)
            .unwrap_or_else(|_| fatal(&format!("DM_OODLE_JOB: cannot open {}", job.display()))),
    );
    if word(&mut input) != u32::from_le_bytes(*b"DMOJ") {
        fatal(&format!(
            "DM_OODLE_JOB: {} is not a job file",
            job.display()
        ));
    }
    let count = word(&mut input);
    let mut path = job;
    path.push(".out");
    let fail = || -> ! { fatal(&format!("DM_OODLE_JOB: cannot write {}", path.display())) };
    let mut output = BufWriter::new(File::create(&path).unwrap_or_else(|_| fail()));
    output
        .write_all(b"DMOR")
        .and_then(|_| output.write_all(&count.to_le_bytes()))
        .unwrap_or_else(|_| fail());
    let mut scratch = vec![0; SCRATCH];
    let (mut comp, mut raw) = (Vec::new(), Vec::new());
    let (mut bad, mut total) = (0u64, 0u64);
    for i in 0..count {
        let (cl, rl) = (word(&mut input) as usize, word(&mut input) as usize);
        buffer(&mut comp, cl.max(1), "DM_OODLE_JOB: input buffer");
        input
            .read_exact(&mut comp[..cl])
            .unwrap_or_else(|_| fatal(&format!("DM_OODLE_JOB: record {i} ends early")));
        buffer(&mut raw, rl.max(1), "DM_OODLE_JOB: output buffer");
        let got = decoder.run(&comp[..cl], &mut raw[..rl], &mut scratch, false);
        let n = if got == rl as i64 { rl } else { 0 };
        if n == 0 {
            if bad < 8 {
                log(&format!(
                    "[RED] DM_OODLE_JOB: record {i} ({cl} → {rl} bytes) failed (decoder returned {got})"
                ));
            }
            bad += 1;
        }
        output
            .write_all(&(n as u32).to_le_bytes())
            .and_then(|_| output.write_all(&raw[..n]))
            .unwrap_or_else(|_| fail());
        total += n as u64;
    }
    output.flush().unwrap_or_else(|_| fail());
    log(&format!(
        "DM_OODLE_JOB: {} records decoded with the game's {name} ({bad} failed, {:.1} MB out) → {}",
        count as u64 - bad,
        total as f64 / 1048576.,
        path.display()
    ));
    finish(bad)
}

#[unsafe(no_mangle)]
extern "C" fn dm_oodle_serve_maybe(late: i32) {
    if env::var_os("DM_OODLE_SERVE").is_none() {
        return;
    }
    let (decoder, off) = Decoder::find("DM_OODLE_SERVE");
    // LZ5 allocates guest work memory, so it needs SDK startup first.
    if late != i32::from(matches!(decoder, Decoder::Lz5(_))) {
        return;
    }
    log(&format!(
        "DM_OODLE_SERVE: {} at main+{off:#x}, requests on stdin",
        decoder.name()
    ));
    // SAFETY: tool mode takes over these streams until _exit, without
    // buffering across replies (the client waits for each response).
    let (mut input, mut output) = unsafe { (File::from_raw_fd(0), File::from_raw_fd(1)) };
    let mut scratch = vec![0; SCRATCH];
    let (mut comp, mut raw) = (Vec::new(), Vec::new());
    let (mut requests, mut bad) = (0u64, 0u64);
    let mut hdr = [0u8; 16];
    while input.read_exact(&mut hdr).is_ok() {
        let cl = usize::from_le_bytes(hdr[..8].try_into().unwrap());
        let flags = usize::from_le_bytes(hdr[8..].try_into().unwrap());
        let rl = flags & isize::MAX as usize;
        if cl > 1 << 32 || rl > 1 << 32 {
            fatal(&format!(
                "DM_OODLE_SERVE: request too large ({cl:#x} → {rl:#x})"
            ));
        }
        buffer(&mut comp, cl.max(1), "DM_OODLE_SERVE: input buffer");
        buffer(&mut raw, rl + 0x10000, "DM_OODLE_SERVE: output buffer");
        input
            .read_exact(&mut comp[..cl])
            .unwrap_or_else(|_| fatal("DM_OODLE_SERVE: request cut short"));
        let got = decoder.run(&comp[..cl], &mut raw[..rl], &mut scratch, flags != rl);
        let n = if got == rl as i64 { rl } else { 0 };
        if n == 0 && rl != 0 {
            if bad < 8 {
                log(&format!(
                    "[RED] DM_OODLE_SERVE: request {requests} ({cl} → {rl} bytes) failed (decoder returned {got})"
                ));
            }
            bad += 1;
        }
        output
            .write_all(&n.to_le_bytes())
            .and_then(|_| output.write_all(&raw[..n]))
            .unwrap_or_else(|_| fatal("DM_OODLE_SERVE: answer write failed"));
        requests += 1;
    }
    log(&format!(
        "DM_OODLE_SERVE: {requests} requests, {bad} failed"
    ));
    finish(bad)
}
