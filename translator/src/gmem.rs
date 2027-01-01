// SPDX-License-Identifier: MIT
//! Raw shader memory helper IR from nxnative's GlobalToStorage.cs and
//! GlobalToStorage.UnifiedGmem.cs (Ryujinx Team and Contributors, MIT).
//! Each request emits a whole helper, including branches and vector results.
//! No guest addresses or memory contents cross this interface.

// Instruction and StorageKind ordinals in the pinned shader IR.
const ADD: i32 = 2;
const CAS: i32 = 5;
const ATOMIC_OR: i32 = 10;
const EXTRACT_S: i32 = 16;
const INSERT: i32 = 18;
const AND: i32 = 20;
const OR: i32 = 23;
const BRANCH: i32 = 24;
const IF_FALSE: i32 = 25;
const IF_TRUE: i32 = 26;
const CALL: i32 = 27;
const EQ: i32 = 32;
const GT_S: i32 = 33;
const GE: i32 = 35;
const GT: i32 = 36;
const LE: i32 = 39;
const LT: i32 = 40;
const NE: i32 = 41;
const SELECT: i32 = 42;
const COPY: i32 = 53;
const LOAD: i32 = 79;
const MARK: i32 = 88;
const MUL: i32 = 95;
const RETURN: i32 = 102;
const SHL: i32 = 104;
const SHR_S: i32 = 105;
const SHR: i32 = 106;
const STORE: i32 = 113;
const SUB: i32 = 114;
const BUFFER: i32 = 6;
const LOCAL: i32 = 7;
const GLOBAL: i32 = 11;
const S8: i32 = 12;
const S16: i32 = 13;
const U8: i32 = 14;
const U16: i32 = 15;
const VECTOR: i32 = 16;
const FOUR_DESTS: i32 = 1 << 24;

const RAW: i32 = 0;
pub(crate) const FIND: i32 = 1;
pub(crate) const BASE: i32 = 2;
pub(crate) const INVARIANT: i32 = 3;
pub(crate) const OFFSET: i32 = 4;
pub(crate) const FAST: i32 = 1;
pub(crate) const HOISTED: i32 = 2;
pub(crate) const HAS_DEST: i32 = 4;
pub(crate) const GUARDED: i32 = 8;

const ENTRIES: i32 = 1 << 14;
const ENTRY_WORDS: i32 = 8;
const HEADER_WORDS: i32 = 10;
const PAGE: i32 = 4096;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Request {
    pub(crate) mode: i32,
    pub(crate) op: i32,
    pub(crate) kind: i32,
    pub(crate) lanes: i32,
    pub(crate) flags: i32,
    pub(crate) map: i32,
    pub(crate) log: i32,
    pub(crate) find: i32,
    pub(crate) vector: i32,
    pub(crate) base: [i32; 6],
}

impl Request {
    fn bytes(self) -> i32 {
        match self.kind {
            S8 | U8 => 1,
            S16 | U16 => 2,
            _ => self.lanes * 4,
        }
    }

    fn valid(self) -> bool {
        let vector = self.lanes > 1;
        let size_ok = (GLOBAL..=U16).contains(&self.kind)
            && (1..=4).contains(&self.lanes)
            && (!vector || self.kind == GLOBAL);
        match self.mode {
            RAW => {
                size_ok
                    && self.flags & !(FAST | HOISTED | HAS_DEST) == 0
                    && match self.op {
                        LOAD | STORE => true,
                        3..=12 => !vector && self.kind == GLOBAL,
                        _ => false,
                    }
            }
            FIND | INVARIANT => self.flags == 0,
            BASE => self.flags & !FAST == 0,
            OFFSET => size_ok && self.flags & !GUARDED == 0,
            _ => false,
        }
    }
}

#[derive(Clone, Copy)]
struct Value {
    id: i32,
    literal: i32,
}
type Pair = [Value; 2];
type Header = [Value; HEADER_WORDS as usize];
const fn c(literal: i32) -> Value {
    Value { id: 0, literal }
}
const fn arg(index: i32) -> Value {
    Value {
        id: index + 1,
        literal: 0,
    }
}
fn args(index: i32) -> Pair {
    [arg(index), arg(index + 1)]
}
fn header(index: i32) -> Header {
    std::array::from_fn(|i| arg(index + i as i32))
}
const NONE: Value = c(0);

struct Hit {
    ok: Value,
    host: Pair,
    index: Value,
    end: Pair,
    delta: Pair,
}

struct Emitter {
    req: Request,
    words: Vec<i32>,
    slots: i32,
}

impl Emitter {
    fn new(req: Request, argc: i32) -> Self {
        let mut words = Vec::with_capacity(match req.mode {
            BASE => 1536,
            RAW | INVARIANT => 896,
            _ => 256,
        });
        words.extend([argc, 0]);
        Self {
            req,
            words,
            slots: argc,
        }
    }

    fn local(&mut self) -> Value {
        self.slots += 1;
        Value {
            id: self.slots,
            literal: 0,
        }
    }

    fn label(&mut self) -> Value {
        let mut label = self.local();
        label.id = -label.id;
        label
    }

    // [instruction | storage << 8 | source count << 16 | flags, destination,
    //  source...]. Slots start at one. Negative destinations identify labels.
    // A zero source introduces one full-width immediate, a zero dest is void.
    fn emit(&mut self, op: i32, storage: i32, dest: Value, sources: &[Value]) {
        self.words
            .extend([op | storage << 8 | (sources.len() as i32) << 16, dest.id]);
        for value in sources {
            self.words.push(value.id);
            if value.id == 0 {
                self.words.push(value.literal);
            }
        }
    }

    fn result(&mut self, op: i32, storage: i32, sources: &[Value]) -> Value {
        let dest = self.local();
        self.emit(op, storage, dest, sources);
        dest
    }

    fn bin(&mut self, op: i32, a: Value, b: Value) -> Value {
        self.result(op, 0, &[a, b])
    }
    fn select(&mut self, pred: Value, yes: Value, no: Value) -> Value {
        self.result(SELECT, 0, &[pred, yes, no])
    }
    fn copy(&mut self, dest: Value, src: Value) {
        self.emit(COPY, 0, dest, &[src]);
    }
    fn mark(&mut self, label: Value) {
        self.emit(MARK, 0, label, &[]);
    }
    fn jump(&mut self, label: Value) {
        self.emit(BRANCH, 0, label, &[]);
    }
    fn branch(&mut self, op: i32, label: Value, predicate: Value) {
        self.emit(op, 0, label, &[predicate]);
    }
    fn ret(&mut self, value: Option<Value>) {
        self.emit(RETURN, 0, NONE, value.as_slice());
    }
    fn map(&mut self, word: Value) -> Value {
        self.result(LOAD, BUFFER, &[c(self.req.map), c(0), word])
    }
    fn entry(&mut self, base: Value, offset: i32) -> Value {
        let index = if offset == 0 {
            base
        } else {
            self.bin(ADD, base, c(offset))
        };
        self.map(index)
    }

    // High word first, then the low-word tiebreaker. Compare results use
    // all bits set for true, so carries and borrows need a select.
    fn compare64(&mut self, ge: bool, a: Pair, b: Pair) -> Value {
        let strict = self.bin(if ge { GT } else { LT }, a[1], b[1]);
        let equal = self.bin(EQ, a[1], b[1]);
        let low = self.bin(if ge { GE } else { LT }, a[0], b[0]);
        let tie = self.bin(AND, equal, low);
        self.bin(OR, strict, tie)
    }

    fn arithmetic(&mut self, op: i32, a: Pair, b: Value, high: Option<Value>) -> Pair {
        let lo = self.bin(op, a[0], b);
        let overflow = if op == ADD {
            self.bin(LT, lo, a[0])
        } else {
            self.bin(LT, a[0], b)
        };
        let carry = self.select(overflow, c(1), c(0));
        let hi = high.map_or(a[1], |v| self.bin(op, a[1], v));
        [lo, self.bin(op, hi, carry)]
    }

    fn add64(&mut self, a: Pair, b: Pair) -> Pair {
        self.arithmetic(ADD, a, b[0], Some(b[1]))
    }
    fn sub64(&mut self, a: Pair, b: Pair) -> Pair {
        self.arithmetic(SUB, a, b[0], Some(b[1]))
    }

    // Require the complete access to fit. Reuse the low-word borrow for
    // the high-word comparison when the access spans multiple bytes.
    fn upper_bound(&mut self, address: Pair, end: Pair, bytes: i32) -> Value {
        if bytes == 1 {
            return self.compare64(false, address, end);
        }
        let underflow = self.bin(LT, end[0], address[0]);
        let borrow = self.select(underflow, c(1), c(0));
        let lo = self.bin(SUB, end[0], address[0]);
        let high = self.bin(SUB, end[1], address[1]);
        let hi = self.bin(SUB, high, borrow);
        let below = self.bin(LT, address[1], end[1]);
        let equal = self.bin(EQ, address[1], end[1]);
        let no_borrow = self.bin(EQ, borrow, c(0));
        let tie = self.bin(AND, equal, no_borrow);
        let ordered = self.bin(OR, below, tie);
        let large = self.bin(NE, hi, c(0));
        let fits = self.bin(GE, lo, c(bytes));
        let span = self.bin(OR, large, fits);
        self.bin(AND, ordered, span)
    }

    // Wide-VA fallback. A positive directory word names the next level,
    // a negative one contains the pool index, and zero is unmapped.
    fn find(&mut self) {
        let addr = args(0);
        let miss = self.label();
        let done = self.label();
        let valid = self.bin(LT, addr[1], c(65536));
        self.branch(IF_FALSE, miss, valid);
        let word = self.local();
        for level in 0..4 {
            let offset = match level {
                0 => self.bin(SHR, addr[1], c(7)),
                1 => {
                    let hi = self.bin(SHL, addr[1], c(2));
                    let lo = self.bin(SHR, addr[0], c(30));
                    self.bin(OR, hi, lo)
                }
                _ => self.bin(SHR, addr[0], c(if level == 2 { 21 } else { 12 })),
            };
            let (root, index) = if level == 0 {
                (arg(2), offset)
            } else {
                (word, self.bin(AND, offset, c(511)))
            };
            let index = self.bin(ADD, root, index);
            let value = self.map(index);
            self.copy(word, value);
            if level < 3 {
                let child = self.bin(GT_S, word, c(0));
                self.branch(IF_FALSE, done, child);
            }
        }
        self.mark(done);
        let index = self.bin(AND, word, c(ENTRIES - 1));
        let found = self.bin(NE, index, c(0));
        self.branch(IF_FALSE, miss, found);
        let entry = self.bin(MUL, index, c(ENTRY_WORDS));
        let start = [self.map(entry), self.entry(entry, 1)];
        let end = [self.entry(entry, 2), self.entry(entry, 3)];
        let above = self.compare64(true, addr, start);
        let below = self.compare64(false, addr, end);
        let hit = self.bin(AND, above, below);
        let value = self.select(hit, index, c(0));
        self.ret(Some(value));
        self.mark(miss);
        self.ret(Some(c(0)));
    }

    // Select between a 1 MiB directory with 4 KiB vector leaves and the
    // 48-bit radix path. The six merge slots are shared by all three arms.
    fn lookup(&mut self, hdr: Header, addr: Pair, bytes: i32) -> Hit {
        let merge: [Value; 6] = std::array::from_fn(|_| self.local());
        let wide = self.label();
        let done = self.label();
        let has_radix = self.bin(NE, hdr[9], c(0));
        self.branch(IF_TRUE, wide, has_radix);

        let rel = self.sub64(addr, [hdr[2], hdr[3]]);
        let inside = self.compare64(false, rel, [hdr[4], hdr[5]]);
        let hi = self.bin(SHL, rel[1], c(12));
        let lo = self.bin(SHR, rel[0], c(20));
        let l1 = self.bin(OR, hi, lo);
        let safe = self.select(inside, l1, c(0));
        let offset = self.bin(ADD, hdr[6], safe);
        let word = self.map(offset);
        let block = self.select(inside, word, c(0));
        let page = self.bin(SHR, addr[0], c(12));
        let l2 = self.bin(AND, page, c(255));
        let block = self.bin(SHL, block, c(8));
        let leaf = self.bin(OR, block, l2);
        let offset = self.bin(SHL, leaf, c(4));
        let [dl, dh, el, packed] = std::array::from_fn(|_| self.local());
        self.emit(
            LOAD | FOUR_DESTS,
            VECTOR,
            dl,
            &[hdr[7], hdr[8], c(4), c(-1), offset],
        );
        let eh = self.bin(AND, packed, c(65535));
        let index = self.bin(SHR, packed, c(16));
        let ok = self.upper_bound(addr, [el, eh], bytes);
        let ok = self.select(ok, c(1), c(0));
        for (dst, src) in merge.into_iter().zip([ok, dl, dh, el, eh, index]) {
            self.copy(dst, src);
        }
        self.jump(done);

        self.mark(wide);
        let miss = self.label();
        let index = self.result(CALL, 0, &[c(self.req.find), addr[0], addr[1], hdr[9]]);
        let found = self.bin(NE, index, c(0));
        self.branch(IF_FALSE, miss, found);
        let entry = self.bin(MUL, index, c(ENTRY_WORDS));
        let [el, eh, dl, dh] = [2, 3, 4, 5].map(|i| self.entry(entry, i));
        let ok = self.upper_bound(addr, [el, eh], bytes);
        let ok = self.select(ok, c(1), c(0));
        for (dst, src) in merge.into_iter().zip([ok, dl, dh, el, eh, index]) {
            self.copy(dst, src);
        }
        self.jump(done);
        self.mark(miss);
        for dest in merge {
            self.copy(dest, c(0));
        }
        self.mark(done);
        let [found, dl, dh, el, eh, index] = merge;
        let ok = self.bin(NE, found, c(0));
        let delta = [dl, dh];
        let host = self.add64(addr, delta);
        Hit {
            ok,
            host,
            index,
            end: [el, eh],
            delta,
        }
    }

    fn store_base(&mut self, values: &[Value]) {
        for (id, &value) in self.req.base.into_iter().zip(values) {
            self.emit(STORE, LOCAL, NONE, &[c(id), value]);
        }
    }
    fn single_span(&mut self, [lo, hi]: Pair) {
        self.store_base(&[lo, hi, lo, hi, c(PAGE)]);
        self.ret(Some(c(PAGE)));
    }

    fn invariant(&mut self) {
        let hit = self.lookup(header(2), args(0), 1);
        let entry = self.bin(MUL, hit.index, c(ENTRY_WORDS));
        let start = [self.map(entry), self.entry(entry, 1)];
        let end = hit.end.map(|v| self.select(hit.ok, v, c(0)));
        self.store_base(&[
            start[0],
            start[1],
            end[0],
            end[1],
            hit.delta[0],
            hit.delta[1],
        ]);
        self.ret(Some(hit.index));
    }

    // A group covers at most one page of bytes, so two pool resolutions
    // suffice even if the accesses straddle a pool boundary.
    fn base(&mut self) {
        let start = args(0);
        let need = arg(2);
        let hdr = header(3);
        if self.req.flags & FAST != 0 {
            let has_need = self.bin(NE, need, c(0));
            let above = self.compare64(true, start, args(13));
            let below = self.compare64(false, start, args(15));
            let rem = self.sub64(args(15), start);
            let large = self.bin(NE, rem[1], c(0));
            let fits = self.bin(GE, rem[0], need);
            let enough = self.bin(OR, large, fits);
            let inside = self.bin(AND, above, below);
            let active = self.bin(AND, has_need, inside);
            let ok = self.bin(AND, active, enough);
            let miss = self.label();
            self.branch(IF_FALSE, miss, ok);
            let host = self.add64(start, args(17));
            self.single_span(host);
            self.mark(miss);
        }
        let first = self.lookup(hdr, start, 1);
        let has_need = self.bin(NE, need, c(0));
        let ok = self.bin(AND, first.ok, has_need);
        let b0: Pair = [0, 1].map(|i| self.select(ok, first.host[i], hdr[i]));
        let rem = self.sub64(first.end, start);
        let large = self.bin(NE, rem[1], c(0));
        let len = self.select(large, c(-1), rem[0]);
        let off = self.bin(AND, start[0], c(PAGE - 1));
        let page_end = self.bin(SUB, c(PAGE), off);
        let split = self.select(ok, len, page_end);
        let crosses = self.bin(LT, split, need);
        let second_needed = self.bin(AND, has_need, crosses);
        let straddle = self.label();
        self.branch(IF_TRUE, straddle, second_needed);
        self.single_span(b0);
        self.mark(straddle);
        let next = self.arithmetic(ADD, start, split, None);
        let second = self.lookup(hdr, next, 1);
        let host = self.arithmetic(SUB, second.host, split, None);
        let b1 = [0, 1].map(|i| self.select(second.ok, host[i], hdr[i]));
        let lo = self.bin(EQ, b0[0], b1[0]);
        let hi = self.bin(EQ, b0[1], b1[1]);
        let same = self.bin(AND, lo, hi);
        let split = self.select(same, c(PAGE), split);
        self.store_base(&[b0[0], b0[1], b1[0], b1[1], split]);
        self.ret(Some(split));
    }

    fn bit_offset(&mut self, address: Value) -> Value {
        let byte = self.bin(AND, address, c(3));
        self.bin(SHL, byte, c(3))
    }

    fn extract(&mut self, word: Value, address: Value) -> Value {
        let offset = self.bit_offset(address);
        let bits = self.req.bytes() * 8;
        if matches!(self.req.kind, S8 | S16) {
            let shifted = self.bin(SHR_S, word, offset);
            self.result(EXTRACT_S, 0, &[shifted, c(0), c(bits)])
        } else {
            let shifted = self.bin(SHR, word, offset);
            self.bin(AND, shifted, c((1 << bits) - 1))
        }
    }

    // Large coalesced groups require guarded blocks to keep AGX register
    // pressure bounded. The unguarded variant selects the zero bank inline.
    fn offset(&mut self) {
        let bytes = self.req.bytes();
        let guarded = self.req.flags & GUARDED != 0;
        let split = arg(4);
        let delta = arg(5);
        let zero = if guarded { self.label() } else { NONE };
        let [lo, hi] = if bytes > 1 {
            let need = self.bin(ADD, delta, c(bytes));
            let first = self.bin(LE, need, split);
            let second = self.bin(GE, delta, split);
            if guarded {
                let valid = self.bin(OR, first, second);
                self.branch(IF_FALSE, zero, valid);
            }
            [0, 1].map(|i| {
                let alt = if guarded {
                    arg(i + 2)
                } else {
                    self.select(second, arg(i + 2), arg(i + 6))
                };
                self.select(first, arg(i), alt)
            })
        } else {
            let first = self.bin(LT, delta, split);
            let ptr = [0, 1].map(|i| self.select(first, arg(i), arg(i + 2)));
            if guarded {
                let lo = self.bin(NE, ptr[0], arg(6));
                let hi = self.bin(NE, ptr[1], arg(7));
                let valid = self.bin(OR, lo, hi);
                self.branch(IF_FALSE, zero, valid);
            }
            ptr
        };
        let value = if self.req.lanes > 1 {
            self.result(
                LOAD,
                VECTOR,
                &[lo, hi, c(self.req.lanes), c(self.req.vector), delta],
            )
        } else if bytes < 4 {
            let word = self.result(LOAD, GLOBAL, &[lo, hi, delta, c(1)]);
            let addr = self.bin(ADD, lo, delta);
            self.extract(word, addr)
        } else {
            self.result(LOAD, GLOBAL, &[lo, hi, delta])
        };
        self.ret(Some(value));
        if guarded {
            self.mark(zero);
            for i in 0..self.req.lanes - 1 {
                self.emit(STORE, LOCAL, NONE, &[c(self.req.vector), c(i), c(0)]);
            }
            self.ret(Some(c(0)));
        }
    }

    fn log_write(&mut self, index: Value) {
        let word = self.bin(SHR, index, c(5));
        let pos = self.bin(AND, index, c(31));
        let bit = self.bin(SHL, c(1), pos);
        let logged = self.label();
        let binding = c(self.req.log);
        let value = self.result(LOAD, BUFFER, &[binding, c(0), word]);
        let masked = self.bin(AND, value, bit);
        let set = self.bin(NE, masked, c(0));
        self.branch(IF_TRUE, logged, set);
        self.result(ATOMIC_OR, BUFFER, &[binding, c(0), word, bit]);
        self.mark(logged);
    }

    fn access(&mut self, [lo, hi]: Pair) -> Option<Value> {
        let req = self.req;
        let small = req.kind != GLOBAL;
        match req.op {
            LOAD if req.lanes > 1 => {
                Some(self.result(LOAD, VECTOR, &[lo, hi, c(req.lanes), c(req.vector)]))
            }
            LOAD => {
                let word = self.result(LOAD, GLOBAL, &[lo, hi]);
                Some(if small {
                    self.extract(word, arg(0))
                } else {
                    word
                })
            }
            STORE if small => {
                let offset = self.bit_offset(arg(0));
                let retry = self.label();
                self.mark(retry);
                let old = self.result(LOAD, GLOBAL, &[lo, hi]);
                let new = self.result(INSERT, 0, &[old, arg(2), offset, c(req.bytes() * 8)]);
                let seen = self.result(CAS, GLOBAL, &[lo, hi, old, new]);
                let changed = self.bin(NE, seen, old);
                self.branch(IF_TRUE, retry, changed);
                None
            }
            STORE => {
                for i in 0..req.lanes {
                    let word = if i == 0 {
                        lo
                    } else {
                        self.bin(ADD, lo, c(i * 4))
                    };
                    self.emit(STORE, GLOBAL, NONE, &[word, hi, arg(i + 2)]);
                }
                None
            }
            CAS => Some(self.result(CAS, GLOBAL, &[lo, hi, arg(2), arg(3)])),
            op => Some(self.result(op, GLOBAL, &[lo, hi, arg(2)])),
        }
    }

    fn raw(&mut self, base_args: i32) {
        let req = self.req;
        let writes = req.op != LOAD;
        let fast = req.flags & FAST != 0;
        let hoisted = req.flags & HOISTED != 0;
        let mut addr = args(0);
        if req.kind != GLOBAL {
            addr[0] = self.bin(AND, addr[0], c(-4));
        }
        let bytes = req.lanes * 4;
        let host = [self.local(), self.local()];
        let selected = if writes { self.local() } else { NONE };
        let skip = if writes { self.label() } else { NONE };
        let access = if fast { self.label() } else { NONE };
        if fast {
            let offset = base_args + if hoisted { HEADER_WORDS } else { 0 };
            let ge = self.compare64(true, addr, args(offset));
            let upper = self.upper_bound(addr, args(offset + 2), bytes);
            let ok = self.bin(AND, ge, upper);
            let miss = self.label();
            self.branch(IF_FALSE, miss, ok);
            let ptr = self.add64(addr, args(offset + 4));
            self.copy(host[0], ptr[0]);
            self.copy(host[1], ptr[1]);
            if writes {
                self.copy(selected, arg(offset + 6));
            }
            self.jump(access);
            self.mark(miss);
        }
        let hdr = if hoisted {
            header(base_args)
        } else {
            std::array::from_fn(|i| self.map(c(ENTRIES * ENTRY_WORDS + i as i32)))
        };
        let hit = self.lookup(hdr, addr, bytes);
        if writes {
            self.branch(IF_FALSE, skip, hit.ok);
            self.copy(host[0], hit.host[0]);
            self.copy(host[1], hit.host[1]);
            self.copy(selected, hit.index);
        } else {
            for i in 0..2 {
                let ptr = self.select(hit.ok, hit.host[i], hdr[i]);
                self.copy(host[i], ptr);
            }
        }
        if fast {
            self.mark(access);
        }
        if writes {
            self.log_write(selected);
        }
        let value = self.access(host);
        self.ret(value);
        if writes {
            self.mark(skip);
            self.ret((req.flags & HAS_DEST != 0).then_some(c(0)));
        }
    }
}

pub(crate) fn plan(req: Request) -> Option<Vec<i32>> {
    if !req.valid() {
        return None;
    }
    let base_args = match req.op {
        LOAD => 2,
        STORE if req.mode == RAW => 2 + req.lanes,
        CAS => 4,
        _ => 3,
    };
    let fast = req.flags & FAST != 0;
    let argc = match req.mode {
        RAW => {
            base_args
                + if req.flags & HOISTED != 0 {
                    HEADER_WORDS
                } else {
                    0
                }
                + if fast { 7 } else { 0 }
        }
        FIND => 3,
        BASE => 3 + HEADER_WORDS + if fast { 6 } else { 0 },
        INVARIANT => 2 + HEADER_WORDS,
        OFFSET => {
            if (req.bytes() > 1) != (req.flags & GUARDED != 0) {
                8
            } else {
                6
            }
        }
        _ => return None,
    };
    let mut emitter = Emitter::new(req, argc);
    match req.mode {
        RAW => emitter.raw(base_args),
        FIND => emitter.find(),
        BASE => emitter.base(),
        INVARIANT => emitter.invariant(),
        _ => emitter.offset(),
    }
    emitter.words[1] = emitter.slots;
    Some(emitter.words)
}

/// Return the word count of one complete [argument count, slot count, IR...]
/// plan. Invalid requests and insufficient space return -1 without writes.
///
/// # Safety
/// The bridge must provide aligned, disjoint buffers for the stated number
/// of i32 words, readable for the request and writable for the output.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_gmem(
    request: *const i32,
    count: i32,
    output: *mut i32,
    capacity: i32,
) -> i32 {
    if request.is_null() || output.is_null() || count != 15 || capacity < 2 {
        return -1;
    }
    const _: () = assert!(size_of::<Request>() == 15 * size_of::<i32>());
    // SAFETY: Request is a C layout of exactly 15 i32 words.
    let req = unsafe { request.cast::<Request>().read() };
    let Some(words) = plan(req) else { return -1 };
    if words.len() > capacity as usize {
        return -1;
    }
    // SAFETY: The capacity was checked and the private Vec is disjoint.
    unsafe {
        std::ptr::copy_nonoverlapping(words.as_ptr(), output, words.len());
    }
    words.len() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(input: &[i32], output: &mut [i32]) -> i32 {
        // SAFETY: These disjoint slices supply the exact pinned extents.
        unsafe {
            feo_ryu_gmem(
                input.as_ptr(),
                input.len() as i32,
                output.as_mut_ptr(),
                output.len() as i32,
            )
        }
    }

    // The reference records EmitterContext.GetOperations() before CFG
    // construction. Canonicalize locals and labels by first use so the
    // fingerprints are independent of temporary slot allocation.
    fn record(words: &[i32], hash: &mut u64) {
        let mut push = |n: i32| {
            *hash = (*hash ^ u64::from(n as u32)).wrapping_mul(1_099_511_628_211);
        };
        let mut ids = vec![0; words[1] as usize + 1];
        let mut next = 1;
        let mut data = words[2..].iter().copied();
        while let Some(code) = data.next() {
            let dest = data.next().unwrap();
            let count = if code & FOUR_DESTS != 0 {
                4
            } else {
                i32::from(dest != 0)
            };
            let sources = (code >> 16) & 255;
            for n in [code & 255, (code >> 8) & 255, count, sources] {
                push(n);
            }
            for i in 0..count {
                let slot = &mut ids[(dest.abs() + i) as usize];
                if *slot == 0 {
                    *slot = next + if dest < 0 { 10_000 } else { 0 };
                    next += 1;
                }
                push(*slot);
            }
            for _ in 0..sources {
                let src = data.next().unwrap();
                if src == 0 {
                    push(0);
                    push(data.next().unwrap());
                } else if src <= words[0] {
                    push(-src);
                } else {
                    let id = ids[src as usize];
                    assert!(id > 0 && id < 10_000);
                    push(id);
                }
            }
        }
    }

    #[test]
    fn pinned_ir_for_512_sets_of_seven_helpers() {
        let mut hashes = [0u64; 7];
        for test in 0..512 {
            let t = test % 24;
            let op = if t >= 14 {
                t - 11
            } else if t % 2 == 0 {
                LOAD
            } else {
                STORE
            };
            let kind = if t < 10 { GLOBAL + t / 2 } else { GLOBAL };
            let lanes = match t {
                10 | 11 => 2,
                12 | 13 => 4,
                _ => 1,
            };
            let flags = (((test / 24) & 1) * HOISTED)
                | (((test / 48) & 1) * FAST)
                | if op != STORE { HAS_DEST } else { 0 };
            let local = test & 1;
            let base = local + ((test >> 1) & 1);
            let vector = if test & 2 == 0 { local + 6 } else { local };
            let fast = (test >> 2) & 1;
            let mut modes = [
                (FIND, 0),
                (BASE, fast),
                (BASE, 1 - fast),
                (INVARIANT, 0),
                (RAW, flags),
                (OFFSET, 0),
                (OFFSET, GUARDED),
            ];
            if test % 3 == 0 {
                modes[1..4].rotate_right(1);
            }
            for ((mode, flags), hash) in modes.into_iter().zip(&mut hashes) {
                let input = [
                    mode,
                    op,
                    kind,
                    lanes,
                    flags,
                    test + 3,
                    test + 4,
                    test % 11,
                    vector,
                    base,
                    base + 1,
                    base + 2,
                    base + 3,
                    base + 4,
                    base + 5,
                ];
                let mut output = [-1; 2050];
                let count = run(&input, &mut output[1..2049]);
                assert!((2..=2048).contains(&count));
                assert_eq!(output[0], -1);
                assert_eq!(output[count as usize + 1], -1);
                let words = &output[1..=count as usize];
                let argc = match mode {
                    FIND => 3,
                    INVARIANT => 12,
                    BASE => 13 + 6 * flags,
                    OFFSET => {
                        if matches!(kind, S8 | U8) == (flags == GUARDED) {
                            8
                        } else {
                            6
                        }
                    }
                    _ => {
                        let n = match op {
                            LOAD => 2,
                            STORE => 2 + lanes,
                            CAS => 4,
                            _ => 3,
                        };
                        n + if flags & FAST != 0 { 7 } else { 0 }
                            + if flags & HOISTED != 0 { 10 } else { 0 }
                    }
                };
                assert_eq!(words[0], argc);
                record(words, hash);
            }
        }
        // Pinned C# EmitterContext output. Each column accumulates one
        // helper per round in creation order, including both base variants.
        assert_eq!(
            hashes,
            [
                7022806564842663424,
                12207661098538245009,
                5698829134936408862,
                5979978174938987762,
                5022123829040204501,
                14338634582627526914,
                7468998462705112590,
            ]
        );
    }

    #[test]
    fn malformed_request_or_short_output_never_writes() {
        let mut output = [17; 2048];
        let mut input = [RAW, LOAD, GLOBAL, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(run(&input[..14], &mut output), -1);
        assert_eq!(run(&input, &mut output[..32]), -1);
        for (index, value) in [
            (0, -1),
            (1, i32::MAX),
            (2, VECTOR),
            (3, 0),
            (3, i32::MAX),
            (4, GUARDED),
        ] {
            let mut bad = input;
            bad[index] = value;
            assert_eq!(run(&bad, &mut output), -1);
        }
        input[1] = CAS;
        input[2] = S8;
        assert_eq!(run(&input, &mut output), -1);
        assert_eq!(output, [17; 2048]);
    }
}
