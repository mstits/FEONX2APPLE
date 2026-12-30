//! Mac display selection, drawable scaling, compositing and Metal 4 queue policy.
//! No display mode changes or drawable allocations from this module.
use core::ffi::{CStr, c_char};
use core::slice;
#[repr(C)]
struct Screen {
    id: u32,
    name: *const c_char,
}
// The host supplies borrowed, NUL-terminated names and environment strings.
unsafe fn bytes<'a>(s: *const c_char) -> &'a [u8] {
    if s.is_null() {
        b""
    } else {
        unsafe { CStr::from_ptr(s) }.to_bytes()
    }
}
unsafe extern "C" {
    fn atoi(s: *const c_char) -> i32;
}
#[unsafe(no_mangle)]
extern "C" fn front_mac_drawable_scale(
    full: i32,
    hidpi: i32,
    w: f64,
    h: f64,
    nw: f64,
    nh: f64,
) -> f64 {
    if full == 0 || hidpi == 0 || ![w, h, nw, nh].iter().all(|&v| v > 0.0 && v.is_finite()) {
        return 1.;
    }
    (nw / w).min(nh / h).min(1.)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn front_mac_composited_mode(s: *const c_char) -> i32 {
    match unsafe { bytes(s) } {
        b"0" => -1,
        b"" | b"auto" => 0,
        _ => i32::from(unsafe { atoi(s) } != 0),
    }
}
#[unsafe(no_mangle)]
extern "C" fn front_mac_layer_opaque(mode: i32, full: i32, mirrored: i32) -> i32 {
    match mode {
        1 => 0,
        -1 => 1,
        _ => i32::from(full == 0 || mirrored == 0),
    }
}
#[unsafe(no_mangle)]
extern "C" fn front_mac_layer_opaque_why(mode: i32, full: i32, mirror: i32) -> *const c_char {
    match mode {
        1 => c"DM_MAC_COMPOSITED=1",
        -1 => c"DM_MAC_COMPOSITED=0",
        _ if full == 0 => c"window",
        _ if mirror != 0 => c"fullscreen on a mirrored display",
        _ => c"fullscreen on an unmirrored display",
    }
    .as_ptr()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn front_mac_screen_match_mode(s: *const c_char) -> i32 {
    match unsafe { bytes(s) } {
        b"0" => 0,
        b"1" => 1,
        _ => 2,
    }
}
#[unsafe(no_mangle)]
extern "C" fn front_mac_keep_vrr(mode: i32, vrr: i32, want: i32, hz: i32, link: i32) -> i32 {
    i32::from(mode == 2 && vrr != 0 && (1..=60).contains(&want) && hz < 120 && link != 0)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn front_mac_window_top(s: *const c_char) -> i32 {
    match unsafe { bytes(s) } {
        b"spaces" => 2,
        b"" => 0,
        _ => i32::from(unsafe { atoi(s) } != 0),
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn front_mac_want_fullscreen(s: *const c_char, top: i32) -> i32 {
    i32::from(top != 2 && !s.is_null() && unsafe { bytes(s) } != b"0")
}
#[unsafe(no_mangle)]
unsafe extern "C" fn front_mac_present_queue_mode(s: *const c_char, mac: i32) -> i32 {
    match unsafe { bytes(s) } {
        b"auto" => -1,
        b"0" => 0,
        [b'a', b'b', ..] => 2,
        v if !v.is_empty() && unsafe { atoi(s) } != 0 => 1,
        _ => -i32::from(mac != 0),
    }
}
#[unsafe(no_mangle)]
extern "C" fn front_mac_present_queue_want(
    mode: i32,
    mac: i32,
    full: i32,
    builtin: i32,
    opaque: i32,
    external: i32,
    ab: i32,
) -> i32 {
    // External producers already submit on a separate queue. Avoid a second
    // three-surface ring when the compositor owns presentation.
    i32::from(
        external == 0
            && match mode {
                0 => false,
                1 => true,
                -1 => mac != 0 && full != 0 && builtin == 0 && opaque != 0,
                _ => ab != 0,
            },
    )
}
fn numeric(s: &[u8]) -> Option<Result<u32, ()>> {
    if s.is_empty() || !s.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(
        s.iter()
            .try_fold(0u32, |v, &c| {
                v.checked_mul(10)?.checked_add(u32::from(c - b'0'))
            })
            .ok_or(()),
    )
}
#[unsafe(no_mangle)]
unsafe extern "C" fn front_mac_pick_screen(
    s: *const c_char,
    screens: *const Screen,
    count: i32,
) -> i32 {
    let query = unsafe { bytes(s) };
    if query.is_empty() || screens.is_null() || count <= 0 {
        return -1;
    }
    // SAFETY: count is the number of live records from NSScreen.
    let screens = unsafe { slice::from_raw_parts(screens, count as usize) };
    if let Some(id) = numeric(query) {
        return match id {
            Ok(n) if n != 0 => screens
                .iter()
                .position(|v| v.id == n)
                .map_or(-1, |i| i as i32),
            _ => -1,
        };
    }
    if let Some(ordinal) = query.strip_prefix(b"#").and_then(numeric) {
        return ordinal
            .ok()
            .filter(|&n| n < count as u32)
            .map_or(-1, |n| n as i32);
    }
    screens
        .iter()
        .position(|screen| {
            unsafe { bytes(screen.name) }
                .windows(query.len())
                .any(|v| v.eq_ignore_ascii_case(query))
        })
        .map_or(-1, |i| i as i32)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn display_matrix() {
        for i in 0..200 {
            let full = i & 1;
            let builtin = (i >> 1) & 1;
            let mirrored = (i >> 2) & 1;
            let external = (i >> 3) & 1;
            let opaque = front_mac_layer_opaque(0, full, mirrored);
            assert_eq!(
                front_mac_present_queue_want(-1, 1, full, builtin, opaque, external, 0),
                i32::from(i % 16 == 1)
            );
            assert_eq!(front_mac_keep_vrr(2, 1, 60, i, 1), i32::from(i < 120));
            assert!((0.0..=1.0).contains(&front_mac_drawable_scale(
                1,
                1,
                1920. + i as f64,
                1080.,
                1920.,
                1080.
            )));
        }
    }
}
