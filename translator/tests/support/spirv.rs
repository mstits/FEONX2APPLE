// SPDX-License-Identifier: MIT
//! Differential oracle for the synthetic translator fixtures. Declaration IDs,
//! temporary allocation, branch polarity and expression folding can differ.
//! Check the complete external layout and execute both instruction streams on
//! identical deterministic inputs. Unsupported instructions fail the test.

#[path = "spirv/cpu.rs"]
mod cpu;
#[path = "spirv/math.rs"]
mod math;

use anyhow::{Context, Result, bail, ensure};
use std::collections::BTreeMap;

type Value = [u32; 4];
const ZERO: Value = [0; 4];
fn scalar(x: u32) -> Value {
    [x, 0, 0, 0]
}

#[derive(Clone, Copy)]
struct Instruction<'a> {
    op: u32,
    args: &'a [u32],
}

impl Instruction<'_> {
    // The interpreter covers only the pinned test dialect. Check its supported
    // operand layouts once, including definitions referenced by forward jumps.
    fn definition(self) -> Result<Option<u32>> {
        let n = self.args.len();
        let valid = match self.op {
            5 => n >= 2,
            6 => n >= 3,
            10 => n >= 1,
            11 => n >= 2,
            12 => matches!(n, 5..=7),
            15 => n >= 4,
            16 => matches!(n, 2 | 3 | 5),
            17 | 19 | 20 | 26 | 248 | 249 | 254 => n == 1,
            14 | 22 | 27 | 29 | 41 | 42 | 46 | 55 | 225 | 247 => n == 2,
            21
            | 23
            | 28
            | 32
            | 83
            | 100
            | 104
            | 109..=113
            | 120
            | 124
            | 127
            | 155
            | 156
            | 168
            | 200
            | 204
            | 205
            | 224
            | 246
            | 250 => n == 3,
            54 | 81 | 103 | 128..=133 | 136 | 166 | 170..=179 | 194..=199 => n == 4,
            65 | 66 => n >= 4,
            60 | 169 | 345 => n == 5,
            88 | 229 | 234 | 236..=242 => n == 6,
            230 => n == 8,
            25 => matches!(n, 8 | 9),
            30 | 33 | 71 => n >= 2,
            72 | 57 => n >= 3,
            43 | 59 | 99 => matches!(n, 3 | 4),
            44 => matches!(n, 3..=6),
            56 | 252 | 253 => n == 0,
            61 => matches!(n, 3 | 5),
            62 => matches!(n, 2 | 4),
            79 => matches!(n, 6..=8),
            80 => matches!(n, 4..=6),
            98 => matches!(n, 4 | 5),
            245 => n >= 4 && n.is_multiple_of(2),
            op => bail!("unsupported SPIR-V instruction {op}"),
        };
        ensure!(valid, "invalid operand count {n} for opcode {}", self.op);
        let id = match self.op {
            5 | 6 | 10 | 14..=17 | 56 | 62 | 71 | 72 | 99 | 224 | 225 | 246 | 247 | 249..=254 => {
                None
            }
            11 | 19..=33 | 248 => Some(self.args[0]),
            _ => Some(self.args[1]),
        };
        Ok(id)
    }

    fn validate(self, defs: &[usize]) -> Result<()> {
        let check = |id: u32| -> Result<()> {
            ensure!(
                defs.get(id as usize).is_some_and(|&i| i != usize::MAX),
                "missing SPIR-V ID %{id}"
            );
            Ok(())
        };
        let a = self.args;
        let ids = match self.op {
            5 | 6 | 16 | 21 | 22 | 71 | 72 => &a[..1],
            10 | 11 | 14 | 17 => return Ok(()),
            12 => {
                check(a[0])?;
                check(a[2])?;
                let inputs = match a[3] {
                    50 => 3,
                    40 | 41 | 79 | 80 => 2,
                    2 | 3 | 4 | 8 | 9 | 13 | 14 | 21 | 29..=32 | 58 | 75 => 1,
                    _ => bail!("unsupported GLSL operation {}", a[3]),
                };
                ensure!(a.len() == 4 + inputs, "invalid extended operands");
                &a[4..]
            }
            15 => {
                check(a[1])?;
                &a[4..]
            }
            23 => {
                ensure!((2..=4).contains(&a[2]), "invalid vector length");
                &a[..2]
            }
            25 | 43 => &a[..2],
            32 => &a[2..],
            54 => {
                check(a[0])?;
                &a[3..]
            }
            59 => {
                check(a[0])?;
                &a[3..]
            }
            61 => &a[..3],
            62 | 246 => &a[..2],
            79 => &a[..4],
            81 => {
                ensure!(a[3] < 4, "invalid vector component");
                &a[..3]
            }
            88 => {
                ensure!(a[4] == 2, "expected explicit LOD");
                check(a[5])?;
                &a[..4]
            }
            98 | 99 => {
                let count = if self.op == 98 { 4 } else { 3 };
                ensure!(
                    a.get(count).is_none_or(|&v| v == 0),
                    "unsupported image operand mask"
                );
                &a[..count]
            }
            247 => &a[..1],
            _ => a,
        };
        for &id in ids {
            check(id)?;
        }
        Ok(())
    }
}

fn words(bytes: &[u8]) -> Result<Vec<u32>> {
    let (words, tail) = bytes.as_chunks::<4>();
    ensure!(
        tail.is_empty() && words.len() > 5,
        "incomplete SPIR-V module"
    );
    let words: Vec<u32> = words.iter().copied().map(u32::from_le_bytes).collect();
    ensure!(
        matches!(
            words.as_slice(),
            [0x0723_0203, 0x0001_0300, _, 1..=0x3f_ffff, 0, ..]
        ),
        "invalid SPIR-V header"
    );
    Ok(words)
}

fn instructions(words: &[u32]) -> Result<Vec<Instruction<'_>>> {
    let mut body = &words[5..];
    let mut code = Vec::new();
    let mut entries = 0;
    while let Some(&header) = body.first() {
        let count = (header >> 16) as usize;
        ensure!(
            (1..=body.len()).contains(&count),
            "invalid SPIR-V word count"
        );
        let op = header & 65535;
        if op == 15 {
            entries += 1;
            ensure!(
                count >= 5
                    && (1..words[3]).contains(&body[2])
                    && body[3..5] == [u32::from_le_bytes(*b"main"), 0],
                "invalid entry point"
            );
        }
        code.push(Instruction {
            op,
            args: &body[1..count],
        });
        body = &body[count..];
    }
    ensure!(
        entries == 1 && code.last().is_some_and(|i| i.op == 56),
        "missing entry or function end"
    );
    Ok(code)
}

fn text(words: &[u32]) -> Result<String> {
    let bytes: Vec<_> = words.iter().copied().flat_map(u32::to_le_bytes).collect();
    let end = bytes
        .iter()
        .position(|&b| b == 0)
        .context("unterminated string")?;
    ensure!(
        bytes[end..].iter().all(|&b| b == 0),
        "invalid string padding"
    );
    Ok(std::str::from_utf8(&bytes[..end])?.to_owned())
}

// Storage class, descriptor set, binding, built-in, location and component.
// Undecorated shared/private blocks use declaration order within their class.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Resource([u32; 6]);

#[derive(Default)]
struct Attributes<'a> {
    decorations: Vec<&'a [u32]>,
    members: Vec<&'a [u32]>,
    name: String,
    names: BTreeMap<u32, String>,
}
impl Attributes<'_> {
    fn get(&self, tag: u32) -> Option<u32> {
        self.decorations
            .iter()
            .find(|d| d[0] == tag)?
            .get(1)
            .copied()
    }
}

struct Module<'a> {
    code: Vec<Instruction<'a>>,
    entry: u32,
    defs: Vec<usize>,
    attrs: BTreeMap<u32, Attributes<'a>>,
    globals: BTreeMap<u32, Resource>,
    base: Vec<Value>,
    signature: Vec<String>,
}

impl<'a> Module<'a> {
    fn parse(code: Vec<Instruction<'a>>, bound: usize) -> Result<Self> {
        let mut defs = vec![usize::MAX; bound];
        let mut base = vec![ZERO; bound];
        let mut attrs = BTreeMap::<u32, Attributes>::new();
        let mut signature = Vec::new();
        let mut entry = 0;
        let mut interfaces = &[][..];
        let mut body = false;
        let mut globals = BTreeMap::new();
        let mut unbound = BTreeMap::<u32, u32>::new();
        for (idx, &inst) in code.iter().enumerate() {
            if let Some(id) = inst.definition()? {
                ensure!(id != 0 && (id as usize) < bound, "out of range ID %{id}");
                let slot = &mut defs[id as usize];
                ensure!(*slot == usize::MAX, "duplicate ID %{id}");
                *slot = idx;
            }
        }
        for &inst in &code {
            inst.validate(&defs)?;
            let Instruction { op, args: a } = inst;
            match op {
                5 => attrs.entry(a[0]).or_default().name = text(&a[1..])?,
                6 => {
                    attrs
                        .entry(a[0])
                        .or_default()
                        .names
                        .insert(a[1], text(&a[2..])?);
                }
                10 | 14 | 17 => signature.push(format!("{op} {a:?}")),
                11 => {
                    ensure!(
                        text(&a[1..])? == "GLSL.std.450",
                        "unknown extended instruction set"
                    );
                    signature.push("GLSL.std.450".into());
                }
                15 => {
                    entry = a[1];
                    interfaces = &a[4..];
                    signature.push(format!("execution model {}", a[0]));
                }
                16 => {
                    ensure!(a[0] == entry, "mode outside entry");
                    signature.push(format!("mode {:?}", &a[1..]));
                }
                41..=44 | 46 => {
                    let mut v = ZERO;
                    match op {
                        41 => v[0] = 1,
                        43 => v[..a.len() - 2].copy_from_slice(&a[2..]),
                        44 => {
                            ensure!(a.len() <= 6, "large composite constant");
                            for (d, &id) in v.iter_mut().zip(&a[2..]) {
                                *d = base[id as usize][0];
                            }
                        }
                        _ => {}
                    }
                    base[a[1] as usize] = v;
                }
                54 => body = true,
                21 | 22 => ensure!(matches!(a[1], 16 | 32 | 64), "unsupported scalar width"),
                61 | 62 => {
                    let flags = if op == 61 { &a[3..] } else { &a[2..] };
                    if !flags.is_empty() {
                        ensure!(matches!(flags, [2, 4 | 8]), "unsupported memory operands");
                        signature.push(format!("memory access {op} {flags:?}"));
                    }
                }
                59 if !body => {
                    let id = a[1];
                    let at = attrs.entry(id).or_default();
                    let tag = |n| at.get(n).unwrap_or(u32::MAX);
                    let mut key = [a[2], tag(34), tag(33), tag(11), tag(30), tag(31)];
                    if key[1..].iter().all(|&x| x == u32::MAX) {
                        let seq = unbound.entry(a[2]).or_default();
                        key[5] = *seq;
                        *seq += 1;
                    }
                    let ptr = code[defs[a[0] as usize]];
                    ensure!(
                        ptr.op == 32 && ptr.args[1] == a[2],
                        "invalid global pointer"
                    );
                    base[id as usize] = [id, 0, ptr.args[2], a[2]];
                    globals.insert(id, Resource(key));
                }
                71 => attrs.entry(a[0]).or_default().decorations.push(&a[1..]),
                72 => attrs.entry(a[0]).or_default().members.push(&a[1..]),
                // Compare the static effect inventory as well as dynamic traces.
                88 | 98 | 99 | 103 | 104 | 224 | 225 | 229..=242 | 252 | 345 => {
                    signature.push(format!("effect {op}"))
                }
                _ => {}
            }
        }
        for at in attrs.values_mut() {
            at.decorations.sort_unstable();
            at.members.sort_unstable();
        }
        let mut m = Self {
            code,
            entry,
            defs,
            attrs,
            globals,
            base,
            signature,
        };
        ensure!(m.def(entry).op == 54, "entry is not a function");
        for id in interfaces {
            m.signature.push(format!(
                "interface {:?}",
                m.globals.get(id).context("bad interface")?
            ));
        }
        for (&id, attr) in &m.attrs {
            if attr.name.starts_with("dmsh_") {
                m.signature.push(format!("helper {}", attr.name));
            }
            if attr.decorations.iter().any(|d| d[0] == 42) {
                m.signature.push(format!("precise {}", m.def(id).op));
            }
        }
        for (&id, key) in &m.globals {
            let shape = m.shape(m.base[id as usize][2], 0)?;
            let at = &m.attrs[&id];
            m.signature
                .push(format!("{key:?} {shape} {} {:?}", at.name, at.decorations));
        }
        m.signature.sort_unstable();
        Ok(m)
    }

    fn def(&self, id: u32) -> Instruction<'a> {
        self.code[self.defs[id as usize]]
    }

    // Recursive type layout includes image dimensions, array lengths, strides,
    // block member offsets, built-ins and names consumed by SPIRV-Cross.
    fn shape(&self, id: u32, depth: usize) -> Result<String> {
        ensure!(depth < 24, "recursive type");
        let Instruction { op, args: a } = self.def(id);
        let inner = |id| self.shape(id, depth + 1);
        let mut s = match op {
            20 | 21 | 22 | 26 => format!("{op}{:?}", &a[1..]),
            23 | 25 | 27 | 28 | 29 => {
                let args = if op == 28 {
                    &[self.base[a[2] as usize][0]][..]
                } else {
                    &a[2..]
                };
                format!("{op}({}){args:?}", inner(a[1])?)
            }
            30 => format!(
                "{:?}",
                a[1..]
                    .iter()
                    .map(|&ty| inner(ty))
                    .collect::<Result<Vec<_>>>()?
            ),
            _ => bail!("unhandled type {op}"),
        };
        if let Some(at) = self.attrs.get(&id) {
            s.push_str(&format!(
                " {} {:?} {:?} {:?}",
                at.name, at.names, at.decorations, at.members
            ));
        }
        Ok(s)
    }

    fn count(&self, ty: u32) -> usize {
        let def = self.def(ty);
        if def.op == 23 {
            def.args[2] as usize
        } else {
            1
        }
    }

    fn width(&self, ty: u32) -> u32 {
        let mut def = self.def(ty);
        if def.op == 23 {
            def = self.def(def.args[1]);
        }
        if matches!(def.op, 21 | 22) {
            def.args[1]
        } else {
            32
        }
    }
}

pub fn compare(old: &[u8], new: &[u8]) -> Result<()> {
    let original = words(old)?;
    let source = instructions(&original)?;
    if old == new {
        return Ok(());
    }
    let translated = words(new)?;
    let left = Module::parse(source, original[3] as usize)?;
    let right = Module::parse(instructions(&translated)?, translated[3] as usize)?;
    ensure!(
        left.signature == right.signature,
        "SPIR-V declaration or effect changed: {:?} vs {:?}",
        left.signature.iter().find(|x| !right.signature.contains(x)),
        right.signature.iter().find(|x| !left.signature.contains(x))
    );
    cpu::compare(&left, &right)
}

#[cfg(test)]
mod tests {
    use super::*;

    // One guarded workgroup write. The guard fires only when the synthetic
    // local thread index reaches 31, after the initial truth-table rows.
    fn compute(base: u32, bits: u32, mutation: u32) -> Vec<u8> {
        let id = |n: u32| base + n;
        let mut w = vec![0x0723_0203, 0x0001_0300, 0, id(19), 0];
        let mut op = |code: u32, a: &[u32]| {
            w.push(((a.len() as u32 + 1) << 16) | code);
            w.extend_from_slice(a);
        };
        op(17, &[1]);
        op(14, &[0, 1]);
        op(15, &[5, id(12), u32::from_le_bytes(*b"main"), 0, id(7)]);
        op(16, &[id(12), 17, if mutation == 1 { 16 } else { 32 }, 1, 1]);
        op(71, &[id(7), 11, if mutation == 2 { 28 } else { 27 }]);
        op(19, &[id(1)]);
        op(33, &[id(2), id(1)]);
        op(21, &[id(3), 32, 0]);
        op(23, &[id(4), id(3), 3]);
        op(32, &[id(5), 1, id(4)]);
        op(32, &[id(6), 4, id(3)]);
        op(59, &[id(5), id(7), 1]);
        op(59, &[id(6), id(8), 4]);
        op(43, &[id(3), id(9), 31]);
        op(43, &[id(3), id(10), bits]);
        op(20, &[id(11)]);
        op(54, &[id(1), id(12), 0, id(2)]);
        op(248, &[id(13)]);
        op(61, &[id(4), id(14), id(7)]);
        op(81, &[id(3), id(15), id(14), 0]);
        op(170, &[id(11), id(16), id(15), id(9)]);
        op(247, &[id(18), 0]);
        if mutation == 3 {
            op(250, &[id(16), id(18), id(17)]);
        } else {
            op(250, &[id(16), id(17), id(18)]);
        }
        op(248, &[id(17)]);
        if mutation == 4 {
            op(62, &[id(8), id(9)]);
        }
        op(62, &[id(8), id(10)]);
        op(249, &[if mutation == 5 { id(17) } else { id(18) }]);
        op(248, &[id(18)]);
        op(253, &[]);
        op(56, &[]);
        w.into_iter().flat_map(u32::to_le_bytes).collect()
    }

    #[test]
    fn renumbered_ids_preserve_effects_but_changed_literals_do_not() {
        for seed in 1..=256u32 {
            let bits = seed.wrapping_mul(0x5a9d_7893);
            let a = compute(0, bits, 0);
            compare(&a, &compute(seed, bits, 0)).unwrap();
            assert!(compare(&a, &compute(seed, bits ^ (1 << (seed % 32)), 0)).is_err());
        }
    }

    #[test]
    fn rejects_changed_modes_bindings_branch_polarity_extra_stores_and_divergence() {
        let a = compute(0, 7, 0);
        for change in 1..=5 {
            assert!(compare(&a, &compute(0, 7, change)).is_err());
        }
    }

    #[test]
    fn malformed_references_and_mask_operands_fail_before_execution() {
        let reference = compute(0, 9, 0);
        let raw = words(&reference).unwrap();
        let mut offset = 5;
        while offset < raw.len() {
            let count = (raw[offset] >> 16) as usize;
            let mut corrupt = raw.clone();
            match raw[offset] & 65535 {
                21 => corrupt[offset + 2] = 8,          // unsupported uint width
                59 => corrupt[offset + 1] = 0,          // missing pointer type
                61 => corrupt[offset] = (4 << 16) | 98, // too few operands for OpImageRead
                62 => {
                    corrupt[offset] = 0x5_003e;
                    corrupt.splice(offset + count..offset + count, [2, 1]);
                }
                250 => corrupt[offset + 3] = u32::MAX, // dangling branch target
                _ => {
                    offset += count;
                    continue;
                }
            }
            let bytes: Vec<u8> = corrupt.into_iter().flat_map(u32::to_le_bytes).collect();
            assert!(compare(&reference, &bytes).is_err());
            offset += count;
        }
    }

    #[test]
    fn equal_bytes_still_require_complete_frames() {
        let a = compute(0, 9, 0);
        compare(&a, &a).unwrap();
        for len in 0..a.len() {
            assert!(compare(&a[..len], &a[..len]).is_err());
        }
    }
}
