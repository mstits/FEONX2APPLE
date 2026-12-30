// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// Rust adaptation of the NVN layout rules documented in nxnative nvn_tex.c,
// including digitalhivehub's corrections. The block-linear layout algorithm
// derives from deko3d dk_image.cpp (zlib, Copyright (C) 2018-2020 fincs).
// This is a modified implementation. Dimensions are in texels unless noted.

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct TexDesc {
    pub target: i32,
    pub format: i32,
    pub flags: i32,
    pub samples: i32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub levels: u32,
    pub stride: u32,
    pub pkg_layout: u16,
    pub gob_order: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct TexLayout {
    pub size: u64,
    pub layer_size: u64,
    pub align: u32,
    pub layers: u32,
    pub bpb: u32,
    pub tile_h: u32,
    pub tile_d: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct Fmt {
    pub bpb: u8,
    pub bw: u8,
    pub bh: u8,
}

const _: () = {
    assert!(size_of::<TexDesc>() == 40);
    assert!(size_of::<TexLayout>() == 40);
    assert!(size_of::<Fmt>() == 3);
};

const fn format_info(id: usize) -> Fmt {
    // Linear and sRGB ASTC share the same sequence of footprints.
    const ASTC: [(u8, u8); 14] = [
        (4, 4),
        (5, 4),
        (5, 5),
        (6, 5),
        (6, 6),
        (8, 5),
        (8, 6),
        (8, 8),
        (10, 5),
        (10, 6),
        (10, 8),
        (10, 10),
        (12, 10),
        (12, 12),
    ];
    let bpb = match id {
        0x01..=0x04 | 0x31 | 0x51..=0x52 => 1,
        0x05..=0x09
        | 0x0d..=0x10
        | 0x32
        | 0x39..=0x3c
        | 0x53..=0x54
        | 0x57..=0x58
        | 0x95..=0x98 => 2,
        0x19..=0x1c | 0x5d..=0x5e => 3,
        0x0a..=0x0c
        | 0x11..=0x15
        | 0x25..=0x28
        | 0x33..=0x35
        | 0x37..=0x38
        | 0x3d..=0x40
        | 0x55..=0x56
        | 0x59..=0x5a
        | 0x63..=0x64
        | 0x69..=0x70
        | 0x99..=0x9c => 4,
        0x1d..=0x21 | 0x5f..=0x60 => 6,
        0x16..=0x18 | 0x29..=0x2d | 0x36 | 0x5b..=0x5c | 0x65..=0x66 | 0x71..=0x75 | 0xa2 => 8,
        0x22..=0x24 | 0x61..=0x62 => 12,
        0x2e..=0x30 | 0x67..=0x68 | 0x76..=0x78 => 16,
        0x41..=0x50 => {
            let bytes = if matches!(id,0x41..=0x42 | 0x45..=0x46 | 0x49..=0x4a) {
                8
            } else {
                16
            };
            return Fmt {
                bpb: bytes,
                bw: 4,
                bh: 4,
            };
        }
        0x79..=0x94 => {
            let (bw, bh) = ASTC[(id - 0x79) % 14];
            return Fmt { bpb: 16, bw, bh };
        }
        _ => 0,
    };
    Fmt { bpb, bw: 1, bh: 1 }
}

#[unsafe(no_mangle)]
pub(crate) static g_nvn_fmt_lut: [Fmt; 256] = {
    let mut table = [format_info(0); 256];
    let mut id = 1;
    while id < table.len() {
        table[id] = format_info(id);
        id += 1;
    }
    table
};

const BUFFER: i32 = 10;
const LINEAR: i32 = 0x50;
const SPARSE: i32 = 0x20;
const COMPRESSIBLE: i32 = 8;
const MINIMAL: i32 = 0x200;
const SINGLE_GOB: i32 = 0x2000;
const PAGE: u32 = 65536;
const MAX_MIPS: u32 = u32::BITS;

impl TexDesc {
    fn fmt(&self) -> Fmt {
        g_nvn_fmt_lut
            .get(self.format as usize)
            .copied()
            .unwrap_or(format_info(0))
    }
    fn linear(&self) -> bool {
        self.target == BUFFER || self.flags & LINEAR != 0
    }
    fn compressed_kind(&self, f: Fmt) -> bool {
        self.flags & COMPRESSIBLE != 0
            && !self.linear()
            && ((0x31..=0x36).contains(&self.format) || f.bw == 1 && matches!(f.bpb, 4 | 8 | 16))
    }
    fn samples_xy(&self) -> (u32, u32) {
        match self.samples {
            2 => (2, 1),
            4 => (2, 2),
            8 => (4, 2),
            _ => (1, 1),
        }
    }
    fn layers(&self) -> Option<u32> {
        match self.target {
            3 => Some(self.height.max(1)),
            4 | 6 | 9 => Some(self.depth.max(1)),
            8 => Some(6),
            _ => None,
        }
    }
    fn height_px(&self) -> u32 {
        if matches!(self.target, 0 | 3) {
            1
        } else {
            self.height
        }
    }
}

// One group of bytes (GOB) is 64 bytes wide and 8 block rows high.
// h and d are powers of two expressed as shifts in groups, not texels.
#[derive(Clone, Copy, Default)]
struct Tile {
    h: u32,
    d: u32,
}
impl Tile {
    fn columns(self) -> u32 {
        (128u32 >> (self.h + self.d)).max(1)
    }
    fn fit(self, rows: u32, slices: u32) -> Self {
        // ceil(log2(n)) = bit width of n-1. Collapse heights smaller than one group.
        let height = (rows.saturating_sub(1)) >> 3;
        Self {
            h: self.h.min(32 - height.leading_zeros()),
            d: self.d.min(32 - slices.saturating_sub(1).leading_zeros()),
        }
    }
}

struct Mip {
    bytes: u32,
    rows: u32,
    slices: u32,
}
impl Mip {
    fn fills(&self, tile: Tile, columns: u32) -> bool {
        self.bytes >= columns * 64 && self.rows >= 8 << tile.h && self.slices >= 1 << tile.d
    }
}

struct Geometry<'a> {
    desc: &'a TexDesc,
    fmt: Fmt,
    width: u32,
    height: u32,
    depth: u32,
    sparse: bool,
    width_log: u32,
}
impl<'a> Geometry<'a> {
    #[inline(always)]
    fn new(desc: &'a TexDesc) -> Option<Self> {
        let fmt = desc.fmt();
        if desc.linear() || fmt.bpb == 0 || desc.levels > MAX_MIPS {
            return None;
        }
        let (sx, sy) = desc.samples_xy();
        let width = desc.width.checked_mul(sx)?;
        let height = if matches!(desc.target, 0 | 3) {
            1
        } else {
            desc.height.checked_mul(sy)?
        };
        let depth = if desc.target == 2 {
            desc.depth.max(1)
        } else {
            1
        };
        // Every subsequent mip is narrower. Reserve space for row alignment.
        let row = width.div_ceil(fmt.bw as u32).checked_mul(fmt.bpb as u32)?;
        row.checked_add(63)?;
        Some(Self {
            desc,
            fmt,
            width,
            height,
            depth,
            sparse: desc.flags & SPARSE != 0,
            width_log: ((desc.pkg_layout.saturating_sub(1) >> 8) & 15) as u32,
        })
    }

    #[inline]
    fn mip(&self, index: u32) -> Mip {
        let cols = (self.width >> index).saturating_sub(1) / (self.fmt.bw as u32) + 1;
        Mip {
            bytes: cols * self.fmt.bpb as u32,
            rows: (self.height >> index).saturating_sub(1) / (self.fmt.bh as u32) + 1,
            slices: (self.depth >> index).max(1),
        }
    }

    fn standard(&self) -> Option<Tile> {
        let (h, d) = match (self.desc.target, self.fmt.bpb) {
            (0 | 3, _) => return None,
            (2, 1 | 2) => (2, 5),
            (2, 4) => (2, 4),
            (2, 8 | 16) => (1, 4),
            (_, 1) => (5, 0),
            (_, 2 | 4) => (4, 0),
            (_, 8 | 16) => (3, 0),
            _ => return None,
        };
        Some(Tile { h, d })
    }
    fn sparse_tile(&self, tile: Tile) -> Tile {
        if self.desc.pkg_layout == 0 && self.desc.target != 2 {
            self.standard().unwrap_or(tile)
        } else {
            tile
        }
    }
    fn initial(&self) -> Tile {
        if self.desc.pkg_layout != 0 {
            let spec = (self.desc.pkg_layout - 1) as u32;
            return Tile {
                h: if matches!(self.desc.target, 0 | 3) {
                    0
                } else {
                    spec & 15
                },
                d: if self.desc.target == 2 {
                    (spec >> 4) & 15
                } else {
                    0
                },
            };
        }
        if self.sparse
            && let Some(t) = self.standard()
            && self.mip(0).fills(t, t.columns())
        {
            return t;
        }
        if !self.sparse && self.desc.flags & (MINIMAL | SINGLE_GOB) == SINGLE_GOB {
            return Tile::default();
        }
        let choose = |n: u32| n.max(1).ilog2().min(4);
        match self.desc.target {
            0 | 3 => Tile::default(),
            2 => Tile {
                h: 0,
                d: choose(self.depth.saturating_add(self.depth / 2)),
            },
            _ => {
                // NVN truncates 1.5 * block rows / 8 before choosing a power of two.
                let rows = self.height.div_ceil(self.fmt.bh as u32);
                Tile {
                    h: choose(rows.saturating_mul(3) / 16),
                    d: 0,
                }
            }
        }
    }
    #[inline(always)]
    fn columns(&self, mip: &Mip, tile: Tile) -> u32 {
        let count = mip.bytes.div_ceil(64);
        if self.width_log == 0 && !self.sparse {
            return count;
        }
        let t = self.sparse_tile(tile);
        let step = if self.width_log == 0 {
            t.columns()
        } else {
            1 << self.width_log
        };
        // A mip fitting a full tile implies that all its ancestors fit too.
        if mip.fills(t, step) {
            (count + step - 1) & !(step - 1)
        } else {
            count
        }
    }

    // CAPTURE records a requested mip's starting byte during the same traversal
    // used to size the layer. Layout-only queries compile out this bookkeeping.
    fn walk<const CAPTURE: bool>(&self, levels: u32, tile: Tile, level: u32) -> Option<(u64, u64)> {
        let mut offset = 0;
        let mut bytes = 0u64;
        for i in 0..levels {
            if CAPTURE && i == level {
                offset = bytes;
            }
            let m = self.mip(i);
            let t = tile.fit(m.rows, m.slices);
            let columns = u64::from(self.columns(&m, tile));
            let groups = ((m.rows - 1) >> (3 + t.h)) + 1;
            let slices = ((m.slices - 1) >> t.d) + 1;
            let n = columns * u64::from(groups);
            let block_bytes = u64::from(slices) << (9 + t.h + t.d);
            bytes = bytes.checked_add(n.checked_mul(block_bytes)?)?;
        }
        Some((bytes, offset))
    }

    fn layer<const CAPTURE: bool>(&self, tile: Tile, level: u32) -> Option<(u64, u64)> {
        let (bytes, offset) = self.walk::<CAPTURE>(self.desc.levels.max(1), tile, level)?;
        let mut align = if self.sparse { PAGE as u64 } else { 1 };
        if self.desc.layers().is_some() {
            let shift = if self.width_log != 0 {
                self.width_log + tile.h + tile.d
            } else {
                let rows = self.desc.height_px().div_ceil(self.fmt.bh as u32);
                tile.fit(rows, 1).h
            };
            align = align.max(512u64 << shift);
        }
        Some((bytes.checked_add(align - 1)? & !(align - 1), offset))
    }

    // Only MINIMAL needs the size of every mip to choose a tile. Queries for
    // a single level avoid a complete layout walk in all other cases.
    fn compare_minimal(&self, tile: Tile) -> bool {
        self.desc.flags & MINIMAL != 0
            && !self.sparse
            && self.desc.pkg_layout == 0
            && tile.h + tile.d != 0
    }
    fn selected_tile(&self) -> Option<Tile> {
        let tile = self.initial();
        if self.compare_minimal(tile)
            && self.layer::<false>(tile, 0)?.0 != self.layer::<false>(Tile::default(), 0)?.0
        {
            return Some(Tile::default());
        }
        Some(tile)
    }

    fn block_layout<const CAPTURE: bool>(&self, level: u32) -> Option<(TexLayout, u64)> {
        let mut tile = self.initial();
        let (mut layer_size, mut offset) = self.layer::<CAPTURE>(tile, level)?;
        if self.compare_minimal(tile) {
            let compact = self.layer::<CAPTURE>(Tile::default(), level)?;
            if compact.0 != layer_size {
                tile = Tile::default();
                (layer_size, offset) = compact;
            }
        }
        let layers = self.desc.layers().unwrap_or(1);
        let mut size = layer_size.checked_mul(u64::from(layers))?;
        let mut align = if self.sparse { PAGE } else { 512 };
        if self.desc.compressed_kind(self.fmt) {
            align = PAGE;
            size = size.checked_next_multiple_of(PAGE as u64)?;
        }
        Some((
            TexLayout {
                size,
                layer_size,
                align,
                layers,
                bpb: self.fmt.bpb as u32,
                tile_h: tile.h,
                tile_d: tile.d,
            },
            offset,
        ))
    }
}

fn layout(d: &TexDesc) -> Option<TexLayout> {
    let fmt = d.fmt();
    let bpb = fmt.bpb as u32;
    let layers = d.layers().unwrap_or(1);
    let mut out = TexLayout {
        align: 512,
        layers,
        bpb,
        ..Default::default()
    };
    if bpb == 0 {
        return Some(out);
    }
    if d.target == BUFFER {
        out.align = if bpb == 12 { 4 } else { bpb };
        out.layer_size = u64::from(bpb) * u64::from(d.width);
        out.size = out.layer_size;
    } else if d.linear() {
        out.align = if d.flags & 0x40 != 0 { 128 } else { 32 };
        let pitch = if d.stride != 0 {
            d.stride
        } else {
            d.width
                .div_ceil(fmt.bw as u32)
                .checked_mul(bpb)?
                .checked_next_multiple_of(out.align)?
        };
        // Even compressed linear surfaces use pixel rows for the total size.
        out.layer_size = u64::from(pitch) * u64::from(d.height_px());
        out.size = out.layer_size;
    } else {
        out = Geometry::new(d)?.block_layout::<false>(0)?.0;
    }
    Some(out)
}

pub(crate) fn level_info(desc: &TexDesc, level: u32) -> Option<(TexLayout, u32, u32, u32, u64)> {
    if level >= desc.levels.max(1) {
        return None;
    }
    let g = Geometry::new(desc)?;
    let (l, offset) = g.block_layout::<true>(level)?;
    let tile = Tile {
        h: l.tile_h,
        d: l.tile_d,
    };
    let m = g.mip(level);
    let t = tile.fit(m.rows, m.slices);
    let columns = g.columns(&m, tile);
    columns.checked_mul(64)?;
    Some((l, columns, t.h, t.d, offset))
}

// C ABI of nvn_tex.h. Callers supply initialized, readable descriptors and
// writable outputs for the duration of the call. No pointers escape.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn nvn_tex_layout(d: *const TexDesc, out: *mut TexLayout) {
    if !out.is_null() {
        let result = unsafe { d.as_ref() }.and_then(layout).unwrap_or(TexLayout {
            align: 512,
            ..Default::default()
        });
        unsafe { out.write(result) }
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn nvn_tex_data_size(l: *const TexLayout) -> u64 {
    let Some(l) = (unsafe { l.as_ref() }) else {
        return 0;
    };
    l.layer_size.saturating_mul(l.layers as u64).min(l.size)
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn nvn_tex_level_offset(d: *const TexDesc, level: u32) -> u64 {
    if level == 0 || level > MAX_MIPS {
        return 0;
    }
    let Some(g) = unsafe { d.as_ref() }.and_then(Geometry::new) else {
        return 0;
    };
    g.selected_tile()
        .and_then(|t| g.walk::<false>(level, t, 0))
        .map(|pair| pair.0)
        .unwrap_or(0)
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn nvn_tex_level_gobs(d: *const TexDesc, level: u32) -> u32 {
    if level >= MAX_MIPS {
        return 0;
    }
    let Some(g) = unsafe { d.as_ref() }.and_then(Geometry::new) else {
        return 0;
    };
    let m = g.mip(level);
    if !g.sparse && g.width_log == 0 {
        return m.bytes.div_ceil(64);
    }
    g.columns(&m, g.initial())
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn nvn_tex_level_tiles(
    d: *const TexDesc,
    level: u32,
    h: *mut u32,
    z: *mut u32,
) {
    if h.is_null() || z.is_null() {
        return;
    }
    let tile = unsafe { d.as_ref() }
        .filter(|_| level < MAX_MIPS)
        .and_then(Geometry::new)
        .and_then(|g| {
            let m = g.mip(level);
            Some(g.selected_tile()?.fit(m.rows, m.slices))
        })
        .unwrap_or_default();
    unsafe {
        h.write(tile.h);
        z.write(tile.d)
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn nvn_tex_sparse_tiles(
    d: *const TexDesc,
    w: *mut u32,
    h: *mut u32,
    z: *mut u32,
) -> i32 {
    if w.is_null() || h.is_null() || z.is_null() {
        return 0;
    }
    let info = unsafe { d.as_ref() }
        .and_then(Geometry::new)
        .filter(|g| g.sparse);
    let Some(g) = info else {
        unsafe {
            w.write(0);
            h.write(0);
            z.write(0)
        }
        return 0;
    };
    let t = g.sparse_tile(g.initial());
    let (sx, sy) = g.desc.samples_xy();
    let gw = t.columns();
    let width = gw * 64 / u32::from(g.fmt.bpb) * u32::from(g.fmt.bw) / sx;
    let height = if matches!(g.desc.target, 0 | 3) {
        1
    } else {
        (8 << t.h) * u32::from(g.fmt.bh) / sy
    };
    unsafe {
        w.write(width);
        h.write(height);
        z.write(1 << t.d)
    }
    (0..g.desc.levels.max(1))
        .take_while(|&i| g.mip(i).fills(t, gw))
        .count() as i32
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn nvn_tbuf_rows(
    n: u64,
    bpb: u32,
    align: u32,
    w: *mut u32,
    h: *mut u32,
    row: *mut u32,
) -> i32 {
    const LIMIT: u64 = 16384;
    if n == 0 || bpb == 0 || w.is_null() || h.is_null() || row.is_null() {
        return 0;
    }
    let width = n.min(LIMIT);
    let pitch = (width * u64::from(bpb)).next_multiple_of(u64::from(align.max(1)));
    let (Ok(height), Ok(stride)) = (u32::try_from(n.div_ceil(LIMIT)), u32::try_from(pitch)) else {
        return 0;
    };
    unsafe {
        w.write(width as u32);
        h.write(height);
        row.write(stride)
    }
    i32::from(height == 1 || pitch == LIMIT * u64::from(bpb))
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn nvn_tex_storage_class(d: *const TexDesc, nvn2: i32) -> i32 {
    let Some(d) = (unsafe { d.as_ref() }) else {
        return 0x100;
    };
    let f = d.fmt();
    if !d.compressed_kind(f) {
        return if nvn2 != 0 || d.linear() {
            0x100
        } else {
            0x1fe
        };
    }
    let ms = match d.samples {
        8.. => 3,
        4..=7 => 2,
        2..=3 => 1,
        _ => 0,
    };
    if (0x31..=0x36).contains(&d.format) {
        0x120 + (d.format - 0x31) * 4 + ms
    } else {
        0x140 + i32::from(f.bpb) * 4 + ms
    }
}
