// Synthetic direct requests exercise all commands and out-of-order controls.
// Include the module here so the test can inspect its private camera state.
#[path = "../service.rs"]
pub mod service;
include!("../irs_service.rs");

unsafe extern "C" {
    fn reference(req: *mut Request) -> u32;
    fn reference_state(id: u32, snapshot: *mut u64);
    fn reference_teardown();
}

fn compare_state() {
    let cameras = state();
    for (id, camera) in cameras.iter().enumerate() {
        let mut expected = [0; 4];
        unsafe { reference_state(id as u32, expected.as_mut_ptr()) };
        // No real SVC list here. The test mapper only runs under the IRS lock.
        let mapping = unsafe { &*MAPPINGS.0[id].get() };
        let actual = [
            u64::from(camera.level),
            u64::from(camera.pending),
            mapping.address as u64,
            mapping.size as u64,
        ];
        assert_eq!(expected, actual, "camera {id}");
    }
}

fn request(cmd: u32, data: &[u8]) -> Request {
    let mut req: Request = unsafe { std::mem::zeroed() };
    req.cmd = cmd;
    req.input = data.as_ptr();
    req.in_len = data.len();
    req.out.fill(0x5a);
    req
}

fn compare(mut req: Request) {
    // The request is an ABI record containing no owned pointers.
    let mut reference_req = unsafe { std::ptr::read(&req) };
    let expected = unsafe { reference(&mut reference_req) };
    let actual = unsafe { (feo_irs_service.answer)(&mut req) };
    assert_eq!(actual, expected, "command {}", req.cmd);
    assert_eq!(req.out, reference_req.out);
    assert_eq!(req.out_len, reference_req.out_len);
    assert_eq!(req.out_copy, reference_req.out_copy);
    assert_eq!(req.out_move, reference_req.out_move);
    compare_state();
}

fn body(cmd: u32, camera: u8) -> [u8; 0x38] {
    let mut b = [0; 0x38];
    b[0] = camera;
    b[8] = ARUID as u8;
    b[16..24].copy_from_slice(&300_000u64.to_le_bytes());
    b[25] = 8;
    match cmd {
        303 => b[0] = ARUID as u8,
        306 => {
            b[36..38].copy_from_slice(&320u16.to_le_bytes());
            b[38..40].copy_from_slice(&240u16.to_le_bytes());
        }
        308 => b[40..48].copy_from_slice(&0x13000u64.to_le_bytes()),
        310 | 312 | 317 => {
            b[8..10].copy_from_slice(&320u16.to_le_bytes());
            b[10..12].copy_from_slice(&240u16.to_le_bytes());
            b[16..24].copy_from_slice(&ARUID.to_le_bytes());
        }
        316 => b[48..56].copy_from_slice(&0x13000u64.to_le_bytes()),
        _ => {}
    }
    b
}

fn parity() {
    let mut pixels = [0xa5u8; 16];
    compare(request(999, &[]));
    for i in 0..256usize {
        let camera = (i % CAMERAS) as u8;
        for cmd in 302..=319 {
            // Offset by one to exercise unaligned, packed arguments.
            let mut packed = [0u8; 0x39];
            let b = &mut packed[1..];
            b.copy_from_slice(&body(cmd, camera));
            match cmd {
                303 => b[0] = [0, 0x80, 0x81][i % 3],
                306 => {
                    let exposure = [6999u64, 7000, 600000, 600001];
                    b[16..24].copy_from_slice(&exposure[i % 4].to_le_bytes());
                    b[44] = (i / 4 % 3) as u8;
                    b[36..38].copy_from_slice(&[7u16, 8, 320][i / 12 % 3].to_le_bytes());
                }
                307 => {
                    b[8] = i as u8;
                    b[25] = (i % 18) as u8;
                }
                308 => b[36] = (i % 6) as u8,
                311 => b[0] = i as u8,
                312 => {
                    b[4..6].copy_from_slice(&[0i16, 1, -1, i16::MAX][i % 4].to_le_bytes());
                    b[8..10].copy_from_slice(&[320u16, 0, 319, 1][i / 4 % 4].to_le_bytes());
                }
                315 => b[4..8].copy_from_slice(&(i as u32 * 0x10203).to_le_bytes()),
                316 => {
                    b[36] = i as u8;
                    b[37] = (i % 6) as u8;
                    b[38..40].copy_from_slice(&[0u16, 300, 301][i / 6 % 3].to_le_bytes());
                }
                _ => {}
            }
            for variant in 0..4 {
                if variant == 3 {
                    match i % 5 {
                        0 => b[0] = 9,
                        1 => b[1] = 1,
                        2 => b[15] ^= 1,
                        3 => b[23] ^= 1,
                        _ => b[24] = 4,
                    }
                }
                let mut req = request(cmd, b);
                if cmd == 309 {
                    req.nb = 1;
                    req.b[0].size = pixels.len() as u64;
                    req.b[0].p = pixels.as_mut_ptr();
                }
                if matches!(cmd, 308 | 316) {
                    req.ncopy = 1;
                    req.copy[0] = 0x2002 + (i % 2) as u32;
                }
                match variant {
                    1 => req.in_len = i % b.len(),
                    2 => match i % 7 {
                        0 => req.na = 1,
                        1 => req.nx = 1,
                        2 => req.nb += 1,
                        3 => req.b[0].p = std::ptr::null_mut(),
                        4 => req.ncopy += 1,
                        5 => req.nmove = 1,
                        _ => req.copy[0] = 0,
                    },
                    _ => {}
                }
                compare(req);
                assert_eq!(pixels, [0xa5; 16]);
            }
        }
        if i.is_multiple_of(11) {
            unsafe { reference_teardown() };
            dm_irs_teardown();
            compare_state();
        }
    }
}

fn concurrent() {
    dm_irs_teardown();
    let first_checks = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    let mut missing = 0;
                    for i in 0..256 {
                        let camera = (i % CAMERAS) as u8;
                        for cmd in [314, 315, 308, 313] {
                            let b = body(cmd, camera);
                            let mut req = request(cmd, &b);
                            if cmd == 308 {
                                req.ncopy = 1;
                                req.copy[0] = 0x2002;
                            }
                            let rc = unsafe { irs_answer(&mut req) };
                            if cmd == 314 && rc == NO_CAMERA_MCU {
                                missing += 1;
                            } else {
                                assert_eq!(rc, 0);
                            }
                        }
                    }
                    missing
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|w| w.join().unwrap())
            .sum::<usize>()
    });
    assert_eq!(first_checks, CAMERAS);
    dm_irs_teardown();
    unsafe { reference_teardown() };
    compare_state();
}

fn main() {
    parity();
    concurrent();
    println!("IRS: 256 × 18 command sequences, malformed requests and 8 concurrent clients passed");
}
