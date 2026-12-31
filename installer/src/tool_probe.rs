//! Observe imports in the build interpreter. Let the packer check the resulting
//! inventory and run the remaining native tools in the same invocation.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (start, stop, replacement) in [
        (
            "def check_capstone():",
            "def _feo_sdk_limits():",
            r#"def _feo_python(mode, modules, env=None, *native):
    found = [m for m in modules if _importable(m)]
    if 'compression.zstd' in modules and 'compression.zstd' not in found and _importable('backports.zstd'):
        found.append('backports.zstd')
    major, version, wheel = 0, '', ''
    if len(found) == len(modules):
        import capstone
        major, version = capstone.cs_version()[0], capstone.__version__
        lib = getattr(getattr(capstone, '_cs', None), '_name', None)
        if lib: wheel = str(Path(os.fsdecode(lib)).resolve())
    _feo_scheduler(env, 'python', mode, sys.executable, json.dumps([found, major, version, wheel]), *native)


def check_capstone(*, survey=False):
    if survey: _feo_python('survey', ('lz4.block', 'capstone'))
    else: _feo_python('capstone', ('capstone',))


def check_prereqs(env, xlate, mac=True):
    _feo_python('build', ('lz4.block', 'capstone', 'fontTools', 'zbic', 'compression.zstd'),
                env, 'check', xlate, str(FIRST_START_S), *_feo_sdk_limits())


"#,
        ),
        (
            "def check_native_python():",
            "def _importable(m):",
            r#"def check_native_python():
    # A native interpreter needs no subprocess to confirm it is not translated.
    if sys.platform == 'darwin' and (arch := os.uname().machine) != 'arm64' and apple_silicon():
        _feo_scheduler(None, 'python', 'architecture', sys.executable, arch)


"#,
        ),
        (
            "        missing = [m for m in ('lz4.block', 'capstone') if not _importable(m)]",
            "        pdir = profile_folder(",
            "        check_capstone(survey=True)\n",
        ),
    ] {
        ensure!(
            driver.matches(start).count() == 1,
            "Missing Python probe {start}"
        );
        let begin = driver.find(start).unwrap();
        let end = begin
            + driver[begin..]
                .find(stop)
                .context("Missing Python probe boundary")?;
        driver.replace_range(begin..end, replacement);
    }
    Ok(())
}
