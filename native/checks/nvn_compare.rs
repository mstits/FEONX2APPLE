// SPDX-License-Identifier: MIT
//! Shared opaque allocations, input sequence and FFI bindings for the NVN checks.

// Full-size SDK allocations include the reserved suffix. These buffers stay
// fully initialized so comparisons after every setter cover the suffix too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C, align(8))]
pub struct Object<const N: usize>(pub [u8; N]);
pub type Device = Object<0x3000>;

pub struct Random(pub u32);

impl Random {
    pub fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        self.0
    }
}

// Link to the actual exported entry points. The C half checks the extracted
// signatures against the pinned SDK's NVNT_* declarations when available.
macro_rules! api {
    ($prefix:literal; $($name:ident($($arg:ty),*) $(-> $ret:ty)?;)+) => {
        pub(crate) mod pinned {
            use super::*;
            unsafe extern "C" {
                $(#[link_name = concat!("ref_", $prefix, stringify!($name))]
                pub fn $name($(_: $arg),*) $(-> $ret)?;)+
            }
        }
        pub(crate) mod host {
            use super::*;
            unsafe extern "C" {
                $(#[link_name = concat!("h_", $prefix, stringify!($name))]
                pub fn $name($(_: $arg),*) $(-> $ret)?;)+
            }
        }
    };
}
pub(crate) use api;
