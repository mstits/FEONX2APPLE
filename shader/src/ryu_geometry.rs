//! Mac geometry slice detection and single-lane vertex/domain SPIR-V lowering.
//! Adapted from nxnative dmsh_build.py (MIT). SPIRV-Cross still produces GLSL.
use regex::Regex;
use std::{collections::HashMap, panic::catch_unwind, ptr, slice, str, sync::LazyLock};

#[derive(Clone, Copy, PartialEq)]
enum Source {
    Position,
    Location(u32),
}

// Only accept a pass-through triangle with a single source component for
// gl_Layer. A real geometry program takes the separate kernel path.
fn gs_slice(glsl: &str) -> Option<(u32, u8)> {
    if !glsl.contains("layout(triangles) in;")
        || !glsl.contains("layout(max_vertices = 3, triangle_strip) out;")
        || glsl.matches("EmitVertex();").count() != 3
        || glsl.matches("gl_Layer =").count() != 3
        || glsl.contains("EndPrimitive")
    {
        return None;
    }
    static INPUT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"layout\(location = (\d+)\) in vec4 (\w+)\[3\];").unwrap());
    static OUTPUT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"layout\(location = (\d+)\) out vec4 (\w+);").unwrap());
    static STMT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^(?:int \w+ = (?:-?\d+|\w+)|\w+ = int\(0x80000000\)|",
            r"float (\w+) = (\w+)\[\w+\]\.([xyzw])|",
            r"float (\w+) = gl_in\[\w+\]\.gl_Position\.([xyzw])|",
            r"(\w+)\.([xyzw]) = (\w+)|",
            r"gl_Layer = floatBitsToInt\((\w+)\))$"
        ))
        .unwrap()
    });
    let bindings = |re: &Regex| {
        re.captures_iter(glsl)
            .map(|c| Some((c.get(2)?.as_str(), Source::Location(c[1].parse().ok()?))))
            .collect::<Option<HashMap<_, _>>>()
    };
    let inputs = bindings(&INPUT)?;
    let outputs = bindings(&OUTPUT)?;
    let mut vars = HashMap::new();
    let mut layer = None;
    let (_, body) = glsl.split_once("void main()")?.1.split_once('{')?;
    for statement in body.split([';', '{', '}']).map(str::trim) {
        if matches!(statement, "" | "if (false)" | "EmitVertex()") {
            continue;
        }
        let cap = STMT.captures(statement)?;
        if let Some(name) = cap.get(1) {
            vars.insert(name.as_str(), (*inputs.get(&cap[2])?, cap[3].as_bytes()[0]));
        } else if let Some(name) = cap.get(4) {
            vars.insert(name.as_str(), (Source::Position, cap[5].as_bytes()[0]));
        } else if let Some(name) = cap.get(6) {
            let expected = if name.as_str() == "gl_Position" {
                Source::Position
            } else {
                *outputs.get(name.as_str())?
            };
            if vars.get(&cap[8]) != Some(&(expected, cap[7].as_bytes()[0])) {
                return None;
            }
        } else if let Some(name) = cap.get(9) {
            let &(Source::Location(loc), comp) = vars.get(name.as_str())? else {
                return None;
            };
            if *layer.get_or_insert((loc, comp)) != (loc, comp) {
                return None;
            }
        }
    }
    layer
}

/// Return the input location above the low byte containing x/y/z/w, or zero.
///
/// # Safety
/// The caller provides a readable immutable byte range until return.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_shader_gs_slice(data: *const u8, len: usize) -> u64 {
    if data.is_null() || len > isize::MAX as usize {
        return 0;
    }
    catch_unwind(|| {
        // SAFETY: the caller holds a reference to the encoded GLSL.
        let text = str::from_utf8(unsafe { slice::from_raw_parts(data, len) }).ok()?;
        let (location, component) = gs_slice(text)?;
        Some(u64::from(location) << 8 | u64::from(component))
    })
    .ok()
    .flatten()
    .unwrap_or(0)
}

#[derive(Clone, Copy)]
enum Constant {
    Zero,
    One,
    Zero4,
    One4,
    True,
}

fn builtin(id: u32) -> Option<Constant> {
    Some(match id {
        36 => Constant::One,
        41 => Constant::Zero,
        4416 | 4417 | 4419 => Constant::One4,
        4418 | 4420 => Constant::Zero4,
        _ => return None,
    })
}

fn op(x: &[u32]) -> u32 {
    x[0] & 0xffff
}

// The common case has no subgroup operations. Walk instruction boundaries
// without allocating. Validate widths before any pass can index operands.
fn needs_lowering(mut words: &[u32]) -> bool {
    let mut found = false;
    while !words.is_empty() {
        let n = (words[0] >> 16) as usize;
        if n == 0 || n > words.len() {
            return false;
        }
        let (x, rest) = words.split_at(n);
        let required = match op(x) {
            333 | 336 => {
                found = true;
                4
            }
            334 | 335 | 337..=339 | 345..=348 => {
                found = true;
                5
            }
            340..=366 => return false,
            71 => {
                found |= n >= 4 && x[2] == 11 && builtin(x[3]).is_some();
                3
            }
            5 | 17 | 20 => 2,
            15 | 21 | 23 | 59 | 61 | 65 | 66 => 4,
            _ => 1,
        };
        if n < required {
            return false;
        }
        words = rest;
    }
    found
}

fn instructions(mut words: &[u32]) -> impl Iterator<Item = &[u32]> {
    std::iter::from_fn(move || {
        let n = (*words.first()? >> 16) as usize;
        let (x, rest) = words.split_at(n);
        words = rest;
        Some(x)
    })
}

fn emit(out: &mut Vec<u32>, opcode: u32, args: &[u32]) {
    out.push((((args.len() + 1) as u32) << 16) | opcode);
    out.extend_from_slice(args);
}

// Preserve the complete nul-terminated name, including the final padded
// word. Only interface IDs after the name can name removed builtins.
fn entry_point(out: &mut Vec<u32>, x: &[u32], vars: &HashMap<u32, Constant>) -> Option<()> {
    let end = 4 + x[3..]
        .iter()
        .position(|word| word.to_le_bytes().contains(&0))?;
    let start = out.len();
    out.extend_from_slice(&x[..end]);
    out.extend(x[end..].iter().filter(|id| !vars.contains_key(id)));
    out[start] = (((out.len() - start) as u32) << 16) | 15;
    Some(())
}

fn single_lane(words: &[u32]) -> Option<Vec<u32>> {
    let (header, code) = words.split_at_checked(5)?;
    if header[0] != 0x07230203 || !needs_lowering(code) {
        return None;
    }
    let mut vars = HashMap::new();
    let (mut uint, mut boolean, mut uvec) = (None, None, None);
    for x in instructions(code) {
        match op(x) {
            71 if x.len() >= 4 && x[2] == 11 => {
                if let Some(kind) = builtin(x[3]) {
                    vars.insert(x[1], kind);
                }
            }
            20 if boolean.is_none() => boolean = Some(x[1]),
            21 if uint.is_none() && x[2..4] == [32, 0] => uint = Some(x[1]),
            23 if uvec.is_none() && Some(x[2]) == uint && x[3] == 4 => uvec = Some(x[1]),
            _ => {}
        }
    }
    // Access chains may select one mask component dynamically. Anything
    // more complicated would reference a variable we are about to remove.
    let mut pointers = HashMap::new();
    for x in instructions(code).filter(|x| matches!(op(x), 65 | 66)) {
        if let Some(&kind) = vars.get(&x[3]) {
            if x.len() != 5 || !matches!(kind, Constant::Zero4 | Constant::One4) {
                return None;
            }
            pointers.insert(x[2], (kind, x[4]));
        }
    }
    let mut bound = header[3];
    let mut declarations = Vec::with_capacity(34);
    let mut declare = |existing: Option<u32>, opcode, args: &[u32]| -> Option<u32> {
        if existing.is_some() {
            return existing;
        }
        let id = bound;
        bound = bound.checked_add(1)?;
        declarations.extend([((args.len() as u32 + 2) << 16) | opcode, id]);
        declarations.extend_from_slice(args);
        Some(id)
    };
    let uint = declare(uint, 21, &[32, 0])?;
    let boolean = declare(boolean, 20, &[])?;
    let uvec = declare(uvec, 23, &[uint, 4])?;
    let limit = bound.checked_add(5)?;
    let id = |kind: Constant| bound + kind as u32;
    let z = id(Constant::Zero);
    let o = id(Constant::One);
    emit(&mut declarations, 43, &[uint, z, 0]);
    emit(&mut declarations, 43, &[uint, o, 1]);
    emit(
        &mut declarations,
        44,
        &[uvec, id(Constant::Zero4), z, z, z, z],
    );
    emit(
        &mut declarations,
        44,
        &[uvec, id(Constant::One4), o, z, z, z],
    );
    emit(&mut declarations, 41, &[boolean, id(Constant::True)]);
    let mut out = Vec::with_capacity(words.len() + declarations.len());
    out.extend_from_slice(header);
    out[3] = limit;
    let mut placed = false;
    for x in instructions(code) {
        match op(x) {
            17 if matches!(x[1], 61..=68 | 4423 | 4431) => continue,
            10 => {
                let name: Vec<u8> = x[1..].iter().flat_map(|w| w.to_le_bytes()).collect();
                if name.windows(6).any(|w| w == b"ballot")
                    || name.windows(8).any(|w| w == b"subgroup")
                {
                    continue;
                }
            }
            5 | 71 if vars.contains_key(&x[1]) => continue,
            59 if vars.contains_key(&x[2]) => continue,
            15 => {
                entry_point(&mut out, x, &vars)?;
                continue;
            }
            54 if !placed => {
                out.extend_from_slice(&declarations);
                placed = true;
            }
            65 | 66 if pointers.contains_key(&x[3]) => return None,
            65 | 66 if pointers.contains_key(&x[2]) => continue,
            61 => {
                if let Some(&kind) = vars.get(&x[3]) {
                    emit(&mut out, 83, &[x[1], x[2], id(kind)]);
                    continue;
                }
                if let Some(&(kind, index)) = pointers.get(&x[3]) {
                    emit(&mut out, 77, &[x[1], x[2], id(kind), index]);
                    continue;
                }
            }
            339 => {
                emit(
                    &mut out,
                    169,
                    &[x[1], x[2], x[4], id(Constant::One4), id(Constant::Zero4)],
                );
                continue;
            }
            o @ (333..=338 | 345..=348) => {
                let value = if matches!(o, 333 | 336) {
                    id(Constant::True)
                } else {
                    x[4]
                };
                emit(&mut out, 83, &[x[1], x[2], value]);
                continue;
            }
            _ => {}
        }
        out.extend_from_slice(x);
    }
    placed.then_some(out)
}

/// Return a rewritten little-endian SPIR-V module. A null result means the
/// original must be left intact, including on malformed instruction lengths.
///
/// # Safety
/// Input must be readable for len bytes during the call. Count points to
/// separate writable storage. Free each non-null result once with its count.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_shader_lane(
    data: *const u8,
    len: usize,
    count: *mut usize,
) -> *mut u32 {
    if data.is_null() || count.is_null() || len > isize::MAX as usize || !len.is_multiple_of(4) {
        return ptr::null_mut();
    }
    let result = catch_unwind(|| {
        // SAFETY: the caller pins the input bytes. Every bit pattern is a
        // valid u32. Use native words only on this little-endian platform.
        let bytes = unsafe { slice::from_raw_parts(data, len) };
        let (prefix, words, _) = unsafe { bytes.align_to::<u32>() };
        if prefix.is_empty() && cfg!(target_endian = "little") {
            single_lane(words)
        } else {
            let words: Vec<_> = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(u32::from_le_bytes)
                .collect();
            single_lane(&words)
        }
    });
    let Ok(Some(out)) = result else {
        return ptr::null_mut();
    };
    // SAFETY: the caller supplies count and owns the boxed slice until free.
    unsafe { count.write(out.len()) };
    Box::into_raw(out.into_boxed_slice()).cast::<u32>()
}

/// # Safety
/// The pointer and word count must be a live result from feo_shader_lane.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_shader_lane_free(pointer: *mut u32, count: usize) {
    if !pointer.is_null() {
        // SAFETY: ownership and the original slice metadata are restored.
        unsafe { drop(Box::from_raw(ptr::slice_from_raw_parts_mut(pointer, count))) }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn vertex() -> Vec<u32> {
        let mut words = vec![0x07230203, 0x10300, 0, 48, 0];
        emit(&mut words, 17, &[61]);
        // 'main' fills a word, so the terminator has its own word.
        emit(
            &mut words,
            15,
            &[0, 42, u32::from_le_bytes(*b"main"), 0, 14, 15, 16],
        );
        emit(&mut words, 71, &[15, 11, 4420]);
        emit(&mut words, 54, &[1, 42, 0, 2]);
        emit(&mut words, 65, &[3, 30, 15, 20]);
        emit(&mut words, 61, &[4, 31, 30]);
        emit(&mut words, 253, &[]);
        emit(&mut words, 56, &[]);
        words
    }

    #[test]
    fn remove_only_the_mask_from_the_interface() {
        let result = single_lane(&vertex()).unwrap();
        let mut iter = instructions(&result[5..]);
        assert_eq!(
            iter.next().unwrap(),
            [7 << 16 | 15, 0, 42, u32::from_le_bytes(*b"main"), 0, 14, 16]
        );
        // Three new types, five constants. The zero mask is constant 53.
        assert_eq!(result[3], 56);
        assert!(iter.any(|x| x == [5 << 16 | 77, 4, 31, 53, 20]));
        assert!(single_lane(&result).is_none());
    }

    #[test]
    fn invalid_widths_and_bound_overflow_are_skipped() {
        let mut words = vertex();
        words[3] = u32::MAX - 7;
        assert!(single_lane(&words).is_none());
        words[3] = 48;
        for bad in [0, 1 << 16 | 61, 2 << 16 | 15, 3 << 16 | 333, u32::MAX] {
            words[5] = bad;
            assert!(single_lane(&words).is_none());
        }
    }

    #[test]
    fn unaligned_input_has_the_same_result() {
        let original = vertex();
        let mut bytes = vec![0];
        bytes.extend(original.iter().flat_map(|w| w.to_le_bytes()));
        let mut count = 0;
        // SAFETY: bytes stays live and the returned words are freed once.
        unsafe {
            let output = feo_shader_lane(bytes[1..].as_ptr(), bytes.len() - 1, &mut count);
            assert!(!output.is_null());
            assert_eq!(
                slice::from_raw_parts(output, count),
                single_lane(&original).unwrap()
            );
            feo_shader_lane_free(output, count);
        }
    }
}
