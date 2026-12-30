//! Common deterministic inputs and paired ABI declarations for the standalone checks.
pub struct Rng(pub u32);

impl Rng {
    pub fn word(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
}

// Both sides must use the same parameter types. Clang prefixes the reference
// objects at preprocessing time. The Rust library exports the ordinary C ABI.
macro_rules! paired {
    ($(fn $name:ident($($param:ident: $ty:ty),*) $(-> $ret:ty)?;)+) => {
        mod reference {
            use super::*;
            unsafe extern "C" {
                $(#[link_name = concat!("ref_", stringify!($name))]
                pub fn $name($($param: $ty),*) $(-> $ret)?;)+
            }
        }
        mod native {
            use super::*;
            unsafe extern "C" {
                $(pub fn $name($($param: $ty),*) $(-> $ret)?;)+
            }
        }
    }
}
pub(crate) use paired;
