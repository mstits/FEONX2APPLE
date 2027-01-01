use super::*;

unsafe extern "C" {
    fn set_state(mode: i32, discard: i32, done: u64, tick: u64, now: u64, t: Timestamp);
    fn check_dump(n: u64) -> i32;
    fn ref_link_silent() -> i32;
    fn ref_link_rate() -> i32;
    fn ref_present_texture_ready(ticket: u64, event: u64) -> i32;
    fn ref_deadline(ns: u64) -> Timestamp;
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn MTLCreateSystemDefaultDevice() -> Id;
    fn set_gpu(queue: Id, event: Id);
    fn dispatch_group_wait(group: Id, deadline: u64) -> isize;
    fn submit_nested(cb: Id, al: Id, buf: Id, kind: i32, result: *mut i32, sem: Id);
}

fn compare() {
    for i in 0..4096u64 {
        let now = i.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let tick = match i % 6 {
            0 => 0,
            1 => now.wrapping_add(1),
            2 => now.wrapping_sub(1),
            _ => now.wrapping_sub(STALL_NS + i % 6 - 4),
        };
        let t = Timestamp {
            sec: (now >> 32) as i64,
            nsec: (i * 75_751_819 % SECOND) as i64,
        };
        let delay = match i % 9 {
            0 => 0,
            1 => u64::MAX,
            2 => SECOND - t.nsec as u64,
            3 => SECOND - t.nsec as u64 - 1,
            _ => now,
        };
        let done = i * 11;
        let ticket = [0, done.saturating_sub(1), done, done + 1, u64::MAX][i as usize % 5];
        unsafe {
            set_state((i % 7) as i32 - 2, (i % 11 == 0) as i32, done, tick, now, t);
            let got = deadline(t, delay);
            let expected = ref_deadline(delay);
            assert_eq!((got.sec, got.nsec), (expected.sec, expected.nsec));
            assert_eq!(mtl_link_silent(), ref_link_silent());
            assert_eq!(mtl_link_rate(), ref_link_rate());
            assert_eq!(
                mtl_present_texture_ready(ticket, 0),
                ref_present_texture_ready(ticket, 0)
            );
            assert_eq!(check_dump(now), 1);
        }
    }
    println!(
        "4096 presentation deadlines, link rates, stall boundaries, queue decisions and watchdog reports passed"
    );
}

// Dropping the waiter's copy models a timeout. A later GPU completion
// must still have a live semaphore, nested block and result storage.
fn late_callbacks() {
    type Inner = Block<(), i32, 1>;
    type Outer = Block<(), i32, 0>;
    unsafe extern "C-unwind" fn inner(block: Id, kind: i32) {
        unsafe {
            let b = &*block.cast::<Inner>();
            b.value.store(kind as u64, Release);
            dispatch_semaphore_signal(b.objects[0]);
        }
    }
    unsafe extern "C-unwind" fn outer(block: Id, kind: i32) {
        unsafe { invoke((*block.cast::<Outer>()).done, kind) }
    }
    for i in 1..=256 {
        unsafe {
            let sem = dispatch_semaphore_create(0);
            let waiter = Inner::new((), [sem], NIL, inner).shared();
            dispatch_release(sem);
            let callback = Outer::new((), [], waiter.0, outer).shared();
            let result = waiter.1;
            drop(waiter);
            invoke(callback.0, i);
            assert_eq!(dispatch_semaphore_wait(sem, 0), 0);
            assert_eq!((*result).load(Acquire), i as u64);
        }
    }
    println!("256 late nested completions passed");
}

struct Pool(Id);
impl Pool {
    fn new() -> Self {
        unsafe { Self(objc_autoreleasePoolPush()) }
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        unsafe { objc_autoreleasePoolPop(self.0) };
    }
}

#[unsafe(export_name = "feo_m8_display_completed")]
unsafe extern "C-unwind" fn display(job: Submission, feedback: Id, committed: f64) {
    unsafe {
        assert!(send!(feedback, c"error"; Id).is_null());
        assert!(committed >= job.latch && committed <= CACurrentMediaTime());
        assert_eq!(job.signal, job.ticket * 7);
        assert_eq!(job.slot, job.ticket as usize % 3);
        assert_eq!(job.fx, job.ticket as i32 % 2);
        dispatch_semaphore_signal(job.pin as Id);
    }
}
static READS: AtomicU64 = AtomicU64::new(0);
static COPIES: AtomicU64 = AtomicU64::new(0);
#[unsafe(export_name = "feo_m8_display_luma")]
unsafe extern "C" fn readback(ptr: *const [u8; 4], w: usize, h: usize, n: u64, ns: u64) {
    assert_eq!((w, h), (4, n as usize));
    unsafe {
        assert!(ns > 0 && ns <= clock_gettime_nsec_np(8));
        assert!(
            std::slice::from_raw_parts(ptr, w * h)
                .iter()
                .all(|pixel| *pixel == [n as u8; 4])
        );
    }
    READS.fetch_add(1, Release);
}
#[unsafe(export_name = "feo_m8_display_error")]
unsafe extern "C-unwind" fn copy_error(_: Id, ticket: u64, copy: i32) {
    panic!("Metal reported an error on ticket {ticket}, copy {copy}");
}
#[unsafe(export_name = "q4_commit_slow")]
unsafe extern "C" fn did_copy(_: u64, site: Text) {
    assert_eq!(
        unsafe { std::ffi::CStr::from_ptr(site) },
        c"present_copy (present copy)"
    );
    COPIES.fetch_add(1, Release);
}
unsafe extern "C" fn capture(ctx: Id, ok: i32) {
    assert_eq!(ok, 1);
    unsafe { dispatch_semaphore_signal(ctx) };
}

unsafe fn fill(enc: Id, buf: Id, len: usize, value: u8) {
    unsafe {
        send!(enc,c"fillBuffer:range:value:",Id=>buf,Range=>Range(0,len),u8=>value;());
        send!(enc,c"endEncoding";());
    }
}
unsafe fn verify(sem: Id, buf: Id, len: usize, value: u8) {
    unsafe {
        assert_eq!(
            dispatch_semaphore_wait(sem, dispatch_time(0, 5_000_000_000)),
            0
        );
        let ptr = send!(buf,c"contents";*const u8);
        assert!(
            std::slice::from_raw_parts(ptr, len)
                .iter()
                .all(|&b| b == value)
        );
    }
}
fn gpu() {
    let _pool = Pool::new();
    unsafe {
        let dev = Owned(MTLCreateSystemDefaultDevice());
        let queue = Owned(send!(dev.0,c"newMTL4CommandQueue";Id));
        let classic = Owned(send!(dev.0,c"newCommandQueue";Id));
        let event = Owned(send!(dev.0,c"newSharedEvent";Id));
        let al = Owned(send!(dev.0,c"newCommandAllocator";Id));
        let cb = Owned(send!(dev.0,c"newCommandBuffer";Id));
        let sem = dispatch_semaphore_create(0);
        let desc = Owned(send!(objc_getClass(c"MTLResidencySetDescriptor".as_ptr()),c"new";Id));
        let set = Owned(
            send!(dev.0,c"newResidencySetWithDescriptor:error:",Id=>desc.0,*mut Id=>null_mut();Id),
        );
        let buf = Owned(send!(dev.0,c"newBufferWithLength:options:",usize=>4096,usize=>0;Id));
        for obj in [
            dev.0, queue.0, classic.0, event.0, al.0, cb.0, sem, set.0, buf.0,
        ] {
            assert!(!obj.is_null());
        }
        set_gpu(queue.0, event.0);
        send!(queue.0,c"addResidencySet:",Id=>set.0;());
        send!(set.0,c"addAllocation:",Id=>buf.0;());
        send!(set.0,c"commit";());
        for i in 1..=256u64 {
            let _iteration = Pool::new();
            let len = (i * 16) as usize;
            let value = i as u8;
            let cmd = send!(classic.0,c"commandBuffer";Id);
            fill(send!(cmd,c"blitCommandEncoder";Id), buf.0, len, value);
            feo_m8_display_readback(cmd, buf.0, 4, i as usize, i);
            feo_capture_commit(cmd, capture, sem);
            verify(sem, buf.0, len, value);
            assert_eq!(
                dispatch_group_wait(*METAL.readbacks, dispatch_time(0, 5_000_000_000)),
                0
            );
            assert_eq!(READS.load(Acquire), i);
            for nested in [false, true] {
                let byte = value.wrapping_add(if nested { 2 } else { 1 });
                send!(al.0,c"reset";());
                send!(cb.0,c"beginCommandBufferWithAllocator:",Id=>al.0;());
                fill(send!(cb.0,c"computeCommandEncoder";Id), buf.0, len, byte);
                send!(cb.0,c"endCommandBuffer";());
                let mut result = 0;
                let kind = 1 + (i % 3) as i32;
                if nested {
                    submit_nested(cb.0, al.0, buf.0, kind, &mut result, sem);
                } else {
                    feo_m8_display_submit(
                        queue.0,
                        cb.0,
                        buf.0,
                        Submission {
                            ticket: i,
                            slot: i as usize % 3,
                            signal: i * 7,
                            pin: sem as u64,
                            latch: CACurrentMediaTime(),
                            fx: i as i32 % 2,
                        },
                    );
                }
                verify(sem, buf.0, len, byte);
                if nested {
                    assert_eq!(result, kind)
                }
            }
            send!(al.0,c"reset";());
            send!(cb.0,c"beginCommandBufferWithAllocator:",Id=>al.0;());
            let byte = value.wrapping_add(3);
            fill(send!(cb.0,c"computeCommandEncoder";Id), buf.0, len, byte);
            send!(cb.0,c"endCommandBuffer";());
            feo_m8_display_copy_commit(cb.0, i);
            assert!(send!(event.0,c"waitUntilSignaledValue:timeoutMS:",u64=>i,u64=>5000;bool));
            assert_eq!(COPIES.load(Acquire), i);
            let ptr = send!(buf.0,c"contents";*const u8);
            assert!(
                std::slice::from_raw_parts(ptr, len)
                    .iter()
                    .all(|&b| b == byte)
            );
            for request in [i, i + 1] {
                assert_eq!(
                    mtl_present_texture_ready(i, request),
                    ref_present_texture_ready(i, request)
                );
            }
        }
        send!(queue.0,c"removeResidencySet:",Id=>set.0;());
        set_gpu(NIL, NIL);
        dispatch_release(sem);
    }
    println!(
        "256 Metal captures and readbacks, 256 Metal 4 display, 256 copy and 256 nested offscreen completions passed"
    );
}
pub fn run() {
    compare();
    late_callbacks();
    if std::env::args().nth(1).as_deref() == Some("1") {
        gpu();
    }
}
