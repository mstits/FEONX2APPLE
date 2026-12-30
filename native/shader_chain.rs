//! The Metal renderer uses the pinned translation-chain tag to select a
//! compatible shader library directory. The installer checks the hex format.
use std::ffi::c_char;

#[unsafe(no_mangle)]
extern "C" fn dm_sh_chain() -> *const c_char {
    concat!(env!("FEO_SHADER_CHAIN"), "\0").as_ptr().cast()
}
