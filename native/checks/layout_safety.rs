// Invalid sizes are outside the C oracle's defined domain. Exercise them here
// with Rust overflow checks enabled and verify the combined transfer lookup.
#[path = "../layout.rs"]
mod layout;
use layout::*;

#[test]
fn invalid_geometry_fails_closed() {
    let base = TexDesc {
        target: 2,
        format: 0x30,
        width: 512,
        height: 512,
        depth: 32,
        levels: 9,
        ..Default::default()
    };
    for desc in [
        TexDesc {
            levels: u32::MAX,
            ..base
        },
        TexDesc {
            width: u32::MAX,
            ..base
        },
        TexDesc {
            width: 1 << 24,
            height: 1 << 24,
            depth: 1 << 24,
            ..base
        },
        TexDesc {
            height: u32::MAX,
            samples: 8,
            ..base
        },
        TexDesc {
            format: i32::MIN,
            ..base
        },
    ] {
        let mut shape = TexLayout::default();
        unsafe {
            nvn_tex_layout(&desc, &mut shape);
        }
        assert_eq!(shape.size, 0);
        assert!(level_info(&desc, 0).is_none());
    }
    assert!(level_info(&base, u32::MAX).is_none());
    let (mut w, mut h, mut row) = (0, 0, 0);
    unsafe {
        assert_eq!(nvn_tex_level_offset(&base, u32::MAX), 0);
        assert_eq!(nvn_tex_level_gobs(&base, u32::MAX), 0);
        assert_eq!(nvn_tbuf_rows(u64::MAX, 16, 64, &mut w, &mut h, &mut row), 0);
    }
}

#[test]
fn transfer_lookup_matches_individual_queries() {
    for i in 0u32..2000 {
        let d = TexDesc {
            target: (i % 10) as i32,
            format: [0x1, 0x1d, 0x26, 0x50, 0x7d, 0xa2][i as usize % 6],
            flags: [0, 0x20, 0x200, 0x2000, 0x2200, 8, 0x28][i as usize % 7],
            width: 1 + i * 7 % 4096,
            height: 1 + i * 13 % 4096,
            depth: 1 + i % 16,
            levels: 1 + i % 12,
            pkg_layout: if i % 3 == 0 { 0x404 } else { 0 },
            ..Default::default()
        };
        for index in 0..d.levels {
            let (full, cols, h, z, off) = level_info(&d, index).unwrap();
            let mut shape = TexLayout::default();
            let (mut height, mut depth) = (0, 0);
            unsafe {
                nvn_tex_layout(&d, &mut shape);
                nvn_tex_level_tiles(&d, index, &mut height, &mut depth);
                assert_eq!(cols, nvn_tex_level_gobs(&d, index));
                assert_eq!(off, nvn_tex_level_offset(&d, index));
            }
            assert_eq!((h, z), (height, depth));
            assert_eq!((full.size, full.layer_size), (shape.size, shape.layer_size));
            assert!(off < shape.layer_size);
        }
    }
}
