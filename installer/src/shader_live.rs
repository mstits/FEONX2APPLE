//! Only the shared profile and chain modules run in the submitting process.
//! The host CLI replaces that process with the native worker. Retain the
//! original importable compile_stage() interface for callers needing a tuple.
use anyhow::Result;
use std::{fs, path::Path};

pub(crate) fn apply(tools: &Path) -> Result<()> {
    let path = tools.join("dmsh_live.py");
    crate::pinned(
        &path,
        "fa9d6fbf0c874f79fea4d891166552f4d48776283970e4e63ffd6b8bf744fac5",
    )?;
    fs::write(
        path,
        r#"#!/usr/bin/env python3
import json, os, subprocess, sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parent))
import dmsh_chain

def _command(mode, profile, cache, chain, request, key):
    pack = str(Path(__file__).resolve().parents[2] / 'mac/feo-pack')
    skip = [str(int(x, 0)) for x in profile.get('shader_key_skip', '0+0').split('+')]
    return [pack, 'shader-live', mode, sys.executable, profile.dir, cache, chain,
            dmsh_chain.version(), dmsh_chain.inputs(profile), request, key, *skip]

def compile_stage(profile, cache, chain, request, key):
    command = _command('api', profile, cache, chain, request, key)
    run = subprocess.run(command, capture_output=True, text=True)
    if run.returncode: raise ValueError(run.stderr.removesuffix('\n'))
    result = json.loads(run.stdout)
    return result['stage'], Path(result['directory'])

def main():
    profile, cache, chain, request, key = sys.argv[1:]
    os.environ['DM_GAME'] = str(Path(profile).resolve())
    try:
        args = _command('host', dmsh_chain.load_game(), cache, chain, request, key)
        os.execv(args[0], args)
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        sys.exit(f'[RED] NVN runtime translation of {key}: {error}')

if __name__ == '__main__':
    main()
"#,
    )?;
    Ok(())
}
