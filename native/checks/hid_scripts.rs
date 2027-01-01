// SPDX-License-Identifier: MIT
//! Synthetic DM_KEYS, DM_REC and DM_CTL trials. Each mode starts in its own
//! process and advances the presented frame only after the worker responds.
use super::{
    CStr, NpadState, Sdk, Wire, c_char, c_void, dm_cheats_keys, dm_input_peek, dm_pad_set_player,
    dm_players_reported, dm_rec_finish, emit, emit_slice, hid_keys_init, ptr,
};
use std::{
    cell::Cell,
    fmt::Write as _,
    fs::{self, OpenOptions},
    io::Write as _,
    sync::atomic::{AtomicI32, AtomicPtr, AtomicU64, Ordering::SeqCst},
    thread,
    time::Duration,
};

const PLAYERS: i32 = 8;
const A: u64 = 1;
const B: u64 = 1 << 1;
const X: u64 = 1 << 2;
const Y: u64 = 1 << 3;
const ZR: u64 = 1 << 9;
const RSL: u64 = 1 << 26;
const RSR: u64 = 1 << 27;
const SHAKE: u64 = 1 << 63;

#[derive(Clone, Copy)]
#[repr(C)]
struct Touch {
    id: u32,
    x: f32,
    y: f32,
}
const _: () = assert!(size_of::<Touch>() == 12);
// SAFETY: Three four-byte fields occupy all 12 bytes, with no padding.
unsafe impl Wire for Touch {}

#[unsafe(no_mangle)]
static dm_touch_observer: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static FRAME: AtomicU64 = AtomicU64::new(0);
static MARK: AtomicI32 = AtomicI32::new(0);
static TOUCH_EVENTS: AtomicI32 = AtomicI32::new(0);
static TOUCH_CLOCK: AtomicI32 = AtomicI32::new(0);
thread_local! {
    static TOUCH_WORKER: Cell<bool> = const { Cell::new(false) };
}

#[unsafe(no_mangle)]
extern "C" fn dm_guest_frame() -> u64 {
    let frame = FRAME.load(SeqCst);
    if TOUCH_WORKER.get() {
        TOUCH_CLOCK.store(TOUCH_EVENTS.load(SeqCst), SeqCst);
    }
    frame
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_touch_script(points: *const Touch, n: i32) {
    assert!(n == 0 || (n == 1 && !points.is_null()));
    emit(&(n as u64));
    if n == 1 {
        // The caller supplies one live point for a press, none for release.
        emit(unsafe { &*points });
    }
    TOUCH_WORKER.set(true);
    TOUCH_EVENTS.fetch_add(1, SeqCst);
}

type Text = *const c_char;
unsafe fn text(s: Text) {
    // Keep the terminator so successive command arguments remain distinct.
    emit_slice(unsafe { CStr::from_ptr(s) }.to_bytes_with_nul());
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_amiibo_scan(path: Text) -> i32 {
    unsafe { text(path) };
    1
}
#[unsafe(no_mangle)]
extern "C" fn dm_amiibo_remove() {
    emit_slice(b"removed\0");
}
#[unsafe(no_mangle)]
unsafe extern "C" fn crash_dump_now(why: Text) {
    unsafe { text(why) };
}
#[unsafe(no_mangle)]
extern "C" fn probe_atrace(address: u64, len: u64) {
    emit(&address);
    emit(&len);
}
#[unsafe(no_mangle)]
extern "C" fn dm_oe_execute(index: i32, params: *const c_void, len: usize) {
    assert!(params.is_null() && len == 0);
    emit(&(index as u64));
}
#[unsafe(no_mangle)]
unsafe extern "C" fn front_web_shot(path: Text) {
    unsafe { text(path) };
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gfx_shot_at(k: i64, path: Text) {
    emit(&(k as u64));
    unsafe { text(path) };
}
#[unsafe(no_mangle)]
extern "C" fn dm_gfx_texlist(target: i32) {
    emit(&(target as u64));
}
#[unsafe(no_mangle)]
extern "C" fn dm_gfx_restop() {
    emit_slice(b"restop\0");
}
#[unsafe(no_mangle)]
extern "C" fn dm_gfx_memtrim() {
    emit_slice(b"memtrim\0");
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gfx_addr_note(address: u64, note: *mut c_char, len: usize) {
    emit(&address);
    if len > 0 {
        let bytes = c" synthetic";
        let count = bytes.to_bytes().len().min(len - 1);
        // The caller provides len writable bytes including the terminator.
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), note, count);
            note.add(count).write(0);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gfx_texraw(serial: u64, path: Text) {
    emit(&serial);
    unsafe { text(path) };
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gfx_bufsnap(key: Text, address: u64, len: usize, path: Text) {
    unsafe { text(key) };
    emit(&address);
    emit(&(len as u64));
    unsafe { text(path) };
}
#[unsafe(no_mangle)]
extern "C" fn dm_ctl_peek(address: u64, count: i32) {
    emit(&address);
    emit(&(count as u64));
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ctl_memdump(address: u64, len: u64, path: Text) {
    emit(&address);
    emit(&len);
    unsafe { text(path) };
}
#[unsafe(no_mangle)]
extern "C" fn dm_ctl_cvar_i32(offset: u64, value: i32) {
    emit(&offset);
    emit(&(value as u64));
}
#[unsafe(no_mangle)]
extern "C" fn dm_ctl_cvar_f32(offset: u64, value: f32) {
    emit(&offset);
    emit(&value);
}
#[unsafe(no_mangle)]
extern "C" fn mtl_hdr_set_requested(mode: i32) {
    emit(&(mode as u64));
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gfx_texdump_next(path: Text) {
    unsafe { text(path) };
}
#[unsafe(no_mangle)]
extern "C" fn dm_gfx_passdump_next(n: i64) {
    emit(&(n as u64));
    MARK.store(n as i32, SeqCst);
}

fn wait_for(ready: impl Fn() -> bool, event: &str) {
    for _ in 0..5000 {
        if ready() {
            return;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert!(
        ready(),
        "timed out waiting for {event} at frame {}",
        FRAME.load(SeqCst)
    );
}

fn read_pad(sdk: &Sdk, player: i32) {
    let mut state = NpadState::default();
    unsafe { (sdk.h_hid_StateFullKey)(&mut state, &(player as u32)) };
    emit(&state);
}

fn check_commands(sdk: &Sdk) {
    fs::write(
        "control",
        concat!(
            "# ignored\r\n\namiibo synthetic.bin\namiibo-remove\ndump\n",
            "atrace def123 0x10\nprogram 3\nwebshot synthetic page\nshot synthetic image\n",
            "texlist 2\nrestop\nmemtrim\naddr 11223344\ntexraw 99442   synthetic texture\n",
            "bufsnap test 123abc 0x300 output\nbufsnap invalid\n",
            "peek abcdef 19\nmemdump 110a 0100   synthetic data\ncvari 555 -1\ncvarf 111 0.25\n",
            "env DM_HDR=2\nenv DM_HDR=x\nenv DM_SYNTHETIC_HID=sentinel\n",
            "texdump synthetic-%d\ndrag invalid\ndrag 0.25 0.5 1 0 0\n",
            "P8 A+ZL~0\nB+T0.25x0.125~0\r\npassdump 101\nP3 L+X"
        ),
    )
    .unwrap();
    // No worker exists before hid_keys_init in this process.
    unsafe {
        std::env::set_var("DM_CTL", "control");
        hid_keys_init();
    }
    wait_for(|| MARK.load(SeqCst) == 101, "first command marker");
    assert_eq!(std::env::var("DM_SYNTHETIC_HID").unwrap(), "sentinel");

    // Finish the incomplete line only after the worker has read the first batch.
    let mut commands = String::from("+Y~0\n");
    for i in 0..256 {
        writeln!(
            commands,
            "texraw {} synthetic-{i}\ncvari {:x} {}",
            i * 73,
            73 + i,
            17 - i
        )
        .unwrap();
    }
    commands.push_str("passdump 202\n");
    OpenOptions::new()
        .append(true)
        .open("control")
        .unwrap()
        .write_all(commands.as_bytes())
        .unwrap();
    wait_for(|| MARK.load(SeqCst) == 202, "second command marker");
    for player in 0..PLAYERS {
        read_pad(sdk, player);
    }
    assert_eq!(unsafe { dm_players_reported() }, 3);
}

fn expect_press(frame: u64, buttons: u64, touches: i32) {
    FRAME.store(frame, SeqCst);
    // Wait for the release clock read too. The next step may already be due
    // but the two presses must be separated by a presented frame.
    wait_for(
        || {
            (unsafe { dm_cheats_keys() } == buttons)
                && TOUCH_EVENTS.load(SeqCst) == touches
                && TOUCH_CLOCK.load(SeqCst) == touches
        },
        "timed input",
    );
}

fn check_timed() {
    let mut steps = String::from(
        "f0:A+T0.1x0.2~f1,p2:f0:ZR~f3,f1:B+T0.3x0.4~f1,\
         f2:X~f1,0:Y+T0.15x0.6~0,f3:A+T0.1x0.6~f2",
    );
    for i in 0..200 {
        let key = char::from(b"ABXY"[i % 4]);
        write!(
            steps,
            ",f{}:{key}+T0.{:03}x0.{:03}~f1",
            i + 6,
            2 * i,
            800 - i
        )
        .unwrap();
    }
    assert!(steps.len() < 8192);
    // Set the script before starting either player's thread.
    unsafe {
        std::env::set_var("DM_KEYS", steps);
        hid_keys_init();
    }
    expect_press(0, A | ZR, 1);
    expect_press(1, B | ZR, 2);
    expect_press(2, X | ZR, 3);
    expect_press(3, 0, 5);
    expect_press(4, A, 6);
    expect_press(5, 0, 7);
    for i in 0..200 {
        expect_press(i + 6, 1 << (i % 4), i as i32 + 8);
    }
    expect_press(206, 0, 208);
    let mut buttons = 0;
    let mut axes = [0; 4];
    unsafe { dm_input_peek(&mut buttons, axes.as_mut_ptr()) };
    emit(&buttons);
    assert_eq!(buttons, A | B | X | Y | ZR);
}

fn check_frames(sdk: &Sdk) {
    let mut steps = String::from(
        "invalid,p0:f0:A~f0,p9:f0:ZL~f1,f1:BadKey~f0,\
         f0:A+LS+RS+L+R+ZL+ZR+Plus+Minus+Left+Up+Right+Down+SL+SR+Shake~f0,\
         p5:F2:rleft+lUp~F2*64/4,p7:f5:L-1/1+R0.25/-0.5~f0*77/3\n",
    );
    let keys = [
        "A",
        "b+Y",
        "X+Left",
        "LLeft+LDown",
        "RRight+RUp",
        "L0.50/-0.50",
        "L0.13/1+R-1/0+Plus",
        "RDown+RLeft",
        "LRight+LUp",
        "L1.1/0+ZR",
        "T0.25x0.50+LS",
        "t0.35x0.15",
        "R-0.1/0.8+L+SL",
        "A+Minus+SR",
    ];
    for i in (0..256).rev() {
        let prefix = if i % 2 == 1 { 'P' } else { 'p' };
        let key = keys[i * 5 % keys.len()];
        let sep = ["\r\n", ", ", "\t"][i % 3];
        write!(
            steps,
            "{prefix}{}:f{i}:{key}~f{}{sep}",
            i % 8 + 1,
            i * 3 % 11
        )
        .unwrap();
    }
    steps.push_str("f96:T0.0x0.4~f2,f98:T0.9x0.9~f2,f100:B~f2");
    fs::write("steps", steps).unwrap();
    // The recorder and its flush thread start after environment setup.
    unsafe {
        std::env::set_var("DM_KEYS", "@steps");
        std::env::set_var("DM_REC", "recording");
        hid_keys_init();
    }
    assert_eq!(unsafe { dm_players_reported() }, PLAYERS);
    let callback = dm_touch_observer.load(SeqCst);
    assert!(!callback.is_null());
    // The recorder publishes a process-lifetime callback with this front.h ABI.
    let observe: unsafe extern "C" fn(*const Touch, i32) = unsafe { std::mem::transmute(callback) };
    for i in 0..272 {
        FRAME.store(i as u64, SeqCst);
        let points = [
            Touch {
                id: 0,
                x: (i % 17) as f32 * 0.003,
                y: (i % 11) as f32 * 0.01,
            },
            Touch {
                id: 1,
                x: 0.9,
                y: 0.8,
            },
        ];
        if i % 6 != 0 {
            unsafe { observe(points.as_ptr(), 2) };
        }
        if i % 3 == 0 {
            unsafe { observe(ptr::null(), 0) };
        }
        for player in 0..PLAYERS {
            let seed = 97 * i + player * 117;
            let mut buttons = (1 << (seed % 16)) | if seed % 3 != 0 { RSL } else { RSR };
            if seed % 13 == 0 {
                buttons |= SHAKE;
            }
            for read in 0..2 {
                unsafe {
                    if i % 7 == 2 || read == 1 {
                        dm_pad_set_player(player, 0, 0, 0, 0, 0);
                    } else {
                        dm_pad_set_player(player, buttons, -32768, 0, 32767, 0);
                    }
                    if read == 1 && seed % 4 != 0 {
                        dm_pad_set_player(player, 0, seed, -seed, -32768, seed % 7);
                    }
                }
                read_pad(sdk, player);
            }
        }
        if i == 87 {
            unsafe { dm_rec_finish() };
        }
    }
    unsafe {
        dm_rec_finish();
        dm_rec_finish();
    }
    let recording = fs::read("recording").unwrap();
    assert!(recording.len() > 4096);
    emit_slice(&recording);
}

pub(super) fn check_scripts(sdk: &Sdk, mode: &str) {
    match mode {
        "scripts" => check_frames(sdk),
        "ctl" => check_commands(sdk),
        "timed" => check_timed(),
        _ => panic!("unknown HID script mode {mode}"),
    }
}
