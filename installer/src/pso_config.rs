// SPDX-License-Identifier: MIT
//! The startup request covers the shader ABI, archive limits, worker budget
//! and CLI. Public helpers remain available to scripts importing the builder.
use anyhow::{Context, Result, ensure};

const INIT: &str = r#"def _cli_words(argv):
    # Undecodable path bytes can survive in Python argv as lone surrogates.
    # Request the usage schema in that case and keep the original words local.
    try: ''.join(argv).encode()
    except UnicodeEncodeError: return []
    return argv


_FEO_CONFIG = _feo_pso('pso-config', dict(op='init', abi=abi.VALUES, cpus=os.cpu_count() or 0,
                        memory=_physical_memory(), argv=_cli_words(sys.argv[1:]) if __name__ == '__main__' else None))
BATCH, MAX_FAILED, COMPUTE_BATCH, JOBS, BASE_JOBS = _FEO_CONFIG['limits']
PART_OBJECT_BYTES, PART_BYTES, ARCHIVE_MAX_BYTES, PART_PIPELINES = _FEO_CONFIG['parts']
_FEO_CONSTANTS = {name: (index, value) for name, index, value in _FEO_CONFIG['constants']}


def mwa_on(platform, osmin):
    return _FEO_CONSTANTS['dm_mwa3_fc'][1]


def rop_f16_for(platform):
    return _FEO_CONFIG['rop_f16'].get(platform)


def host_constants(platform='ios', osmin=None):
    return _FEO_CONSTANTS.copy()


HOST_CONSTANTS = host_constants()
"#;

const PARSE: &str = r#"def _cli_args(argv):
    parsed = _FEO_CONFIG['cli'] if argv is None else None
    argv = list(sys.argv[1:] if argv is None else argv)
    if parsed is None:
        defaults = dict(batch=BATCH, pipelines=PART_PIPELINES, objects=PART_OBJECT_BYTES,
                        bytes=PART_BYTES, jobs=JOBS, base_jobs=BASE_JOBS)
        parsed = _feo_pso('pso-config', dict(op='parse', argv=_cli_words(argv), defaults=defaults))
    if 'fields' in parsed: return argparse.Namespace(**dict(parsed['fields']))
    # Keep version-dependent help and error formatting with the interpreter.
    ap = argparse.ArgumentParser(description=parsed['description'])
    for name, attrs in parsed['options']:
        if attrs.get('type') == 'int': attrs['type'] = int
        ap.add_argument(name, **attrs)
    a = ap.parse_args(argv)
    if a.batch_size < 0: ap.error('--batch-size must be zero or positive')
    if a.part_pipelines < 0: ap.error('--part-pipelines must be zero or positive')
    return a


def main(argv=None):
    a = _cli_args(argv)
"#;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (start, end, body) in [
        (
            "# The function constants the host sets on a base",
            "def _physical_memory():",
            "",
        ),
        ("BATCH = 1000 ", "_FEO_TRIM = ", INIT),
        ("def main(argv=None):", "    if a.game:", PARSE),
    ] {
        ensure!(
            script.matches(start).count() == 1,
            "Unexpected Metal configuration marker {start}"
        );
        let at = script
            .find(start)
            .context("Missing Metal configuration marker")?;
        let stop = at
            + script[at..]
                .find(end)
                .with_context(|| format!("Missing Metal configuration boundary {end}"))?;
        script.replace_range(at..stop, body);
    }
    Ok(())
}
