// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Deterministic clock and event traces shared with the pinned reference.
use super::*;
use core::cell::Cell;

unsafe extern "C" {
    fn ref_wait(ticket: u64, done: u64, read: u64, event: u64, timeout: u64) -> i32;
    fn ref_pressure_name(pressure: i32) -> Text;
    fn ref_load(frame: u64) -> f64;
    fn ref_step(keeper: *mut Keeper, now: u64, gpu: f64, allowed: i32) -> i32;
    fn ref_note(keeper: *mut Keeper, period: f64, now: u64, vrr: i32, cap_fps: i32) -> i32;
    fn ref_plan(size: *mut usize, crop: *const usize, enabled: i32, scaled: i32, whole: *mut i32);
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
struct Probe {
    start: u64,
    elapsed: u64,
    generated: bool,
    ticket: u64,
    done: u64,
    read: u64,
    event: u64,
    timeout: u64,
    signaled: u64,
    signal_late: bool,
    ticket_ok: bool,
    copy_ok: bool,
    clocks: u32,
    ticket_waited: bool,
    milliseconds: Option<u64>,
    warned: bool,
    blocked: Option<bool>,
}

thread_local! {
    static CASE: Cell<Probe> = Cell::new(Probe::default());
    static SAMPLES: Cell<u64> = const { Cell::new(0) };
}

fn update(change: impl FnOnce(&mut Probe)) {
    let mut probe = CASE.get();
    change(&mut probe);
    CASE.set(probe);
}

#[unsafe(no_mangle)]
extern "C" fn probe_clock() -> u64 {
    let p = CASE.get();
    update(|p| p.clocks += 1);
    p.start
        .saturating_add(if p.clocks == 0 { 0 } else { p.elapsed })
}

#[unsafe(no_mangle)]
extern "C" fn probe_fg() -> i32 {
    CASE.get().generated.into()
}

#[unsafe(no_mangle)]
extern "C" fn probe_signaled() -> u64 {
    CASE.get().signaled
}

#[unsafe(no_mangle)]
extern "C" fn probe_ticket(ticket: u64, timeout: u64, generated: i32) -> i32 {
    update(|p| {
        assert_eq!(
            (ticket, timeout, generated),
            (p.ticket, p.timeout, p.generated.into())
        );
        p.ticket_waited = true;
    });
    CASE.get().ticket_ok.into()
}

#[unsafe(no_mangle)]
extern "C" fn probe_copy(event: u64, milliseconds: u64) -> i32 {
    update(|p| {
        assert_eq!(event, p.event);
        assert!(p.milliseconds.replace(milliseconds).is_none());
        if p.signal_late {
            p.signaled = event;
        }
    });
    CASE.get().copy_ok.into()
}

#[unsafe(no_mangle)]
extern "C" fn probe_warn() {
    update(|p| p.warned = true);
}

#[unsafe(no_mangle)]
extern "C" fn probe_blocked(blocked: i32) {
    update(|p| assert!(p.blocked.replace(blocked != 0).is_none()));
}

#[unsafe(no_mangle)]
extern "C" fn probe_gpu(frame: u64) -> f64 {
    let value = frame.wrapping_mul(SAMPLES.get()).rotate_left(5);
    if value.is_multiple_of(3) {
        -1.0
    } else {
        (value % 5_000) as f64 / 100.0
    }
}

impl Waits for Probe {
    fn now(&self) -> u64 {
        probe_clock()
    }
    fn busy(&self, ticket: u64) -> bool {
        !slot_free(ticket, self.done, self.read, self.generated)
    }
    fn ticket(&self, ticket: u64, timeout: u64) -> bool {
        probe_ticket(ticket, timeout, self.generated.into()) != 0
    }
    fn pending(&self, event: u64) -> bool {
        probe_signaled() < event
    }
    fn copy(&self, event: u64, milliseconds: u64) -> bool {
        probe_copy(event, milliseconds) != 0
    }
    fn warn(&self) {
        probe_warn();
    }
}

fn waits() {
    let deadlines = [
        0,
        1,
        999_999,
        1_000_000,
        1_000_001,
        2_000_000_000,
        2_000_000_001,
        12_000_000_000,
        u64::MAX - 1,
        u64::MAX,
    ];
    for i in 0_u64..16_384 {
        let probe = Probe {
            start: if i & 1024 != 0 {
                u64::MAX - 1_000_000
            } else {
                30_000 + i
            },
            elapsed: [0, 1, 903_771, 2_000_000_003][(i >> 8 & 3) as usize],
            generated: i & 1 != 0,
            ticket: if i & 2 == 0 { 23 } else { 34 },
            done: 20 + i % 7,
            read: 29 + i % 11,
            event: if i & 4 != 0 { 0 } else { 71 },
            timeout: deadlines[(i as usize / 64) % deadlines.len()],
            signaled: if i & 8 != 0 { 70 } else { 71 },
            signal_late: i & 2048 != 0,
            ticket_ok: i & 16 != 0,
            copy_ok: i & 32 != 0,
            ..Probe::default()
        };
        CASE.set(probe);
        let expected = unsafe {
            ref_wait(
                probe.ticket,
                probe.done,
                probe.read,
                probe.event,
                probe.timeout,
            )
        };
        let trace = CASE.get();
        CASE.set(probe);
        let (ok, blocked) = acquire(&probe, probe.ticket, probe.event, probe.timeout);
        probe_blocked(blocked.into());
        assert_eq!(i32::from(ok), expected, "wait {i}");
        assert_eq!(CASE.get(), trace, "trace {i}");
    }
}

fn geometry() {
    for i in 0..4096_usize {
        let extent = [120 + 7 * i % 1800, 70 + 23 * i % 1060];
        let crop = if i.is_multiple_of(5) {
            [0, 0, extent[0], extent[1]]
        } else {
            [i % 7, i % 11, extent[0] - 7, extent[1] - 11]
        };
        let enabled = !i.is_multiple_of(3);
        let scaled = enabled && i & 1 != 0;
        let mut size = [extent[0], extent[1], crop[2] / 2, crop[3] / 2];
        let plan = CopyPlan::new(
            extent,
            enabled.then_some(crop),
            scaled.then_some([size[2], size[3]]),
        );
        let mut whole = 0;
        unsafe {
            ref_plan(
                size.as_mut_ptr(),
                crop.as_ptr(),
                enabled.into(),
                scaled.into(),
                &mut whole,
            );
        }
        assert_eq!([plan.width, plan.height], size[2..]);
        assert_eq!(plan.scaled || plan.subrect, whole != 0);
        assert_eq!(plan.region[0], if enabled { crop[0] } else { 0 });
    }
}

fn keeper() {
    let mut runtime = Runtime::default();
    let mut reference = Keeper::default();
    runtime.policy.sustain = 1;
    reference.sustain = 1;
    let mut now = 0;
    let mut starts = 0;
    for i in 0..8192_u64 {
        let pressure = (i % 9) as i32 - 2;
        assert_eq!(pressure_name(pressure), unsafe {
            CStr::from_ptr(ref_pressure_name(pressure))
        });
        let period = 1.0 / [120.0, 60.0, 30.0, 40.0, 60.0][(i as usize / 48) % 5];
        let cap = [0, 60, 0, 30, 120, 0][(i as usize / 173) % 6];
        let vrr = (i / 27).is_multiple_of(7);
        now += (1e9 * period) as u64;
        let (signal, start) = runtime.note(period, now, vrr, cap);
        let flags = unsafe { ref_note(&mut reference, period, now, vrr.into(), cap) };
        assert_eq!(i32::from(signal) | (i32::from(start) << 1), flags);
        starts += u32::from(start);
        SAMPLES.set(i.wrapping_mul(0xa36b_947d_fd29_d7dd));
        let frame = i % 83;
        let gpu = gpu_load(frame, |frame| probe_gpu(frame));
        assert_eq!(gpu.to_bits(), unsafe { ref_load(frame) }.to_bits());
        if i.is_multiple_of(3) {
            let allowed = !vrr && pressure < 2;
            let event = runtime.policy.step(now, gpu, allowed);
            assert_eq!(event as i32, unsafe {
                ref_step(&mut reference, now, gpu, allowed.into())
            });
        }
        assert_eq!(runtime.policy.minimum(), reference.minimum());
        assert_eq!(runtime.policy.state, reference.state);
    }
    assert!(starts > 200);
}

pub(super) fn run() {
    waits();
    geometry();
    keeper();
    if std::env::args().nth(1).as_deref() == Some("1") {
        hardware();
    }
    println!(
        "Metal snapshots matched 16,384 acquisition histories, 4,096 crops and 8,192 GPU clock steps"
    );
}

#[repr(C)]
struct Region(Triple, Triple);

#[unsafe(export_name = "now_ns")]
extern "C" fn host_clock() -> u64 {
    unsafe { clock_gettime_nsec_np(CLOCK_UPTIME_RAW) }
}

unsafe extern "C" {
    fn MTLCreateSystemDefaultDevice() -> Id;
}

extern "C" fn device_visibility() -> usize {
    1
}

unsafe fn texture(device: Id, format: usize, width: usize, height: usize) -> Owned {
    unsafe {
        let desc = send!(objc_getClass(c"MTLTextureDescriptor".as_ptr()),
            c"texture2DDescriptorWithPixelFormat:width:height:mipmapped:",
            usize => format, usize => width, usize => height, bool => false; Id);
        send!(desc, c"setStorageMode:", usize => 0; ());
        send!(desc, c"setUsage:", usize => 17; ());
        let value = Owned(send!(device, c"newTextureWithDescriptor:", Id => desc; Id));
        assert!(!value.0.is_null());
        value
    }
}

fn hardware() {
    let _pool = Pool::new();
    unsafe {
        let device = Owned(MTLCreateSystemDefaultDevice());
        assert!(!device.0.is_null());
        let queue = Owned(send!(device.0, c"newMTL4CommandQueue"; Id));
        let allocator = Owned(send!(device.0, c"newCommandAllocator"; Id));
        let cb = Owned(send!(device.0, c"newCommandBuffer"; Id));
        let event = Owned(send!(device.0, c"newSharedEvent"; Id));
        let descriptor =
            Owned(send!(objc_getClass(c"MTLResidencySetDescriptor".as_ptr()), c"new"; Id));
        let set = Owned(send!(device.0, c"newResidencySetWithDescriptor:error:",
            Id => descriptor.0, *mut Id => null_mut(); Id));
        for obj in [queue.0, allocator.0, cb.0, event.0, set.0] {
            assert!(!obj.is_null());
        }
        send!(queue.0, c"addResidencySet:", Id => set.0; ());
        let kernel = Kernel::compile(device.0)
            .unwrap_or_else(|err| panic!("{:?}", CStr::from_ptr(message(err))));
        for i in 0..256_usize {
            let _iteration = Pool::new();
            let (w, h) = (32 + 13 * i % 159, 24 + 17 * i % 83);
            let format = if i & 1 != 0 { 70 } else { 80 };
            let srgb = i & 2 != 0;
            let source = texture(device.0, format + usize::from(srgb), w, h);
            let raw = if srgb {
                Owned(send!(source.0, c"newTextureViewWithPixelFormat:", usize => format; Id))
            } else {
                Owned(objc_retain(source.0))
            };
            assert!(!raw.0.is_null());
            let region = (i & 4 != 0).then_some([i % 13, i % 7, w - 13, h - 7]);
            let plan = CopyPlan::new([w, h], region, None);
            let [x, y, cw, ch] = plan.region;
            let dst = texture(device.0, format, cw, ch);
            let input: Vec<u32> = (0..w * h)
                .map(|j| ((j + i) as u32).wrapping_mul(0x9e37_79b9))
                .collect();
            let mut result = vec![0_u32; cw * ch];
            send!(source.0, c"replaceRegion:mipmapLevel:withBytes:bytesPerRow:",
                Region => Region(Triple(0, 0, 0), Triple(w, h, 1)), usize => 0, *const u32 => input.as_ptr(), usize => w * 4; ());
            send!(set.0, c"addAllocation:", Id => source.0; ());
            send!(set.0, c"addAllocation:", Id => dst.0; ());
            send!(set.0, c"commit"; ());
            send!(allocator.0, c"reset"; ());
            send!(cb.0, c"beginCommandBufferWithAllocator:", Id => allocator.0; ());
            plan.blit(device_visibility, cb.0, raw.0, dst.0);
            send!(cb.0, c"endCommandBuffer"; ());
            send!(queue.0, c"commit:count:", *const Id => &cb.0, usize => 1; ());
            let value = i as u64 + 1;
            send!(queue.0, c"signalEvent:value:", Id => event.0, u64 => value; ());
            assert!(wait_event(event.0, value, 2_000));
            assert!(signaled(event.0) >= value);
            send!(dst.0, c"getBytes:bytesPerRow:fromRegion:mipmapLevel:", *mut u32 => result.as_mut_ptr(),
                usize => cw*4, Region => Region(Triple(0, 0, 0), Triple(cw, ch, 1)), usize => 0; ());
            for (row, output) in result.chunks_exact(cw).enumerate() {
                let off = (row + y) * w + x;
                assert_eq!(output, &input[off..off + cw], "snapshot {i}, row {row}");
            }
            send!(set.0, c"removeAllAllocations"; ());
            send!(set.0, c"commit"; ());
            kernel
                .spin()
                .unwrap_or_else(|err| panic!("{:?}", CStr::from_ptr(message(err))));
        }
        send!(queue.0, c"removeResidencySet:", Id => set.0; ());
    }
    println!(
        "Metal 4 validated 256 raw RGBA/BGRA snapshots including sRGB crops and 256 clock-keeper dispatches"
    );
}
