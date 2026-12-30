// SPDX-License-Identifier: MIT
//! Compare the compiled Rust ABI with the pinned renderer, then create its
//! actual textures on the default Metal device. No copied shader assets.
#![cfg(target_os = "macos")]

#[path = "../../native/checks/formats_rgb.rs"]
mod rgb;

use anyhow::{Context, Result, ensure};
use libloading::Library;
use objc2::{rc::autoreleasepool, runtime::ProtocolObject};
use objc2_metal::{
    MTLCreateSystemDefaultDevice, MTLDevice, MTLPixelFormat, MTLStorageMode, MTLTexture,
    MTLTextureDescriptor, MTLTextureSwizzle, MTLTextureSwizzleChannels, MTLTextureUsage,
};
use std::{env, fs, path::Path, process::Command, ptr};

fn run(cmd: &mut Command) -> Result<()> {
    ensure!(cmd.status()?.success(), "Command failed: {cmd:?}");
    Ok(())
}

fn build(work: &Path) -> Result<(Library, Library)> {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let cpu = env::var("FEO_CPU").unwrap_or_else(|_| "native".into());
    let staged = work.join("dm/gfx/nvn/nvn_mtl.m");
    fs::create_dir_all(staged.parent().unwrap())?;
    let original = repo.join("engine/dm/gfx/nvn/nvn_mtl.m");
    fs::copy(&original, &staged)?;
    run(Command::new(env!("CARGO_BIN_EXE_feo-install"))
        .args(["adapt", "formats"])
        .arg(work))?;

    // Only the six pure C functions under test. Remove their internal linkage
    // so the linker can export them, checking the adapted header at compile time.
    let body = |file: &Path, start: &str| -> Result<String> {
        let text = fs::read_to_string(file)?;
        let begin = text.find(start).context("Missing format functions")?;
        let end = text[begin..]
            .find("// A zero-copy buffer over")
            .context("Missing format boundary")?;
        Ok(text[begin..begin + end].to_owned())
    };
    let declarations = body(&staged, "extern int rb_packed_shift")?;
    ensure!(declarations.matches("extern ").count() == 6);
    let source = body(&original, "static int rb_packed_shift")?.replace("static ", "");
    let reference = work.join("reference.dylib");
    let rust = work.join("formats.dylib");
    let header = work.join("adapted.h");
    fs::write(&header, declarations)?;
    fs::write(work.join("rows.c"), source)?;
    let mut clang = Command::new("clang");
    clang
        .current_dir(repo)
        .arg(format!("-mcpu={cpu}"))
        .args([
            "-O2",
            "-Wall",
            "-Werror",
            "-dynamiclib",
            "-Iengine/dm/gfx/tex",
            "-Iengine/dm/gfx/nvn/include",
            "-include",
            "string.h",
            "-include",
            "nvn.h",
            "-include",
            "nvn_fmt_mtl.h",
            "-include",
        ])
        .arg(header);
    for (name, pixel) in [
        ("B5G6R5Unorm", MTLPixelFormat::B5G6R5Unorm),
        ("BGR5A1Unorm", MTLPixelFormat::BGR5A1Unorm),
        ("ABGR4Unorm", MTLPixelFormat::ABGR4Unorm),
    ] {
        clang.arg(format!("-DMTLPixelFormat{name}={}", pixel.0));
    }
    run(clang
        .arg(work.join("rows.c"))
        .arg("engine/dm/gfx/tex/nvn_fmt_mtl.c")
        .arg("-o")
        .arg(&reference))?;
    run(Command::new("rustc")
        .current_dir(repo)
        .args([
            "--edition=2024",
            "--crate-type=cdylib",
            "-Cpanic=abort",
            "-O",
        ])
        .arg(format!("-Ctarget-cpu={cpu}"))
        .args(["native/formats.rs", "-o"])
        .arg(&rust))?;
    // SAFETY: The two libraries were just built in this private test directory.
    unsafe { Ok((Library::new(reference)?, Library::new(rust)?)) }
}

type Map = unsafe extern "C" fn(i32, *mut u32, *mut u8) -> i32;

#[derive(Debug, PartialEq)]
struct Mapping {
    kind: i32,
    pixel: u32,
    channels: [u8; 6],
}

fn lookup(map: Map, f: i32, mask: u8) -> Mapping {
    let mut pixel = u32::MAX;
    let mut channels = [0xff; 6];
    let p = if mask & 1 != 0 {
        &mut pixel
    } else {
        ptr::null_mut()
    };
    let c = if mask & 2 != 0 {
        channels[1..].as_mut_ptr()
    } else {
        ptr::null_mut()
    };
    // SAFETY: Either null or four writable bytes surrounded by sentinels.
    let kind = unsafe { map(f, p, c) };
    assert_eq!((channels[0], channels[5]), (0xff, 0xff));
    Mapping {
        kind,
        pixel,
        channels,
    }
}

fn textures(
    dev: &ProtocolObject<dyn MTLDevice>,
    map: Map,
    width: usize,
    height: usize,
) -> Result<usize> {
    let mut counts = [0usize; 3];
    for f in 1..=0xa2 {
        let m = lookup(map, f, 3);
        counts[m.kind as usize] += 1;
        if m.kind == 0 {
            continue;
        }
        let pixel = MTLPixelFormat(m.pixel as usize);
        // SAFETY: Each mapping was compared with the pinned reference first.
        // Dimensions are nonzero and bounded by 131 pixels on both axes.
        let desc = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                pixel, width, height, false,
            )
        };
        if (250..=262).contains(&m.pixel) {
            desc.setStorageMode(MTLStorageMode::Private);
            desc.setUsage(MTLTextureUsage::ShaderRead | MTLTextureUsage::RenderTarget);
        } else {
            desc.setStorageMode(MTLStorageMode::Shared);
            desc.setUsage(MTLTextureUsage::ShaderRead);
            let [_, red, green, blue, alpha, _] = m.channels.map(MTLTextureSwizzle);
            desc.setSwizzle(MTLTextureSwizzleChannels {
                red,
                green,
                blue,
                alpha,
            });
        }
        let tex = dev
            .newTextureWithDescriptor(&desc)
            .with_context(|| format!("Rejected format {f:#x} at {width}x{height}"))?;
        ensure!(
            tex.pixelFormat() == pixel
                && tex.width() == width
                && tex.height() == height
                && tex.swizzle() == desc.swizzle(),
            "Wrong Metal properties for format {f:#x} at {width}x{height}"
        );
    }
    ensure!(
        counts[1] + counts[2] == 148,
        "Unexpected mapping counts: {counts:?}"
    );
    Ok(counts[1] + counts[2])
}

#[test]
#[ignore = "requires Apple silicon, Metal and the pinned engine"]
fn formats() -> Result<()> {
    let work = tempfile::tempdir()?;
    let (reference, rust) = build(work.path())?;
    // SAFETY: Both expose the signature declared in nvn_fmt_mtl.h. Symbols
    // remain scoped to their libraries throughout all GPU and CPU tests.
    let (c, rs) = unsafe {
        (
            reference.get::<Map>(b"nvn_fmt_to_mtl")?,
            rust.get::<Map>(b"nvn_fmt_to_mtl")?,
        )
    };
    ensure!(*c as usize != *rs as usize);
    for f in (-256..=512).chain([i32::MIN, i32::MAX]) {
        for mask in 0..4 {
            assert_eq!(
                lookup(*c, f, mask),
                lookup(*rs, f, mask),
                "format {f:#x}, outputs {mask}"
            );
        }
    }
    // Exact sRGB expectations from upstream t_fmt_mtl.
    for f in [0x37, 0x38, 0x45, 0x46, 0x47, 0x48, 0x4e, 0x9b, 0x9c] {
        assert!(matches!(
            lookup(*rs, f, 1).pixel,
            71 | 81 | 131 | 133 | 135 | 153
        ));
    }
    for f in 0x87..=0x94 {
        assert!((186..=200).contains(&lookup(*rs, f, 1).pixel));
    }
    autoreleasepool(|_| -> Result<()> {
        let dev = MTLCreateSystemDefaultDevice().context("Missing Metal device")?;
        let baseline = textures(&dev, *rs, 120, 120)?;
        let mut created = 0;
        for pass in 0..200 {
            created += autoreleasepool(|_| {
                textures(&dev, *rs, 1 + (pass * 5) % 127, 1 + (pass * 13) % 131)
            })?;
        }
        println!(
            "{}: {baseline} baseline textures and {created} textures over 200 passes",
            dev.name()
        );
        Ok(())
    })?;
    rgb::compare(&reference, &rust)
}
