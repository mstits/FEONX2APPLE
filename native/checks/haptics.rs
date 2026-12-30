//! Calls both ABIs in one process, recording only synthetic controller events.
use std::sync::Mutex;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Vibration(f32, f32, f32, f32);
#[repr(C)]
struct Update(i32, i32, Vibration);
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Snapshot(i32, u64, [Vibration; 2]);
#[repr(C)]
struct Level(f32, f32);

type Sink = Option<extern "C" fn(Snapshot)>;

macro_rules! api {
    ($name:ident, $prefix:literal) => {
        mod $name {
            use super::*;
            static EVENTS: Mutex<Vec<Snapshot>> = Mutex::new(Vec::new());
            pub extern "C" fn record(state: Snapshot) {
                EVENTS.lock().unwrap().push(state);
            }
            pub fn events() -> Vec<Snapshot> {
                std::mem::take(&mut *EVENTS.lock().unwrap())
            }
            unsafe extern "C" {
                #[link_name = concat!($prefix, "init")]
                pub fn init(sink: Sink, on: i32);
                #[link_name = concat!($prefix, "set_enabled")]
                pub fn set_enabled(on: i32);
                #[link_name = concat!($prefix, "route")]
                pub fn route(p: i32, on: i32);
                #[link_name = concat!($prefix, "clear")]
                pub fn clear(p: i32);
                #[link_name = concat!($prefix, "epoch")]
                pub fn epoch(p: i32) -> u64;
                #[link_name = concat!($prefix, "available")]
                pub fn available() -> u32;
                #[link_name = concat!($prefix, "enabled")]
                pub fn enabled() -> i32;
                #[link_name = concat!($prefix, "suspend")]
                pub fn suspend(reason: u32, on: i32);
                #[link_name = concat!($prefix, "send")]
                pub fn send(updates: *const Update, count: i32);
                #[link_name = concat!($prefix, "actual")]
                pub fn actual(p: i32, m: i32) -> Vibration;
                #[link_name = concat!($prefix, "level")]
                pub fn level(values: *const Vibration, count: i32, gain: f32) -> Level;
            }
        }
    };
}
api!(original, "ref_dm_haptics_");
api!(native, "dm_haptics_");

macro_rules! both {
    ($op:ident($($arg:expr),*)) => {
        unsafe {
            original::$op($($arg),*);
            native::$op($($arg),*);
        }
    };
}

struct Sequence(u32);
impl Sequence {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    fn sample(&mut self, scale: f32) -> f32 {
        let n = self.next();
        match n % 16 {
            0 => -0.0,
            1 => f32::NAN,
            2 => f32::INFINITY,
            3 => f32::NEG_INFINITY,
            4 => f32::from_bits(n),
            5 => f32::from_bits(1),
            6 => -scale,
            7 => 0.0,
            _ => (n % 2048) as f32 * scale / 1536.0,
        }
    }
    fn value(&mut self) -> Vibration {
        Vibration(
            self.sample(1.0),
            self.sample(1250.0),
            self.sample(1.0),
            self.sample(1250.0),
        )
    }
}

fn compare() {
    assert_eq!(original::events(), native::events());
    unsafe {
        assert_eq!(original::available(), native::available());
        assert_eq!(original::enabled(), native::enabled());
        for p in -1..=8 {
            assert_eq!(original::epoch(p), native::epoch(p));
            for m in -1..=2 {
                let a = original::actual(p, m);
                let b = native::actual(p, m);
                assert_eq!(a, b);
                assert_eq!(a.0.to_bits(), b.0.to_bits());
                assert_eq!(a.2.to_bits(), b.2.to_bits());
            }
        }
    }
}

fn parity() {
    let mut source = Sequence(0xfee1_dead);
    compare();
    for i in 0..256u32 {
        let enabled = [0, 1, 1, 1, -2][i as usize % 5];
        unsafe {
            original::init((i % 13 != 0).then_some(original::record), enabled);
            native::init((i % 13 != 0).then_some(native::record), enabled);
        }
        for p in 0..8 {
            both!(route(p, 1));
        }
        both!(send(core::ptr::null(), 1));
        both!(clear(i32::MAX));
        both!(route(i32::MIN, 1));
        compare();
        for step in 0..128 {
            let p = (source.next() % 10) as i32 - 1;
            let on = (source.next() & 1) as i32;
            let values: [Vibration; 20] = core::array::from_fn(|_| source.value());
            let count = (source.next() % 22) as i32 - 1;
            let gain = source.sample(3.0);
            let a = unsafe { original::level(values.as_ptr(), count, gain) };
            let b = unsafe { native::level(values.as_ptr(), count, gain) };
            assert_eq!(a.0.to_bits(), b.0.to_bits(), "intensity {i}/{step}");
            assert_eq!(
                a.1.to_bits(),
                b.1.to_bits(),
                "sharpness {i}/{step} n={count}, {} vs {}",
                a.1,
                b.1
            );
            match source.next() % 24 {
                0 => both!(set_enabled(on)),
                1..=2 => both!(route(p, on)),
                3 => both!(clear(p)),
                4 => {
                    let reason = source.next() & 7;
                    both!(suspend(reason, on));
                }
                5 => both!(suspend(u32::MAX, 0)),
                _ => {
                    let batch: [Update; 20] = core::array::from_fn(|j| {
                        let player = if j < 16 { 7 - (j / 2) as i32 } else { p };
                        let motor = if j < 16 {
                            (j % 2) as i32
                        } else {
                            (source.next() % 4) as i32 - 1
                        };
                        Update(player, motor, values[j])
                    });
                    both!(send(batch.as_ptr(), count));
                    compare();
                    // Repeat to exercise deduplication and duplicate player entries.
                    both!(send(batch.as_ptr(), count));
                }
            }
            compare();
        }
    }
    let missing = unsafe { native::level(core::ptr::null(), 1, 1.0) };
    assert_eq!((missing.0, missing.1), (0.0, 0.0));
    println!(
        "256 x 128 haptic batches, routing, epochs, callbacks and bitwise level comparisons passed"
    );
}

fn concurrent() {
    unsafe { native::init(Some(native::record), 1) };
    let first = unsafe { native::epoch(0) };
    // All workers contend for the same player. Every batch must remain atomic,
    // including while routes change and the old epoch is invalidated.
    std::thread::scope(|scope| {
        for worker in 0..8 {
            scope.spawn(move || {
                for i in 0..256 {
                    let v = Vibration((worker * 256 + i + 1) as f32 / 2048.0, 160.0, 0.0, 320.0);
                    let batch = [Update(0, 0, v), Update(0, 1, v)];
                    unsafe {
                        native::route(0, 1);
                        native::send(batch.as_ptr(), 2);
                        assert_eq!(native::available(), 1);
                    }
                }
            });
        }
    });
    let mut epoch = first;
    let mut deliveries = 0;
    for Snapshot(p, counter, [left, right]) in native::events() {
        if p != 0 {
            continue;
        }
        assert_eq!(left, right);
        if left.0 != 0.0 {
            deliveries += 1;
            assert_eq!(counter, epoch);
        } else {
            if counter != first {
                epoch += 1;
            }
            assert_eq!(counter, epoch);
        }
    }
    assert_eq!(epoch - first, 8 * 256);
    assert_eq!(deliveries, 8 * 256);
    println!("8 x 256 concurrent same-player route changes and two-motor batches passed");
}

fn main() {
    parity();
    concurrent();
}
