// SPDX-License-Identifier: MIT
//! Differential replay driver. Both interpreters receive the same addresses
//! and bytes. Snapshot every rs_t field at encoder boundaries, including
//! the current command range, descriptor compatibility and dirty masks.
#[path = "../vk_format.rs"]
mod vk_format;
#[path = "../vk_pass.rs"]
mod vk_pass;
#[path = "../vk_pipeline.rs"]
mod vk_pipeline;
#[path = "../vk_replay.rs"]
mod vk_replay;

use std::{
    cell::RefCell,
    mem::size_of_val,
    ptr,
    sync::atomic::{AtomicU64, Ordering::SeqCst},
};

type State = [u64; 615];
type CommandBuffer = [u64; 40];
type Replay = unsafe extern "C-unwind" fn(*mut State, *const CommandBuffer);

unsafe extern "C-unwind" {
    fn reference_replay(state: *mut State, cb: *const CommandBuffer);
    fn installed_replay(state: *mut State, cb: *const CommandBuffer);
}

thread_local! {
    static TRACE: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

#[unsafe(no_mangle)]
extern "C" fn trace_special(
    count: u32,
    instances: u32,
    first: u32,
    offset: i32,
    base: u32,
    indexed: i32,
) {
    TRACE.with_borrow_mut(|trace| {
        trace.extend([
            pair(count, instances),
            pair(first, offset as u32),
            pair(base, indexed as u32),
        ])
    });
}

#[unsafe(no_mangle)]
unsafe extern "C" fn trace_clear(pass: *const [u64; 36]) {
    TRACE.with_borrow_mut(|trace| trace.extend_from_slice(unsafe { &*pass }));
}

fn put(state: &mut State, offset: usize, value: u32) {
    let word = &mut state[offset / 8];
    let shift = (offset % 8) * 8;
    *word = (*word & !(u64::from(u32::MAX) << shift)) | (u64::from(value) << shift);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn trace_encode(state: *mut State, op: u32) -> i32 {
    let s = unsafe { &mut *state };
    TRACE.with_borrow_mut(|trace| {
        trace.push(u64::from(op));
        trace.extend_from_slice(s);
    });
    match op {
        1 => put(s, 4504, 0), // begin a new pass
        3 => put(s, 4504, 1), // defer ending it until the next operation
        10 | 13 => {
            // The next identical binding should not dirty a consumed slot.
            for offset in [2452, 2456, 4656, 4720, 4872, 4888, 4892, 4896] {
                put(s, offset, 0);
            }
        }
        19 => {
            let cmd = s[4] as *const u64;
            s[4608 / 8] = unsafe { *cmd.add(1) };
            put(s, 4616, unsafe { *cmd.add(2) } as u32);
        }
        u32::MAX => return 0,
        _ => {}
    }
    1
}

struct Rng(u32);
impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
    fn wide(&mut self) -> u64 {
        pair(self.next(), self.next())
    }
}

fn pair(a: u32, b: u32) -> u64 {
    u64::from(a) | (u64::from(b) << 32)
}
fn addr<T>(value: &T) -> u64 {
    ptr::from_ref(value) as u64
}

#[derive(Default)]
struct Stream(Vec<u64>);
impl Stream {
    fn command(&mut self, op: u32, payload: &[u64]) {
        self.0.push(pair(op, 8 + size_of_val(payload) as u32));
        self.0.extend_from_slice(payload);
    }
    fn words(&mut self, op: u32, payload: &[u32]) {
        self.0.push(pair(
            op,
            8 + (size_of_val(payload) as u32).next_multiple_of(8),
        ));
        let (words, tail) = payload.as_chunks::<2>();
        self.0.extend(words.iter().map(|&[a, b]| pair(a, b)));
        if let [last] = tail {
            self.0.push(u64::from(*last));
        }
    }
    fn buffer(&self) -> CommandBuffer {
        let mut cmd = [0; 40];
        cmd[4] = self.0.as_ptr() as u64;
        cmd[5] = size_of_val(self.0.as_slice()) as u64;
        cmd
    }
    fn draw(&mut self) {
        self.command(13, &[pair(3, 1), 0]);
    }
    fn bind(&mut self, rng: &mut Rng, sets: &[[u64; 6]; 16], keys: &[u64; 8], compute: bool) {
        let first = rng.next() % 8;
        let n = 1 + rng.next() % (8 - first);
        let n_offsets = rng.next() % 73;
        let mut args = vec![pair(first, n), pair(n_offsets, u32::from(compute))];
        for i in 0..8 {
            let index = rng.next() as usize % 17;
            args.push(if i >= n {
                u64::MAX
            } else {
                sets.get(index).map_or(0, addr)
            });
        }
        args.extend_from_slice(keys);
        args.extend((0..n_offsets.div_ceil(2)).map(|_| rng.wide()));
        self.command(5, &args);
    }
    fn vertices(&mut self, rng: &mut Rng) {
        let first = rng.next() % 14;
        let n = 1 + rng.next() % (14 - first);
        let mut args = [0; 44];
        args[0] = pair(first, n);
        for v in &mut args[1..43] {
            *v = rng.wide();
        }
        args[43] = u64::from(rng.next() & ((1 << n) - 1));
        self.command(6, &args);
        self.draw();
        self.command(6, &args);
        self.draw();
        args[29] ^= 7;
        args[43] |= 1;
        self.command(6, &args);
    }
    fn rectangles(&mut self, rng: &mut Rng) {
        for op in [8, 9, 35, 36] {
            let n = 1 + rng.next() % 16;
            let first = if op >= 35 { 0 } else { rng.next() % (17 - n) };
            let width = if matches!(op, 8 | 35) { 6 } else { 4 };
            let mut args = vec![first, n];
            args.extend((0..width * n).map(|_| rng.next()));
            self.words(op, &args);
            self.draw();
        }
    }
    fn push(&mut self, rng: &mut Rng, offset: u32, size: u32, stages: u32) {
        let mut args = vec![offset, size, stages];
        args.extend((0..size.div_ceil(4)).map(|_| rng.next()));
        self.words(14, &args);
    }
    fn dynamic(&mut self, rng: &mut Rng, round: u32) {
        for what in 0..3 {
            self.words(24, &[what, 0x80000000, 0x7fc00001, rng.next(), rng.next()]);
            self.words(22, &[what, (round + what) % 4, rng.next()]);
            self.draw();
        }
        for what in [1, 2, 4, 64, 128, 256, 512, 1024, 2048, 4096] {
            let a = match what {
                1 | 2048 => round % 4,
                2 => round % 2,
                4 | 256 => round % 11,
                _ => rng.next() & 3,
            };
            let mut fields = [
                what,
                a,
                rng.next() % 8,
                rng.next() % 8,
                rng.next() % 8,
                rng.next() % 8,
            ];
            if what == 2048 && round.is_multiple_of(5) {
                fields[2 + (round as usize % 4)] = 8;
            }
            self.words(37, &fields);
            self.draw();
        }
    }
    fn clear(&mut self, rng: &mut Rng, image: &[u64; 13], ds: bool, round: u32) {
        let address = addr(image);
        let mut fields = vec![
            address as u32,
            (address >> 32) as u32,
            u32::from(ds),
            0.5f32.to_bits(),
            rng.next() & 0xff,
            0.75f32.to_bits(),
            1f32.to_bits(),
            5,
        ];
        let remaining = u32::MAX;
        fields.extend([6, 0, remaining, 0, remaining]);
        fields.extend([2, 1, 1, 0, remaining]);
        fields.extend([4, 0, 3, 1, 1]);
        fields.extend([6, remaining, remaining, 0, remaining]);
        fields.extend([
            round % 8,
            rng.next() % 7,
            rng.next() % 12,
            rng.next() % 8,
            rng.next() % 11,
        ]);
        self.words(21, &fields);
    }
}

struct Environment {
    submission: [u64; 8],
    event: AtomicU64,
    tickets: [AtomicU64; 16],
}

impl Environment {
    fn run(&self, entry: Replay, primary: &CommandBuffer) -> Vec<u64> {
        let mut state = [0u64; 615];
        state[4] = 0x4455;
        state[5] = 0x6677;
        state[4256 / 8] = addr(&self.submission);
        put(&mut state, 4504, 1);
        self.event.store(11, SeqCst);
        for (i, ticket) in self.tickets.iter().enumerate() {
            ticket.store(i as u64, SeqCst);
        }
        unsafe { entry(&mut state, primary) };
        assert_eq!(&state[4..6], &[0x4455, 0x6677]);
        let mut trace = TRACE.with_borrow_mut(std::mem::take);
        trace.extend_from_slice(&state);
        trace.push(self.event.load(SeqCst));
        trace.extend(self.tickets.iter().map(|ticket| ticket.load(SeqCst)));
        trace
    }
}

fn compare(round: u32, rng: &mut Rng) {
    let env = Environment {
        submission: [rng.wide(); 8],
        event: AtomicU64::new(0),
        tickets: std::array::from_fn(|_| AtomicU64::new(0)),
    };
    let pool = [pair(0, 16), 0, addr(&env.tickets)];
    let mut layouts = [[0u64; 256]; 16];
    let mut sets = [[0u64; 6]; 16];
    for (i, set) in sets.iter_mut().enumerate() {
        layouts[i][1] = pair(0, rng.next() % 25);
        set[0] = addr(&layouts[i]);
        set[1] = if i % 2 == 0 { 0 } else { addr(&pool) };
    }
    let mut keys: [u64; 8] = std::array::from_fn(|_| rng.wide());
    let fmt = [0u64, 0, 0, u64::from((round / 2) % 6) << 24];
    let mut image = [0u64; 13];
    image[0] = addr(&fmt);
    image[1] = addr(&fmt);
    image[2] = pair(37, 1 + round % 2);
    image[4] = pair(
        rng.next() % 17,
        if round.is_multiple_of(29) {
            35
        } else {
            1 + rng.next() % 6
        },
    );
    image[5] = pair(1 + rng.next() % 5, 1);

    let mut nested = Stream::default();
    nested.bind(rng, &sets, &keys, true);
    nested.vertices(rng);
    nested.command(30, &[addr(&env.event), u64::from(round % 2)]);
    nested.draw();
    nested.command(u32::MAX, &[]);
    nested.command(4, &[u64::MAX, 0]); // must not run past an unknown command
    let nested_cb = nested.buffer();
    let mut child = Stream::default();
    child.command(4, &[rng.wide(), 1]);
    child.bind(rng, &sets, &keys, false);
    child.command(31, &[2, addr(&nested_cb), 0]);
    child.draw();
    let child_cb = child.buffer();

    let mut primary = Stream::default();
    let pipeline = [0u64; 279];
    let buffer = [1024u64, 0, addr(&pool), 32];
    primary.command(4, &[addr(&pipeline), 0]);
    primary.command(4, &[rng.wide(), 1]);
    primary.command(7, &[addr(&buffer), rng.wide(), u64::from(round % 3)]);
    primary.vertices(rng);
    for i in 0..9 {
        if i % 3 == 0 {
            keys[rng.next() as usize % 8] = rng.wide();
        }
        primary.bind(rng, &sets, &keys, i % 2 != 0);
        primary.draw();
    }
    primary.command(3, &[]);
    primary.dynamic(rng, round);
    primary.rectangles(rng);
    let offset = rng.next() % 256;
    let stages = rng.next();
    primary.push(rng, 0, 256, 0x3f);
    primary.push(rng, offset, 256 - offset, stages);
    primary.push(rng, 255, 0, round % 64);
    primary.draw();
    primary.command(3, &[]);
    primary.command(1, &[]);
    primary.command(31, &[3, addr(&child_cb), 0, addr(&nested_cb)]);
    primary.command(31, &[0]);
    primary.draw();
    primary.command(17, &[addr(&pool), pair(round % 20, rng.next() % 24), 0]);
    primary.command(19, &[addr(&pool), pair(round % 16, 1), 0]);
    primary.command(20, &[addr(&pool), pair(round % 16, 1), 0]);
    primary.command(20, &[addr(&pool), pair(round % 16, 1), 0]);
    let mut stages = [[0u64; 279]; 4];
    for (slot, stage) in stages.iter_mut().enumerate() {
        stage[26] = pair(slot as u32 & 1, slot as u32 >> 1);
        primary.command(4, &[addr(stage), 0]);
        for topology in [3, 5] {
            primary.words(37, &[4, topology, 0, 0, 0, 0]);
            for (count, instances) in [(0, 2), (8, 0), (9, 2)] {
                primary.words(13, &[count, instances, rng.next(), rng.next()]);
                primary.words(10, &[count, instances, rng.next(), rng.next(), rng.next()]);
            }
        }
    }
    primary.command(4, &[addr(&pipeline), 0]);
    primary.clear(rng, &image, false, round);
    primary.clear(rng, &image, true, round);
    primary.draw();
    let buf = primary.buffer();
    let expected = env.run(reference_replay, &buf);
    let actual = env.run(installed_replay, &buf);
    assert_eq!(expected.len(), actual.len(), "trace length, round {round}");
    if let Some(i) = expected.iter().zip(&actual).position(|(a, b)| a != b) {
        panic!(
            "round {round}, trace word {i}, pinned {:#x}, Rust {:#x}",
            expected[i], actual[i]
        );
    }
}

fn main() {
    let mut rng = Rng(0x481a_92ed);
    for round in 0..384 {
        compare(round, &mut rng);
    }
    println!(
        "Vulkan draws, replay state, secondary streams, queries, events and clear layers matched in 384 rounds"
    );
}
