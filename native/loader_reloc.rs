// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! ELF relocation for the mapped AArch64 image and the ARM32 guest view.
//! Callers hold the module write lock or own the registry before startup.
use super::*;

unsafe extern "C" {
    fn resolve_import(m: Ptr, name: Text) -> u64;
    fn hle_implements(name: Text) -> i32;
    fn arm32_hle_is_forced(name: Text) -> i32;
    fn arm32_hle_implements(name: Text) -> i32;
    fn arm32_hle_register(name: Text) -> u32;
}

const JUMP_SLOT: u32 = 1026;
const RELATIVE: u32 = 1027;
#[repr(C)]
#[derive(Clone, Copy)]
struct Rela {
    offset: usize,
    info: usize,
    addend: i64,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Rel32 {
    offset: u32,
    info: u32,
}
const _: () = assert!(size_of::<Rela>() == 24 && size_of::<Rel32>() == 8);

#[derive(Default)]
struct Tables {
    records: [(usize, usize); 2],
    relr: usize,
    relrsz: usize,
}
impl Tables {
    unsafe fn read(m: *mut Module) -> Self {
        unsafe {
            let arm = (*m).is_arm32 != 0;
            let mut t = Self::default();
            dynamic(m, |tag, v| match tag {
                7 if !arm => t.records[0].0 = v, // DT_RELA
                8 if !arm => t.records[0].1 = v,
                17 if arm => t.records[0].0 = v, // DT_REL
                18 if arm => t.records[0].1 = v,
                23 => t.records[1].0 = v, // DT_JMPREL
                2 => t.records[1].1 = v,  // DT_PLTRELSZ
                36 => t.relr = v,
                35 => t.relrsz = v,
                _ => (),
            });
            t
        }
    }

    // The first record gives an absolute offset; odd records encode
    // the next 63 slots. Skip runs of empty bitmap bits on sparse tables.
    unsafe fn apply_relr(&self, m: *mut Module) -> u32 {
        if self.relr == 0 {
            return 0;
        }
        unsafe {
            let n = self.relrsz / 8;
            let table = image::<usize>(m, self.relr, n);
            let mut next = None;
            let mut count = 0;
            let add = |off: usize| {
                let p = image::<usize>(m, off, 1);
                p.write_unaligned(p.read_unaligned().wrapping_add((*m).base as usize));
            };
            for i in 0..n {
                let v = table.add(i).read_unaligned();
                if v & 1 == 0 {
                    add(v);
                    next = Some(v + 8);
                    count += 1;
                } else {
                    let Some(start) = next else {
                        die!(
                            "%s: DT_RELR bitmap entry with no start before it",
                            (*m).name.as_ptr()
                        );
                    };
                    let mut bitmap = v >> 1;
                    while bitmap != 0 {
                        add(start + 8 * bitmap.trailing_zeros() as usize);
                        count += 1;
                        bitmap &= bitmap - 1;
                    }
                    next = Some(start + 63 * 8);
                }
            }
            count
        }
    }

    unsafe fn each<T: Copy>(&self, m: *mut Module, mut apply: impl FnMut(T)) {
        unsafe {
            for &(offset, len) in &self.records {
                let n = len / size_of::<T>();
                if n == 0 {
                    continue;
                }
                let table = image::<T>(m, offset, n);
                for i in 0..n {
                    apply(table.add(i).read_unaligned());
                }
            }
        }
    }
}

impl Sym64 {
    fn local(self) -> bool {
        self.st_info >> 4 == 0 || self.st_other & 3 != 0
    }
    fn weak(self) -> bool {
        self.st_info >> 4 == 2
    }
}
struct Binding {
    value: usize,
    other: bool,
    weak_zero: bool,
}

unsafe fn bind(r: &mut Registry, m: *mut Module, s: Sym64) -> Binding {
    unsafe {
        let name = symbol_name(m, &s);
        let mut v = r.forced.lookup(&r.order, name) as usize;
        let mut other = false;
        if v == 0 && s.st_shndx != 0 {
            let own = ((*m).base as usize).wrapping_add(s.st_value);
            if !s.local() {
                v = loaded_sym(&r.order, name) as usize;
                if v == 0 {
                    v = resolve_import(m.cast(), name) as usize;
                }
            }
            if v == 0 {
                v = own;
            }
            other = v != own;
        }
        let mut weak_zero = false;
        if v == 0 {
            v = loaded_sym(&r.order, name) as usize;
            weak_zero = v == 0 && s.st_shndx == 0 && s.weak() && hle_implements(name) == 0;
            if v == 0 && !weak_zero {
                v = resolve_import(m.cast(), name) as usize;
            }
        }
        Binding {
            value: v,
            other,
            weak_zero,
        }
    }
}

unsafe fn guest32(order: &[usize], name: Text) -> u32 {
    unsafe {
        let p = loaded_sym(order, name);
        if p.is_null() {
            0
        } else {
            (p as usize).wrapping_sub(g_guest32_base as usize) as u32
        }
    }
}

unsafe fn relocate32(order: &[usize], m: *mut Module, tables: &Tables) {
    unsafe {
        let (mut relative, mut abs, mut jumps, mut weak) = (0u32, 0u32, 0u32, 0u32);
        tables.each(m, |r: Rel32| {
            let p = image::<u32>(m, r.offset as usize, 1);
            let kind = r.info & 0xff;
            if kind == 23 {
                // R_ARM_RELATIVE
                p.write_unaligned(p.read_unaligned().wrapping_add((*m).guest_base32));
                relative += 1;
                return;
            }
            let s = symbol(m, r.info >> 8);
            let name = symbol_name(m, &s);
            let value = if arm32_hle_is_forced(name) != 0 {
                arm32_hle_register(name)
            } else if s.st_shndx != 0 {
                let addr = if s.local() { 0 } else { guest32(order, name) };
                if addr == 0 {
                    (*m).guest_base32.wrapping_add(s.st_value as u32)
                } else {
                    addr
                }
            } else {
                let addr = guest32(order, name);
                if addr != 0 {
                    addr
                } else if s.weak() && arm32_hle_implements(name) == 0 {
                    if weak < 8 {
                        log!(
                            "%s (arm32): undefined weak %s bound to 0",
                            (*m).name.as_ptr(),
                            name
                        );
                    }
                    weak += 1;
                    0
                } else {
                    arm32_hle_register(name)
                }
            };
            match kind {
                2 => {
                    p.write_unaligned(p.read_unaligned().wrapping_add(value));
                    abs += 1;
                }
                21 => {
                    p.write_unaligned(value);
                    abs += 1;
                }
                22 => {
                    p.write_unaligned(value);
                    jumps += 1;
                }
                _ => die!(
                    "%s (arm32): unsupported relocation type %u for %s",
                    (*m).name.as_ptr(),
                    kind,
                    name
                ),
            }
        });
        log!(
            "%s (arm32): reloc relative=%d abs/glob=%d jump=%d weak0=%d",
            (*m).name.as_ptr(),
            relative,
            abs,
            jumps,
            weak
        );
    }
}

pub(super) unsafe fn relocate(registry: &mut Registry, m: *mut Module, alone: bool) {
    unsafe {
        let tables = Tables::read(m);
        if (*m).is_arm32 != 0 {
            return relocate32(&registry.order, m, &tables);
        }
        let relr = tables.apply_relr(m);
        let (mut relative, mut abs, mut jumps, mut other, mut weak) =
            (0u32, 0u32, 0u32, 0u32, 0u32);
        let module = (*m).name.as_ptr();
        let base = (*m).base as usize;
        tables.each(m, |r: Rela| {
            let p = image::<usize>(m, r.offset, 1);
            let kind = r.info as u32;
            if kind == RELATIVE {
                p.write_unaligned(base.wrapping_add_signed(r.addend as isize));
                relative += 1;
                return;
            }
            let s = symbol(m, (r.info >> 32) as u32);
            let name = symbol_name(m, &s);
            let value = if alone {
                // A private JIT plugin has no access to global or host bindings.
                if s.st_shndx != 0 {
                    base.wrapping_add(s.st_value)
                } else if s.weak() {
                    0
                } else {
                    die!(
                        "%s: %s is not defined in the module, and a module loaded alone binds nothing outside itself",
                        module,
                        name
                    );
                }
            } else {
                let binding = bind(registry, m, s);
                if binding.other {
                    if other < 8 {
                        let from = module_of(binding.value as *const c_void).cast::<Module>();
                        let owner = if from.is_null() {
                            c"?".as_ptr()
                        } else {
                            (*from).name.as_ptr()
                        };
                        log!(
                            "%s: %s bound to an earlier module's definition (%s)",
                            module,
                            name,
                            owner
                        );
                    }
                    other += 1;
                }
                if binding.weak_zero {
                    if weak < 8 {
                        log!("%s: undefined weak %s bound to 0", module, name);
                    }
                    weak += 1;
                }
                binding.value
            };
            if kind == JUMP_SLOT {
                p.write_unaligned(value);
                jumps += 1;
            } else {
                p.write_unaligned(value.wrapping_add_signed(r.addend as isize));
                abs += 1;
            }
        });
        if alone {
            log!(
                "NRO %s loaded alone (load %u, base %p): %u relative relocations, %u to its own or undefined weak symbols",
                module,
                (*m).loads,
                (*m).base,
                relative + relr,
                abs + jumps
            );
            return;
        }
        if (*m).nro == 0 || (*m).loads <= 1 {
            let suffix = if other == 0 {
                c""
            } else {
                c" (some bound to an earlier module's definition)"
            };
            log!(
                "%s: reloc relative=%d relr=%u abs/glob=%d jump=%d%s",
                module,
                relative,
                relr,
                abs,
                jumps,
                suffix.as_ptr()
            );
        }
        if other > 8 {
            log!(
                "%s: %d bound to an earlier module's definition in all",
                module,
                other
            );
        }
    }
}

pub(super) unsafe fn rebind(registry: &mut Registry, changed: *mut Module, loading: bool) -> u32 {
    unsafe {
        let mut count = 0;
        for i in 0..g_nmod as usize {
            let m = g_mod.add(i);
            if (loading && m == changed) || (*m).loaded.load(SeqCst) == 0 || (*m).alone != 0 {
                continue;
            }
            Tables::read(m).each(m, |r: Rela| {
                let kind = r.info as u32;
                if kind == RELATIVE {
                    return;
                }
                let s = symbol(m, (r.info >> 32) as u32);
                let p = image::<usize>(m, r.offset, 1);
                let add = if kind == JUMP_SLOT {
                    0
                } else {
                    r.addend as usize
                };
                let current = p.read_unaligned().wrapping_sub(add);
                if loading {
                    if s.st_shndx != 0 || module_sym(changed, symbol_name(m, &s)).is_null() {
                        return;
                    }
                } else if current.wrapping_sub((*changed).base as usize) >= (*changed).size {
                    return;
                }
                let binding = bind(registry, m, s);
                if current != binding.value {
                    p.write_unaligned(binding.value.wrapping_add(add));
                    count += 1;
                }
            });
        }
        count
    }
}
