pub(super) fn maxwell(code: &mut Vec<u8>, body: &[u64]) {
    const NOP: u64 = 0x50b0_0000_0007_0f00;
    const EXIT: u64 = 0xe300_0000_0007_000f;
    let words = [body, &[EXIT]].concat();
    for group in words.chunks(3) {
        // One scheduling word per three instructions.
        code.extend(0x001f_8000_fc00_07e0u64.to_le_bytes());
        for i in 0..3 {
            code.extend(group.get(i).unwrap_or(&NOP).to_le_bytes());
        }
    }
}
pub(super) fn ampere(code: &mut Vec<u8>, low: u64, high: u64) {
    code.extend((low | 7 << 12).to_le_bytes());
    code.extend((high | 0x000f_ea00_0000_0000).to_le_bytes());
}
