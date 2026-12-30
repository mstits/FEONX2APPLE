// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Direct AAPCS64-compatible imports. The resolver reads a dense array
//! of two pointers and dispatches straight to libSystem.
use core::ffi::{c_char, c_int, c_long, c_ulong, c_void};

#[repr(C)]
struct Entry {
    name: *const c_char,
    function: *const c_void,
}
// SAFETY: Both pointers refer to immutable static strings or executable text.
unsafe impl Sync for Entry {}
const _: () = assert!(size_of::<Entry>() == 16 && align_of::<Entry>() == 8);

type Text = *const c_char;
type Buffer = *mut c_char;

macro_rules! imports {
    ($($symbol:ident($($arg:ty),*) -> $result:ty;)*) => {
        unsafe extern "C" {
            $(fn $symbol($(_: $arg),*) -> $result;)*
        }

        #[unsafe(link_section = "__DATA,swhle")]
        #[unsafe(no_mangle)]
        static feo_libc_services: [Entry; 63] = [
            $(Entry {
                name: concat!(stringify!($symbol), "\0").as_ptr().cast(),
                function: $symbol as *const c_void,
            },)*
            // The guest SDK uses UTC even for its local-time functions.
            Entry { name: c"mktime".as_ptr(), function: timegm as *const c_void },
            Entry { name: c"localtime_r".as_ptr(), function: gmtime_r as *const c_void },
        ];
    };
}

imports! {
    memcpy(*mut c_void, *const c_void, usize) -> *mut c_void;
    memset(*mut c_void, c_int, usize) -> *mut c_void;
    memmove(*mut c_void, *const c_void, usize) -> *mut c_void;
    memcmp(*const c_void, *const c_void, usize) -> c_int;
    memchr(*const c_void, c_int, usize) -> *mut c_void;
    strlen(Text) -> usize;
    strnlen(Text, usize) -> usize;
    strcmp(Text, Text) -> c_int;
    strncmp(Text, Text, usize) -> c_int;
    strcpy(Buffer, Text) -> Buffer;
    strncpy(Buffer, Text, usize) -> Buffer;
    strcat(Buffer, Text) -> Buffer;
    strncat(Buffer, Text, usize) -> Buffer;
    strchr(Text, c_int) -> Buffer;
    strrchr(Text, c_int) -> Buffer;
    strstr(Text, Text) -> Buffer;
    strspn(Text, Text) -> usize;
    strcspn(Text, Text) -> usize;
    strpbrk(Text, Text) -> Buffer;
    strcasecmp(Text, Text) -> c_int;
    strncasecmp(Text, Text, usize) -> c_int;
    atoi(Text) -> c_int;
    atof(Text) -> f64;
    strtol(Text, *mut Buffer, c_int) -> c_long;
    strtoul(Text, *mut Buffer, c_int) -> c_ulong;
    strtoll(Text, *mut Buffer, c_int) -> i64;
    strtoull(Text, *mut Buffer, c_int) -> u64;
    strtod(Text, *mut Buffer) -> f64;
    strtof(Text, *mut Buffer) -> f32;
    sqrtf(f32) -> f32;
    cbrtf(f32) -> f32;
    expf(f32) -> f32;
    acosf(f32) -> f32;
    cosf(f32) -> f32;
    sinf(f32) -> f32;
    atan2f(f32, f32) -> f32;
    fmodf(f32, f32) -> f32;
    cos(f64) -> f64;
    sin(f64) -> f64;
    powf(f32, f32) -> f32;
    atanf(f32) -> f32;
    tanf(f32) -> f32;
    asinf(f32) -> f32;
    log10(f64) -> f64;
    pow(f64, f64) -> f64;
    logf(f32) -> f32;
    ldexpf(f32, c_int) -> f32;
    log10f(f32) -> f32;
    log(f64) -> f64;
    ldexp(f64, c_int) -> f64;
    frexp(f64, *mut c_int) -> f64;
    atan2(f64, f64) -> f64;
    modff(f32, *mut f32) -> f32;
    exp2f(f32) -> f32;
    exp2(f64) -> f64;
    log2f(f32) -> f32;
    log2(f64) -> f64;
    lroundf(f32) -> c_long;
    timegm(*mut c_void) -> i64;
    gmtime_r(*const i64, *mut c_void) -> *mut c_void;
    strftime(Buffer, usize, Text, *const c_void) -> usize;
}
