// SPDX-License-Identifier: MIT
//! Drive the same pinned fakes against both adapters. No live IOKit entry
//! points are linked. Only the real serial queues and barriers run.
#[cfg(not(reference))]
mod adapter;
#[cfg(not(reference))]
mod haptics;
mod haptics_mocks;
use haptics_mocks::{channel, fake, pooled};
#[allow(dead_code)]
mod metal_library;

use metal_library::{Id, Owned, objc_msgSend, sel_registerName, send, string};
use std::{ffi::c_char, ptr::null_mut};

const PLAYERS: i32 = 8;
const NIL: Id = null_mut();
const SILENT: [f32; 4] = [0., 160., 0., 320.];

// dm_vibration_update from hle_haptics.h. Both adapters take the same C ABI.
#[repr(C)]
struct Update(i32, i32, [f32; 4]);
const _: () = assert!(size_of::<Update>() == 24);

unsafe extern "C" {
    static GCProductCategoryDualShock4: Id;
    fn dm_haptics_send(batch: *const Update, count: i32);
    fn dm_haptics_available() -> u32;
    fn dm_haptics_enabled() -> i32;
    fn dm_haptics_apple_init();
    fn dm_haptics_apple_controller(player: i32, pad: Id);
    fn dm_haptics_apple_hold(hold: i32);
    fn dm_haptics_apple_shutdown();
    fn dm_haptics_apple_teardown();
    fn mock_environment(gain: *const c_char, cut: *const c_char);
    fn mock_ready();
    fn mock_drain();
    fn mock_sync();
    fn mock_advance(seconds: f64);
    fn mock_pending() -> usize;
    fn mock_outstanding() -> i32;
    fn mock_clear();
    fn mock_hid(vendor: i32, product: i32) -> Id;
    fn mock_error(hid: Id, timeout: bool, fail: bool);
    fn mock_log_hid(n: i32, kind: i32, hid: Id);
    fn mock_block(hid: Id);
    fn mock_started(hid: Id) -> bool;
    fn mock_resume(hid: Id);
    fn mock_stale(engine: Id) -> Id;
    fn mock_invoke(block: Id);
    fn mock_log_core(n: i32, pad: Id);
    fn mock_sink(player: i32, on: bool);
    fn mock_log_sink(n: i32) -> i32;
    fn mock_silent() -> bool;
    fn mock_focus(on: bool);
}

fn pair(p: i32, left: [f32; 4], right: [f32; 4]) {
    let batch = [Update(p, 0, left), Update(p, 1, right)];
    unsafe {
        dm_haptics_send(batch.as_ptr(), 2);
        mock_drain();
    }
}

fn levels(p: i32, n: i32) {
    let a = ((n * 29) % 251 + 1) as f32 / 252.;
    let b = ((n * 101) % 257 + 1) as f32 / 258.;
    pair(
        p,
        [a, (40 + n % 590) as f32, b, (82 + n % 1171) as f32],
        [b * 0.33, 160., a * 0.7, 320.],
    );
}

fn controller(kind: i32) -> Owned {
    let names = [c"Sony", c"Pro", c"8bItDo test", c"Stadia", c"LUNA"];
    let pad = fake(c"TestController");
    unsafe {
        let category = match kind {
            0 => GCProductCategoryDualShock4,
            1 => string(c"Switch Pro Controller"),
            _ => string(c""),
        };
        send!(pad.0, c"setProductCategory:", Id => category; ());
        send!(pad.0, c"setVendorName:", Id => string(names[kind as usize]); ());
    }
    pad
}

fn hid_trial(n: i32, kind: i32, vendor: i32, product: i32) {
    let p = (n + kind) % PLAYERS;
    let q = (p + 1) % PLAYERS;
    let pad = controller(kind);
    let other = controller(kind);
    let bluetooth = n % 2 != 0;
    // The mock registry keeps every TestHid alive until detached and drained.
    unsafe {
        let synthetic = mock_hid(vendor, product);
        send!(synthetic, c"setSynthetic:", bool => true; ());
        let bad = mock_hid(vendor, product);
        if kind == 0 {
            send!(bad, c"setFailOpen:", bool => true; ());
        } else if kind == 4 || (kind >= 2 && bluetooth) {
            send!(bad, c"setUsage:", i32 => 6; ());
        } else {
            send!(bad, c"setFailReport:", bool => true; ());
        }
        let device = mock_hid(vendor, product);
        send!(device, c"setBluetooth:", bool => bluetooth; ());
        if kind >= 2 && bluetooth {
            send!(device, c"setTransport:", Id => string(c"Bluetooth Low Energy"); ());
        }
        dm_haptics_apple_controller(p, pad.0);
        mock_drain();
        let opens = |h| send!(h, c"opens"; i32);
        let closes = |h| send!(h, c"closes"; i32);
        assert_eq!(opens(synthetic), 0);
        assert_eq!(opens(bad), closes(bad));
        assert_eq!(opens(device), 1);
        assert_ne!(dm_haptics_available() & (1 << p), 0);
        dm_haptics_apple_controller(p, pad.0);
        dm_haptics_apple_controller(q, other.0);
        mock_drain();
        assert_eq!(dm_haptics_available() & (1 << q), 0);
        dm_haptics_apple_controller(q, NIL);
        mock_drain();
        let timeout = kind >= 2 && n % 64 == 0;
        mock_error(device, timeout, n % 23 == 0);
        levels(p, if timeout { 8 } else { n * 11 + kind });
        if timeout {
            assert_eq!(dm_haptics_available() & (1 << p), 0);
            dm_haptics_apple_controller(p, NIL);
            dm_haptics_apple_controller(p, pad.0);
            mock_drain();
            assert_eq!(opens(device), 1);
        }
        mock_error(device, false, false);
        for j in 1..5 {
            mock_advance(0.001 * f64::from((n + j) % 11));
            levels(p, n * 811 + j);
        }
        mock_advance(0.094);
        pair(p, SILENT, SILENT);
        mock_advance(0.12);
        levels(p, n + 77);
        dm_haptics_apple_hold(1);
        mock_drain();
        levels(p, n + 22);
        dm_haptics_apple_hold(0);
        mock_drain();
        dm_haptics_apple_controller(p, NIL);
        mock_drain();
        assert_eq!(opens(device), closes(device));
        assert_eq!(mock_outstanding(), 0);
        mock_log_hid(n, kind, device);
        mock_clear();
    }
}

// A blocked Luna write cannot stall Sony. Detach or hold queues a final zero.
fn blocked_trial(detach: bool) {
    let (a, b) = (fake(c"TestController"), fake(c"TestController"));
    unsafe {
        let luna = mock_hid(0x0171, 0x0419);
        let sony = mock_hid(0x054c, 0x05c4);
        send!(a.0, c"setVendorName:", Id => string(c"Luna"); ());
        send!(b.0, c"setProductCategory:", Id => GCProductCategoryDualShock4; ());
        dm_haptics_apple_controller(0, a.0);
        dm_haptics_apple_controller(1, b.0);
        mock_drain();
        mock_block(luna);
        let mut update = Update(0, 0, [1., 160., 0., 320.]);
        dm_haptics_send(&update, 1);
        assert!(mock_started(luna));
        update.0 = 1;
        dm_haptics_send(&update, 1);
        mock_sync();
        let count = |h| send!(send!(h, c"reports"; Id), c"count"; usize);
        assert_eq!(count(sony), 1);
        if detach {
            dm_haptics_apple_controller(0, NIL);
        } else {
            dm_haptics_apple_hold(1);
        }
        mock_resume(luna);
        mock_drain();
        assert_eq!(count(luna), 2);
        let last = send!(luna, c"report"; Id);
        assert_eq!(send!(last, c"length"; usize), 9);
        // The mock stores a copy of this nine-byte NSData until mock_clear.
        let bytes = send!(last, c"bytes"; *const u8);
        assert_eq!(&std::slice::from_raw_parts(bytes, 9)[4..6], &[0, 0]);
        dm_haptics_apple_hold(0);
        dm_haptics_apple_controller(0, NIL);
        dm_haptics_apple_controller(1, NIL);
        mock_drain();
        for h in [luna, sony] {
            assert_eq!(send!(h, c"closes"; i32), 1);
        }
        mock_clear();
    }
}

fn core_trial(n: i32) {
    let p = n % PLAYERS;
    let h = fake(c"TestHaptics");
    let route = [0, 3, 4, 1][n as usize % 4];
    let pad = channel(&h, route, n & 4 != 0, n / 8 % 6, 0);
    // The retained mock holds all engines, including the stale one.
    unsafe {
        dm_haptics_apple_controller(p, pad.0);
        mock_drain();
        assert_ne!(dm_haptics_available() & (1 << p), 0);
        levels(p, n + 9);
        levels(p, n + 8);
        mock_advance(1.05);
        levels(p, n + 19);
        mock_advance(0.44);
        let last = send!(send!(h.0, c"engines"; Id), c"lastObject"; Id);
        let stale = Owned(mock_stale(last));
        if n % 7 == 0 {
            send!(send!(last, c"testPlayer"; Id), c"setRaiseSend:", bool => true; ());
        }
        levels(p, n + 17);
        if n % 5 == 0 {
            mock_invoke(send!(last, c"resetHandler"; Id));
        }
        mock_drain();
        pair(p, SILENT, SILENT);
        mock_advance(1.2);
        levels(p, n + 27);
        dm_haptics_apple_controller(p, NIL);
        mock_invoke(stale.0);
        mock_drain();
        mock_advance(1.35);
        mock_log_core(n, pad.0);
    }
}

fn sink_trial(n: i32) {
    let p = n % PLAYERS;
    unsafe {
        mock_sink(p, true);
        mock_drain();
        levels(p, n + 20);
        assert_eq!(mock_log_sink(n), p);
        mock_focus(false);
        levels(p, n + 16);
        assert!(mock_silent());
        mock_focus(true);
        levels(p, n + 16);
        mock_sink(p, false);
        mock_drain();
        assert!(mock_silent());
        assert_eq!(dm_haptics_available(), 0);
    }
}

#[unsafe(no_mangle)]
extern "C" fn run_trials() {
    let gain = [c"1", c"0.8", c"1.25", c"0.125", c"12x", c"nan", c"1", c"3"];
    let cut = [
        c"0", c"0.1", c"-1", c".15x", c"0.2", c"inf", c"0.03", c"0.35",
    ];
    for n in 0..256 {
        // The driver creates one pool per run and drains the serial queues
        // before releasing it. Only the test harness invokes this entry.
        pooled(|| unsafe {
            mock_environment(
                gain[n as usize % 8].as_ptr(),
                cut[n as usize / 5 % 8].as_ptr(),
            );
            dm_haptics_apple_init();
            dm_haptics_apple_init();
            mock_ready();
            mock_advance(2.);
            dm_haptics_apple_controller(-1, NIL);
            mock_sink(PLAYERS, true);
            sink_trial(n);
            if n % 16 == 0 {
                blocked_trial(n / 16 % 2 == 1);
            }
            let sony = [0x05c4, 0x09cc, 0x0ba0][n as usize % 3];
            hid_trial(n, 0, 0x054c, sony);
            hid_trial(n, 1, 0x057e, 0x2009);
            hid_trial(n, 2, 0x2dc8, 0x6012);
            hid_trial(n, 3, 0x18d1, 0x9400);
            hid_trial(n, 4, 0x0171, 0x0419);
            core_trial(n);
            dm_haptics_apple_shutdown();
            mock_drain();
            dm_haptics_apple_teardown();
            assert_eq!(dm_haptics_available(), 0);
            assert_eq!(dm_haptics_enabled(), 0);
        });
    }
    assert_eq!(unsafe { mock_pending() }, 0);
}
