// SPDX-License-Identifier: MIT
//! Exercise production command ordering with a real shared event. A nil
//! event supplies the failure result without blocking the suite ten seconds.
use super::*;
use crate::metal_library::Owned;
use std::cell::RefCell;

#[link(name = "Metal", kind = "framework")]
unsafe extern "C" {
    fn MTLCreateSystemDefaultDevice() -> Id;
    fn dispatch_group_create() -> Id;
    fn dispatch_release(group: Id);
}
thread_local! {
    static LOG:RefCell<Vec<u8>>=const {RefCell::new(Vec::new())};
}
fn note(code: u8) {
    LOG.with_borrow_mut(|v| v.push(code));
}
fn take() -> Vec<u8> {
    LOG.with_borrow_mut(std::mem::take)
}
static VALUE: AtomicU64 = AtomicU64::new(0);
static mut EVENT: Id = null_mut();
static mut COMMAND: Id = null_mut();
static mut GROUP: Id = null_mut();
static mut CLEARS: i32 = 0;
static mut LEDGER: i32 = 0;
static mut SITE: i32 = 0;
macro_rules! op {
    ($name:ident,$code:expr) => {
        #[unsafe(no_mangle)]
        extern "C" fn $name() {
            note($code);
        }
    };
}
op!(feo_lc_land, 3);
op!(feo_lc_storage_all, 4);
op!(drw_drained, 12);
op!(feo_m8_drop_for_suspend, 14);
op!(mtl_present_flush, 15);
op!(feo_m8_display_drain, 16);
op!(mtl_init, 18);
op!(feo_m8_suspend_wait, 21);
op!(feo_m8_keep_drain, 22);
op!(feo_m1_suspend_finish, 24);
#[unsafe(no_mangle)]
extern "C" fn feo_m8_snap_drain(strict: i32) {
    note(if strict == 1 { 17 } else { 23 });
}
#[unsafe(no_mangle)]
extern "C" fn mtl_finish_gpu_at(site: i32) {
    assert_eq!(site, 10);
    note(20);
}
#[unsafe(no_mangle)]
extern "C" fn ws_put(site: i32, t: u64, b: i32) {
    assert_eq!((site, b), (unsafe { SITE }, 1));
    assert!(t > 0);
    note(11);
}
extern "C" fn transform() {
    note(1)
}
extern "C" fn pass() {
    note(2)
}
extern "C" fn updates() {
    note(5)
}
extern "C" fn commit(cb: Id, mode: i32) {
    assert!(cb.is_null() && mode == 0);
    note(6)
}
extern "C" fn event() -> Id {
    note(7);
    unsafe { EVENT }
}
unsafe extern "C" fn signal(e: Id, v: u64) {
    note(8);
    assert_eq!(v, VALUE.load(SeqCst));
    unsafe {
        send!(e,c"setSignaledValue:",u64=>v;());
    }
}
extern "C" fn drain() {
    note(9)
}
extern "C" fn measure() -> i32 {
    note(10);
    unsafe { LEDGER }
}
extern "C" fn restart() {
    note(13)
}
extern "C" fn queue() -> Id {
    note(19);
    unsafe { COMMAND }
}

#[unsafe(export_name = "feo_submit_commands")]
static mut STATE: Commands = Commands {
    end_transform: transform,
    end_pass: pass,
    clears: &raw const CLEARS,
    land_updates: updates,
    commit,
    event,
    counter: &VALUE,
    signal,
    drain,
    measure,
    restart,
    queue_buffer: queue,
    readbacks: &raw const GROUP,
};

#[test]
fn event_and_drain_order() {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let device = Owned(MTLCreateSystemDefaultDevice());
        assert!(!device.0.is_null());
        let shared = Owned(send!(device.0,c"newSharedEvent";Id));
        let queue = Owned(send!(device.0,c"newCommandQueue";Id));
        assert!(!shared.0.is_null() && !queue.0.is_null());
        GROUP = dispatch_group_create();
        for round in 0..256i32 {
            let site = if round & 1 == 0 { 10 } else { round % 17 };
            SITE = site;
            LEDGER = round >> 1 & 1;
            CLEARS = round >> 2 & 1;
            let ok = round % 32 != 31;
            EVENT = if ok { shared.0 } else { null_mut() };
            assert_eq!(gpu_read_wait(site), i32::from(ok));
            let mut expected = vec![1, 2];
            if CLEARS != 0 {
                expected.push(if site == 10 { 3 } else { 4 })
            }
            expected.extend([5, 6, 7, 8, 9, 10]);
            if LEDGER != 0 {
                expected.push(11)
            }
            if ok {
                expected.push(12)
            }
            expected.push(13);
            assert_eq!(take(), expected);
            assert_eq!(VALUE.load(SeqCst), round as u64 + 1);
            let scope = objc_autoreleasePoolPush();
            COMMAND = send!(queue.0,c"commandBuffer";Id);
            assert!(!COMMAND.is_null());
            mtl_drain();
            assert_eq!(take(), [14, 15, 16, 17, 18, 19, 20]);
            assert_eq!(send!(COMMAND,c"status";usize), 4);
            COMMAND = null_mut();
            objc_autoreleasePoolPop(scope);
            mtl_suspend_drain();
            assert_eq!(take(), [18, 21, 22, 23, 24]);
        }
        dispatch_release(GROUP);
        GROUP = null_mut();
        EVENT = null_mut();
        drop((shared, queue, device));
        objc_autoreleasePoolPop(pool);
    }
}
