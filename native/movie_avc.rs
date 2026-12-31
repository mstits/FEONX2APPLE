// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! AVC movie and codec decoder. Input is Annex B, except for explicit avcC
//! configuration. VideoToolbox receives length-prefixed access units and
//! returns pictures in decode order. Keep presentation timestamps intact.
use core::{
    arch::aarch64::{vld4q_u8, vst4q_u8},
    ffi::{c_char, c_void},
    ptr::{self, null, null_mut},
    slice,
};

const MAX_HEADER: usize = 512;
const MAX_QUEUE: usize = 32;
const MAX_REFS: usize = 16;
const MAX_MMCO: usize = 32;

// Only headers are read. Do not allocate or unescape the body of a large slice.
struct Bits {
    data: [u8; MAX_HEADER],
    end: usize,
    pos: usize,
    bad: bool,
}

impl Bits {
    fn new(nal: &[u8]) -> Self {
        let mut data = [0; MAX_HEADER];
        let mut n = 0;
        for i in 1..nal.len() {
            if i >= 3 && nal[i - 2..=i] == [0, 0, 3] {
                continue;
            }
            data[n] = nal[i];
            n += 1;
            if n == data.len() {
                break;
            }
        }
        Self {
            data,
            end: n * 8,
            pos: 0,
            bad: false,
        }
    }

    fn read(&mut self, width: u32) -> u32 {
        let end = self.pos + width as usize;
        if width > 32 || end > self.end {
            self.bad = true;
            return 0;
        }
        let mut value = 0;
        while self.pos < end {
            value = value << 1 | u32::from((self.data[self.pos / 8] >> (7 - self.pos % 8)) & 1);
            self.pos += 1;
        }
        value
    }

    fn flag(&mut self) -> bool {
        self.read(1) != 0
    }

    fn ue(&mut self) -> u32 {
        let mut zeros = 0;
        while !self.bad && !self.flag() {
            zeros += 1;
            if zeros > 30 {
                self.bad = true;
            }
        }
        if self.bad {
            0
        } else {
            (1 << zeros) - 1 + self.read(zeros)
        }
    }

    fn se(&mut self) -> i32 {
        let code = self.ue() as i32;
        if code & 1 == 1 {
            (code + 1) / 2
        } else {
            -code / 2
        }
    }

    fn scaling_lists(&mut self, chroma: u32) {
        for i in 0..if chroma == 3 { 12 } else { 8 } {
            if !self.flag() {
                continue;
            }
            let mut scale = 8;
            for _ in 0..if i < 6 { 16 } else { 64 } {
                scale = (scale + self.se()) & 255;
                if scale == 0 || self.bad {
                    break;
                }
            }
        }
    }

    fn hrd(&mut self) {
        let count = self.ue();
        if count > 31 {
            self.bad = true;
            return;
        }
        self.read(8);
        for _ in 0..=count {
            self.ue();
            self.ue();
            self.read(1);
        }
        self.read(20);
    }

    // H.264 E.2.1. Skip optional fields before bitstream_restriction_flag.
    fn vui(&mut self) -> Option<(u32, u32)> {
        if self.flag() && self.read(8) == 255 {
            self.read(32);
        }
        if self.flag() {
            self.read(1);
        }
        if self.flag() {
            self.read(4);
            if self.flag() {
                self.read(24);
            }
        }
        if self.flag() {
            self.ue();
            self.ue();
        }
        if self.flag() {
            self.read(32);
            self.read(32);
            self.read(1);
        }
        let nal_hrd = self.flag();
        if nal_hrd {
            self.hrd();
        }
        let vcl_hrd = self.flag();
        if vcl_hrd {
            self.hrd();
        }
        if nal_hrd || vcl_hrd {
            self.read(1);
        }
        self.read(1);
        if !self.flag() {
            return None;
        }
        self.read(1);
        for _ in 0..4 {
            self.ue();
        }
        Some((self.ue(), self.ue()))
    }
}

#[derive(Default)]
struct Sps {
    valid: bool,
    depth: usize,
    id: u32,
    poc: u32,
    frame_bits: u32,
    poc_bits: u32,
    chroma: u32,
    frame_only: bool,
    refs: usize,
    dpb: usize,
    reorder: usize,
}

// Annex A, Table A-1. The maximum decoded picture buffer is measured in macroblocks.
fn dpb_blocks(level: u32, profile: u32, flags: u32) -> u64 {
    match level {
        9 | 10 => 396,
        11 if flags & 16 != 0 && matches!(profile, 66 | 77 | 88) => 396,
        11 => 900,
        12 | 13 | 20 => 2376,
        21 => 4752,
        22 | 30 => 8100,
        31 => 18000,
        32 => 20480,
        40 | 41 => 32768,
        42 => 34816,
        50 => 110400,
        51 | 52 => 184320,
        60..=62 => 696320,
        _ => 0,
    }
}

impl Sps {
    fn parse(nal: &[u8]) -> Self {
        // Truncated headers keep the profile fallback, except that even a
        // partial type 2 header establishes decode order as output order.
        let mut s = Self {
            depth: if nal.get(1) == Some(&66) { 0 } else { 4 },
            chroma: 1,
            ..Self::default()
        };
        if !(4..=MAX_HEADER).contains(&nal.len()) || nal[0] & 31 != 7 {
            return s;
        }
        let mut b = Bits::new(nal);
        let profile = b.read(8);
        let flags = b.read(8);
        let level = b.read(8);
        s.id = b.ue();
        if s.id > 31 {
            return s;
        }
        match profile {
            44 | 83 | 86 | 100 | 110 | 118 | 122 | 128 | 134 | 135 | 138 | 139 | 144 | 244 => {
                s.chroma = b.ue();
                if s.chroma > 3 || (s.chroma == 3 && b.flag()) {
                    return s;
                }
                b.ue();
                b.ue();
                b.read(1);
                if b.flag() {
                    b.scaling_lists(s.chroma);
                }
            }
            66 | 77 | 88 => {}
            _ => return s,
        }
        s.frame_bits = b.ue() + 4;
        if s.frame_bits > 16 {
            return s;
        }
        s.poc = b.ue();
        if b.bad {
            return s;
        }
        match s.poc {
            0 => {
                s.poc_bits = b.ue() + 4;
                if s.poc_bits > 16 {
                    return s;
                }
            }
            1 => {
                b.read(1);
                b.se();
                b.se();
                let count = b.ue();
                if count > 255 {
                    return s;
                }
                for _ in 0..count {
                    b.se();
                }
            }
            2 => s.depth = 0,
            _ => return s,
        }
        s.refs = b.ue() as usize;
        if s.refs > MAX_REFS {
            return s;
        }
        b.read(1);
        let width = b.ue();
        let height = b.ue();
        s.frame_only = b.flag();
        if !s.frame_only {
            b.read(1);
        }
        b.read(1);
        if b.flag() {
            for _ in 0..4 {
                b.ue();
            }
        }
        if b.bad || width > 65535 || height > 65535 {
            return s;
        }
        let blocks = u64::from(width + 1) * u64::from(height + 1) * (2 - u64::from(s.frame_only));
        let capacity = (dpb_blocks(level, profile, flags) / blocks).min(MAX_REFS as u64) as u32;
        if capacity == 0 {
            return s;
        }
        let inferred = if flags & 16 != 0 && matches!(profile, 44 | 86 | 100 | 110 | 122 | 244) {
            0
        } else {
            capacity
        };
        let (reorder, dpb) = if b.flag() { b.vui() } else { None }.unwrap_or((inferred, inferred));
        if b.bad || dpb > capacity || (dpb as usize) < s.refs || reorder > dpb {
            return s;
        }
        s.dpb = dpb.max(1) as usize;
        s.reorder = reorder as usize;
        s.valid = true;
        if profile != 66 && s.poc != 2 {
            s.depth = s.reorder;
        }
        s
    }
}

struct Pps {
    id: u32,
    sps_id: u32,
    bottom: bool,
    refs: [u32; 2],
    weighted: bool,
    bipred: u32,
    redundant: bool,
}

impl Pps {
    fn parse(nal: &[u8]) -> Option<Self> {
        let mut b = Bits::new(nal);
        let id = b.ue();
        let sps_id = b.ue();
        if id > 255 || sps_id > 31 {
            return None;
        }
        b.read(1);
        let bottom = b.flag();
        if b.ue() != 0 {
            return None;
        } // unsupported slice groups
        let refs = [b.ue() + 1, b.ue() + 1];
        if refs.iter().any(|&r| r > 32) {
            return None;
        }
        let weighted = b.flag();
        let bipred = b.read(2);
        b.se();
        b.se();
        b.se();
        b.read(2);
        let redundant = b.flag();
        (!b.bad).then_some(Self {
            id,
            sps_id,
            bottom,
            refs,
            weighted,
            bipred,
            redundant,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct Mmco {
    op: u32,
    a: u32,
    b: u32,
}

#[derive(PartialEq, Eq, Default)]
struct Slice {
    frame: i32,
    lsb: i32,
    bottom: i32,
    reference: bool,
    idr: bool,
    discard: bool,
    long_term: bool,
    adaptive: bool,
    reset: bool,
    count: usize,
    ops: [Mmco; MAX_MMCO],
}

impl Slice {
    fn parse(nal: &[u8], sp: &Sps, pp: &Pps) -> Option<Self> {
        let kind = nal[0] & 31;
        if !sp.valid || pp.sps_id != sp.id || sp.poc != 0 || !matches!(kind, 1 | 5) {
            return None;
        }
        let mut b = Bits::new(nal);
        b.ue();
        let ty = b.ue();
        if ty > 9 || b.ue() != pp.id {
            return None;
        }
        let ty = ty % 5;
        let mut s = Self {
            reference: nal[0] & 96 != 0,
            idr: kind == 5,
            frame: b.read(sp.frame_bits) as i32,
            ..Self::default()
        };
        if !sp.frame_only && b.flag() {
            return None;
        } // field picture
        if s.idr {
            b.ue();
        }
        s.lsb = b.read(sp.poc_bits) as i32;
        if pp.bottom {
            s.bottom = b.se();
        }
        if pp.redundant && b.ue() != 0 {
            return None;
        }
        if ty == 1 {
            b.read(1);
        }
        let mut refs = pp.refs;
        let lists = if ty == 1 { 2 } else { 1 };
        if matches!(ty, 0 | 1 | 3) {
            if b.flag() {
                for r in &mut refs[..lists] {
                    *r = b.ue() + 1;
                    if *r > 32 {
                        return None;
                    }
                }
            }
            for _ in 0..lists {
                if !b.flag() {
                    continue;
                }
                for i in 0..=32 {
                    let op = b.ue();
                    if op == 3 {
                        break;
                    }
                    if b.bad || op > 2 || i == 32 {
                        return None;
                    }
                    b.ue();
                }
            }
        }
        if (pp.weighted && matches!(ty, 0 | 3)) || (pp.bipred == 1 && ty == 1) {
            if b.ue() > 7 || (sp.chroma != 0 && b.ue() > 7) {
                return None;
            }
            for &count in &refs[..lists] {
                for _ in 0..count {
                    if b.flag() {
                        b.se();
                        b.se();
                    }
                    if sp.chroma != 0 && b.flag() {
                        for _ in 0..4 {
                            b.se();
                        }
                    }
                }
            }
        }
        if s.reference {
            if s.idr {
                s.discard = b.flag();
                s.long_term = b.flag();
            } else if b.flag() {
                s.adaptive = true;
                loop {
                    let op = b.ue();
                    if op == 0 {
                        break;
                    }
                    if b.bad || op > 6 || s.count == MAX_MMCO {
                        return None;
                    }
                    let a = if op <= 4 { b.ue() } else { 0 };
                    let index = if matches!(op, 3 | 6) { b.ue() } else { 0 };
                    s.reset |= op == 5;
                    s.ops[s.count] = Mmco { op, a, b: index };
                    s.count += 1;
                }
            }
        }
        (!b.bad && (!s.idr || (s.reference && s.frame == 0))).then_some(s)
    }
}

// The SDK emits only Annex B packets. Guessing length prefixes would make
// lengths 256 through 511 indistinguishable from three-byte start codes.
fn each_nal(mut bytes: &[u8], mut visit: impl FnMut(&[u8])) -> bool {
    let Some(first) = bytes.iter().position(|&x| x != 0) else {
        return false;
    };
    if first < 2 || bytes[first] != 1 {
        return false;
    }
    bytes = &bytes[first + 1..];
    loop {
        let end = bytes.windows(3).position(|w| w == [0, 0, 1]);
        let payload = &bytes[..end.unwrap_or(bytes.len())];
        if let Some(last) = payload.iter().rposition(|&x| x != 0) {
            visit(&payload[..=last]);
        }
        let Some(index) = end else {
            break;
        };
        bytes = &bytes[index + 3..];
    }
    true
}

#[derive(Clone, Copy, Default)]
struct Frame {
    sequence: u64,
    reference: u64,
    poc: i64,
    ordered: bool,
}

#[derive(Clone, Copy)]
struct Reference {
    frame: i32,
    long_term: Option<u32>,
    id: u64,
}

impl Reference {
    fn wrapped(self, current: i32, modulus: i32) -> i32 {
        if self.frame > current {
            self.frame - modulus
        } else {
            self.frame
        }
    }
}

// Entries in the decoded picture buffer survive output. Only reference marking
// retires them. A gap in frame_num disables this model until the next reset.
#[derive(Default)]
struct Dpb {
    entries: [Option<Reference>; MAX_REFS],
    long_term_limit: u32,
}

impl Dpb {
    fn len(&self) -> usize {
        self.entries.iter().flatten().count()
    }

    fn active(&self, id: u64) -> bool {
        id != 0 && self.entries.iter().flatten().any(|r| r.id == id)
    }

    fn put(&mut self, frame: i32, long_term: Option<u32>, id: u64) -> Option<()> {
        let slot = self.entries.iter_mut().find(|r| r.is_none())?;
        *slot = Some(Reference {
            frame,
            long_term,
            id,
        });
        Some(())
    }

    fn unmark(&mut self, idx: u32) {
        for item in &mut self.entries {
            if item.is_some_and(|r| r.long_term == Some(idx)) {
                *item = None;
            }
        }
    }

    // H.264 8.2.5. An invalid MMCO falls back to the SPS reorder bound.
    fn mark(&mut self, s: &Slice, sp: &Sps, id: u64) -> Option<()> {
        if s.idr {
            self.entries.fill(None);
            self.long_term_limit = u32::from(s.long_term);
            return self.put(0, s.long_term.then_some(0), id);
        }
        let modulus = 1 << sp.frame_bits;
        if !s.adaptive {
            if self.len() >= sp.refs {
                let (slot, _) = self
                    .entries
                    .iter()
                    .enumerate()
                    .filter_map(|(i, r)| {
                        let r = r.filter(|r| r.long_term.is_none())?;
                        Some((i, r.wrapped(s.frame, modulus)))
                    })
                    .min_by_key(|&(_, num)| num)?;
                self.entries[slot] = None;
            }
            return self.put(s.frame, None, id);
        }
        let frame = if s.reset { 0 } else { s.frame };
        let mut current_long = false;
        for &Mmco { op, a, b } in &s.ops[..s.count] {
            match op {
                1 | 3 => {
                    let pic = s.frame - (a as i32 + 1);
                    let slot = self.entries.iter().position(|entry| {
                        entry.is_some_and(|r| {
                            r.long_term.is_none() && r.wrapped(s.frame, modulus) == pic
                        })
                    })?;
                    if op == 1 {
                        self.entries[slot] = None;
                    } else {
                        if b >= self.long_term_limit {
                            return None;
                        }
                        self.unmark(b);
                        self.entries[slot].as_mut()?.long_term = Some(b);
                    }
                }
                2 => {
                    let slot = self
                        .entries
                        .iter_mut()
                        .find(|r| r.is_some_and(|r| r.long_term == Some(a)))?;
                    *slot = None;
                }
                4 if a <= MAX_REFS as u32 => {
                    self.long_term_limit = a;
                    for item in &mut self.entries {
                        if item.and_then(|r| r.long_term).is_some_and(|idx| idx >= a) {
                            *item = None;
                        }
                    }
                }
                5 => *self = Self::default(),
                6 if !current_long && b < self.long_term_limit => {
                    self.unmark(b);
                    self.put(frame, Some(b), id)?;
                    current_long = true;
                }
                _ => return None,
            }
        }
        if !current_long {
            self.put(frame, None, id)?;
        }
        (self.len() <= sp.refs).then_some(())
    }
}

struct Queued {
    image: Owned,
    pts: i64,
    frame: Frame,
    ready: bool,
}

#[derive(Default)]
struct Ordering {
    sequence: u64,
    saw_picture: bool,
    ordered: bool,
    dpb: Option<Dpb>,
    prev_frame: i32,
    prev_lsb: i32,
    prev_msb: i64,
    next_ref: u64,
}

#[derive(Default)]
struct Output {
    sp: Sps,
    order: Ordering,
    queue: Vec<Queued>,
    order_logged: bool,
    red: bool,
}

impl Output {
    fn stop_ordering(&mut self) {
        self.order.ordered = false;
        self.order.dpb = None;
        self.queue.sort_by_key(|q| (q.frame.sequence, q.pts));
    }

    fn picture(&mut self, idr: bool, header: Option<&Slice>) -> Frame {
        let state = &mut self.order;
        // A looping MP4 can restart timestamps. Drain the preceding coded
        // sequence before accepting output from the new one.
        if idr && state.saw_picture {
            state.sequence += 1;
        }
        state.saw_picture = true;
        let mut frame = Frame {
            sequence: state.sequence,
            ..Frame::default()
        };
        let Some(s) =
            header.filter(|s| self.sp.depth != 0 && self.sp.refs != 0 && (s.idr || state.ordered))
        else {
            if self.sp.depth != 0 && self.sp.valid && !self.order_logged {
                self.order_logged = true;
                unsafe {
                    dm_log(
                        c"[dm] [movie] AVC: POC ordering off (poc=%d frame_only=%d valid=%d idr=%d)".as_ptr(),
                        self.sp.poc,
                        i32::from(self.sp.frame_only),
                        i32::from(header.is_some()),
                        i32::from(idr),
                    );
                }
            }
            self.stop_ordering();
            return frame;
        };
        let max_frame = 1 << self.sp.frame_bits;
        let max_lsb = 1 << self.sp.poc_bits;
        if s.idr {
            state.ordered = true;
            state.dpb = Some(Dpb::default());
            state.prev_frame = 0;
            state.prev_lsb = 0;
            state.prev_msb = 0;
            if s.discard {
                self.queue.clear();
            }
        } else if s.frame != (state.prev_frame + 1) % max_frame {
            state.dpb = None;
        }
        // H.264 8.2.1.1. Half-range ties differ in the two wrap directions.
        let mut msb = state.prev_msb;
        if state.prev_lsb - s.lsb >= max_lsb / 2 {
            msb += i64::from(max_lsb);
        } else if s.lsb - state.prev_lsb > max_lsb / 2 {
            msb -= i64::from(max_lsb);
        }
        let top = msb + i64::from(s.lsb);
        let poc = top + i64::from(s.bottom.min(0));
        if s.reset {
            if top - poc >= i64::from(max_lsb) {
                self.stop_ordering();
                return frame;
            }
            // MMCO 5 starts a fresh sequence with this frame as picture zero.
            state.sequence += 1;
            frame.sequence = state.sequence;
            state.prev_frame = 0;
            state.prev_msb = 0;
            state.prev_lsb = (top - poc) as i32;
            state.dpb = Some(Dpb::default());
        } else {
            frame.poc = poc;
            if s.reference {
                state.prev_frame = s.frame;
                state.prev_lsb = s.lsb;
                state.prev_msb = msb;
            }
        }
        frame.ordered = true;
        if s.reference {
            state.next_ref += 1;
            frame.reference = state.next_ref;
            if state
                .dpb
                .as_mut()
                .is_some_and(|d| d.mark(s, &self.sp, frame.reference).is_none())
            {
                state.dpb = None;
            }
        }
        frame
    }

    // H.264 C.4.4 / C.4.5. Count active references once, plus every pending
    // picture that is no longer referenced. Bump in increasing POC order.
    fn bump(&mut self) {
        if !self.order.ordered {
            return;
        }
        let dpb = self.order.dpb.as_ref();
        let current = |q: &Queued| !q.ready && q.frame.sequence == self.order.sequence;
        let extra = |q: &Queued| usize::from(dpb.is_some_and(|d| !d.active(q.frame.reference)));
        let mut full = dpb.map_or(0, Dpb::len);
        let mut pending = 0;
        for q in self.queue.iter().filter(|q| current(q)) {
            full += extra(q);
            pending += 1;
        }
        for q in &mut self.queue {
            if full <= self.sp.dpb && pending <= self.sp.reorder {
                break;
            }
            if current(q) {
                full -= extra(q);
                pending -= 1;
                q.ready = true;
            }
        }
    }

    fn enqueue(&mut self, image: Owned, pts: i64, frame: Frame) {
        if self.queue.len() == MAX_QUEUE {
            if !self.red {
                self.red = true;
                unsafe {
                    dm_log(
                        c"[dm] [RED] movie: AVC reorder queue full, dropping the oldest frame"
                            .as_ptr(),
                    );
                }
            }
            self.queue.remove(0);
        }
        if !frame.ordered {
            self.stop_ordering();
        }
        let index = self
            .queue
            .iter()
            .rposition(|q| {
                q.frame.sequence < frame.sequence
                    || (q.frame.sequence == frame.sequence
                        && if self.order.ordered {
                            q.frame.poc <= frame.poc
                        } else {
                            q.pts <= pts
                        })
            })
            .map_or(0, |i| i + 1);
        self.queue.insert(
            index,
            Queued {
                image,
                pts,
                frame,
                ready: false,
            },
        );
        self.bump();
    }

    fn ready(&self) -> bool {
        self.queue.first().is_some_and(|q| {
            q.ready
                || q.frame.sequence != self.order.sequence
                || (!self.order.ordered && self.queue.len() > self.sp.depth)
        })
    }
}

// CoreFoundation and VideoToolbox use opaque, reference counted handles.
type Object = *const c_void;
type Ptr = *mut c_void;
const INVALID_SESSION: i32 = -12903;
const UNAVAILABLE: i32 = -12913;
const CANCELLED: i32 = 1;
const NO_OUTPUT: u32 = 2;
const READ_ONLY: usize = 1;
const MICROS: i32 = 1_000_000;

#[derive(Clone, Copy)]
#[repr(C, packed(4))]
struct Time {
    value: i64,
    scale: i32,
    flags: u32,
    epoch: i64,
}

#[repr(C)]
struct Dimensions {
    width: i32,
    height: i32,
}

#[repr(C)]
struct Callback {
    output: unsafe extern "C" fn(Ptr, Ptr, i32, u32, Object, Time, Time),
    context: Ptr,
}

unsafe extern "C" {
    fn movie_vt_wait(control: Ptr) -> i32;
    fn movie_vt_wait_unavailable(control: Ptr) -> i32;
    fn dm_log(format: *const c_char, ...);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(value: Object);
    fn CFRetain(value: Object) -> Object;
    fn CFGetTypeID(value: Object) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFEqual(a: Object, b: Object) -> u8;
    fn CFNumberCreate(alloc: Object, kind: isize, value: Object) -> Object;
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;
    fn CFDictionaryCreate(
        alloc: Object,
        keys: *const Object,
        values: *const Object,
        count: isize,
        key_callbacks: Object,
        value_callbacks: Object,
    ) -> Object;
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    static kCMFormatDescriptionExtension_YCbCrMatrix: Object;
    static kCMFormatDescriptionYCbCrMatrix_ITU_R_709_2: Object;
    static kCMTimeInvalid: Time;
    fn CMTimeMake(value: i64, scale: i32) -> Time;
    fn CMFormatDescriptionGetExtension(format: Object, key: Object) -> Object;
    fn CMVideoFormatDescriptionCreateFromH264ParameterSets(
        alloc: Object,
        count: usize,
        sets: *const *const u8,
        sizes: *const usize,
        length_size: i32,
        out: *mut Object,
    ) -> i32;
    fn CMVideoFormatDescriptionGetDimensions(format: Object) -> Dimensions;
    fn CMBlockBufferCreateWithMemoryBlock(
        alloc: Object,
        block: Object,
        len: usize,
        block_alloc: Object,
        custom: Object,
        offset: usize,
        size: usize,
        flags: u32,
        out: *mut Object,
    ) -> i32;
    fn CMBlockBufferReplaceDataBytes(
        bytes: *const u8,
        block: Object,
        offset: usize,
        size: usize,
    ) -> i32;
    fn CMSampleBufferCreateReady(
        alloc: Object,
        block: Object,
        format: Object,
        count: isize,
        num_times: isize,
        timing: Object,
        num_sizes: isize,
        sizes: *const usize,
        out: *mut Object,
    ) -> i32;
}

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    fn VTDecompressionSessionCreate(
        alloc: Object,
        format: Object,
        spec: Object,
        attrs: Object,
        callback: Object,
        out: *mut Object,
    ) -> i32;
    fn VTDecompressionSessionInvalidate(session: Object);
    fn VTDecompressionSessionWaitForAsynchronousFrames(session: Object) -> i32;
    fn VTDecompressionSessionDecodeFrame(
        session: Object,
        sample: Object,
        flags: u32,
        source: Ptr,
        info: *mut u32,
    ) -> i32;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    static kCVPixelBufferPixelFormatTypeKey: Object;
    static kCVImageBufferYCbCrMatrixKey: Object;
    static kCVImageBufferYCbCrMatrix_ITU_R_709_2: Object;
    static kCVImageBufferYCbCrMatrix_ITU_R_2020: Object;
    fn CVBufferCopyAttachment(image: Object, key: Object, mode: *mut u32) -> Object;
    fn CVPixelBufferLockBaseAddress(image: Object, flags: usize) -> i32;
    fn CVPixelBufferUnlockBaseAddress(image: Object, flags: usize) -> i32;
    fn CVPixelBufferGetWidth(image: Object) -> usize;
    fn CVPixelBufferGetHeight(image: Object) -> usize;
    fn CVPixelBufferGetBaseAddress(image: Object) -> *const u8;
    fn CVPixelBufferGetBytesPerRow(image: Object) -> usize;
    fn CVPixelBufferGetWidthOfPlane(image: Object, index: usize) -> usize;
    fn CVPixelBufferGetHeightOfPlane(image: Object, index: usize) -> usize;
    fn CVPixelBufferGetBaseAddressOfPlane(image: Object, index: usize) -> *const u8;
    fn CVPixelBufferGetBytesPerRowOfPlane(image: Object, index: usize) -> usize;
}

#[derive(Default)]
struct Owned(Object);
impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) }
        }
    }
}

struct Session {
    handle: Owned,
}
impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            VTDecompressionSessionWaitForAsynchronousFrames(self.handle.0);
            VTDecompressionSessionInvalidate(self.handle.0);
        }
    }
}

struct Locked {
    handle: Owned,
}
impl Drop for Locked {
    fn drop(&mut self) {
        unsafe {
            CVPixelBufferUnlockBaseAddress(self.handle.0, READ_ONLY);
        }
    }
}

fn checked(status: i32) -> Result<(), i32> {
    if status == 0 { Ok(()) } else { Err(status) }
}

fn sample_buffer(bytes: &[u8], format: Object, pts: i64) -> Result<Owned, i32> {
    let len = bytes.len();
    let mut block = Owned::default();
    let mut sample = Owned::default();
    unsafe {
        checked(CMBlockBufferCreateWithMemoryBlock(
            null(),
            null_mut(),
            len,
            null(),
            null(),
            0,
            len,
            0,
            &mut block.0,
        ))?;
        checked(CMBlockBufferReplaceDataBytes(
            bytes.as_ptr(),
            block.0,
            0,
            len,
        ))?;
        let timing = [kCMTimeInvalid, CMTimeMake(pts, MICROS), kCMTimeInvalid];
        checked(CMSampleBufferCreateReady(
            null(),
            block.0,
            format,
            1,
            1,
            timing.as_ptr().cast(),
            1,
            &len,
            &mut sample.0,
        ))?;
    }
    Ok(sample)
}

// Synchronous frame submission gives each call exclusive callback state.
// The session holds no back-pointer to a decoder borrowed by the worker.
struct Submission<'a> {
    output: &'a mut Output,
    frame: Option<Frame>,
    status: i32,
}

unsafe extern "C" fn on_frame(
    _: Ptr,
    source: Ptr,
    status: i32,
    _: u32,
    image: Object,
    pts: Time,
    _: Time,
) {
    let Some(call) = (unsafe { source.cast::<Submission<'_>>().as_mut() }) else {
        return;
    };
    if status != 0 {
        call.status = status;
        return;
    }
    let Some(frame) = call.frame else {
        return;
    };
    if image.is_null() {
        return;
    }
    let us = if pts.scale == 0 {
        0
    } else {
        pts.value
            .wrapping_mul(i64::from(MICROS))
            .wrapping_div(i64::from(pts.scale))
    };
    call.output
        .enqueue(Owned(unsafe { CFRetain(image) }), us, frame);
}

#[derive(Default)]
struct Decoder {
    session: Option<Session>,
    format: Owned,
    locked: Option<Locked>,
    control: Ptr,
    // None until an IDR. Compressed samples have to survive session loss.
    history: Option<Vec<Owned>>,
    sps: Vec<u8>,
    pps: Vec<u8>,
    pp: Option<Pps>,
    dirty: bool,
    rgba: bool,
    output: Output,
    bytes: Vec<u8>,
}

#[derive(Default)]
struct AccessUnit {
    picture: bool,
    idr: bool,
    slice: Option<Slice>,
}

macro_rules! warn_once {
    ($decoder:expr, $fmt:expr $(, $arg:expr)* $(,)?) => {
        if !$decoder.output.red {
            $decoder.output.red = true;
            unsafe { dm_log($fmt.as_ptr() $(, $arg)*); }
        }
    };
}

impl Decoder {
    fn keep(&mut self, nal: &[u8]) {
        if nal.len() > MAX_HEADER {
            warn_once!(
                self,
                c"[dm] [RED] movie: AVC parameter set of %zu bytes, too long",
                nal.len()
            );
            return;
        }
        let sps = nal[0] & 31 == 7;
        let saved = if sps { &mut self.sps } else { &mut self.pps };
        if saved == nal {
            return;
        }
        saved.clear();
        saved.extend_from_slice(nal);
        self.dirty = true;
        self.output.order.ordered = false;
        self.output.order.dpb = None;
        if sps {
            self.output.sp = Sps::parse(nal);
        } else {
            self.pp = Pps::parse(nal);
        }
    }

    fn avcc(&mut self, data: &[u8]) {
        if data.len() < 7 || data[0] != 1 {
            warn_once!(
                self,
                c"[dm] [RED] movie: unrecognized avcC record (%zu bytes, version %d)",
                data.len(),
                data.first().map_or(-1, |&v| i32::from(v))
            );
            return;
        }
        let mut p = &data[5..];
        for mask in [31, 255] {
            let Some((&count, rest)) = p.split_first() else {
                return;
            };
            p = rest;
            for _ in 0..(count & mask) {
                let Some((size, rest)) = p.split_first_chunk::<2>() else {
                    return;
                };
                let Some((nal, rest)) = rest.split_at_checked(u16::from_be_bytes(*size) as usize)
                else {
                    return;
                };
                if !nal.is_empty() {
                    self.keep(nal);
                }
                p = rest;
            }
        }
    }

    fn add(&mut self, unit: &mut AccessUnit, nal: &[u8]) {
        match nal[0] & 31 {
            7 | 8 => {
                self.keep(nal);
                return;
            }
            9..=11 => return, // access unit delimiter and end markers
            kind @ 1..=5 => {
                let header = self
                    .pp
                    .as_ref()
                    .and_then(|pp| Slice::parse(nal, &self.output.sp, pp));
                if !unit.picture {
                    unit.slice = header;
                } else if unit.slice != header {
                    unit.slice = None;
                }
                unit.picture = true;
                unit.idr |= kind == 5;
            }
            _ => {}
        }
        self.bytes
            .extend_from_slice(&(nal.len() as u32).to_be_bytes());
        self.bytes.extend_from_slice(nal);
    }

    fn open(&mut self) -> Result<(), i32> {
        self.session = None;
        self.format = Owned::default();
        if self.sps.is_empty() || self.pps.is_empty() {
            warn_once!(
                self,
                c"[dm] [RED] movie: AVC has no SPS / PPS, outputting black frames"
            );
            return Err(-1);
        }
        let sets = [self.sps.as_ptr(), self.pps.as_ptr()];
        let sizes = [self.sps.len(), self.pps.len()];
        let status = unsafe {
            CMVideoFormatDescriptionCreateFromH264ParameterSets(
                null(),
                2,
                sets.as_ptr(),
                sizes.as_ptr(),
                4,
                &mut self.format.0,
            )
        };
        if status != 0 {
            warn_once!(
    self,
    c"[dm] [RED] movie: AVC parameter sets give no format description (%d), outputting black frames",
    status,
);
            return Err(-1);
        }
        let pixel_format = u32::from_be_bytes(if self.rgba { *b"BGRA" } else { *b"420v" });
        let attrs = unsafe {
            let num = Owned(CFNumberCreate(
                null(),
                3,
                ptr::from_ref(&pixel_format).cast(),
            ));
            Owned(CFDictionaryCreate(
                null(),
                &raw const kCVPixelBufferPixelFormatTypeKey,
                &num.0,
                1,
                (&raw const kCFTypeDictionaryKeyCallBacks).cast(),
                (&raw const kCFTypeDictionaryValueCallBacks).cast(),
            ))
        };
        let callback = Callback {
            output: on_frame,
            context: null_mut(),
        };
        loop {
            if unsafe { movie_vt_wait(self.control) } == 0 {
                return Err(CANCELLED);
            }
            let mut session = Owned::default();
            let status = unsafe {
                VTDecompressionSessionCreate(
                    null(),
                    self.format.0,
                    null(),
                    attrs.0,
                    ptr::from_ref(&callback).cast(),
                    &mut session.0,
                )
            };
            if status == UNAVAILABLE {
                match unsafe { movie_vt_wait_unavailable(self.control) } {
                    n if n < 0 => return Err(CANCELLED),
                    0 => {}
                    _ => continue,
                }
            }
            if status != 0 {
                warn_once!(
    self,
    c"[dm] [RED] movie: VideoToolbox cannot create an AVC decode session (%d), outputting black frames",
    status,
);
                return Err(-1);
            }
            self.session = Some(Session { handle: session });
            break;
        }
        self.dirty = false;
        unsafe {
            let dims = CMVideoFormatDescriptionGetDimensions(self.format.0);
            dm_log(
                c"[dm] [movie] AVC: VideoToolbox decoding %d×%d, profile %d, reorder depth %d"
                    .as_ptr(),
                dims.width,
                dims.height,
                i32::from(self.sps.get(1).copied().unwrap_or(0)),
                self.output.sp.depth as i32,
            );
        }
        Ok(())
    }

    fn submit(&mut self, sample: Object, frame: Option<Frame>) -> Result<(), i32> {
        let Some(session) = self.session.as_ref() else {
            return Err(INVALID_SESSION);
        };
        let flags = if frame.is_none() {
            if unsafe { movie_vt_wait(self.control) } == 0 {
                return Err(CANCELLED);
            }
            NO_OUTPUT
        } else {
            0
        };
        let mut call = Submission {
            output: &mut self.output,
            frame,
            status: 0,
        };
        // Neither asynchronous nor temporal processing is enabled. The stack
        // refcon and callback status are valid until DecodeFrame returns.
        let status = unsafe {
            VTDecompressionSessionDecodeFrame(
                session.handle.0,
                sample,
                flags,
                ptr::from_mut(&mut call).cast(),
                null_mut(),
            )
        };
        checked(status)?;
        checked(call.status)
    }

    fn send(&mut self, frame: Frame, pts: i64) -> Result<(), i32> {
        let sample = sample_buffer(&self.bytes, self.format.0, pts)?;
        let mut result = self.submit(sample.0, Some(frame));
        while result == Err(INVALID_SESSION) && self.history.is_some() {
            match self.open() {
                Ok(()) => {}
                Err(CANCELLED) => return Err(CANCELLED),
                Err(_) => break,
            }
            let Some(history) = self.history.take() else {
                break;
            };
            result = history
                .iter()
                .try_for_each(|saved| self.submit(saved.0, None));
            self.history = Some(history);
            if result.is_ok() {
                result = self.submit(sample.0, Some(frame));
            }
        }
        result?;
        if let Some(history) = &mut self.history {
            history.push(sample);
        }
        Ok(())
    }

    fn decode(&mut self, bytes: &[u8], pts: i64) -> i32 {
        self.locked = None;
        self.bytes.clear();
        let mut unit = AccessUnit::default();
        if !bytes.is_empty() && !each_nal(bytes, |nal| self.add(&mut unit, nal)) {
            warn_once!(
    self,
    c"[dm] [RED] movie: AVC packet without an Annex B start code (%d bytes), not decoded",
    bytes.len() as i32,
);
            return -1;
        }
        if self.bytes.is_empty() {
            return 0;
        }
        if self.dirty || unit.idr {
            self.history = unit.idr.then(Vec::new);
        }
        if (self.dirty || self.session.is_none())
            && let Err(status) = self.open()
        {
            return if status == CANCELLED { 0 } else { -1 };
        }
        let frame = if unit.picture {
            self.output.picture(unit.idr, unit.slice.as_ref())
        } else {
            Frame {
                sequence: self.output.order.sequence,
                ..Frame::default()
            }
        };
        if let Err(status) = self.send(frame, pts) {
            if status == CANCELLED {
                return 0;
            }
            self.output.stop_ordering();
            warn_once!(
                self,
                c"[dm] [RED] movie: AVC decode submission failed (%d, first case)",
                status
            );
            return -1;
        }
        0
    }

    fn bt709(&self, height: i32) -> bool {
        unsafe {
            if !self.format.0.is_null() {
                let matrix = CMFormatDescriptionGetExtension(
                    self.format.0,
                    kCMFormatDescriptionExtension_YCbCrMatrix,
                );
                if !matrix.is_null() && CFGetTypeID(matrix) == CFStringGetTypeID() {
                    return CFEqual(matrix, kCMFormatDescriptionYCbCrMatrix_ITU_R_709_2) != 0;
                }
            }
        }
        height >= 720
    }

    fn pop(&mut self, flush: i32) -> Option<(Locked, i64)> {
        if self.output.queue.is_empty() || (flush == 0 && !self.output.ready()) {
            return None;
        }
        let q = self.output.queue.remove(0);
        checked(unsafe { CVPixelBufferLockBaseAddress(q.image.0, READ_ONLY) }).ok()?;
        Some((Locked { handle: q.image }, q.pts))
    }
}

#[repr(C)]
struct Picture {
    y: *const u8,
    uv: *const u8,
    ystride: usize,
    uvstride: usize,
    w: i32,
    h: i32,
    matrix: i32,
    pts_us: i64,
}

const _: () =
    assert!(size_of::<Picture>() == 56 && size_of::<Time>() == 24 && align_of::<Time>() == 4);

impl Locked {
    fn planes(&self, pts_us: i64) -> Picture {
        let image = self.handle.0;
        unsafe {
            Picture {
                y: CVPixelBufferGetBaseAddressOfPlane(image, 0),
                uv: CVPixelBufferGetBaseAddressOfPlane(image, 1),
                ystride: CVPixelBufferGetBytesPerRowOfPlane(image, 0),
                uvstride: CVPixelBufferGetBytesPerRowOfPlane(image, 1),
                w: CVPixelBufferGetWidthOfPlane(image, 0) as i32,
                h: CVPixelBufferGetHeightOfPlane(image, 0) as i32,
                matrix: 0,
                pts_us,
            }
        }
    }

    fn matrix(&self, decoder: &Decoder, height: i32) -> i32 {
        unsafe {
            let matrix = Owned(CVBufferCopyAttachment(
                self.handle.0,
                kCVImageBufferYCbCrMatrixKey,
                null_mut(),
            ));
            if matrix.0.is_null() || CFGetTypeID(matrix.0) != CFStringGetTypeID() {
                if decoder.bt709(height) { 2 } else { 1 }
            } else if CFEqual(matrix.0, kCVImageBufferYCbCrMatrix_ITU_R_709_2) != 0 {
                2
            } else if CFEqual(matrix.0, kCVImageBufferYCbCrMatrix_ITU_R_2020) != 0 {
                5
            } else {
                1
            }
        }
    }

    unsafe fn nv12(&self, dst: *mut u8, w: usize, h: usize) {
        let p = self.planes(0);
        let cw = w.min(p.w as usize);
        let ch = h.min(p.h as usize);
        unsafe {
            let uv = dst.add(w * h);
            if cw < w || ch < h {
                dst.write_bytes(16, w * h);
                uv.write_bytes(128, w * h / 2);
            }
            for r in 0..ch {
                ptr::copy_nonoverlapping(p.y.add(r * p.ystride), dst.add(r * w), cw);
            }
            let n = cw.next_multiple_of(2).min(w);
            for r in 0..ch.div_ceil(2).min(h / 2) {
                ptr::copy_nonoverlapping(p.uv.add(r * p.uvstride), uv.add(r * w), n);
            }
        }
    }

    unsafe fn rgba(&self, dst: *mut u8, w: usize, h: usize) {
        let image = self.handle.0;
        unsafe {
            let cw = w.min(CVPixelBufferGetWidth(image));
            let ch = h.min(CVPixelBufferGetHeight(image));
            let src = CVPixelBufferGetBaseAddress(image);
            let stride = CVPixelBufferGetBytesPerRow(image);
            if cw < w || ch < h {
                for i in 0..w * h {
                    dst.add(4 * i).cast::<u32>().write_unaligned(0xff000000);
                }
            }
            for r in 0..ch {
                let s = src.add(r * stride);
                let d = dst.add(r * w * 4);
                let mut x = 0;
                while x + 16 <= cw {
                    let mut v = vld4q_u8(s.add(x * 4));
                    core::mem::swap(&mut v.0, &mut v.2);
                    vst4q_u8(d.add(x * 4), v);
                    x += 16;
                }
                // Preserve the original opaque scalar tail.
                while x < cw {
                    let p = s.add(x * 4);
                    d.add(x * 4)
                        .cast::<[u8; 4]>()
                        .write([*p.add(2), *p.add(1), *p, 255]);
                    x += 1;
                }
            }
        }
    }
}

// The movie/codec worker owns this opaque handle. Its caller supplies readable
// packet bytes and a writable picture or output buffer of the configured size.
unsafe fn packet<'a>(data: *const u8, len: usize) -> &'a [u8] {
    if len == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(data, len) }
    }
}

#[unsafe(no_mangle)]
extern "C" fn mavc_new(control: Ptr) -> *mut Decoder {
    Box::into_raw(Box::new(Decoder {
        control,
        ..Decoder::default()
    }))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mavc_free(a: *mut Decoder) {
    if !a.is_null() {
        unsafe {
            drop(Box::from_raw(a));
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mavc_drop(a: *mut Decoder) {
    let a = unsafe { &mut *a };
    a.locked = None;
    a.output.queue.clear();
    a.output.order = Ordering::default();
    a.history = None;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mavc_param_sets(a: *mut Decoder, data: *const u8, len: usize) {
    let a = unsafe { &mut *a };
    if !each_nal(unsafe { packet(data, len) }, |nal| {
        if matches!(nal[0] & 31, 7 | 8) {
            a.keep(nal);
        }
    }) {
        warn_once!(
    a,
    c"[dm] [RED] movie: AVC parameter sets without an Annex B start code (%zu bytes), not taken",
    len,
);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mavc_avcc(a: *mut Decoder, data: *const u8, len: usize) {
    unsafe {
        (*a).avcc(packet(data, len));
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mavc_bt709(a: *const Decoder, height: i32) -> i32 {
    i32::from(unsafe { (*a).bt709(height) })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mavc_queued(a: *const Decoder) -> i32 {
    unsafe { (*a).output.queue.len() as i32 }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mavc_ready(a: *const Decoder) -> i32 {
    i32::from(unsafe { (*a).output.ready() })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mavc_set_rgba(a: *mut Decoder) {
    let a = unsafe { &mut *a };
    if !a.rgba {
        a.rgba = true;
        a.dirty = true;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mavc_decode(a: *mut Decoder, data: *const u8, len: i32, pts: i64) -> i32 {
    unsafe { (*a).decode(packet(data, len.max(0) as usize), pts) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mavc_take_picture(a: *mut Decoder, flush: i32, out: *mut Picture) -> i32 {
    let a = unsafe { &mut *a };
    a.locked = None;
    if a.rgba {
        return 0;
    }
    let Some((image, pts)) = a.pop(flush) else {
        return 0;
    };
    let mut picture = image.planes(pts);
    picture.matrix = image.matrix(a, picture.h);
    // Keep both planes valid until the next decode, take, flush, or free.
    a.locked = Some(image);
    unsafe {
        out.write(picture);
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mavc_take(
    a: *mut Decoder,
    flush: i32,
    dst: *mut u8,
    w: i32,
    h: i32,
    pts: *mut i64,
) -> i32 {
    let a = unsafe { &mut *a };
    a.locked = None;
    if w < 0 || h < 0 || dst.is_null() {
        return 0;
    }
    let Some((image, time)) = a.pop(flush) else {
        return 0;
    };
    unsafe {
        if !pts.is_null() {
            pts.write(time);
        }
        if a.rgba {
            image.rgba(dst, w as usize, h as usize);
        } else {
            image.nv12(dst, w as usize, h as usize);
        }
    }
    1
}
