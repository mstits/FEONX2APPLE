//! Query the device once without compiling a helper in each work directory.
use anyhow::{Context, Result, ensure};
use objc2_metal::{MTLCreateSystemDefaultDevice, MTLDevice};

fn valid_architecture(name: &str) -> bool {
    name.strip_prefix("applegpu_").is_some_and(|suffix| {
        !suffix.is_empty()
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

pub(crate) fn run() -> Result<()> {
    let device = MTLCreateSystemDefaultDevice().context("No default Metal device")?;
    let name = device.architecture().name().to_string();
    ensure!(
        valid_architecture(&name),
        "Unknown Metal architecture {name:?}"
    );
    println!("{name}");
    Ok(())
}

#[test]
fn architecture_is_one_component() {
    for name in ["applegpu_g14s", "applegpu_g16s", "applegpu_g16_2"] {
        assert!(valid_architecture(name));
    }
    for name in ["", "g16s", "applegpu_", "applegpu_../", "applegpu_g16s\n"] {
        assert!(!valid_architecture(name));
    }
}
