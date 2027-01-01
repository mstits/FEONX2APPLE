//! Keep XNB's public entry point, error types and shared LZ4 fallback.
//! LZX framing, state and output stay in a single native call.
use crate::shader_split::section;
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "# MonoGame's compressed XNB",
        "    if d[5] & 0x40:",
        r#"def xnb_decompress(d, first_block=False):
    if len(d) >= 14 and d[5] & 0x80:
        try:
            return _scan_data('lzx', d, first_block=bool(first_block))[1]
        except ValueError as e:
            if str(e) == 'index out of range':
                if isinstance(d, bytearray): raise IndexError('bytearray index out of range') from None
                if isinstance(d, memoryview): raise IndexError('index out of bounds on dimension 1') from None
                raise IndexError(str(e)) from None
            if str(e) == 'list assignment index out of range': raise IndexError(str(e)) from None
            if str(e) == 'byte must be in range(0, 256)': raise
            raise LzxError(str(e)) from None
    dec_size = struct.unpack_from('<I', d, 10)[0]
    body = d[14:struct.unpack_from('<I', d, 6)[0]]
"#,
    )
}
