//! Preserve the upstream shader and ray-tracing tool entry points.
use anyhow::{Result, ensure};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for name in ["_split_args", "wide_atomics", "check_msl"] {
        ensure!(
            script.matches(&format!("def {name}(")).count() == 1,
            "Unexpected image atomic hook {name}"
        );
    }
    *script = r#"def _split_args(text):
    return _feo_shader('atomic', '_split_args', source=text)


def wide_atomics(source):
    if '_rg32ui' not in source or '.atomic_' not in source: return source
    return _feo_shader('atomic', 'wide_atomics', source=source)


def check_msl(source):
    if 'tomic' not in source: return source
    return _feo_shader('atomic', 'check_msl', source=source)
"#
    .into();
    Ok(())
}
