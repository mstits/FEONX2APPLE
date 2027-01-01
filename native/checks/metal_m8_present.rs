use super::*;

unsafe extern "C" {
    static mut g_pq_done: u64;
    static mut g_pq_read: u64;
    static mut g_pq_inflight: i32;
    static mut g_classic_busy: i32;
    static mut g_link_presenting: i32;
    static g_present_gpu_s: f64;
    static quantiles: [f64; 3];
    fn present_gpu_note(time: f64, fx: i32);
    fn ref_catchup();
    fn ref_slot(ticket: u64, owed: i32, shown: u64) -> i32;
    fn ref_luma(data: *const [u8; 4], w: usize, h: usize, out: *mut u8) -> u64;
}
fn sample(seed: &mut u64) -> u64 {
    *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
    *seed
}

#[test]
fn gpu_duration_and_percentiles() {
    let mut seed = 5;
    let mut duration = 0.;
    let mut windows = [Window::new(), Window::new()];
    let mut reports = [0; 2];
    for i in 0..280_000 {
        let fx = (sample(&mut seed) >> 63) as usize;
        let seconds = match i % 71 {
            0 => 0.,
            1 => 1.,
            2 => f64::NAN,
            3 => -0.1,
            4 => f64::INFINITY,
            _ => (sample(&mut seed) % 63_000) as f64 / 1e6,
        };
        unsafe {
            present_gpu_note(seconds, fx as i32);
        }
        let w = &mut windows[fx];
        let ready = update_gpu(&mut duration, w, seconds);
        assert!((duration - unsafe { g_present_gpu_s }).abs() < 1e-15);
        if ready {
            reports[fx] += 1;
            let a = &w.samples;
            assert_eq!([a[299], a[569], a[599]], unsafe { quantiles });
        }
    }
    assert!(reports.into_iter().all(|n| n >= 200));
}
#[test]
fn out_of_order_tickets_and_allocators() {
    let mut seed = 23;
    for i in 0..8192 {
        let ticket = sample(&mut seed);
        let shown = sample(&mut seed);
        let owed = i & 1 != 0;
        let slot = allocator_slot(ticket, owed, shown);
        assert_eq!(slot as i32, unsafe { ref_slot(ticket, owed.into(), shown) });
        let inflight = (i >> 1) % 4;
        let classic = (i >> 3) & 1;
        let presenting = (i >> 4) & 1;
        let read = if i % 7 == 0 { ticket } else { shown };
        unsafe {
            g_pq_done = ticket;
            g_pq_read = read;
            g_pq_inflight = inflight;
            g_classic_busy = classic;
            g_link_presenting = presenting;
            ref_catchup();
            let expected = if can_catch_up(inflight, classic, presenting, ticket, read) {
                read
            } else {
                ticket
            };
            let reference = g_pq_done;
            assert_eq!(reference, expected);
        }
    }
}
#[test]
fn mean_and_thumbnail_are_independent_of_alpha() {
    let mut seed = 103;
    for _ in 0..256 {
        let w = 1 + (sample(&mut seed) % 395) as usize;
        let h = 1 + (sample(&mut seed) % 301) as usize;
        let pixels: Vec<_> = (0..w * h)
            .map(|_| ((sample(&mut seed) >> 32) as u32).to_le_bytes())
            .collect();
        let mut expected = [0; 4096];
        let sum = unsafe { ref_luma(pixels.as_ptr(), w, h, expected.as_mut_ptr()) };
        let mut hex = [0; 8193];
        assert_eq!(luminance(&pixels, w, &mut hex), sum);
        let n = (w.div_ceil(4) * h.div_ceil(4)).min(4096);
        assert_eq!(hex[2 * n], 0);
        for (grey, pair) in expected[..n].iter().zip(hex.chunks_exact(2)) {
            assert_eq!(
                u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap(),
                *grey
            );
        }
        let (_, _, bytes) = luma_box([0., 0., 1., 1.], w, h).unwrap();
        assert_eq!(bytes, w * h * 4);
        assert!(luma_box([0.9, 0., 0.7, 1.], w, h).is_none());
    }
}
#[test]
fn screenshot_schedule_preserves_duplicate_requests() {
    let mut seed = 639;
    for count in 0..256 {
        let frames: Vec<_> = (0..count)
            .map(|_| (sample(&mut seed) % 55) as i64 - 5)
            .collect();
        let input = frames
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let s =
            Schedule::load(&CString::new(format!("{input}:frame_%d,copy.png")).unwrap()).unwrap();
        for frame in -5..50 {
            assert_eq!(
                s.count(frame),
                frames.iter().filter(|&&n| n == frame).count()
            );
        }
        assert_eq!(s.path.as_bytes(), b"frame_%d,copy.png");
    }
    let many =
        Schedule::load(&CString::new(format!("{}:burst", "77,".repeat(8300))).unwrap()).unwrap();
    assert_eq!(many.count(77), 4096);
}
