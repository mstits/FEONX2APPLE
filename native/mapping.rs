//! Keyboard and controller routing. Parsing is allocation-free and uses byte
//! slices so even malformed, non-UTF8 environment entries can be skipped.
//! Subsequent events only inspect numeric codes and compact bitsets.

use core::ffi::{CStr, c_char};

const KEYS: usize = 128;
const BUTTONS: usize = 16;
const SOURCES: usize = 27;
const GL: u64 = 1 << 61;
const GR: u64 = 1 << 62;
const STANDARD: u64 = 0xffff;
type KeyMap = [i8; KEYS];
type PadMap = [i8; SOURCES];
type Report = Option<unsafe extern "C" fn(*const c_char, usize)>;

#[repr(C)]
pub struct KeyState {
    pressed: [u8; KEYS],
    pub(crate) held: u32,
}

const COMMON: [&[u8]; BUTTONS] = [
    b"A", b"B", b"X", b"Y", b"LS", b"RS", b"L", b"R", b"ZL", b"ZR", b"Plus", b"Minus", b"Left",
    b"Up", b"Right", b"Down",
];
const EXTRA_KEY: [&[u8]; 11] = [
    b"LUp", b"LDown", b"LLeft", b"LRight", b"RUp", b"RDown", b"RLeft", b"RRight", b"SL", b"SR",
    b"Shake",
];
const EXTRA_PAD: [&[u8]; 11] = [
    b"GL",
    b"GR",
    b"Paddle1",
    b"Paddle2",
    b"Paddle3",
    b"Paddle4",
    b"BackL",
    b"BackR",
    b"BackL2",
    b"BackR2",
    b"Touchpad",
];

#[unsafe(no_mangle)]
pub extern "C" fn key_code_modifier(code: u32) -> i32 {
    i32::from((54..=63).contains(&code))
}

#[unsafe(no_mangle)]
pub extern "C" fn key_code_bindable(code: u32) -> i32 {
    i32::from(code < 128 && !matches!(code, 54 | 55 | 57 | 63))
}

// Device-specific left/right bits win. Synthetic events may supply only a
// shared Shift, Control or Option flag.
#[unsafe(no_mangle)]
pub extern "C" fn key_modifier_down(code: u32, flags: u64) -> i32 {
    let (sides, side, shared) = match code {
        56 | 60 => (0x6, if code == 56 { 0x2 } else { 0x4 }, 0x20000),
        59 | 62 => (0x2001, if code == 59 { 0x1 } else { 0x2000 }, 0x40000),
        58 | 61 => (0x60, if code == 58 { 0x20 } else { 0x40 }, 0x80000),
        _ => return 0,
    };
    i32::from(flags & (if flags & sides != 0 { side } else { shared }) != 0)
}

/// # Safety
/// out must point to writable space for all 128 key entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn key_map_default(out: *mut KeyMap) {
    let mut map = [-1; KEYS];
    for (f, code) in [
        38, 40, 32, 34, 3, 5, 12, 14, 6, 8, 36, 48, 123, 126, 124, 125, 13, 1, 0, 2,
    ]
    .into_iter()
    .enumerate()
    {
        map[code] = f as i8;
    }
    map[33] = 24;
    map[30] = 25;
    map[49] = 26;
    if !out.is_null() {
        unsafe { out.write(map) }
    }
}

/// # Safety
/// out must point to writable space for all 27 pad entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pad_map_default(out: *mut PadMap) {
    let mut map = [-1; SOURCES];
    for (source, destination) in map.iter_mut().take(BUTTONS).enumerate() {
        *destination = source as i8;
    }
    if !out.is_null() {
        unsafe { out.write(map) }
    }
}

fn assign_key(map: &mut KeyMap, source: usize, value: &[u8]) -> bool {
    let mut code = 0u32;
    let remove = value.eq_ignore_ascii_case(b"none");
    if !remove {
        if !(1..=3).contains(&value.len()) {
            return false;
        }
        for &b in value {
            if !b.is_ascii_digit() {
                return false;
            }
            code = code * 10 + u32::from(b - b'0');
        }
        if key_code_bindable(code) == 0 {
            return false;
        }
    }
    for entry in map.iter_mut() {
        if *entry == source as i8 {
            *entry = -1
        }
    }
    if !remove {
        map[code as usize] = source as i8;
    }
    true
}

fn assign_pad(map: &mut PadMap, source: usize, value: &[u8]) -> bool {
    map[source] = if value.eq_ignore_ascii_case(b"none") {
        -1
    } else if value.eq_ignore_ascii_case(b"shake") {
        63
    } else if let Some(target) = COMMON.iter().position(|s| s.eq_ignore_ascii_case(value)) {
        target as i8
    } else {
        return false;
    };
    true
}

unsafe fn parse(
    spec: *const c_char,
    pad: bool,
    report: Report,
    mut assign: impl FnMut(usize, &[u8]) -> bool,
) -> i32 {
    if spec.is_null() {
        return 0;
    }
    // The host passes NUL-terminated, read-only environment strings. A final
    // comma terminates the last token, while interior empty tokens are errors.
    let bytes = unsafe { CStr::from_ptr(spec) }.to_bytes();
    if bytes.is_empty() {
        return 0;
    }
    let extra = if pad { &EXTRA_PAD } else { &EXTRA_KEY };
    let mut bad = 0i32;
    for token in bytes
        .strip_suffix(b",")
        .unwrap_or(bytes)
        .split(|&b| b == b',')
    {
        if let Some(eq) = token.iter().position(|&b| b == b'=')
            && let Some(id) = COMMON
                .iter()
                .chain(extra)
                .position(|s| s.eq_ignore_ascii_case(&token[..eq]))
            && assign(id, &token[eq + 1..])
        {
            continue;
        }
        bad = bad.saturating_add(1);
        if let Some(warn) = report {
            unsafe { warn(token.as_ptr().cast(), token.len()) }
        }
    }
    bad
}

/// # Safety
/// The host supplies an initialized, exclusive key map, a NUL-terminated
/// spec (or null) and an optional synchronous, non-retaining warning hook.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_parse_keys(
    map: *mut KeyMap,
    spec: *const c_char,
    report: Report,
) -> i32 {
    let Some(map) = (unsafe { map.as_mut() }) else {
        return 1;
    };
    unsafe { parse(spec, false, report, |f, value| assign_key(map, f, value)) }
}

/// # Safety
/// Same contract as feo_parse_keys, with a 27-entry controller map.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_parse_pad(
    map: *mut PadMap,
    spec: *const c_char,
    report: Report,
) -> i32 {
    let Some(map) = (unsafe { map.as_mut() }) else {
        return 1;
    };
    unsafe { parse(spec, true, report, |f, value| assign_pad(map, f, value)) }
}

/// # Safety
/// spec must be a readable NUL-terminated string or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn input_map_valid(spec: *const c_char, pad: i32) -> i32 {
    unsafe {
        if spec.is_null() || spec.read() == 0 {
            return 0;
        }
        // Validity never depends on existing assignments.
        let bad = if pad != 0 {
            feo_parse_pad(&mut [-1; SOURCES], spec, None)
        } else {
            feo_parse_keys(&mut [-1; KEYS], spec, None)
        };
        i32::from(bad == 0)
    }
}

/// # Safety
/// map points to a complete initialized key map.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn key_map_fn(map: *const KeyMap, code: u32) -> i32 {
    unsafe { map.as_ref() }
        .and_then(|m| m.get(code as usize))
        .copied()
        .map_or(-1, i32::from)
}

/// # Safety
/// out must point to writable storage for a complete key state.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn key_state_clear(out: *mut KeyState) {
    if !out.is_null() {
        unsafe { out.write_bytes(0, 1) }
    }
}

/// # Safety
/// State is exclusively owned by the event loop and initialized with
/// key_state_clear. The initialized key map must not alias the state.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn key_state_event(
    state: *mut KeyState,
    map: *const KeyMap,
    code: u32,
    down: i32,
    shift: i32,
) -> i32 {
    let Some(s) = (unsafe { state.as_mut() }) else {
        return 0;
    };
    let Some(&pressed) = s.pressed.get(code as usize) else {
        return 0;
    };
    let index = code as usize;
    if down != 0 {
        if pressed != 0 {
            return 0;
        }
        let f = unsafe { key_map_fn(map, code) };
        let f = match (shift != 0, code, f) {
            (true, 123, 12) => 22,
            (true, 126, 13) => 20,
            (true, 124, 14) => 23,
            (true, 125, 15) => 21,
            _ => f,
        };
        if !(0..27).contains(&f) {
            return 0;
        }
        s.pressed[index] = f as u8 + 1;
        s.held |= 1 << f;
    } else {
        if !(1..=27).contains(&pressed) {
            return 0;
        }
        s.pressed[index] = 0;
        // A shifted arrow and an explicit key may both hold one direction.
        if !s.pressed.contains(&pressed) {
            s.held &= !(1 << (pressed - 1));
        }
    }
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn key_state_buttons(held: u32) -> u64 {
    let h = u64::from(held);
    (h & STANDARD) | ((h & (3 << 24)) << 2) | ((h & (1 << 26)) << 37)
}

/// # Safety
/// Each non-null destination must point to a writable i32.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn key_state_sticks(
    held: u32,
    lx: *mut i32,
    ly: *mut i32,
    rx: *mut i32,
    ry: *mut i32,
) {
    let bit = |n: u32| ((held >> n) & 1) as i32;
    for (out, plus, minus) in [(lx, 19, 18), (ly, 16, 17), (rx, 23, 22), (ry, 20, 21)] {
        if !out.is_null() {
            unsafe { out.write((bit(plus) - bit(minus)) * 32767) }
        }
    }
}

#[inline(always)]
fn target(map: &PadMap, source: usize) -> u64 {
    1u64.checked_shl(map[source] as u32).unwrap_or(0)
}

/// # Safety
/// map points to an initialized controller map.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pad_map_target(map: *const PadMap, source: i32) -> u64 {
    if map.is_null() || source as usize >= SOURCES {
        return 0;
    }
    target(unsafe { &*map }, source as usize)
}

#[inline(always)]
fn back(map: &PadMap, buttons: u64) -> u64 {
    let mut out = buttons & !(GL | GR);
    if buttons & GL != 0 {
        out |= target(map, 16)
    }
    if buttons & GR != 0 {
        out |= target(map, 17)
    }
    out
}

/// # Safety
/// map points to an initialized controller map.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pad_map_apply_back(map: *const PadMap, buttons: u64) -> u64 {
    unsafe { map.as_ref() }.map_or(0, |m| back(m, buttons))
}

/// # Safety
/// map points to an initialized controller map.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pad_map_apply(map: *const PadMap, buttons: u64) -> u64 {
    let Some(m) = (unsafe { map.as_ref() }) else {
        return 0;
    };
    let mut out = back(m, buttons & !STANDARD);
    // Typical idle input visits no entries. A single press visits only its
    // source, even when a binding sends the button to another mapped source.
    let mut pressed = buttons & STANDARD;
    while pressed != 0 {
        out |= target(m, pressed.trailing_zeros() as usize);
        pressed &= pressed - 1;
    }
    out
}

/// # Safety
/// map points to an initialized controller map.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pad_map_is_default(map: *const PadMap) -> i32 {
    let Some(m) = (unsafe { map.as_ref() }) else {
        return 0;
    };
    i32::from(
        m.iter()
            .enumerate()
            .all(|(i, &b)| if i < BUTTONS { b == i as i8 } else { b < 0 }),
    )
}
