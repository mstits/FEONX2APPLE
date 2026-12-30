//! The survey still extracts the symbols and file counts. Send just the
//! signals needed for a profile, never an image, symbol table or path list.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree.join("dm/games/profile_guess.py");
    let mut script = pinned(
        &path,
        "fd678b8c7dc4f0ad8b140cb6ced21493a3b2539e3c0157c2359bccb24bf31427",
    )?;
    for (start, end, replacement) in [
        (
            "def guess(F, hooks=None):",
            "\nHEAP_API = ",
            r#"def _feo_profile(romfs, **facts):
    import json, subprocess
    cmd = [HERE.parent / 'mac/feo-pack', 'profile-guess']
    request = dict(hagi_config='hagi.config' in romfs['root'], **facts)
    result = subprocess.run(cmd, input=json.dumps(request, separators=(',', ':')),
                            capture_output=True, encoding='utf-8', errors='replace')
    if result.returncode:
        raise ValueError(result.stderr.strip().removeprefix('Error: ') or 'Profile selection failed')
    return {key: (value, reason) for key, value, reason in json.loads(result.stdout)}


def guess(F, hooks=None):
    mods, romfs = F['mods'], F['romfs']
    imports = mods['main']['imports']
    # Keep the module order and assign shared integer IDs to the subset of
    # main's imports also exported by another module or supplied by the host.
    symbols = {}
    def shared(names):
        return [symbols.setdefault(s, len(symbols)) for s in imports.intersection(names)]
    modules = [(name, m.get('kind', ''), bool(m.get('far')), m.get('bss', 0),
                shared(m.get('exports', ()))) for name, m in mods.items()]
    return _feo_profile(romfs, engine_only=False, modules=modules,
                        hooks=shared(host_hooks() if hooks is None else hooks),
                        heap_api=HEAP_API in imports, nvn='nvnBootstrapLoader' in imports,
                        ounce=bool(F.get('ounce')), sysres=F['sysres'],
                        markers=list(F.get('main_markers', ())),
                        pak=bool(romfs.get('exts', {}).get('.pak')),
                        re_pak=bool(romfs.get('mags', {}).get('RE Engine PAK')))

"#,
        ),
        (
            "def engine(F):",
            "\n# ---- The heap check",
            "def engine(F):\n    return _feo_profile(F['romfs'], engine_only=True)\n\n",
        ),
    ] {
        let from = script.find(start).context("Missing profile rule")?;
        let to = from
            + script[from..]
                .find(end)
                .context("Missing profile rule boundary")?;
        script.replace_range(from..to, replacement);
    }
    Ok(fs::write(path, script)?)
}
