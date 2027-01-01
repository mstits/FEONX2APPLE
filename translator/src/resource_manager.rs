// SPDX-License-Identifier: MIT
//! ResourceManager and ResourceReservations, adapted from Ryujinx.
//! Copyright (c) Ryujinx Team and Contributors and nxnative contributors.
//!
//! The translator owns all storage. Each call borrows blittable elements for
//! the duration of one operation. No handle survives a managed allocation.
use crate::resource_bindings::feo_ryu_texture_positions;
use std::slice;

const STORAGE: usize = 32;
const GLOBAL_MAP: i32 = 0xff;
const BIAS_LIMIT: i32 = 512;
const ARRAY: i32 = 1 << 8;

// These are the existing six-word rows of resource_plan::descriptors.
// Maintaining them in insertion order removes the two inverse dictionaries.
type Buffer = [i32; 6];

#[repr(C)]
#[derive(Default, Debug, Clone)]
pub struct Storage {
    pub(crate) count: i32,
    pub(crate) written: u32,
    pub(crate) bounded: u32,
}

impl Storage {
    pub(crate) fn bind(
        &mut self,
        rows: &mut [Buffer],
        bank: i32,
        word: i32,
        write: bool,
        bounds: bool,
    ) -> Option<(usize, i32)> {
        let key = ((bank & 255) << 16) | (word & 0xffff);
        let active = rows.get(..self.count as usize)?;
        let slot = match active.iter().position(|r| r[3] == key) {
            Some(i) => i,
            None => {
                let i = active.len();
                *rows.get_mut(i)? = [-1, -1, i as i32, key, 0, 0];
                self.count += 1;
                i
            }
        };
        let mask = 1u32 << slot;
        if write {
            self.written |= mask;
        }
        // Bounds depend on the original bank, not its truncated key byte.
        let action = if bounds && bank != GLOBAL_MAP && self.bounded & mask == 0 {
            self.bounded |= mask;
            if bank == 0 { 2 } else { 1 }
        } else {
            0
        };
        Some((slot, action))
    }
}

/// Reserve or reuse a storage binding and return the first bounds action.
///
/// # Safety
/// The caller pins a header, 32 initialized resource rows and a separate
/// output word, all writable and non-overlapping.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_storage_slot(
    state: *mut Storage,
    rows: *mut Buffer,
    capacity: i32,
    bank: i32,
    word: i32,
    write: i32,
    bounds: i32,
    action: *mut i32,
) -> i32 {
    if state.is_null() || rows.is_null() || action.is_null() || capacity != STORAGE as i32 {
        return -1;
    }
    unsafe {
        let Some((index, first)) = (*state).bind(
            slice::from_raw_parts_mut(rows, STORAGE),
            bank,
            word,
            write != 0,
            bounds != 0,
        ) else {
            return -1;
        };
        *action = first;
        index as i32
    }
}

/// Resolve the earliest storage slot carrying a binding.
///
/// # Safety
/// The caller pins count valid rows and two distinct writable output words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_storage_info(
    rows: *const Buffer,
    count: i32,
    binding: i32,
    bank: *mut i32,
    word: *mut i32,
) -> i32 {
    if rows.is_null() || count as usize > STORAGE || bank.is_null() || word.is_null() {
        return -1;
    }
    unsafe {
        let key = slice::from_raw_parts(rows, count as usize)
            .iter()
            .find(|r| r[1] == binding)
            .map(|r| r[3]);
        *bank = (key.unwrap_or(0) >> 16) & 0xff;
        *word = key.unwrap_or(0) & 0xffff;
        i32::from(key.is_some())
    }
}

// Key fields precede mutable declaration metadata. A scalar handle is
// independent of the querying sampler type. Array keys include the type.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Texture {
    pub(crate) slot: i32,
    pub(crate) handle: i32,
    pub(crate) length: i32,
    pub(crate) separate: i32,
    pub(crate) key_type: i32,
    pub(crate) format: i32,
    pub(crate) set: i32,
    pub(crate) binding: i32,
    pub(crate) kind: i32,
    pub(crate) flags: i32,
    pub(crate) accurate: i32,
    pub(crate) bias: i32,
}

impl Texture {
    fn same_key(&self, other: &Self) -> bool {
        self.slot == other.slot
            && self.handle == other.handle
            && self.length == other.length
            && self.separate == other.separate
            && self.key_type == other.key_type
            && self.format == other.format
    }

    pub(crate) fn merge(&mut self, rows: &[Self], rule: i32) -> i32 {
        self.key_type = if self.length > 1 { self.kind } else { 0 };
        self.flags = rule & 15;
        self.accurate = i32::from(rule & 32 != 0);
        self.bias = -1;
        let Some(index) = rows.iter().position(|r| self.same_key(r)) else {
            return -1;
        };
        let prior = rows[index];
        self.set = prior.set;
        self.binding = prior.binding;
        self.bias = prior.bias;
        if prior.accurate != 0 {
            self.kind = prior.kind
        }
        self.accurate |= prior.accurate;
        self.flags |= prior.flags;
        index as i32
    }

    pub(crate) fn handle_at(&self, slot: i32, offset: i32) -> bool {
        self.length == 1
            && self.accurate != 0
            && (self.slot < 0 || self.slot & 0xffff == slot)
            && self.handle & 0x3fff == offset
    }
}

const _: () = {
    assert!(size_of::<Texture>() == 48);
    assert!(size_of::<Buffer>() == 24);
    assert!(size_of::<Storage>() == 12);
};

// A managed empty List<T> may supply a null reference.
unsafe fn textures<'a>(data: *mut Texture, count: i32) -> Option<&'a mut [Texture]> {
    if count == 0 {
        Some(&mut [])
    } else if data.is_null() || count < 0 {
        None
    } else {
        Some(unsafe { slice::from_raw_parts_mut(data, count as usize) })
    }
}

/// Merge the accumulated sampler metadata into a pending declaration.
/// On a miss the managed caller allocates the GPU binding before appending.
///
/// # Safety
/// Pin count initialized exclusive texture rows and a separate pending row.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_texture_merge(
    data: *mut Texture,
    count: i32,
    request: *mut Texture,
    rule: i32,
) -> i32 {
    let Some(rows) = (unsafe { textures(data, count) }) else {
        return -2;
    };
    if request.is_null() {
        return -2;
    }
    unsafe { (*request).merge(rows, rule) }
}

fn descriptor(rows: &[Texture], binding: i32) -> i32 {
    let (mut singles, mut arrays, mut first) = (0, 0, None);
    for r in rows {
        if r.length <= 1 {
            if r.binding == binding {
                return singles;
            }
            singles += 1;
        } else {
            if r.binding == binding && first.is_none() {
                first = Some(arrays)
            }
            arrays += 1;
        }
    }
    first.map_or(-1, |i| singles + i)
}

/// Query by binding, resolve descriptor order or promote texture layer types.
///
/// # Safety
/// The caller pins count initialized texture rows for exclusive use.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_texture_lookup(
    data: *mut Texture,
    count: i32,
    op: i32,
    binding: i32,
    set: i32,
) -> i32 {
    let Some(rows) = (unsafe { textures(data, count) }) else {
        return -1;
    };
    match op {
        0 => rows
            .iter()
            .position(|r| r.binding == binding)
            .map_or(-1, |i| i as i32),
        1 => descriptor(rows, binding),
        2 => i32::from(
            rows.iter()
                .find(|r| r.binding == binding)
                .is_some_and(|r| r.length != 1),
        ),
        3 => {
            for r in rows
                .iter_mut()
                .filter(|r| r.set == set && r.binding == binding && r.kind != 0)
            {
                r.kind |= ARRAY;
            }
            0
        }
        _ => -1,
    }
}

/// Collect all accurate scalar types in insertion order, regardless of the
/// sampler half of a combined texture handle.
///
/// # Safety
/// Pin count exclusive rows and an equally long, separate output span.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_texture_types(
    data: *mut Texture,
    count: i32,
    slot: i32,
    offset: i32,
    dst: *mut i32,
) -> i32 {
    let Some(rows) = (unsafe { textures(data, count) }) else {
        return -1;
    };
    if count == 0 {
        return 0;
    }
    if dst.is_null() {
        return -1;
    }
    let mut n = 0;
    for r in rows.iter().filter(|r| r.handle_at(slot, offset)) {
        unsafe { dst.add(n).write(r.kind) };
        n += 1;
    }
    n as i32
}

/// Output stable positions. An omitted array receives i32::MIN, and a
/// retained array receives its complemented descriptor position.
///
/// # Safety
/// Pin count initialized rows and count separate, writable position words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_texture_order(
    data: *mut Texture,
    count: i32,
    arrays: i32,
    dst: *mut i32,
) -> i32 {
    let Some(rows) = (unsafe { textures(data, count) }) else {
        return -1;
    };
    if count == 0 {
        return 0;
    }
    if dst.is_null() {
        return -1;
    }
    let mut n = 0;
    for (i, row) in rows.iter().enumerate() {
        let result = if arrays != 0 {
            row.length
        } else if row.length > 1 {
            i32::MIN
        } else {
            n += 1;
            n - 1
        };
        unsafe { dst.add(i).write(result) }
    }
    if arrays == 0 {
        n
    } else if unsafe { feo_ryu_texture_positions(dst, count) } == 0 {
        count
    } else {
        -1
    }
}

pub(crate) fn bias(
    rows: &mut [Texture],
    set: i32,
    binding: i32,
    length: i32,
    image: bool,
    wrap: bool,
    entries: &mut i32,
) -> i32 {
    if length < 1 || (image && length != 1) {
        return -1;
    }
    let Some(i) = rows
        .iter()
        .position(|r| r.set == set && r.binding == binding)
    else {
        return -1;
    };
    let target = rows[i];
    if let Some(prior) = rows
        .iter()
        .find(|r| r.handle == target.handle && r.slot == target.slot && r.bias >= 0)
    {
        return prior.bias;
    }
    let Some(end) = length
        .checked_mul(if wrap { 2 } else { 1 })
        .and_then(|n| n.checked_add(*entries))
    else {
        return -1;
    };
    if end > BIAS_LIMIT {
        return -1;
    }
    rows[i].bias = *entries;
    *entries = end;
    rows[i].bias
}

/// Aliased handles share the first entry of the buffer image bias table.
/// Images and textures use separate lists but consume a common budget.
///
/// # Safety
/// Pin count exclusive rows and one disjoint writable ledger word.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_texture_bias(
    data: *mut Texture,
    count: i32,
    set: i32,
    binding: i32,
    length: i32,
    image: i32,
    wrap: i32,
    entries: *mut i32,
) -> i32 {
    let Some(rows) = (unsafe { textures(data, count) }) else {
        return -1;
    };
    if entries.is_null() {
        return -1;
    }
    bias(rows, set, binding, length, image != 0, wrap != 0, unsafe {
        &mut *entries
    })
}

const MAP: usize = 144;

// Each half of the inverse map holds system attributes followed by 32
// four-component user attributes. Zero is absent, an offset is stored +1.
pub(crate) fn io_index(
    storage: i32,
    variable: i32,
    location: i32,
    component: i32,
) -> Option<usize> {
    let start = match storage {
        1 => 0,
        3 => MAP,
        _ => return None,
    };
    let index = match (variable, location, component) {
        (23, 0, 0..=3) => component,
        (22, 0, 0) => 4,
        (5, 0, 0..=7) => 5 + component,
        (19, 0, 0) => 13,
        (41, 0, 0) => 14,
        (42, 0, 0) => 15,
        (38, 0..=31, 0..=3) => 16 + location * 4 + component,
        _ => return None,
    };
    Some(start + index as usize)
}

/// Expand the compact reservation maps into ordered IoDefinition rows and
/// a constant-time reverse index. Skip fixed geometry's padding word.
///
/// # Safety
/// Supply two pinned 144-word maps, input + output five-word rows, and a
/// separate 288-byte reverse map. All three spans must be disjoint.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_io_entries(
    maps: *const i32,
    words: i32,
    input: i32,
    output: i32,
    rows: *mut [i32; 5],
    reverse: *mut u8,
) -> i32 {
    if maps.is_null()
        || rows.is_null()
        || reverse.is_null()
        || words != 2 * MAP as i32
        || input as usize > MAP
        || output as usize > MAP
    {
        return -1;
    }
    let maps = unsafe { slice::from_raw_parts(maps, MAP * 2) };
    let lookup = unsafe { slice::from_raw_parts_mut(reverse, MAP * 2) };
    lookup.fill(0);
    let mut n = 0;
    for (storage, map, size) in [(1, &maps[..MAP], input), (3, &maps[MAP..], output)] {
        for (offset, &key) in map[..size as usize].iter().enumerate() {
            if key == 0 {
                continue;
            }
            let (variable, location, component) = (key & 255, (key >> 8) & 255, key >> 16);
            let Some(index) = io_index(storage, variable, location, component) else {
                return -1;
            };
            if lookup[index] != 0 {
                return -1;
            }
            lookup[index] = (offset + 1) as u8;
            unsafe {
                rows.add(n)
                    .write([storage, variable, location, component, offset as i32])
            };
            n += 1;
        }
    }
    n as i32
}

/// # Safety
/// The caller pins the 288-byte reverse index during the lookup.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_io_offset(
    reverse: *const u8,
    storage: i32,
    variable: i32,
    location: i32,
    component: i32,
) -> i32 {
    if reverse.is_null() {
        return -1;
    }
    io_index(storage, variable, location, component)
        .map_or(-1, |i| unsafe { *reverse.add(i) } as i32 - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_tables_and_invalid_arguments_do_not_write_out_of_bounds() {
        let mut value = 0x4321;
        let mut texture = Texture::default();
        let mut header = Storage::default();
        let mut rows = [[-2; 6]; STORAGE];
        let null = std::ptr::null_mut();
        unsafe {
            assert_eq!(
                feo_ryu_storage_slot(&mut header, rows.as_mut_ptr(), 31, 0, 0, 1, 1, &mut value),
                -1
            );
            assert_eq!(rows, [[-2; 6]; STORAGE]);
            assert_eq!(feo_ryu_texture_merge(null, 0, &mut texture, 0), -1);
            assert_eq!(feo_ryu_texture_merge(null, 1, &mut texture, 0), -2);
            assert_eq!(feo_ryu_texture_order(null, 0, 1, &mut value), 0);
            assert_eq!(feo_ryu_texture_order(null, 1, 1, &mut value), -1);
            assert_eq!(feo_ryu_texture_types(null, -1, 0, 0, &mut value), -1);
            assert_eq!(feo_ryu_texture_lookup(null, 0, 0, 0, 0), -1);
            assert_eq!(feo_ryu_texture_lookup(null, 0, 2, 0, 0), 0);
            assert_eq!(feo_ryu_texture_bias(null, 0, 1, 0, 1, 1, 0, &mut value), -1);
            assert_eq!(feo_ryu_io_offset(std::ptr::null(), 1, 23, 0, 0), -1);
            assert_eq!(value, 0x4321);
        }
    }

    #[test]
    fn storage_tables_preserve_aliases_and_first_bounds_actions() {
        for seed in 0..256 {
            let mut table = Storage::default();
            let mut rows = [[0; 6]; STORAGE];
            let mut written = 0u32;
            let mut bounded = 0u32;
            for i in 0..32 {
                let bank = [0, 3, 24, GLOBAL_MAP][(seed + i) as usize % 4];
                let word = (seed << 8) | i;
                let write = seed & (1 << (i % 8)) != 0;
                let mask = 1 << i;
                let result = table.bind(&mut rows, bank, word, write, true).unwrap();
                let action = match bank {
                    0 => 2,
                    GLOBAL_MAP => 0,
                    _ => 1,
                };
                assert_eq!(result, (i as usize, action));
                if write {
                    written |= mask;
                }
                if action != 0 {
                    bounded |= mask;
                }
                rows[i as usize][1] = i + seed;
                let mut decoded = (-1, -1);
                let found = unsafe {
                    feo_ryu_storage_info(
                        rows.as_ptr(),
                        table.count,
                        i + seed,
                        &mut decoded.0,
                        &mut decoded.1,
                    )
                };
                assert_eq!((found, decoded), (1, (bank, word)));
                assert_eq!(
                    table.bind(&mut rows, bank + 256, word + 65536, false, false),
                    Some((i as usize, 0))
                );
            }
            assert_eq!((table.written, table.bounded), (written, bounded));
            assert!(table.bind(&mut rows, 1, -1, true, true).is_none());
            assert_eq!(table.count, 32);
        }
    }

    #[test]
    fn stable_scalar_then_array_order_and_duplicate_binding_numbers() {
        for seed in 0usize..256 {
            let mut rows: Vec<_> = (0..=seed)
                .map(|i| Texture {
                    binding: (i % 17) as i32,
                    length: [0, 1, 2, 1, 8][(i + seed) % 5],
                    ..Texture::default()
                })
                .collect();
            let mut order = vec![0; rows.len()];
            let n = rows.len() as i32;
            for arrays in [false, true] {
                let mut indices: Vec<_> = (0..rows.len())
                    .filter(|&i| arrays || rows[i].length <= 1)
                    .collect();
                indices.sort_by_key(|&i| rows[i].length > 1);
                let count = unsafe {
                    feo_ryu_texture_order(rows.as_mut_ptr(), n, arrays.into(), order.as_mut_ptr())
                };
                assert_eq!(count as usize, indices.len());
                for (position, &index) in indices.iter().enumerate() {
                    assert_eq!(
                        order[index],
                        if rows[index].length > 1 {
                            !(position as i32)
                        } else {
                            position as i32
                        }
                    );
                }
                if arrays {
                    for binding in 0..20 {
                        let expected = indices
                            .iter()
                            .position(|&i| rows[i].binding == binding)
                            .map_or(-1, |i| i as i32);
                        assert_eq!(descriptor(&rows, binding), expected);
                    }
                } else {
                    for (i, r) in rows.iter().enumerate() {
                        assert_eq!(order[i] == i32::MIN, r.length > 1)
                    }
                }
            }
        }
    }

    #[test]
    fn scalar_queries_keep_the_first_accurate_type_and_array_keys_do_not_alias() {
        for slot in -1..255 {
            let mut first = Texture {
                slot,
                handle: 0x4567_1234,
                length: 1,
                kind: 2,
                ..Texture::default()
            };
            assert_eq!(first.merge(&[], 3), -1);
            first.binding = 50;
            let mut sample = Texture { kind: 3, ..first };
            assert_eq!(sample.merge(&[first], 32 | 4), 0);
            assert_eq!((sample.kind, sample.flags, sample.accurate), (3, 7, 1));
            let mut query = Texture { kind: 1, ..first };
            assert_eq!(query.merge(&[sample], 8), 0);
            assert_eq!((query.kind, query.flags), (3, 15));
            assert!(query.handle_at(slot.max(0), 0x1234));
            let mut array = Texture { length: 2, ..query };
            assert_eq!(array.merge(&[sample], 32), -1);
            let mut different = Texture { kind: 1, ..array };
            assert_eq!(different.merge(&[array], 32), -1);
            let mut rows = [sample, array, different];
            unsafe { feo_ryu_texture_lookup(rows.as_mut_ptr(), 3, 3, 50, 0) };
            assert_eq!(rows[0].kind, 3 | ARRAY);
            assert_eq!(rows[1].key_type, 3);
        }
    }

    #[test]
    fn bias_is_shared_by_handle_but_not_by_descriptor_kind() {
        let texture = Texture {
            slot: 2,
            bias: -1,
            handle: 20,
            ..Texture::default()
        };
        let mut rows = [
            texture,
            Texture {
                binding: 1,
                format: 3,
                ..texture
            },
        ];
        let mut image = [texture];
        let mut entries = 0;
        assert_eq!(bias(&mut rows, 0, 0, 255, false, true, &mut entries), 0);
        assert_eq!(bias(&mut rows, 0, 1, 16, false, false, &mut entries), 0);
        assert_eq!(bias(&mut image, 0, 0, 2, true, false, &mut entries), -1);
        assert_eq!(bias(&mut image, 0, 0, 1, true, true, &mut entries), 510);
        assert_eq!(entries, BIAS_LIMIT);
        assert_eq!(
            bias(&mut [texture], 0, 0, 1, false, false, &mut entries),
            -1
        );
        assert_eq!(
            bias(&mut [texture], 0, 0, i32::MAX, false, true, &mut entries),
            -1
        );
    }

    #[test]
    fn inverse_reservation_index_round_trips_sparse_maps_and_fixed_holes() {
        for seed in 0i32..256 {
            let mut data = [0; 14 + 2 * MAP];
            data[..9].copy_from_slice(&[
                seed & 1,
                1,
                seed % 3,
                seed & 7,
                seed,
                seed.wrapping_mul(17731),
                7 ^ (seed & 7),
                255 - seed,
                !seed.wrapping_mul(7649),
            ]);
            let mut entries = [[0; 5]; MAP * 2];
            let mut reverse = [0; MAP * 2];
            let n = unsafe {
                assert_eq!(
                    crate::resource_plan::feo_ryu_reservations(
                        data.as_mut_ptr(),
                        data.len() as i32
                    ),
                    0
                );
                feo_ryu_io_entries(
                    data[14..].as_ptr(),
                    (MAP * 2) as i32,
                    data[12],
                    data[13],
                    entries.as_mut_ptr(),
                    reverse.as_mut_ptr(),
                )
            };
            assert_eq!(n, data[12] + data[13] - i32::from(seed % 3 == 2));
            for &[storage, variable, location, component, offset] in &entries[..n as usize] {
                let expected = data[14 + if storage == 1 { 0 } else { MAP } + offset as usize];
                assert_eq!(expected, variable | (location << 8) | (component << 16));
                let actual = unsafe {
                    feo_ryu_io_offset(reverse.as_ptr(), storage, variable, location, component)
                };
                assert_eq!(actual, offset);
            }
            for (s, v, l, c) in [
                (1, 38, -1, 0),
                (3, 38, 32, 0),
                (1, 38, 0, 4),
                (2, 23, 0, 0),
                (3, 5, 0, 8),
            ] {
                assert_eq!(
                    unsafe { feo_ryu_io_offset(reverse.as_ptr(), s, v, l, c) },
                    -1
                );
            }
        }
    }
}
