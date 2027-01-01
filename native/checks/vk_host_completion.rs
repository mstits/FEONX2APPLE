// SPDX-License-Identifier: MIT
// Run the actual completion callback from a copied stack block after the
// creating frame has gone away. A nil encoder represents no GPU timestamp.
use super::*;
use crate::vk_replay::QueryPool;

unsafe extern "C" {
    fn _Block_copy(block: *const Handler) -> *const Handler;
    fn _Block_release(block: *const Handler);
}

#[inline(never)]
unsafe fn enqueue(pool: *const QueryPool, ticket: u64, count: u32, seed: u32) -> *const Handler {
    static DESCRIPTOR: [usize; 2] = [0, size_of::<Handler>()];
    unsafe {
        let q = allocate(size_of::<Submission>()).cast::<Submission>();
        let first = seed % 31;
        for i in 0..count {
            // First reset the result, then resolve an unavailable sample
            // or a host timestamp, covering both fallbacks.
            pass::feo_vk_pass_query(q, pool.cast_mut().cast(), i, 0, 1);
            pass::feo_vk_pass_query(
                q,
                pool.cast_mut().cast(),
                i,
                first + i,
                2 + ((seed + i) & 1) as u8,
            );
        }
        let block = Handler {
            isa: (&raw const _NSConcreteStackBlock).cast_mut().cast(),
            flags: 0,
            reserved: 0,
            invoke: completed,
            descriptor: &DESCRIPTOR,
            submission: q,
            ticket,
            start: first,
            count,
            last: true,
        };
        _Block_copy(&block)
    }
}

#[test]
fn completion_publishes_queries_before_waking_waiters() {
    let mut values: [AtomicU64; 64] = std::array::from_fn(|_| AtomicU64::new(0));
    let queries = QueryPool {
        kind: 2,
        count: 64,
        values: values.as_mut_ptr(),
        tickets: null_mut(),
    };
    let mut seed = 0xabcd_1234u32;
    for round in 1..=512u64 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let count = 1 + seed % 64;
        let time = round << 32 | u64::from(seed);
        crate::TIME.store(time, SeqCst);
        let block = unsafe { enqueue(&queries, round, count, seed) } as usize;
        let waiter = std::thread::spawn(move || unsafe {
            let handler = &*(block as *const Handler);
            (handler.invoke)(handler, null_mut());
            _Block_release(handler);
        });
        unsafe {
            wait_done(round);
        }
        assert_eq!(DONE.load(SeqCst), round);
        assert!(
            values[..count as usize]
                .iter()
                .all(|v| v.load(SeqCst) == time)
        );
        waiter.join().unwrap();
        unsafe {
            advance(round - 1, true);
        }
        assert_eq!(DONE.load(SeqCst), round);
    }
}
