// SPDX-License-Identifier: MIT
//! Exercise the texture resolver with the real NVN format and layout tables.
#![allow(dead_code)]
#[path = "../formats.rs"]
mod formats;
#[path = "../layout.rs"]
mod layout;
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[path = "../metal_library.rs"]
mod metal_library;
#[cfg(resolve_port)]
#[path = "../metal_m2_resolve.rs"]
mod metal_m2_resolve;
#[path = "../metal_tiles.rs"]
mod metal_tiles;
#[path = "../texture.rs"]
mod texture;

unsafe extern "C" {
    fn trace_format(value:u32)->u64;
    fn trace_device() -> i32;
    fn trace_texture(seed:u32,round:u32)->u64;
    fn trace_family(seed:u32,index:u32)->u64;
    fn trace_pair(round:u32)->u64;
}
fn main(){
    for format in 0..512 {
        println!("format {format} {:x}",unsafe{trace_format(format)});
    }
    if unsafe{trace_device()}==0{
        eprintln!("No Metal device, GPU-specific texture cases skipped");
        return;
    }
    let mut state=0x51a9f607u32;
    for index in 0..2048 {
        state^=state<<13;
        state^=state>>17;
        state^=state<<5;
        println!("texture {index} {:x}",unsafe{trace_texture(state,index)});
    }
    for index in 0..256 {
        state=state.wrapping_mul(1664525).wrapping_add(1013904223);
        println!("family {index} {:x}",unsafe{trace_family(state,index)});
    }
    for index in 0..224{
        println!("pair {index} {:x}",unsafe{trace_pair(index)});
    }
}
