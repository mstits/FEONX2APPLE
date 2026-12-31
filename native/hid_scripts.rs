// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Scripted controller input (DM_KEYS, DM_CTL) and physical input recording
//! (DM_REC). All three share one key vocabulary and the presented-frame clock.
use super::*;
use std::{
    ffi::{CStr, CString, OsStr},
    fmt::Write as _,
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write as _},
    os::unix::ffi::OsStrExt,
    ptr::{null, null_mut},
    sync::{
        LazyLock,
        atomic::{
            AtomicPtr,
            Ordering::{Acquire, Relaxed, Release},
        },
    },
    thread,
    time::{Duration, Instant},
};

type Text = *const c_char;
#[repr(C)]
struct Point {
    id: u32,
    x: f32,
    y: f32,
}

unsafe extern "C" {
    fn dm_guest_frame() -> u64;
    fn dm_touch_script(points: *const Point, n: i32);
    static dm_touch_observer: AtomicPtr<c_void>;
    fn dm_amiibo_scan(path: Text) -> i32;
    fn dm_amiibo_remove();
    fn crash_dump_now(why: Text);
    fn probe_atrace(lo: u64, len: u64);
    fn dm_oe_execute(index: i32, param: *const c_void, n: usize);
    fn front_web_shot(path: Text);
    fn dm_gfx_shot_at(k: i64, path: Text);
    fn dm_gfx_texlist(target: i32);
    fn dm_gfx_restop();
    fn dm_gfx_memtrim();
    fn dm_gfx_addr_note(address: u64, note: *mut c_char, len: usize);
    fn dm_gfx_texraw(serial: u64, path: Text);
    fn dm_gfx_bufsnap(key: Text, address: u64, len: usize, path: Text);
    fn dm_ctl_peek(start: usize, n: i32);
    fn dm_ctl_memdump(start: usize, len: usize, path: Text);
    fn dm_ctl_cvar_i32(off: usize, v: i32);
    fn dm_ctl_cvar_f32(off: usize, v: f32);
    fn mtl_hdr_set_requested(mode: i32);
    fn dm_gfx_texdump_next(path: Text);
    fn dm_gfx_passdump_next(n: i64);

    fn atoi(s: Text) -> i32;
    fn atol(s: Text) -> i64;
    fn atof(s: Text) -> f64;
    fn strtoull(s: Text, end: *mut *mut c_char, base: i32) -> u64;
    fn strtol(s: Text, end: *mut *mut c_char, base: i32) -> i64;
    fn strtof(s: Text, end: *mut *mut c_char) -> f32;
    fn sscanf(s: Text, format: Text, ...) -> i32;
    fn setenv(key: Text, value: Text, overwrite: i32) -> i32;
    fn atexit(handler: extern "C" fn()) -> i32;
}

macro_rules! script_log {
    ($fmt:literal $(, $arg:expr)* $(,)?) => {{
        // SAFETY: the literal specifies the promoted types supplied below.
        unsafe { dm_log($fmt.as_ptr() $(, $arg)*) }
    }}
}

fn frame() -> u64 {
    unsafe { dm_guest_frame() }
}

fn touch(position: Option<[f32; 2]>) {
    // The touch reader copies the snapshot before returning.
    unsafe {
        match position {
            Some([x, y]) => dm_touch_script(&Point { id: 0, x, y }, 1),
            None => dm_touch_script(null(), 0),
        }
    }
}

fn split(bytes: &[u8], separator: u8) -> (&[u8], Option<&[u8]>) {
    let Some(i) = bytes.iter().position(|&c| c == separator) else {
        return (bytes, None);
    };
    (&bytes[..i], Some(&bytes[i + 1..]))
}

// All text here comes from environment entries or file lines cut at the
// first NUL. Preserve non-UTF8 paths and the host libc's numeric grammar.
fn text(bytes: &[u8]) -> CString {
    CString::new(bytes).expect("NUL-free script field")
}

const NAMES: &[(u64, &str)] = &[
    (DM_BTN_A, "A"),
    (DM_BTN_B, "B"),
    (DM_BTN_X, "X"),
    (DM_BTN_Y, "Y"),
    (DM_BTN_LS, "LS"),
    (DM_BTN_RS, "RS"),
    (DM_BTN_L, "L"),
    (DM_BTN_R, "R"),
    (DM_BTN_ZL, "ZL"),
    (DM_BTN_ZR, "ZR"),
    (DM_BTN_PLUS, "Plus"),
    (DM_BTN_MINUS, "Minus"),
    (DM_BTN_LEFT, "Left"),
    (DM_BTN_UP, "Up"),
    (DM_BTN_RIGHT, "Right"),
    (DM_BTN_DOWN, "Down"),
    (DM_BTN_RSL, "SL"),
    (DM_BTN_RSR, "SR"),
    (DM_BTN_SHAKE, "Shake"),
];

#[derive(Clone, Copy, Default)]
struct Input {
    buttons: u64,
    axes: [i32; 4],
    touch: Option<[f32; 2]>,
}

impl Input {
    fn parse(keys: &[u8]) -> Self {
        let mut input = Self::default();
        let mut rest = keys;
        while !rest.is_empty() {
            let (key, next) = split(rest, b'+');
            rest = next.unwrap_or_default();
            if let Some(&(bit, _)) = NAMES
                .iter()
                .find(|(_, name)| key.eq_ignore_ascii_case(name.as_bytes()))
            {
                input.buttons |= bit;
                continue;
            }
            if let Some((&prefix, suffix)) = key.split_first() {
                let side = prefix.to_ascii_uppercase();
                if matches!(side, b'L' | b'R') {
                    let i = if side == b'L' { 0 } else { 2 };
                    if suffix.eq_ignore_ascii_case(b"Left") {
                        input.axes[i] = -DM_STICK_MAX;
                        continue;
                    }
                    if suffix.eq_ignore_ascii_case(b"Right") {
                        input.axes[i] = DM_STICK_MAX;
                        continue;
                    }
                    if suffix.eq_ignore_ascii_case(b"Up") {
                        input.axes[i + 1] = DM_STICK_MAX;
                        continue;
                    }
                    if suffix.eq_ignore_ascii_case(b"Down") {
                        input.axes[i + 1] = -DM_STICK_MAX;
                        continue;
                    }
                    if prefix == side
                        && suffix.contains(&b'/')
                        && let Some(xy) = pair(suffix, c"%f/%f")
                        && xy.iter().all(|v| v.abs() <= 1.)
                    {
                        input.axes[i..i + 2].copy_from_slice(
                            &xy.map(|v| (v * DM_STICK_MAX as f32).round_ties_even() as i32),
                        );
                        continue;
                    }
                } else if side == b'T'
                    && let Some(xy) = pair(suffix, c"%fx%f")
                {
                    input.touch = Some(xy);
                    continue;
                }
            }
            script_log!(
                c"[dm] [RED] DM_KEYS unknown key name: %s",
                text(key).as_ptr()
            );
        }
        input
    }

    fn press(self, player: i32, was_touching: bool) {
        if player == 0 && (self.touch.is_some() || was_touching) {
            touch(self.touch);
        }
        let [lx, ly, rx, ry] = self.axes;
        script_set_player(player, self.buttons, lx, ly, rx, ry);
    }

    fn release(self, player: i32) {
        script_set_player(player, 0, 0, 0, 0, 0);
        if player == 0 && self.touch.is_some() {
            touch(None);
        }
    }
}

fn pair(bytes: &[u8], format: &CStr) -> Option<[f32; 2]> {
    let (mut x, mut y) = (0f32, 0f32);
    // Both formats consume exactly two single-precision values.
    let n = unsafe { sscanf(text(bytes).as_ptr(), format.as_ptr(), &mut x, &mut y) };
    (n == 2).then_some([x, y])
}

fn timing(bytes: &[u8]) -> (bool, f64) {
    let framed = matches!(bytes.first(), Some(b'f' | b'F'));
    (framed, unsafe {
        atof(text(&bytes[usize::from(framed)..]).as_ptr())
    })
}

#[derive(Clone, Copy)]
struct Step {
    at: f64,
    hold: f64,
    frame: bool,
    frame_hold: bool,
    input: Input,
}

impl Step {
    fn end(self) -> u64 {
        let start = if self.frame { self.at as u64 } else { frame() };
        start.wrapping_add(self.hold as u64)
    }
}

const STEP_LIMIT: usize = 1 << 20;

#[derive(Default)]
struct Timeline {
    steps: Vec<Step>,
    next: usize,
    held: Option<Step>,
}

#[derive(Default)]
struct Script {
    players: [Timeline; DM_PLAYERS],
    count: usize,
}

impl Script {
    fn parse(bytes: &[u8]) -> Self {
        let mut script = Self::default();
        let mut has_frames = false;
        let mut has_seconds = false;
        let tokens = split(bytes, 0).0.split(|c| b", \t\r\n".contains(c));
        'steps: for token in tokens.filter(|t| !t.is_empty()) {
            let (player, token) = match token {
                [b'p' | b'P', p @ b'0'..=b'9', b':', rest @ ..] => {
                    if !(b'1'..=b'0' + DM_PLAYERS as u8).contains(p) {
                        script_log!(
                            c"[dm] [RED] DM_KEYS player out of range (1..%d): %s",
                            DM_PLAYERS as i32,
                            text(token).as_ptr()
                        );
                        continue;
                    }
                    ((p - b'1') as usize, rest)
                }
                _ => (0, token),
            };
            let (start, Some(spec)) = split(token, b':') else {
                script_log!(
                    c"[dm] [RED] DM_KEYS step lacks 'seconds:': %s",
                    text(token).as_ptr()
                );
                continue;
            };
            let (frame, at) = timing(start);
            let (spec, repeat) = split(spec, b'*');
            let (count, every) = repeat.map_or((1, 0.), |r| {
                let (count, interval) = split(r, b'/');
                let count = unsafe { atoi(text(count).as_ptr()) }.max(1);
                (
                    count,
                    interval.map_or(1., |v| unsafe { atof(text(v).as_ptr()) }),
                )
            });
            let (keys, duration) = split(spec, b'~');
            let (frame_hold, hold) = duration.map_or((false, 0.15), timing);
            let input = Input::parse(keys);
            let steps = &mut script.players[player].steps;
            let take = (count as usize).min(STEP_LIMIT - script.count);
            if steps.try_reserve(take).is_err() {
                script_log!(
                    c"[dm] [RED] DM_KEYS: more than %d steps, the rest is dropped",
                    STEP_LIMIT as i32
                );
                break;
            }
            for i in 0..take {
                steps.push(Step {
                    at: at + i as f64 * every,
                    hold,
                    frame,
                    frame_hold,
                    input,
                });
            }
            script.count += take;
            if take > 0 {
                has_frames |= frame;
                has_seconds |= !frame;
            }
            if take < count as usize {
                script_log!(
                    c"[dm] [RED] DM_KEYS: more than %d steps, the rest is dropped",
                    STEP_LIMIT as i32
                );
                break 'steps;
            }
        }
        // Frame numbers and seconds cannot be compared. For one clock, a
        // stable sort interleaves repeats while preserving ties in list order.
        if !(has_frames && has_seconds) {
            for timeline in &mut script.players {
                timeline.steps.sort_by(|a, b| a.at.total_cmp(&b.at));
            }
        }
        script
    }

    fn start(self) {
        if self.count == 0 {
            return;
        }
        for (p, timeline) in self.players.iter().enumerate().skip(1) {
            if !timeline.steps.is_empty() {
                dm_pad_script_player(p as i32);
            }
        }
        if self
            .players
            .iter()
            .flat_map(|t| &t.steps)
            .all(|s| s.frame && s.frame_hold)
        {
            let count = self.count;
            *REPLAY.lock().unwrap_or_else(|e| e.into_inner()) = Some(self);
            SYNC_ON.store(true, Release);
            script_log!(c"[dm] DM_KEYS: %d steps, all in frames: applied at the game's input reads of their frames", count as i32);
            return;
        }
        let start = Instant::now();
        let mut started = false;
        for (p, timeline) in self.players.into_iter().enumerate() {
            if !timeline.steps.is_empty() {
                started |= thread::Builder::new()
                    .spawn(move || timeline.play(p as i32, start))
                    .is_ok();
            }
        }
        if started {
            script_log!(c"[dm] DM_KEYS: %d steps", self.count as i32);
        }
    }
}

impl Timeline {
    // Consume every state due at this read. A zero-length press still sets
    // the edge latch. Adjacent frame holds move a finger without lifting it.
    fn sync(&mut self, player: i32, f: u64) -> bool {
        loop {
            let next = self.steps.get(self.next).copied();
            let mut touching = false;
            if let Some(previous) = self.held {
                let end = previous.end();
                if end > f {
                    return true;
                }
                if next.is_some_and(|s| s.at <= end as f64) {
                    touching = previous.input.touch.is_some();
                } else {
                    previous.input.release(player);
                    self.held = None;
                }
            }
            let Some(step) = next else { return false };
            if self.held.is_none() && step.at > f as f64 {
                return true;
            }
            step.input.press(player, touching);
            self.held = Some(step);
            self.next += 1;
        }
    }

    fn play(self, player: i32, start: Instant) {
        let mut touching = false;
        let mut released = -1i64;
        for (i, step) in self.steps.iter().enumerate() {
            // A later frame must see the release before a second press,
            // even when presentation has run ahead of this worker.
            while !(if step.frame {
                frame() as f64 >= step.at && frame() as i64 > released
            } else {
                start.elapsed().as_secs_f64() >= step.at
            }) {
                thread::sleep(Duration::from_millis(5));
            }
            let units = if step.frame { c"frame " } else { c"" };
            let duration = if step.frame_hold { c"frames" } else { c"s" };
            if player == 0 {
                script_log!(
                    c"[dm] DM_KEYS: %s%.2f press %#llx (hold %.2f %s)",
                    units.as_ptr(),
                    step.at,
                    step.input.buttons,
                    step.hold,
                    duration.as_ptr()
                );
            } else {
                script_log!(
                    c"[dm] DM_KEYS: p%d %s%.2f press %#llx (hold %.2f %s)",
                    player + 1,
                    units.as_ptr(),
                    step.at,
                    step.input.buttons,
                    step.hold,
                    duration.as_ptr()
                );
            }
            step.input.press(player, touching);
            if step.frame_hold {
                let end = step.end();
                while frame() < end {
                    thread::sleep(Duration::from_millis(5));
                }
                if self
                    .steps
                    .get(i + 1)
                    .is_some_and(|s| s.frame && s.at <= end as f64)
                {
                    touching = step.input.touch.is_some();
                    continue;
                }
            } else {
                sleep_seconds(step.hold);
            }
            touching = false;
            step.input.release(player);
            released = frame() as i64;
        }
    }
}

fn sleep_seconds(seconds: f64) {
    thread::sleep(Duration::from_micros((seconds * 1e6) as u32 as u64));
}

static SYNC_ON: AtomicBool = AtomicBool::new(false);
static REPLAY: Mutex<Option<Script>> = Mutex::new(None);

pub(super) fn keys_sync() {
    if !SYNC_ON.load(Acquire) {
        return;
    }
    let mut replay = REPLAY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(script) = replay.as_mut() {
        let f = frame();
        let mut active = false;
        for (p, timeline) in script.players.iter_mut().enumerate() {
            if !timeline.steps.is_empty() {
                active |= timeline.sync(p as i32, f);
            }
        }
        if !active {
            SYNC_ON.store(false, Relaxed);
            script_log!(
                c"[dm] DM_KEYS: the %d frame steps were played, the last let go at frame %llu",
                script.count as i32,
                f
            );
            *replay = None;
        }
    }
}

// DM_CTL is append-only. Reopen on each poll so an updated file may replace
// the original. Only consume complete lines within the host's 1100-byte buffer.
fn control(path: &OsStr, resume: bool) {
    let mut offset = if resume {
        std::fs::metadata(path).map_or(0, |m| m.len())
    } else {
        0
    };
    let mut line = Vec::with_capacity(1100);
    loop {
        if let Ok(mut file) = File::open(path)
            && file.seek(SeekFrom::Start(offset)).is_ok()
        {
            let mut reader = BufReader::new(file);
            loop {
                line.clear();
                if (&mut reader)
                    .take(1099)
                    .read_until(b'\n', &mut line)
                    .is_err()
                    || line.last() != Some(&b'\n')
                    || line.contains(&0)
                {
                    break;
                }
                offset += line.len() as u64;
                line.pop();
                let bytes = line.strip_suffix(b"\r").unwrap_or(&line);
                if !bytes.is_empty() && !bytes.starts_with(b"#") {
                    command(bytes);
                }
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn command(line: &[u8]) {
    let (name, tail) = split(line, b' ');
    let Some(bytes) = tail else {
        unsafe {
            match name {
                b"amiibo-remove" => dm_amiibo_remove(),
                b"dump" => crash_dump_now(c"DM_CTL dump".as_ptr()),
                b"restop" => dm_gfx_restop(),
                b"memtrim" => dm_gfx_memtrim(),
                _ => control_press(line),
            }
        }
        return;
    };
    let args = text(bytes);
    let arg = args.as_ptr();
    // SAFETY: argument storage outlives these synchronous calls. Numeric
    // conversions leave the cursor in this same NUL-terminated allocation.
    unsafe {
        match name {
            b"amiibo" => {
                dm_amiibo_scan(arg);
            }
            b"program" => {
                let index = atoi(arg);
                dm_log(c"[dm] DM_CTL: oe::ExecuteProgram(%d)".as_ptr(), index);
                dm_oe_execute(index, null(), 0);
            }
            b"webshot" => front_web_shot(arg),
            b"shot" => {
                dm_gfx_shot_at(1, arg);
                dm_log(
                    c"[dm] DM_CTL: screenshot of the next frame → %s".as_ptr(),
                    arg,
                );
            }
            b"texlist" => dm_gfx_texlist(atoi(arg)),
            b"addr" => {
                let address = strtoull(arg, null_mut(), 16);
                let mut note = [0; 600];
                dm_gfx_addr_note(address, note.as_mut_ptr(), note.len());
                let message = if note[0] == 0 {
                    c" nothing known".as_ptr()
                } else {
                    note.as_ptr()
                };
                dm_log(c"[dm] DM_CTL: addr %#llx:%s".as_ptr(), address, message);
            }
            b"bufsnap" => {
                let mut key = [0 as c_char; 32];
                let mut path = [0 as c_char; 512];
                let mut address = 0u64;
                let mut size = 0i64;
                if sscanf(
                    arg,
                    c"%31s %llx %lli %511s".as_ptr(),
                    key.as_mut_ptr(),
                    &mut address,
                    &mut size,
                    path.as_mut_ptr(),
                ) == 4
                {
                    dm_gfx_bufsnap(key.as_ptr(), address, size as usize, path.as_ptr());
                } else {
                    dm_log(
                        c"[dm] DM_CTL: bufsnap <shader key> <hex address> <bytes> <path>".as_ptr(),
                    );
                }
            }
            b"texraw" | b"memdump" => {
                let mut cursor = null_mut();
                let serial = name == b"texraw";
                let address = strtoull(arg, &mut cursor, if serial { 10 } else { 16 });
                let len = if serial {
                    0
                } else {
                    strtoull(cursor, &mut cursor, 0)
                };
                while *cursor == b' ' as c_char {
                    cursor = cursor.add(1);
                }
                if serial {
                    dm_gfx_texraw(address, cursor);
                } else {
                    dm_ctl_memdump(address as usize, len as usize, cursor);
                }
            }
            b"peek" | b"atrace" | b"cvari" | b"cvarf" => {
                let mut cursor = null_mut();
                let address = strtoull(arg, &mut cursor, 16);
                match name {
                    b"peek" => dm_ctl_peek(address as usize, strtol(cursor, null_mut(), 0) as i32),
                    b"atrace" => probe_atrace(address, strtoull(cursor, null_mut(), 0)),
                    b"cvari" => {
                        dm_ctl_cvar_i32(address as usize, strtol(cursor, null_mut(), 0) as i32)
                    }
                    _ => dm_ctl_cvar_f32(address as usize, strtof(cursor, null_mut())),
                }
            }
            b"env" => {
                if let (key, Some(value)) = split(bytes, b'=') {
                    if key == b"DM_HDR" {
                        let mode = match value {
                            b"1" => 1,
                            b"2" => 2,
                            _ => 0,
                        };
                        mtl_hdr_set_requested(mode);
                        dm_log(c"[dm] DM_CTL: env DM_HDR=%d".as_ptr(), mode);
                    } else {
                        let (k, v) = (text(key), text(value));
                        setenv(k.as_ptr(), v.as_ptr(), 1);
                        dm_log(c"[dm] DM_CTL: env %s=%s".as_ptr(), k.as_ptr(), v.as_ptr());
                        if key.starts_with(b"DM_IMU_") || key == b"DM_SIX_DELAY" {
                            motion::imu_env_reread();
                        }
                    }
                }
            }
            b"texdump" => {
                dm_gfx_texdump_next(arg);
                dm_log(
                    c"[dm] DM_CTL: colour targets of the next frame → %s (as DM_NVN_TEXDUMP)"
                        .as_ptr(),
                    arg,
                );
            }
            b"passdump" => {
                let n = atol(arg);
                dm_gfx_passdump_next(n);
                dm_log(
                    c"[dm] DM_CTL: passes of the next %ld frames (as DM_NVN_PASSDUMP)".as_ptr(),
                    n,
                );
            }
            b"drag" => drag(&args),
            _ => control_press(line),
        }
    }
}

fn drag(args: &CStr) {
    let (mut x0, mut y0, mut x1, mut y1, mut s) = (0f32, 0f32, 0f32, 0f32, 0.3f32);
    if unsafe {
        sscanf(
            args.as_ptr(),
            c"%f %f %f %f %f".as_ptr(),
            &mut x0,
            &mut y0,
            &mut x1,
            &mut y1,
            &mut s,
        )
    } < 4
    {
        script_log!(c"[dm] [RED] DM_CTL drag wants x0 y0 x1 y1 [seconds]");
        return;
    }
    let n = ((s / 0.008) as i32).max(2);
    script_log!(
        c"[dm] DM_CTL: drag (%.3f,%.3f) → (%.3f,%.3f) over %.2f s",
        x0 as f64,
        y0 as f64,
        x1 as f64,
        y1 as f64,
        s as f64
    );
    for i in 0..=n {
        touch(Some([
            x0 + (x1 - x0) * i as f32 / n as f32,
            y0 + (y1 - y0) * i as f32 / n as f32,
        ]));
        thread::sleep(Duration::from_micros((s * 1e6 / n as f32) as u32 as u64));
    }
    touch(None);
}

fn control_press(line: &[u8]) {
    let (keys, hold) = split(line, b'~');
    let hold = hold.map_or(0.15, |v| unsafe { atof(text(v).as_ptr()) });
    let (player, keys) = match keys {
        [b'P', digit @ b'2'..=b'8', b' ', rest @ ..] => {
            let p = (digit - b'1') as i32;
            dm_pad_script_player(p);
            (p, rest)
        }
        _ => (0, keys),
    };
    let input = Input::parse(keys);
    if player == 0 {
        script_log!(
            c"[dm] DM_CTL: press %#llx (hold %.2f s)",
            input.buttons,
            hold
        );
    } else {
        script_log!(
            c"[dm] DM_CTL: player %d press %#llx (hold %.2f s)",
            player + 1,
            input.buttons,
            hold
        );
    }
    input.press(player, false);
    sleep_seconds(hold);
    input.release(player);
}

// DM_REC stamps each state with the frame in which it was read. Within a
// frame, retain all button edges but only the last stick/touch positions.
#[derive(Clone, Copy, Default, PartialEq)]
struct Sample {
    buttons: u64,
    axes: [i32; 4],
    touch: Option<[i32; 2]>,
}

impl Sample {
    fn matches(self, other: Self) -> bool {
        self.buttons == other.buttons
            && self.axes == other.axes
            && match (self.touch, other.touch) {
                (Some([x, y]), Some([a, b])) => x.abs_diff(a) < 5 && y.abs_diff(b) < 5,
                (None, None) => true,
                _ => false,
            }
    }

    fn append(self, out: &mut String, p: usize, from: u64, to: u64) {
        if self == Self::default() {
            return;
        }
        let line = out.len();
        if p != 0 {
            let _ = write!(out, "p{}:", p + 1);
        }
        let _ = write!(out, "f{from}:");
        let keys = out.len();
        for &(bit, name) in NAMES {
            if self.buttons & bit != 0 {
                if out.len() > keys {
                    out.push('+');
                }
                out.push_str(name);
            }
        }
        for (side, &[x, y]) in ['L', 'R'].into_iter().zip(self.axes.as_chunks::<2>().0) {
            if x != 0 || y != 0 {
                if out.len() > keys {
                    out.push('+');
                }
                let max = DM_STICK_MAX as f64;
                let _ = write!(out, "{side}{:.6}/{:.6}", x as f64 / max, y as f64 / max);
            }
        }
        if let Some([x, y]) = self.touch {
            if out.len() > keys {
                out.push('+');
            }
            let _ = write!(out, "T{:.3}x{:.3}", x as f64 / 1000., y as f64 / 1000.);
        }
        let _ = writeln!(out, "~f{},", to.wrapping_sub(from));
        if out.len() - line >= 200 {
            out.truncate(line);
        }
    }
}

#[derive(Default)]
struct Track {
    current: Sample,
    from: u64,
    pending: Option<(u64, Sample)>,
}

impl Track {
    fn commit(&mut self, p: usize, buffer: &mut String) {
        if let Some((at, sample)) = self.pending.take()
            && !sample.matches(self.current)
        {
            self.current.append(buffer, p, self.from, at);
            self.from = at;
            self.current = sample;
        }
    }
}

#[derive(Default)]
struct Recording {
    tracks: [Track; DM_PLAYERS],
    buffer: String,
    finger: Option<[f32; 2]>,
    edge: Option<[f32; 2]>,
}

static REC_ON: AtomicBool = AtomicBool::new(false);
static RECORD: LazyLock<Mutex<Recording>> = LazyLock::new(Mutex::default);
static OUTPUT: Mutex<Option<File>> = Mutex::new(None);

pub(super) fn rec_read(p: usize, buttons: u64, axes: [i32; 4]) {
    if !REC_ON.load(Relaxed) || p >= DM_PLAYERS {
        return;
    }
    // Only physical player one's own pad or keyboard can record a shake.
    let shake = if p == 0 {
        (KEYBOARD.buttons.load(SeqCst) | PAD[0].buttons.load(SeqCst)) & DM_BTN_SHAKE
    } else {
        0
    };
    let buttons = (buttons & (0xffff | DM_BTN_RSL | DM_BTN_RSR)) | shake;
    let mut state = RECORD.lock().unwrap_or_else(|e| e.into_inner());
    let f = frame();
    let mut sample = Sample {
        buttons,
        axes: axes.map(|v| v.clamp(-DM_STICK_MAX, DM_STICK_MAX)),
        touch: None,
    };
    if p == 0 {
        sample.touch = state
            .finger
            .or(state.edge.take())
            .map(|xy| xy.map(|v| (v * 1000.).round_ties_even() as i32));
    }
    let Recording { tracks, buffer, .. } = &mut *state;
    let track = &mut tracks[p];
    if let Some((at, previous)) = track.pending {
        if f != at {
            track.commit(p, buffer);
        } else {
            sample.buttons |= previous.buttons;
        }
    }
    track.pending = Some((f, sample));
}

unsafe extern "C" fn rec_touch(points: *const Point, n: i32) {
    let mut state = RECORD.lock().unwrap_or_else(|e| e.into_inner());
    if n > 0 && !points.is_null() {
        // SAFETY: the observer receives the physical snapshot from dm_touch_set.
        let point = unsafe { points.read_unaligned() };
        state.finger = Some([point.x, point.y]);
        state.edge = state.finger;
    } else {
        state.finger = None;
    }
}

fn flush() {
    // Serialize timed and final flushes, keeping file I/O off input threads.
    let mut output = OUTPUT.lock().unwrap_or_else(|e| e.into_inner());
    let buffer = std::mem::take(&mut RECORD.lock().unwrap_or_else(|e| e.into_inner()).buffer);
    if !buffer.is_empty()
        && let Some(file) = output.as_mut()
    {
        let _ = file.write_all(buffer.as_bytes());
        let _ = file.flush();
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_rec_finish() {
    if !REC_ON.load(SeqCst) {
        return;
    }
    {
        let mut state = RECORD.lock().unwrap_or_else(|e| e.into_inner());
        let Recording { tracks, buffer, .. } = &mut *state;
        let now = frame();
        for (p, track) in tracks.iter_mut().enumerate() {
            let end = track
                .pending
                .map_or(now, |(at, _)| now.max(at.wrapping_add(1)));
            track.commit(p, buffer);
            track.current.append(buffer, p, track.from, end);
            track.current = Sample::default();
            track.from = end;
        }
    }
    flush();
}

fn record(path: &OsStr) {
    let name = text(path.as_bytes());
    let Ok(file) = File::create(path) else {
        script_log!(c"[dm] [RED] DM_REC: cannot write %s", name.as_ptr());
        return;
    };
    *OUTPUT.lock().unwrap_or_else(|e| e.into_inner()) = Some(file);
    *RECORD.lock().unwrap_or_else(|e| e.into_inner()) = Recording::default();
    // dm_touch_set loads this process-lifetime callback after applying the
    // physical input. Scripted touches deliberately bypass the observer.
    unsafe { dm_touch_observer.store(rec_touch as *mut c_void, SeqCst) };
    REC_ON.store(true, SeqCst);
    let _ = thread::Builder::new().spawn(|| {
        loop {
            thread::sleep(Duration::from_millis(250));
            flush();
        }
    });
    unsafe { atexit(dm_rec_finish) };
    script_log!(
        c"[dm] DM_REC: recording input to %s as DM_KEYS steps in presented frames",
        name.as_ptr()
    );
}

#[unsafe(no_mangle)]
extern "C" fn hid_keys_init() {
    if std::env::var_os("DM_STICK_MOTION").is_some_and(|s| s == "1") {
        motion::dm_stick_motion_set(1);
    }
    if let Some(path) = std::env::var_os("DM_CTL").filter(|p| !p.is_empty()) {
        let name = text(path.as_bytes());
        let resume = std::env::var_os("DM_PREV_PROGRAM").is_some()
            || std::env::var_os("DM_RELAUNCH").is_some();
        if thread::Builder::new()
            .spawn(move || control(&path, resume))
            .is_ok()
        {
            script_log!(
                c"[dm] DM_CTL: reading key presses and screenshot requests from %s",
                name.as_ptr()
            );
        }
    }
    if let Some(path) = std::env::var_os("DM_REC").filter(|p| !p.is_empty()) {
        record(&path);
    }
    let Some(keys) = std::env::var_os("DM_KEYS").filter(|s| !s.is_empty()) else {
        return;
    };
    if let Some(path) = keys.as_bytes().strip_prefix(b"@") {
        match std::fs::read(OsStr::from_bytes(path)) {
            Ok(bytes) => Script::parse(&bytes).start(),
            Err(_) => script_log!(c"[dm] [RED] DM_KEYS: cannot read %s", text(path).as_ptr()),
        }
    } else {
        Script::parse(keys.as_bytes()).start();
    }
}
