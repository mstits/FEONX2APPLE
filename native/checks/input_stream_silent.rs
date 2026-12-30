// SPDX-License-Identifier: MIT
//! Only the in-memory buffer and surround callbacks from t_audio.c are
//! linked. Its live output tests and executable entry point are excluded.
use std::{ffi::c_void, ptr};
unsafe extern "C" {
    fn test_buffer_layout() -> i32;
    fn test_surround_output() -> i32;
    fn dm_audio_input_available() -> i32;
    fn dm_audio_input_open(fmt: i32, channels: i32, rate: i32, frames: i32) -> *mut c_void;
    fn dm_audio_input_open_muted(fmt: i32, channels: i32, rate: i32, frames: i32) -> *mut c_void;
    fn dm_audio_input_start(stream: *mut c_void) -> i32;
    fn dm_audio_input_read(stream: *mut c_void, data: *mut i16, frames: i32) -> i32;
    fn dm_audio_input_process(planes: *const *const f32, channels: i32, frames: u32, rate: f64);
    fn dm_audio_input_close(stream: *mut c_void);
}
fn main() {
    let input = [0.25f32; 32];
    let plane = input.as_ptr();
    for _ in 0..200 {
        unsafe {
            assert_eq!(test_buffer_layout(), 0);
            assert_eq!(test_surround_output(), 0);
            assert_eq!(dm_audio_input_available(), 0);
            assert_eq!(dm_audio_input_open(2, 1, 48000, 32), ptr::null_mut());
            let stream = dm_audio_input_open_muted(2, 1, 48000, 32);
            assert!(!stream.is_null());
            assert_eq!(dm_audio_input_start(stream), 0);
            dm_audio_input_process(&plane, 1, 32, 48000.);
            let mut out = [42; 34];
            assert_eq!(dm_audio_input_read(stream, out[1..].as_mut_ptr(), 33), 0);
            assert_eq!(out[1..33], [0; 32]);
            assert_eq!((out[0], out[33]), (42, 42));
            dm_audio_input_close(stream);
        }
    }
}
