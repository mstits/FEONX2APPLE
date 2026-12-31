//! Keep Python module imports in the interpreter. The Mac tool environment,
//! worker default and native prerequisite probes belong to the Rust packer.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (start, stop, body) in [
        (
            "def tool_env(environ=os.environ):",
            "# ---- The experimental builder",
            r#"def _feo_scheduler(env, *args):
    # Do not serialize the user's environment. Pass it to the probes by
    # inheritance exactly as the build would pass it to the compiler.
    try:
        with subprocess.Popen([_FEO_PACK, 'build-scheduler', *args], env=env,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
            output, error = proc.communicate()
    except OSError as e: raise BuildError(str(e)) from e
    if proc.returncode: raise BuildError(error.decode('utf-8', 'replace').strip().removeprefix('Error: ') or 'build preflight failed')
    return output


def tool_env(environ=os.environ, *, schedule=False):
    plan = json.loads(_feo_scheduler(None, 'environment', environ.get('PATH') or '', *TOOL_PATHS))
    env = dict(environ, **plan['set'])
    for name in plan['unset']: env.pop(name, None)
    if schedule: env.setdefault('J', plan['workers'])
    return env


"#,
        ),
        (
            "    tools = {'xcodebuild': 'Xcode', 'zstd':",
            "def check_native_python(",
            r#"    _feo_scheduler(env, 'check', xlate, str(FIRST_START_S), *_feo_sdk_limits())


def _feo_sdk_limits():
    return own_compilers.MIN_SDK_VERSION, own_compilers.MIN_XCODE_VERSION, own_compilers.XCODE_VERSION


def check_sdk_version(env, sdk, version=None):
    _feo_scheduler(env, 'sdk', sdk, *_feo_sdk_limits(), *(() if version is None else (version,)))


def check_translator(xlate, env):
    _feo_scheduler(env, 'translator', xlate, str(FIRST_START_S))


"#,
        ),
        (
            "    env = tool_env()\n",
            "    py = sys.executable\n",
            "    env = tool_env(schedule=True)\n    env.setdefault('USER', getpass.getuser())\n",
        ),
    ] {
        ensure!(
            driver.matches(start).count() == 1,
            "Unexpected build scheduler entry {start}"
        );
        let offset = driver.find(start).unwrap();
        let end = offset
            + driver[offset..]
                .find(stop)
                .context("Missing build scheduler boundary")?;
        driver.replace_range(offset..end, body);
    }
    Ok(())
}
