// SPDX-License-Identifier: MIT
//! Small interpreter for synthetic shader tests. Physical addresses are
//! numbers in a simulated map only. Texture and subgroup operations record
//! their exact inputs and supply deterministic stand-in results to consumers.
use super::*;
use std::collections::BTreeSet;

const FUNCTION: u32 = 7;
const PHYSICAL: u32 = 5349;
const IMAGE: u32 = 11;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Address {
    Word(Resource, u32),
    Physical(u64),
    Image(Resource, Value, u32),
}
#[derive(Debug, Eq, PartialEq)]
enum Effect {
    Store(Address, u32),
    Image(u32, Resource, Value, Value),
    Atomic(u32, Address, Vec<u32>),
    Barrier(u32, Vec<u32>),
    Shuffle(u32, u32, u32),
    Discard,
}

struct Cpu<'a> {
    module: &'a Module<'a>,
    seed: u32,
    values: Vec<Value>,
    locals: Vec<Option<Value>>,
    memory: BTreeMap<Address, u32>,
    reads: BTreeSet<Address>,
    effects: Vec<Effect>,
    steps: usize,
}

fn mix(x: u32, y: u32) -> u32 {
    (x ^ y.rotate_left(11))
        .wrapping_mul(0x9e37_79b9)
        .rotate_left(7)
        .wrapping_add(0x7f4a_7c15)
}

// First eight inputs cover all three-input truth-table rows. Also exercise
// signed zero, NaNs, all half modifiers and both sides of buffer bounds.
fn input(seed: u32, resource: Resource, offset: u32, name: &str) -> u32 {
    let key = resource.0;
    let s = seed.wrapping_mul(1103515245).wrapping_add(12345);
    let raw = key
        .iter()
        .fold(mix(s, offset.wrapping_add(19)), |z, &x| mix(z, x));
    let h = raw ^ (raw >> 16);
    match key[0] {
        1 if key[3] == 27 => match seed {
            0..=7 => (seed >> (offset % 3)) & 1,
            8..=39 => {
                if offset == 0 {
                    seed - 8
                } else {
                    h % 8
                }
            }
            40..=47 => {
                [0, 0x8000, 0x7e00, 0xfc00, 0x7c00, 1, 0x8001, 0x3c00]
                    [((seed + offset) % 8) as usize]
                    * 0x10001
            }
            _ => h,
        },
        1 => (((h % 8192) as f32 - 4096.) / 16.).to_bits(),
        2 if name.starts_with("nvn_texq_") => match offset {
            3 => seed % 16,
            5 => seed % 2,
            _ if seed < 2 => seed,
            _ => h % 16384,
        },
        2 if name.ends_with("_c27") => match offset {
            0 => seed % 4,
            1 => {
                if seed.is_multiple_of(2) {
                    4096
                } else {
                    0
                }
            }
            64 => 0x1000,
            65 => 3,
            66 => seed % 1024,
            67 => {
                if seed.is_multiple_of(3) {
                    0
                } else {
                    8192
                }
            }
            _ => h,
        },
        2 => {
            let bits = match seed {
                0 => 0,
                1 => 1f64.to_bits(),
                2 => (-0.0f64).to_bits(),
                3 => {
                    if (offset / 2).is_multiple_of(2) {
                        (-1.0f64).to_bits()
                    } else {
                        1f64.to_bits()
                    }
                }
                4 => 0x3ff0_0000_0000_1000,
                5 => 0x36a0_0000_0000_0000,
                6 => 0x3fed_cba9_8765_4321,
                7 => 0xbefd_ffff_ffff_ffff,
                8 => 0x7ff0_0000_0000_0000,
                9 => 0x7ff8_0000_0000_0123,
                10 => 0xfff0_0000_0000_0000,
                11 => 1,
                12 => 0x000f_ffff_ffff_ffff,
                13 => 0x7fef_ffff_ffff_ffff,
                _ => {
                    return if offset % 2 == 1 {
                        let exponent = if seed < 128 {
                            960 + (h >> 20) % 128
                        } else {
                            1 + (h >> 20) % 2046
                        };
                        (h & 0x800f_ffff) | (exponent << 20)
                    } else {
                        h
                    };
                }
            };
            (bits >> ((offset % 2) * 32)) as u32
        }
        _ => h,
    }
}

impl Module<'_> {
    // Pointers carry the root variable, word offset, pointee type and class.
    // Resolve offsets from the module's own strides and member decorations.
    fn index(&self, p: Value, index: u32) -> Result<Value> {
        let [base, off, ty, storage] = p;
        let Instruction { op, args: a } = self.def(ty);
        let (inner, step) = match op {
            23 => (a[1], index),
            28 | 29 => {
                let stride = self
                    .attrs
                    .get(&ty)
                    .and_then(|x| x.get(6))
                    .map(|v| v / 4)
                    .unwrap_or_else(|| self.count(a[1]) as u32);
                (a[1], index.wrapping_mul(stride))
            }
            30 => {
                let field = *a.get(index as usize + 1).context("invalid field")?;
                let off = self
                    .attrs
                    .get(&ty)
                    .and_then(|at| at.members.iter().find(|d| d[0] == index && d[1] == 35))
                    .map(|d| d[2] / 4)
                    .unwrap_or_else(|| {
                        a[1..index as usize + 1]
                            .iter()
                            .map(|&t| self.count(t) as u32)
                            .sum()
                    });
                (field, off)
            }
            _ => bail!("cannot index type {op}"),
        };
        Ok([base, off.wrapping_add(step), inner, storage])
    }
}

impl<'a> Cpu<'a> {
    fn new(m: &'a Module<'a>) -> Self {
        Self {
            module: m,
            seed: 0,
            values: m.base.clone(),
            locals: vec![None; m.base.len()],
            memory: BTreeMap::new(),
            reads: BTreeSet::new(),
            effects: Vec::new(),
            steps: 0,
        }
    }
    fn run(&mut self, seed: u32) -> Result<()> {
        self.seed = seed;
        self.values.copy_from_slice(&self.module.base);
        self.locals.fill(None);
        self.memory.clear();
        self.effects.clear();
        self.reads.clear();
        self.steps = 0;
        self.call(self.module.entry, &[], 0)?;
        Ok(())
    }

    fn address(&self, p: Value, index: u32) -> Result<Address> {
        let [root, off, _, class] = p;
        if class == PHYSICAL {
            return Ok(Address::Physical(
                math::wide(p).wrapping_add(u64::from(index) * 4),
            ));
        }
        let key = *self.module.globals.get(&root).context("unbound pointer")?;
        if class == IMAGE {
            return Ok(Address::Image(key, self.values[off as usize], p[2]));
        }
        Ok(Address::Word(key, off.wrapping_add(index)))
    }

    fn load(&mut self, p: Value) -> Result<Value> {
        let [root, _, ty, class] = p;
        if class == FUNCTION {
            return self.locals[root as usize].context("uninitialized local");
        }
        if class == 0 {
            return Ok(scalar(root));
        }
        let mut result = ZERO;
        let count = self.module.count(ty) * self.module.width(ty).div_ceil(32) as usize;
        for (j, dst) in result[..count].iter_mut().enumerate() {
            let addr = self.address(p, j as u32)?;
            if let Some(&word) = self.memory.get(&addr) {
                *dst = word;
                continue;
            }
            self.reads.insert(addr);
            *dst = match addr {
                Address::Word(key, off) => {
                    input(self.seed, key, off, &self.module.attrs[&root].name)
                }
                Address::Physical(addr) => {
                    if self.seed.is_multiple_of(7) {
                        0
                    } else {
                        mix(self.seed, addr as u32) & !0xfff
                    }
                }
                Address::Image(..) => bail!("unexpected image load"),
            };
        }
        Ok(result)
    }

    fn store(&mut self, p: Value, value: Value) -> Result<()> {
        if p[3] == FUNCTION {
            self.locals[p[0] as usize] = Some(value);
            return Ok(());
        }
        let count = self.module.count(p[2]);
        for (j, &word) in value[..count].iter().enumerate() {
            let addr = self.address(p, j as u32)?;
            self.memory.insert(addr, word);
            // The last value wins for stage outputs. Shared/storage writes
            // can be observed by another invocation and must retain order.
            if p[3] != 3 {
                self.effects.push(Effect::Store(addr, word));
            }
        }
        Ok(())
    }

    fn atomic(&mut self, op: u32, args: &[u32]) -> Result<Value> {
        let addr = self.address(self.values[args[0] as usize], 0)?;
        let values = args[1..]
            .iter()
            .map(|&id| self.values[id as usize][0])
            .collect::<Vec<_>>();
        let last = *values.last().context("atomic missing operand")?;
        let old = self
            .memory
            .get(&addr)
            .copied()
            .unwrap_or_else(|| match self.seed % 4 {
                0 => 0,
                1 => last,
                2 => u32::MAX,
                _ => mix(self.seed, last),
            });
        let new = match op {
            229 => last,
            230 => {
                if old == last {
                    values[3]
                } else {
                    old
                }
            }
            234 => old.wrapping_add(last),
            236 => (old as i32).min(last as i32) as u32,
            237 => old.min(last),
            238 => (old as i32).max(last as i32) as u32,
            239 => old.max(last),
            240 => old & last,
            241 => old | last,
            242 => old ^ last,
            _ => bail!("unsupported atomic {op}"),
        };
        self.memory.insert(addr, new);
        self.effects.push(Effect::Atomic(op, addr, values));
        Ok(scalar(old))
    }

    fn image(&mut self, op: u32, args: &[u32], count: usize) -> Result<Value> {
        let get = |j: usize| self.values[args[j] as usize];
        let key = self.module.globals[&get(0)[0]];
        let coords = if args.len() > 1 { get(1) } else { ZERO };
        let extra = match op {
            88 => get(3),
            99 => get(2),
            _ => ZERO,
        };
        self.effects.push(Effect::Image(op, key, coords, extra));
        let mut result = ZERO;
        for (i, word) in result[..count].iter_mut().enumerate() {
            let value = mix(self.seed, i as u32);
            *word = match op {
                103 | 104 => {
                    if self.seed.is_multiple_of(2) {
                        1 + value % 128
                    } else {
                        4096
                    }
                }
                88 => (value & 0x007f_ffff) | 0x3f00_0000,
                _ => value,
            };
        }
        Ok(result)
    }

    fn call(&mut self, f: u32, args: &[Value], depth: u32) -> Result<Value> {
        ensure!(depth < 8, "recursive call");
        let m = self.module;
        let mut pc = m.defs[f as usize] + 1;
        let mut parameter = 0;
        let (mut current, mut previous) = (0, 0);
        loop {
            self.steps += 1;
            ensure!(self.steps <= 100_000, "non-terminating shader");
            let Instruction { op, args: a } =
                *m.code.get(pc).context("invalid instruction target")?;
            pc += 1;
            let val = |id: u32| self.values[id as usize];
            let word = |id: u32| val(id)[0];
            match op {
                246 | 247 => continue,
                248 => {
                    previous = current;
                    current = a[0];
                    continue;
                }
                249 => {
                    pc = m.defs[a[0] as usize];
                    continue;
                }
                250 => {
                    pc = m.defs[a[if word(a[0]) != 0 { 1 } else { 2 }] as usize];
                    continue;
                }
                252 => {
                    self.effects.push(Effect::Discard);
                    return Ok(ZERO);
                }
                253 => return Ok(ZERO),
                254 => return Ok(val(a[0])),
                62 => {
                    self.store(val(a[0]), val(a[1]))?;
                    continue;
                }
                99 => {
                    self.image(op, a, 0)?;
                    continue;
                }
                224 | 225 => {
                    self.effects
                        .push(Effect::Barrier(op, a.iter().copied().map(word).collect()));
                    continue;
                }
                _ => {}
            }
            ensure!(a.len() >= 2, "unexpected instruction {op}");
            let dst = a[1] as usize;
            let b = &a[2..];
            let next = match op {
                55 => {
                    let p = *args.get(parameter).context("missing argument")?;
                    parameter += 1;
                    p
                }
                57 => {
                    let argv = b[1..].iter().map(|&x| val(x)).collect::<Vec<_>>();
                    self.call(b[0], &argv, depth + 1)?
                }
                59 => {
                    ensure!(b[0] == FUNCTION, "unexpected variable");
                    self.locals[dst] = b.get(1).map(|&x| val(x));
                    [a[1], 0, m.def(a[0]).args[2], FUNCTION]
                }
                60 => [b[0], b[1], word(b[2]), IMAGE],
                61 => self.load(val(b[0]))?,
                65 | 66 => {
                    let mut p = val(b[0]);
                    for &j in &b[1..] {
                        p = m.index(p, word(j))?;
                    }
                    p
                }
                88 | 98 | 103 | 104 => self.image(op, b, m.count(a[0]))?,
                100 => val(b[0]),
                120 => {
                    let address = val(b[0]);
                    [address[0], address[1], m.def(a[0]).args[2], PHYSICAL]
                }
                229..=242 => self.atomic(op, b)?,
                245 => {
                    let (edges, tail) = b.as_chunks::<2>();
                    ensure!(tail.is_empty(), "incomplete phi edge");
                    let branch = edges
                        .iter()
                        .find(|c| c[1] == previous)
                        .context("bad phi label")?;
                    val(branch[0])
                }
                345 => {
                    let (scope, value, lane) = (word(b[0]), word(b[1]), word(b[2]));
                    self.effects.push(Effect::Shuffle(scope, value, lane));
                    scalar(mix(self.seed ^ lane, value))
                }
                _ => math::eval(m, &self.values, op, a[0], b)?,
            };
            self.values[dst] = next;
        }
    }
}

pub(super) fn compare(left: &Module<'_>, right: &Module<'_>) -> Result<()> {
    let mut a = Cpu::new(left);
    let mut b = Cpu::new(right);
    for seed in 0..256 {
        a.run(seed)
            .with_context(|| format!("reference simulation {seed}"))?;
        b.run(seed)
            .with_context(|| format!("candidate simulation {seed}"))?;
        ensure!(
            a.reads == b.reads,
            "simulation {seed} read different addresses"
        );
        if a.effects != b.effects {
            let first = a
                .effects
                .iter()
                .zip(&b.effects)
                .take_while(|(x, y)| x == y)
                .count();
            bail!(
                "simulation {seed} effect {first}: {:?} vs {:?}",
                a.effects.get(first),
                b.effects.get(first)
            );
        }
        ensure!(
            a.memory == b.memory,
            "simulation {seed} produced different outputs: {:?} vs {:?}",
            a.memory,
            b.memory
        );
    }
    Ok(())
}
