//! Compare the two registered services and the child session returned by GetCore.
#[path = "../bt_service.rs"]
mod bt_service;
#[allow(dead_code)]
#[path = "../service.rs"]
mod service;
use bt_service::{feo_bt_service, feo_btm_service};
use service::{Answer, Request};
use std::{
    cell::Cell,
    ffi::{CStr, c_char, c_void},
    ptr::null_mut,
};

unsafe extern "C" {
    fn ref_bt_answer(request: *mut Request) -> u32;
    fn ref_btm_user_answer(request: *mut Request) -> u32;
}

thread_local! {
    static EVENT: Cell<Option<u32>> = const { Cell::new(None) };
    static CHILD: Cell<Option<Answer>> = const { Cell::new(None) };
}

#[unsafe(no_mangle)]
extern "C" fn hle_new_event(write_end: *mut u32) -> u32 {
    assert!(write_end.is_null());
    EVENT.take().expect("second event in one request")
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sf_session(
    name: *const c_char,
    answer: Answer,
    ctx: *mut c_void,
    close: Option<unsafe extern "C" fn(*mut c_void)>,
) -> u32 {
    assert_eq!(unsafe { CStr::from_ptr(name) }, c"btm:uc");
    assert!(ctx.is_null() && close.is_none());
    assert!(CHILD.replace(Some(answer)).is_none());
    0xd0003
}

#[derive(PartialEq, Debug)]
struct Response {
    result: u32,
    data: [u8; 0xc0],
    length: usize,
    copy: u32,
    moved: u32,
    requested_event: bool,
}

fn request(answer: Answer, cmd: u32, handle: u32) -> Response {
    // A nonzero fill catches spurious writes, including on handle exhaustion.
    let mut r: Request = unsafe { std::mem::zeroed() };
    r.cmd = cmd;
    r.object = handle;
    r.out.fill(0xa5);
    r.out_len = 23;
    r.out_copy = 42;
    r.out_move = 37;
    EVENT.set(Some(handle));
    Response {
        result: unsafe { answer(&mut r) },
        data: r.out,
        length: r.out_len,
        copy: r.out_copy,
        moved: r.out_move,
        requested_event: EVENT.take().is_none(),
    }
}

fn main() {
    assert_eq!(unsafe { CStr::from_ptr(feo_bt_service.name) }, c"bt");
    assert_eq!(unsafe { CStr::from_ptr(feo_btm_service.name) }, c"btm:u");
    let bt = feo_bt_service.answer;
    let user = feo_btm_service.answer;
    let original = request(ref_btm_user_answer, 0, 0);
    let original_core = CHILD.take().unwrap();
    assert_eq!(original, request(user, 0, 0));
    let core = CHILD.take().unwrap();

    for (reference, native) in [
        (ref_bt_answer as Answer, bt),
        (ref_btm_user_answer as Answer, user),
        (original_core, core),
    ] {
        assert_eq!(unsafe { native(null_mut()) }, 0x1ce0a);
        for cmd in [38, 0xffff, u32::MAX] {
            assert_eq!(request(reference, cmd, 0), request(native, cmd, 0));
        }
    }
    for cmd in 0..38 {
        assert_eq!(request(original_core, cmd, 0), request(core, cmd, 0));
    }

    // Stateless callbacks may run simultaneously for different sessions.
    std::thread::scope(|scope| {
        for i in 0..4 {
            scope.spawn(move || {
                for n in 0..64 {
                    let handle = match 64 * i + n {
                        0 => 0,
                        1 => u32::MAX,
                        value => 0x1000 + value,
                    };
                    assert_eq!(request(ref_bt_answer, 9, handle), request(bt, 9, handle));
                    for cmd in [
                        0, 17, 21, 26, 33, 4, 7, 9, 36, 37, 5, 10, 20, 1, 2, 3, 6, 8, 18, 19,
                    ] {
                        assert_eq!(
                            request(original_core, cmd, handle),
                            request(core, cmd, handle)
                        );
                    }
                    assert!(CHILD.take().is_none());
                }
            });
        }
    });
    println!(
        "BLE service registrations, GetCore and 256 concurrent offline command sequences passed"
    );
}
