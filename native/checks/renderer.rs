//! Presentation, anisotropy and Metal row alias checks on synthetic inputs.
mod parity;
use parity::Rng;
use std::{
    ffi::{c_char, c_void},
    mem::MaybeUninit,
    ptr::null,
};

type History = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Link {
    ticket: u64,
    target: f64,
    lead: f64,
    gap: f64,
    ticks: i32,
}

#[repr(C)]
#[derive(Default, Debug, PartialEq)]
struct Alias {
    from: usize,
    real: usize,
    len: usize,
    relative: usize,
}

parity::paired! {
    fn nvn_present_history_put(h:History,ticket:u64,time:f64);
    fn nvn_present_history_get(h:History,ticket:u64) -> f64;
    fn nvn_present_history_pacing(h:History,ticket:u64,since:u64,current:*mut f64,prev:*mut f64);
    fn nvn_link_history_put(h:History,value:Link);
    fn nvn_link_history_get(h:History,ticket:u64,out:*mut Link) -> i32;
    fn nvn_queue_history_put(h:History,ticket:u64,time:f64);
    fn nvn_queue_history_get(h:History,ticket:u64,out:*mut f64) -> i32;
    fn nvn_aniso_floor(mode:i32,mag:i32,cmp:i32,reduction:i32,lo:f32,hi:f32,aniso:f32,floor:i32) -> f32;
    fn nvn_aniso_tex(levels:u32) -> i32;
    fn nvn_aniso_env(value:*const c_char) -> i32;
}
unsafe extern "C" {
    fn feo_rows_plan(
        from: usize,
        len: usize,
        off: usize,
        need: usize,
        page: usize,
        out: *mut Alias,
    ) -> i32;
    fn pthread_mutex_init(m: History, attr: *const c_void) -> i32;
    fn pthread_mutex_destroy(m: History) -> i32;
}

// Keep the Darwin mutex and opaque record storage pinned from init to destroy.
// The installer checks sizeof(nvn_present_history) on the adapted C side.
struct Record(Box<[MaybeUninit<u64>]>);
impl Record {
    fn new() -> Self {
        let mut data = Box::<[u64]>::new_zeroed_slice(73800 / 8);
        // SAFETY: the leading 64 bytes are reserved for an aligned pthread_mutex_t.
        assert_eq!(
            unsafe { pthread_mutex_init(data.as_mut_ptr().cast(), null()) },
            0
        );
        Self(data)
    }
    fn ptr(&mut self) -> History {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for Record {
    fn drop(&mut self) {
        // SAFETY: this test makes synchronous calls, with no outstanding lock holders.
        assert_eq!(unsafe { pthread_mutex_destroy(self.ptr()) }, 0);
    }
}

fn history(rng: &mut Rng) {
    let (mut left, mut right) = (Record::new(), Record::new());
    let (x, y) = (left.ptr(), right.ptr());
    for i in 0..4096 {
        let ticket = (rng.word() % 5096) as u64;
        let time = if i % 11 == 0 {
            -2.0
        } else if i % 17 == 0 {
            -1.0
        } else {
            f64::from(i) / 120.0
        };
        let msg = Link {
            ticket,
            target: time,
            lead: f64::from(i),
            gap: f64::from(i / 2),
            ticks: i % 4,
        };
        let n = if i % 7 == 0 {
            (rng.word() % 5096) as u64
        } else {
            ticket
        };
        let since = (rng.word() % 5096) as u64;
        let (mut before, mut after, mut prev, mut next) = (0.0, 0.0, 0.0, 0.0);
        let (mut a, mut b) = (Link::default(), Link::default());
        // SAFETY: x and y refer to separate initialized records. Callers retain
        // the output storage until all reads have finished.
        unsafe {
            reference::nvn_present_history_put(x, ticket, time);
            native::nvn_present_history_put(y, ticket, time);
            reference::nvn_link_history_put(x, msg);
            native::nvn_link_history_put(y, msg);
            reference::nvn_queue_history_put(x, ticket, 0.5 * f64::from(i));
            native::nvn_queue_history_put(y, ticket, 0.5 * f64::from(i));
            assert_eq!(
                reference::nvn_present_history_get(x, n),
                native::nvn_present_history_get(y, n)
            );
            reference::nvn_present_history_pacing(x, n, since, &mut before, &mut prev);
            native::nvn_present_history_pacing(y, n, since, &mut after, &mut next);
            assert_eq!((before, prev), (after, next));
            assert_eq!(
                reference::nvn_link_history_get(x, n, &mut a),
                native::nvn_link_history_get(y, n, &mut b)
            );
            assert_eq!(a, b);
            assert_eq!(
                reference::nvn_queue_history_get(x, n, &mut before),
                native::nvn_queue_history_get(y, n, &mut after)
            );
            assert_eq!(before, after);
        }
    }
}

fn sampling(rng: &mut Rng) {
    for i in 0..256 {
        let mode = (rng.word() % 6) as i32;
        let mag = (rng.word() % 2) as i32;
        let cmp = i32::from(i % 5 == 0);
        let reduction = i32::from(i % 7 == 0);
        let lo = (rng.word() % 8) as f32 - 3.0;
        let hi = (rng.word() % 12) as f32;
        let aniso = (i % 17) as f32;
        let floor = i % 19;
        let levels = rng.word() % 8;
        // SAFETY: pure scalar functions.
        unsafe {
            assert_eq!(
                reference::nvn_aniso_floor(mode, mag, cmp, reduction, lo, hi, aniso, floor),
                native::nvn_aniso_floor(mode, mag, cmp, reduction, lo, hi, aniso, floor)
            );
            assert_eq!(
                reference::nvn_aniso_tex(levels),
                native::nvn_aniso_tex(levels)
            );
        }
        let page = if i % 2 == 1 { 16384 } else { 4096 };
        let length = 1 + rng.word() as usize % 1048576;
        let off = rng.word() as usize % length;
        let need = 1 + rng.word() as usize % 1048576;
        let from = 4096 * page;
        let mut plan = Alias::default();
        // SAFETY: the planner only computes offsets, never dereferences from.
        assert_eq!(
            unsafe { feo_rows_plan(from, length, off, need, page, &mut plan) },
            1
        );
        let low = off / page * page;
        let relative = off - low;
        let real = (length - low).div_ceil(page) * page;
        let len = (relative + need).div_ceil(page) * page;
        assert_eq!(
            plan,
            Alias {
                from: from + low,
                len,
                relative,
                real: real.min(len)
            }
        );
    }
}

fn main() {
    let mut rng = Rng(0x75837452);
    for _ in 0..200 {
        history(&mut rng);
        sampling(&mut rng);
    }
    for input in [
        None,
        Some(c""),
        Some(c"-2"),
        Some(c"  +16"),
        Some(c"\x0b8"),
        Some(c"8x"),
        Some(c"2 "),
        Some(c"00002"),
        Some(c"0x10"),
        Some(c"1234567890123456789012345"),
        Some(c"17"),
        Some(c"16"),
        Some(c"1"),
    ] {
        let ptr = input.map_or(null(), |s| s.as_ptr());
        // SAFETY: both parsers accept null or a live NUL-terminated string.
        unsafe {
            assert_eq!(reference::nvn_aniso_env(ptr), native::nvn_aniso_env(ptr));
        }
    }
    for (base, length, off, need, page) in [
        (0, 1, 0, 1, 4096),
        (1, 100, 0, 2, 4096),
        (4096, 100, 100, 2, 4096),
        (4096, 100, 3, usize::MAX, 4096),
        (4096, usize::MAX, 0, 2, 4096),
        (usize::MAX - 4095, 4096, 0, 1, 4096),
        (4096, 100, 0, 1, 0),
        (4096, 100, 0, 1, 3),
    ] {
        let mut plan = Alias::default();
        assert_eq!(
            unsafe { feo_rows_plan(base, length, off, need, page, &mut plan) },
            0
        );
    }
    println!("200 renderer sequences passed, 819200 frame records and 51200 sampler and row plans");
}
