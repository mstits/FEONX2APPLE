// SPDX-License-Identifier: MIT
//! Service-side audio renderer for SDKs that send audren:u updates.
//! The host owns the mixer buffers, guest address translation, and locks.
//! Keep graph traversal and effect ordering bounded and allocation-free.
use core::{
    ffi::{CStr, c_char, c_void},
    ptr, slice,
};

const WIDTH: usize = 24;
const LIMIT: usize = 64;
const FRAME: usize = 1024;
type Mix = [u8; 0x930];
type Effect = [u8; 0xc0];
type Sink = [u8; 0x140];
type Resolve = unsafe extern "C" fn(u64) -> *mut u8;
type Warn = unsafe extern "C" fn(*mut c_void, u32, *const c_char, i32);

#[inline]
fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
#[inline]
fn scalar(bytes: &[u8], offset: usize) -> f32 {
    f32::from_bits(word(bytes, offset))
}
fn channels(m: &Mix) -> usize {
    (word(m, 8) as i32).clamp(0, WIDTH as i32) as usize
}
fn index(mixes: &[Mix], id: u32) -> Option<usize> {
    if id == 0x7fff_ffff {
        return None;
    }
    if mixes.get(id as usize).is_some_and(|m| word(m, 0x10) == id) {
        Some(id as usize)
    } else {
        mixes.iter().position(|m| word(m, 0x10) == id)
    }
}

struct Graph<'a> {
    mixes: &'a [Mix],
    effects: &'a [Effect],
    sinks: &'a [Sink],
    planes: &'a mut [f32],
    frames: usize,
    owner: *mut c_void,
    resolve: Resolve,
    warn: Warn,
}

type Resource = [u8; 0x70];
const BLOCK: usize = 64;

// The service update and renderer serialize access to the same four-buffer
// voice under the host's mutex. No ownership crosses the ABI.
#[repr(C)]
pub struct Voice {
    p: [u8; 0x170],
    in_use: i32,
    state: i32,
    valid: [i32; 4],
    idx: i32,
    have: i32,
    dpos: i32,
    consumed: u32,
    played: u64,
    pos: i32,
    frac: f64,
    h1: i16,
    h2: i16,
    current: [f32; 6],
}
const _: () = {
    assert!(size_of::<Voice>() == 464);
    assert!(core::mem::offset_of!(Voice, played) == 408);
    assert!(core::mem::offset_of!(Voice, current) == 436);
};

fn wide(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

// A wave is valid only during the serialized render call. Resolve the buffer
// once per transition, not once per PCM sample.
struct Decoder {
    format: u8,
    channels: usize,
    resolve: Resolve,
    coefficients: *const i16,
    data: *const u8,
    size: usize,
}
impl Decoder {
    fn bind(&mut self, v: &Voice) {
        let wb = v.wave();
        self.data = unsafe { (self.resolve)(wide(wb, 0)) };
        self.size = wide(wb, 8).min(isize::MAX as u64) as usize;
    }

    fn restart_adpcm(&self, v: &mut Voice) {
        let wb = v.wave();
        if wide(wb, 0x28) >= 6 {
            let context = unsafe { (self.resolve)(wide(wb, 0x20)) };
            if !context.is_null() {
                // SAFETY: client supplied a six-byte predictor/history header.
                [v.h1, v.h2] = unsafe { context.add(2).cast::<[i16; 2]>().read_unaligned() };
            }
        }
        v.dpos = v.pos / 14 * 14;
    }

    fn adpcm(&self, v: &mut Voice) {
        // Each eight-byte block stores a predictor and 14 signed nibbles.
        // The first sample after a seek needs the preceding block history.
        if v.dpos < 0 || v.pos.saturating_sub(v.dpos) >= 14 {
            self.restart_adpcm(v);
        }
        while v.dpos <= v.pos {
            let position = v.dpos as usize;
            let start = (position / 14) * 8;
            let sub = position % 14;
            let at = start + 1 + sub / 2;
            v.dpos += 1; // pos < end <= i32::MAX
            if self.coefficients.is_null() || self.data.is_null() || at >= self.size {
                v.current[0] = 0.;
                continue;
            }
            // SAFETY: the sample lies within the wave and the predictor
            // selects one of the eight client-provided coefficient pairs.
            let (header, byte) = unsafe { (self.data.add(start).read(), self.data.add(at).read()) };
            let pair = ((header >> 4) & 7) as usize;
            let [a, b] = unsafe {
                self.coefficients
                    .cast::<[i16; 2]>()
                    .add(pair)
                    .read_unaligned()
            };
            let delta = if sub & 1 == 0 {
                (byte as i8) >> 4
            } else {
                ((byte << 4) as i8) >> 4
            };
            let excitation = (i32::from(delta) << (header & 15)) * 2048;
            let sample = (excitation + 1024)
                .wrapping_add(i32::from(a) * i32::from(v.h1))
                .wrapping_add(i32::from(b) * i32::from(v.h2))
                >> 11;
            v.h2 = v.h1;
            v.h1 = sample.clamp(-32768, 32767) as i16;
            v.current[0] = f32::from(v.h1);
        }
    }

    #[inline]
    fn decode(&self, v: &mut Voice) {
        if self.format == 6 {
            self.adpcm(v);
            return;
        }
        let bytes = self.format as usize;
        let first = v.pos as usize * self.channels * bytes;
        for (channel, sample) in v.current[..self.channels].iter_mut().enumerate() {
            let offset = first + channel * bytes;
            // SAFETY: the active wave remains readable for its advertised
            // length. Truncated channel tails contribute silence.
            *sample = if self.data.is_null() || offset + bytes > self.size {
                0.
            } else if bytes == 1 {
                f32::from(unsafe { self.data.add(offset).cast::<i8>().read() }) * 256.
            } else {
                f32::from(unsafe { self.data.add(offset).cast::<i16>().read_unaligned() })
            };
        }
    }

    fn begin(&mut self, v: &mut Voice) -> bool {
        for _ in 0..4 {
            if v.valid[v.idx as usize] == 0 {
                return false;
            }
            let wave = v.wave();
            let start = word(wave, 0x10) as i32;
            let end = word(wave, 0x14) as i32;
            if wide(wave, 0) == 0 || start < 0 || start >= end {
                v.consume();
                continue;
            }
            self.bind(v);
            v.pos = start;
            v.frac = 0.;
            if self.format == 6 {
                self.restart_adpcm(v);
            }
            v.have = 1;
            self.decode(v);
            return true;
        }
        false
    }

    #[inline]
    fn advance(&mut self, v: &mut Voice) -> bool {
        v.pos = v.pos.saturating_add(1);
        v.played = v.played.wrapping_add(1);
        let wave = v.wave();
        if v.pos >= word(wave, 0x14) as i32 {
            let start = word(wave, 0x10) as i32;
            if wave[0x18] == 0 || start < 0 || start >= v.pos {
                let eos = wave[0x19] != 0;
                v.consume();
                if eos {
                    v.played = 0;
                }
                return self.begin(v);
            }
            v.pos = start;
            if self.format == 6 {
                self.restart_adpcm(v);
            }
        }
        self.decode(v);
        true
    }
}
impl Voice {
    fn wave(&self) -> &[u8] {
        let start = 0x60 + self.idx as usize * 0x38;
        &self.p[start..start + 0x38]
    }
    fn consume(&mut self) {
        self.valid[self.idx as usize] = 0;
        self.consumed = self.consumed.wrapping_add(1);
        self.idx = (self.idx + 1) & 3;
        self.have = 0;
    }
}

impl Graph<'_> {
    fn voice(&mut self, v: &mut Voice, resources: &[Resource], rate: i32) {
        if v.in_use == 0 || v.state != 0 || !(0..4).contains(&v.idx) {
            return;
        }
        let format = v.p[11];
        let inputs = word(&v.p, 0x18) as usize;
        if !matches!(format, 1 | 2 | 6) {
            self.note(
                0,
                c"a voice sample format other than PCM8, PCM16 and ADPCM is silent",
                format.into(),
            );
            return;
        }
        if !(1..=6).contains(&inputs) || (format == 6 && inputs != 1) {
            self.note(
                1,
                c"a voice channel count the renderer does not take is silent",
                inputs as u32,
            );
            return;
        }
        let splitter = word(&v.p, 0x5c);
        if splitter != u32::MAX {
            self.note(
                2,
                c"a voice sends to a splitter, which the host does not follow",
                splitter,
            );
        }
        let filters = u32::from(v.p[0x24]) + u32::from(v.p[0x30]);
        if filters != 0 {
            self.note(3, c"a voice biquad filter is not applied", filters);
        }
        let Some(m) = index(self.mixes, word(&v.p, 0x58)) else {
            return;
        };
        let width = channels(&self.mixes[m]);
        let volume = scalar(&v.p, 0x20);
        let pitch = f64::from(scalar(&v.p, 0x1c));
        let step = f64::from(word(&v.p, 0xc)) * pitch / f64::from(rate);
        if step.is_nan() || step <= 0. || (v.have != 0 && !(-1.0..1.0).contains(&v.frac)) {
            return;
        }
        let step = step.min(16.);
        let mut levels = [[0.; WIDTH]; 6];
        for (i, row) in levels.iter_mut().take(inputs).enumerate() {
            let id = word(&v.p, 0x140 + 4 * i) as usize;
            if let Some(resource) = resources.get(id).filter(|r| r[0x64] != 0) {
                for (j, level) in row.iter_mut().take(width).enumerate() {
                    *level = scalar(resource, 4 + 4 * j) * volume;
                }
            }
        }
        let mut decoder = Decoder {
            format,
            channels: inputs,
            resolve: self.resolve,
            coefficients: if format == 6 {
                unsafe { (self.resolve)(wide(&v.p, 0x48)).cast() }
            } else {
                ptr::null()
            },
            data: ptr::null(),
            size: 0,
        };
        if v.have == 0 {
            if !decoder.begin(v) {
                return;
            }
        } else {
            if !(0..i32::MAX).contains(&v.pos) {
                return;
            }
            decoder.bind(v);
        }

        // Stage one short planar block, preserving the client's pitch,
        // consumption and loop cursor. Accumulate whole contiguous runs so
        // LLVM can emit NEON FMAs without reordering channels per sample.
        let mut block = [[0f32; BLOCK]; 6];
        for start in (0..self.frames).step_by(BLOCK) {
            let mut count = 0;
            let mut exhausted = false;
            'fill: for i in 0..BLOCK.min(self.frames - start) {
                for (row, &sample) in block.iter_mut().zip(&v.current).take(inputs) {
                    row[i] = sample;
                }
                count += 1;
                v.frac += step;
                while v.frac >= 1. {
                    if !decoder.advance(v) {
                        exhausted = true;
                        break 'fill;
                    }
                    v.frac -= 1.;
                }
            }
            for (src, row) in block.iter().zip(&levels).take(inputs) {
                for (j, &gain) in row.iter().take(width).enumerate() {
                    if gain == 0. {
                        continue;
                    }
                    let base = (m * WIDTH + j) * self.frames + start;
                    for (dst, &x) in self.planes[base..base + count].iter_mut().zip(src) {
                        *dst = x.mul_add(gain, *dst);
                    }
                }
            }
            if exhausted {
                break;
            }
        }
    }
}

// Two views into disjoint planes let LLVM vectorize contiguous multiply-adds.
// An in-place buffer effect must read the old value before updating it.
fn add(planes: &mut [f32], n: usize, source: usize, target: usize, gain: f32) {
    let (a, b) = (source * n, target * n);
    if a == b {
        for y in &mut planes[a..a + n] {
            *y = y.mul_add(gain, *y);
        }
        return;
    }
    let (src, dst) = if a < b {
        let (lo, hi) = planes.split_at_mut(b);
        (&lo[a..a + n], &mut hi[..n])
    } else {
        let (lo, hi) = planes.split_at_mut(a);
        (&hi[..n], &mut lo[b..b + n])
    };
    for (x, y) in src.iter().zip(dst) {
        *y = x.mul_add(gain, *y);
    }
}

impl Graph<'_> {
    fn note(&self, bit: u32, text: &CStr, value: u32) {
        // The service suppresses repeated diagnostics per renderer.
        unsafe { (self.warn)(self.owner, bit, text.as_ptr(), value as i32) }
    }
    fn copy(&mut self, a: usize, b: usize) {
        if a != b {
            let n = self.frames;
            self.planes.copy_within(a * n..(a + 1) * n, b * n);
        }
    }

    fn aux(&mut self, data: &[u8], base: usize, width: usize, on: bool) {
        let count = word(data, 0x30) as usize;
        let cap = word(data, 0x38);
        if count > WIDTH || cap == 0 || count * self.frames > cap as usize {
            self.note(
                4,
                c"an Aux effect whose ring does not hold a frame is skipped",
                cap,
            );
            return;
        }
        let pair = |offset: usize| {
            if !on {
                return None;
            }
            let address = |at: usize| {
                let word = u64::from_le_bytes(data[at..at + 8].try_into().unwrap());
                unsafe { (self.resolve)(word) }
            };
            let info = address(offset);
            let ring = address(offset + 8);
            (!info.is_null() && !ring.is_null()).then_some((info, ring.cast::<i32>()))
        };
        let send = pair(0x40);
        let receive = pair(0x50);
        for ch in 0..count {
            let (a, b) = (data[ch] as usize, data[0x18 + ch] as usize);
            if a >= width || b >= width {
                continue;
            }
            let at = (ch * self.frames) as u32;
            let advance = if ch + 1 == count {
                (count * self.frames) as u32
            } else {
                0
            };
            let n = self.frames;
            // SAFETY: resolved guest buffers belong to the client for this
            // callback. Avoid aligned references to guest memory. Advance ring
            // cursors only after the last channel, as in the service protocol.
            unsafe {
                if let Some((info, ring)) = send {
                    let cursor = info.add(0x44).cast::<u32>();
                    let start = cursor.read_unaligned();
                    let mut i = start.wrapping_add(at) % cap;
                    for &x in &self.planes[(base + a) * n..(base + a + 1) * n] {
                        let sample = if x < -2147483520. {
                            i32::MIN
                        } else {
                            x.round_ties_even() as i32
                        };
                        ring.add(i as usize).write_unaligned(sample);
                        i += 1;
                        if i == cap {
                            i = 0;
                        }
                    }
                    if advance != 0 {
                        cursor.write_unaligned(start.wrapping_add(advance) % cap);
                    }
                }
                if let Some((info, ring)) = receive {
                    let cursor = info.add(0x40).cast::<u32>();
                    let start = cursor.read_unaligned();
                    let mut i = start.wrapping_add(at) % cap;
                    for out in &mut self.planes[(base + b) * n..(base + b + 1) * n] {
                        *out = ring.add(i as usize).read_unaligned() as f32;
                        i += 1;
                        if i == cap {
                            i = 0;
                        }
                    }
                    if advance != 0 {
                        cursor.write_unaligned(start.wrapping_add(advance) % cap);
                    }
                } else {
                    self.copy(base + a, base + b);
                }
            }
        }
    }

    fn apply_effects(&mut self, m: usize) {
        let record = &self.mixes[m];
        let id = word(record, 0x10);
        let width = channels(record);
        let base = m * WIDTH;
        // Stable insertion order for equal priorities, at most 64 entries.
        let mut order = [0usize; LIMIT];
        let mut len = 0;
        for (idx, effect) in self.effects.iter().enumerate() {
            if effect[0] == 0 || word(effect, 4) != id {
                continue;
            }
            let key = word(effect, 0x18);
            let mut pos = len;
            while pos > 0 && key < word(&self.effects[order[pos - 1]], 0x18) {
                order[pos] = order[pos - 1];
                pos -= 1;
            }
            order[pos] = idx;
            len += 1;
            if len == LIMIT {
                break;
            }
        }
        for &idx in &order[..len] {
            let effect = &self.effects[idx];
            let active = effect[2] != 0;
            let d = &effect[0x20..];
            match effect[0] {
                1 if active => {
                    let count = (word(d, 0x90) as usize).min(WIDTH);
                    for ch in 0..count {
                        let (a, b) = (d[ch] as usize, d[0x18 + ch] as usize);
                        if a < width && b < width {
                            add(
                                self.planes,
                                self.frames,
                                base + a,
                                base + b,
                                scalar(d, 0x30 + ch * 4),
                            );
                        }
                    }
                }
                2 => self.aux(d, base, width, active),
                kind @ 3..=6 if active => {
                    self.note(
                        5 + u32::from(kind),
                        c"a delay / reverb / I3DL2 reverb / biquad effect passes the dry signal only (type)",
                        kind.into(),
                    );
                    let count = if kind == 6 {
                        0
                    } else {
                        u16::from_le_bytes([d[14], d[15]]).min(6)
                    };
                    for ch in 0..count as usize {
                        let (a, b) = (d[ch] as usize, d[6 + ch] as usize);
                        if a < width && b < width {
                            self.copy(base + a, base + b);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn render(&mut self, out: &mut [[i16; 2]]) {
        let mut depths = [0usize; LIMIT];
        let mut last = None;
        let mut longest = 0;
        for (i, mix) in self.mixes.iter().take(LIMIT).enumerate() {
            if mix[12] == 0 {
                continue;
            }
            if word(mix, 0x10) == 0 {
                last = Some(i);
                continue;
            }
            let splitter = word(mix, 0x928);
            if splitter != u32::MAX {
                self.note(
                    12,
                    c"a sub mix sends to a splitter, which the host does not follow",
                    splitter,
                );
            }
            let mut cursor = mix;
            for depth in 1..LIMIT {
                let Some(target) = index(self.mixes, word(cursor, 0x924)) else {
                    break;
                };
                cursor = &self.mixes[target];
                if word(cursor, 0x10) == 0 {
                    depths[i] = depth;
                    longest = longest.max(depth);
                    break;
                }
            }
        }
        // Deepest first, preserving client order for peers. Cycles and
        // unresolved destinations have no path to the device.
        for depth in (1..=longest).rev() {
            for (i, &d) in depths.iter().enumerate() {
                if d != depth {
                    continue;
                }
                let mix = &self.mixes[i];
                self.apply_effects(i);
                let Some(target) = index(self.mixes, word(mix, 0x924)) else {
                    continue;
                };
                let volume = scalar(mix, 0);
                for a in 0..channels(mix) {
                    for b in 0..channels(&self.mixes[target]) {
                        let gain = volume * scalar(mix, 0x24 + 4 * (a * WIDTH + b));
                        if gain != 0. {
                            add(
                                self.planes,
                                self.frames,
                                i * WIDTH + a,
                                target * WIDTH + b,
                                gain,
                            );
                        }
                    }
                }
            }
        }
        if let Some(fin) = last {
            self.apply_effects(fin);
            self.output(fin, out);
        }
    }

    fn output(&self, fin: usize, out: &mut [[i16; 2]]) {
        let mix = &self.mixes[fin];
        let volume = scalar(mix, 0);
        let width = channels(mix);
        for sink in self.sinks {
            if sink[1] == 0 {
                continue;
            }
            if sink[0] != 1 {
                self.note(13, c"a circular buffer sink is not filled", sink[0].into());
                continue;
            }
            let count = word(sink, 0x120) as usize;
            if !(1..=6).contains(&count) {
                continue;
            }
            let channel = |c: usize| {
                let input = sink[0x124 + c] as usize;
                let start = (fin * WIDTH + input) * self.frames;
                (input < width).then(|| &self.planes[start..start + self.frames])
            };
            let mut coefficients = [1f32, 0.707, 0.251, 0.707];
            if sink[0x12b] != 0 {
                for (i, x) in coefficients.iter_mut().enumerate() {
                    *x = scalar(sink, 0x12c + 4 * i);
                }
            }
            let [front, center, lfe, back] = coefficients;
            let inputs: [_; 6] = core::array::from_fn(channel);
            let pcm = |v: f32| (v.round_ties_even() as i64 as i32).clamp(-32768, 32767) as i16;
            for (s, dst) in out.iter_mut().enumerate() {
                let sample = |c: usize| inputs[c].map_or(0., |p| p[s] * volume);
                *dst = match count {
                    1 => [pcm(sample(0)); 2],
                    6 => {
                        // Match the host compiler's contracted operation order.
                        let common = sample(2) * center;
                        let fold = |ch| {
                            let a = sample(ch).mul_add(front, common);
                            let b = sample(3).mul_add(lfe, a);
                            pcm(sample(ch + 4).mul_add(back, b))
                        };
                        [fold(0), fold(1)]
                    }
                    _ => [pcm(sample(0)), pcm(sample(1))],
                };
            }
            break;
        }
    }
}

/// # Safety
/// The serialized renderer provides readable records for the counts specified
/// and exclusive initialized mix planes and output. The address callback must
/// translate each active client Aux ring and header into valid non-overlapping
/// buffers, wave PCM, coefficient tables and context records for this call,
/// or return null. The voice array is exclusive and its channel resources
/// remain readable for the duration. The diagnostic callback may update
/// the owner, but must not invalidate any of these views.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_mixer_render(
    owner: *mut c_void,
    voices: *mut Voice,
    nvoices: i32,
    resources: *const Resource,
    nresources: i32,
    rate: i32,
    mixes: *const Mix,
    nmix: i32,
    effects: *const Effect,
    nfx: i32,
    sinks: *const Sink,
    nsink: i32,
    planes: *mut f32,
    samples: i32,
    out: *mut [i16; 2],
    resolve: Resolve,
    warn: Warn,
) {
    if !(1..=FRAME as i32).contains(&samples) || out.is_null() {
        return;
    }
    let frames = samples as usize;
    unsafe {
        ptr::write_bytes(out, 0, frames);
    }
    if nmix <= 0
        || mixes.is_null()
        || planes.is_null()
        || !matches!(rate, 32000 | 48000)
        || nvoices < 0
        || nresources < 0
        || (nvoices > 0 && voices.is_null())
        || (nresources > 0 && resources.is_null())
        || nfx < 0
        || nsink < 0
        || (nsink > 0 && sinks.is_null())
        || (nfx > 0 && effects.is_null())
    {
        return;
    }
    unsafe {
        // Clear the complete plane region before constructing initialized
        // slices. The service grows it with realloc when a submix appears.
        ptr::write_bytes(planes, 0, nmix as usize * WIDTH * frames);
        let mut graph = Graph {
            owner,
            resolve,
            warn,
            mixes: slice::from_raw_parts(mixes, nmix as usize),
            effects: if nfx == 0 {
                &[]
            } else {
                slice::from_raw_parts(effects, nfx as usize)
            },
            sinks: if nsink == 0 {
                &[]
            } else {
                slice::from_raw_parts(sinks, nsink as usize)
            },
            planes: slice::from_raw_parts_mut(planes, nmix as usize * WIDTH * frames),
            frames,
        };
        if nvoices > 0 {
            let resources = if nresources == 0 {
                &[]
            } else {
                slice::from_raw_parts(resources, nresources as usize)
            };
            for voice in slice::from_raw_parts_mut(voices, nvoices as usize) {
                graph.voice(voice, resources, rate);
            }
        }
        graph.render(slice::from_raw_parts_mut(out, frames));
    }
}

/// # Safety
/// The input and output stereo frames are disjoint. The destination holds
/// samples * 48000 / rate frames. Phase and history are exclusive to one stream.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_mixer_output(
    src: *const [i16; 2],
    samples: i32,
    rate: i32,
    phase: *mut f64,
    history: *mut [f32; 2],
    out: *mut [i16; 2],
) {
    if src.is_null() || out.is_null() || !(1..=FRAME as i32).contains(&samples) {
        return;
    }
    let n = samples as usize;
    if rate == 48000 {
        unsafe { ptr::copy_nonoverlapping(src, out, n) };
        return;
    }
    if rate != 32000 || !n.is_multiple_of(2) || phase.is_null() || history.is_null() {
        return;
    }
    unsafe {
        let input = slice::from_raw_parts(src, n);
        let output = slice::from_raw_parts_mut(out, 3 * n / 2);
        let mut pos = phase.read();
        if !(-1.0..1.0).contains(&pos) {
            pos = 0.;
        }
        let previous = history.read();
        for pair in output {
            let i = pos as usize;
            let fraction = (pos - i as f64) as f32;
            let a = if i == 0 {
                previous
            } else {
                input[(i - 1).min(n - 1)].map(f32::from)
            };
            let b = input[i.min(n - 1)].map(f32::from);
            *pair = core::array::from_fn(|c| {
                (b[c] - a[c]).mul_add(fraction, a[c]).round_ties_even() as i16
            });
            pos += 32000. / 48000.;
        }
        phase.write(pos - n as f64);
        history.write(input[n - 1].map(f32::from));
    }
}

#[cfg(feo_host_msl)]
impl Voice {
    pub(crate) fn idle() -> Self {
        // Voice is a repr(C) record of integers and floats. The client starts
        // with all four slots empty and the first append at index zero.
        unsafe { core::mem::zeroed() }
    }

    pub(crate) fn update(&mut self, parameter: &[u8; 0x170]) {
        if parameter[9] == 0 {
            self.in_use = 0;
            return;
        }
        if parameter[8] != 0 || self.in_use == 0 {
            *self = Self::idle();
            self.state = 1;
        }
        self.in_use = 1;
        self.p = *parameter;
        for (slot, valid) in self.valid.iter_mut().enumerate() {
            // A clear "sent" byte means the client appended since the last update.
            if parameter[0x60 + slot * 0x38 + 0x1a] == 0 {
                *valid = 1;
                if slot == self.idx as usize {
                    self.have = 0;
                }
            }
        }
        for _ in 0..parameter[0x159] {
            if self.valid[self.idx as usize] == 0 {
                break;
            }
            self.consume();
        }
        let next = i32::from(parameter[10]);
        if next == 1 && self.state != 1 {
            // Stop drains the queue in playback order. A new voice that was
            // already stopped keeps its pending buffers until Start.
            while self.valid[self.idx as usize] != 0 {
                self.consume();
            }
            self.played = 0;
            self.have = 0;
            self.h1 = 0;
            self.h2 = 0;
        }
        self.state = next;
    }

    pub(crate) fn report(&self, output: &mut [u8; 16]) {
        if self.in_use != 0 {
            output[..8].copy_from_slice(&self.played.to_le_bytes());
            output[8..12].copy_from_slice(&self.consumed.to_le_bytes());
        }
    }
}
