//! Keep the pinned inventory and Python AST fingerprints in one place. The
//! CLI also runs under -I -S, where Python omits the script's directory.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let projects = "'tools/dmsh_xlate/Program.cs', 'tools/dmsh_xlate/dmsh_xlate.csproj'";
    ensure!(
        script.matches(projects).count() == 1,
        "Unexpected translator inventory"
    );
    *script = script.replace(projects, "'tools/dmsh_xlate/inputs.sha256'");
    for (start, end, body) in [
        (
            "# This target-specific lowering",
            "FILES += ['tools/' + f for f in ('dmsh_rt.py'",
            "",
        ),
        (
            "FILES += ['../third_party/ryujinx/src/Ryujinx.Graphics.Shader/'",
            "FILES += ['../mac/min_os.mk']",
            "",
        ),
        (
            "def version():",
            "def code_form(",
            r#"sys.path.insert(0, HERE)
from dmsh_abi import _feo_shader

def version():
    return _feo_shader('chain', 'version', gfx=os.fsdecode(GFX), files=FILES, options=options())

"#,
        ),
        (
            "def profile_rows(",
            "def manifest_path(",
            r#"def profile_rows(g):
    return _feo_shader('chain', 'profile', rows=g.rows).encode()

"#,
        ),
        (
            "def table_pairs(",
            "XLATE_RYU_SUFFIXES = ",
            r#"def _pairs(*tables):
    data = [(os.fsdecode(path), kind) for path, kind in tables]
    return set(map(tuple, _feo_shader('chain', 'pairs', tables=data)))

def table_pairs(p, kind=None):
    return _pairs((p, kind))

def _asked(g):
    return (manifest_path(g), 'G'), (g.table('geo_mesh.tsv'), None)

def mesh_pairs(g, package=None):
    geo = g.table('geo_pairs.tsv')
    if not geo.exists() and package: geo = Path(package).resolve().with_name('geo_pairs.tsv')
    return _pairs(*_asked(g), (geo, None))

def asked_mesh_pairs(g):
    return _pairs(*_asked(g))

def inputs(g):
    return _feo_shader('chain', 'inputs', rows=g.rows, manifest=os.fsdecode(manifest_path(g)),
                       tables=[(f, os.fsdecode(g.table(f))) for f in INPUT_TABLES])

def write_stamp(lib, game_id, digest):
    _feo_shader('chain', 'stamp', lib=os.fsdecode(lib), stamp=STAMP, game=game_id, digest=digest)

"#,
        ),
        (
            "XLATE_RYU_SUFFIXES = ",
            "def header_text(",
            r#"def xlate_source_files(gfx_dir=None):
    gfx = os.fsdecode(Path(GFX if gfx_dir is None else gfx_dir))
    return list(map(Path, _feo_shader('chain', 'files', gfx=gfx)))

def xlate_source_sha(gfx_dir=None):
    gfx = os.fsdecode(Path(GFX if gfx_dir is None else gfx_dir))
    return _feo_shader('chain', 'xlate', gfx=gfx)

"#,
        ),
    ] {
        ensure!(
            script.matches(start).count() == 1,
            "Unexpected shader chain hook {start}"
        );
        let first = script.find(start).context("Missing shader chain hook")?;
        let last = first
            + script[first..]
                .find(end)
                .context("Missing shader chain boundary")?;
        script.replace_range(first..last, body);
    }
    *script = script.replace("import gzip, os, sys, ast, hashlib", "import os, sys, ast");
    Ok(())
}
