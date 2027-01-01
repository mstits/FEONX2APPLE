// SPDX-License-Identifier: MIT
//! Image descriptor selection from Ryujinx.Graphics.Shader/StructuredIr/ShaderProperties.cs.
//! Copyright (c) Ryujinx Team and Contributors and nxnative contributors.

// TextureFormat.cs ordinals, checked by the installer.
const UNKNOWN: i32 = 0;
const R32_UINT: i32 = 11;
const R32_SINT: i32 = 12;
const RGBA8_UNORM: i32 = 25;

// ShaderProperties.Access. Use integers for the input to accept any ABI bit pattern.
const LOAD: i32 = 0;
const FORMATTED_LOAD: i32 = 1;
const ATOMIC: i32 = 2;
const STRICT_ATOMIC: i32 = 3;

#[repr(i32)]
pub(crate) enum Diagnostic {
    None,
    Unknown,
    Unsupported,
    Reject,
}

#[repr(C)]
pub struct Selection {
    pub(crate) format: i32,
    pub(crate) diagnostic: Diagnostic,
}

/// The formatted-load extension allows an untyped image but never an untyped
/// atomic. A strict atomic must fail before any fallback is logged or used.
#[unsafe(no_mangle)]
pub extern "C" fn feo_ryu_ir_formats(format: i32, access: i32) -> Selection {
    let (format, diagnostic) = match (access, format) {
        (FORMATTED_LOAD, _) => (UNKNOWN, Diagnostic::None),
        (LOAD, UNKNOWN) => (RGBA8_UNORM, Diagnostic::Unknown),
        (LOAD, _) | (ATOMIC | STRICT_ATOMIC, R32_UINT | R32_SINT) => (format, Diagnostic::None),
        (ATOMIC, _) => (R32_SINT, Diagnostic::Unsupported),
        _ => (format, Diagnostic::Reject),
    };
    Selection { format, diagnostic }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_and_diagnostic_abi() {
        assert_eq!(size_of::<Selection>(), 8);
        assert_eq!(std::mem::offset_of!(Selection, diagnostic), 4);
        let select = |format, access| {
            let result = feo_ryu_ir_formats(format, access);
            (result.format, result.diagnostic as i32)
        };

        // All declared descriptors and out-of-range values on both sides of
        // the enum. Plain loads only substitute the exact Unknown sentinel.
        for format in (-16..=64).chain([i32::MIN, i32::MAX]) {
            assert_eq!(select(format, 1), (0, 0));
            if format == 0 {
                assert_eq!(select(format, 0), (25, 1));
            } else {
                assert_eq!(select(format, 0), (format, 0));
            }
            if [11, 12].contains(&format) {
                assert_eq!(select(format, 2), (format, 0));
                assert_eq!(select(format, 3), (format, 0));
            } else {
                assert_eq!(select(format, 2), (12, 2));
                assert_eq!(select(format, 3), (format, 3));
            }
            assert_eq!(select(format, -1), (format, 3));
        }
    }
}
