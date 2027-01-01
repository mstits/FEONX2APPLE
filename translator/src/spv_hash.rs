// SPDX-License-Identifier: MIT
//! Deterministic SPIR-V dictionary hashes, matching Spv.Generator's
//! DeterministicHashCode (Ryujinx, MIT). The worker hashes object references
//! using their managed virtual methods. Rust consumes the resulting words.
//! These are hash-table keys, never persistent or security digests.

const PRIME1: u32 = 2_654_435_761;
const PRIME2: u32 = 2_246_822_519;
const PRIME3: u32 = 3_266_489_917;
const PRIME4: u32 = 668_265_263;

#[inline]
fn finish(mut hash: u32) -> i32 {
    hash = (hash ^ (hash >> 15)).wrapping_mul(PRIME2);
    hash = (hash ^ (hash >> 13)).wrapping_mul(PRIME3);
    (hash ^ (hash >> 16)) as i32
}

#[inline]
fn combine(words: &[u32]) -> i32 {
    let mut hash = PRIME2.wrapping_add((words.len() as u32).wrapping_mul(4));
    for &word in words {
        hash = hash
            .wrapping_add(word.wrapping_mul(PRIME3))
            .rotate_left(17)
            .wrapping_mul(PRIME4);
    }
    finish(hash)
}

// Blittable leaf calls for the common small operand spans, type declarations
// and instructions. Keep these bounded, allocation-free and callback-free:
// the NativeAOT caller suppresses GC transitions on these paths.
#[unsafe(no_mangle)]
pub extern "C" fn feo_spv_hash0() -> i32 {
    combine(&[])
}

#[unsafe(no_mangle)]
pub extern "C" fn feo_spv_hash1(a: u32) -> i32 {
    combine(&[a])
}

#[unsafe(no_mangle)]
pub extern "C" fn feo_spv_hash2(a: u32, b: u32) -> i32 {
    combine(&[a, b])
}

#[unsafe(no_mangle)]
pub extern "C" fn feo_spv_hash3(a: u32, b: u32, c: u32) -> i32 {
    combine(&[a, b, c])
}

#[unsafe(no_mangle)]
pub extern "C" fn feo_spv_hash4(a: u32, b: u32, c: u32, d: u32) -> i32 {
    combine(&[a, b, c, d])
}

// Fused handling of the common scalar constants and type declarations. A
// LiteralInteger hashes (OperandType.Number, UInt64.GetHashCode(bits)). The
// managed side guards exact types to retain subclasses' virtual overrides.
#[unsafe(no_mangle)]
pub extern "C" fn feo_spv_hash_literals(kind: u32, count: u32, a: u64, b: u64) -> i32 {
    let literal = |bits: u64| combine(&[kind, bits as u32 ^ (bits >> 32) as u32]) as u32;
    match count {
        1 => combine(&[literal(a)]),
        2 => combine(&[literal(a), literal(b)]),
        _ => 0,
    }
}

/// # Safety
/// For nonzero length, words must be readable and aligned for count managed
/// Int32 values. The caller keeps the span pinned for this synchronous call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_spv_hash_words(words: *const u32, count: u32) -> i32 {
    if count == 0 {
        return combine(&[]);
    }
    if words.is_null()
        || !words.is_aligned()
        || count > i32::MAX as u32
        || count as usize > isize::MAX as usize / size_of::<u32>()
    {
        return 0;
    }
    // SAFETY: the caller supplies count words with the stated lifetime.
    combine(unsafe { std::slice::from_raw_parts(words, count as usize) })
}

/// # Safety
/// For nonzero length, chars must be readable and aligned for count UTF-16
/// code units. Do not transcode, stop at a NUL or replace unpaired surrogates.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_spv_hash_text(chars: *const u16, count: u32) -> i32 {
    if count == 0 {
        return finish(PRIME1);
    }
    if chars.is_null()
        || !chars.is_aligned()
        || count > i32::MAX as u32
        || count as usize > isize::MAX as usize / size_of::<u16>()
    {
        return 0;
    }
    // SAFETY: the worker pins the string throughout this call.
    let units = unsafe { std::slice::from_raw_parts(chars, count as usize) };
    let mut hash = PRIME1.wrapping_add(count);
    for &unit in units {
        hash = hash.wrapping_add((hash << 7) ^ u32::from(unit));
    }
    finish(hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Results from the pinned Spv.Generator methods, including a lone
    // surrogate, an actual surrogate pair and an embedded NUL.
    #[test]
    fn dictionary_keys_are_utf16_code_units() {
        let text = |units: &[u16]| {
            // SAFETY: the slice is valid and borrowed for this call.
            unsafe { feo_spv_hash_text(units.as_ptr(), units.len() as u32) }
        };
        for (key, expected) in [
            ("", 179_721_900),
            ("a", 323_468_233),
            ("alpha", 622_851_124),
            ("GLSL.std.450", -1_044_001_116),
            ("a\0b\u{ffff}", 1_227_105_045),
        ] {
            assert_eq!(text(&key.encode_utf16().collect::<Vec<_>>()), expected);
        }
        assert_eq!(text(&[0, 120, 0xd800, 121, 0xdbff]), 1_073_834_763);
        assert_eq!(text(&[0xd835, 0xdfce]), -365_469_968);
    }

    #[test]
    fn pinned_integer_span_results() {
        let answers = [
            782_447_033,
            221_867_833,
            2_133_696_061,
            -1_041_662_896,
            -1_568_527_457,
            871_749_253,
            -1_317_803_387,
            -485_147_973,
            1_488_949_456,
            1_122_352_097,
            -1_069_955_409,
        ];
        let mut words = Vec::new();
        for (n, expected) in answers.into_iter().enumerate() {
            // SAFETY: the vector contains n initialized words.
            assert_eq!(
                unsafe { feo_spv_hash_words(words.as_ptr(), n as u32) },
                expected
            );
            words.push(0x8000_0001u32.wrapping_add((n as u32).wrapping_mul(0x9e37_79b9)));
        }
    }

    #[test]
    fn fixed_arity_and_fused_literals_match_the_span() {
        assert_eq!(feo_spv_hash0(), combine(&[]));
        for i in 0..512u32 {
            let a = i.wrapping_mul(0x9e37_79b9);
            let b = !i;
            let c = a.rotate_left(i);
            let d = b.wrapping_mul(i);
            assert_eq!(feo_spv_hash1(a), combine(&[a]));
            assert_eq!(feo_spv_hash2(a, b), combine(&[a, b]));
            assert_eq!(feo_spv_hash3(a, b, c), combine(&[a, b, c]));
            assert_eq!(feo_spv_hash4(a, b, c, d), combine(&[a, b, c, d]));

            let x = (u64::from(b) << 32) | u64::from(a);
            let y = (u64::from(d) << 32) | u64::from(c);
            let xh = feo_spv_hash2(1, a ^ b) as u32;
            let yh = feo_spv_hash2(1, c ^ d) as u32;
            assert_eq!(feo_spv_hash_literals(1, 1, x, 0), feo_spv_hash1(xh));
            assert_eq!(feo_spv_hash_literals(1, 2, x, y), feo_spv_hash2(xh, yh));
        }
    }

    #[test]
    fn empty_managed_spans_accept_null() {
        // SAFETY: zero length requires no readable elements.
        unsafe {
            assert_eq!(feo_spv_hash_words(std::ptr::null(), 0), feo_spv_hash0());
            assert_eq!(feo_spv_hash_text(std::ptr::null(), 0), 179_721_900);
        }
    }
}
