//! Compare the Metal compiler cache identity without invoking a compiler.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import json, sys
from pathlib import Path
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'dm/gfx/tools'))
import pso_offline as p
assert Path(p.__file__) == root / 'dm/gfx/tools/pso_offline.py'

calls = 0
def audit(event, args):
    global calls
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
        assert args[1][1] == 'pso-identity'
        calls += 1
sys.addaudithook(audit)

def keys(config, digest, archs, target):
    before = calls
    wire = json.dumps(config)
    if installed and len(archs) > 1:
        result = p._feo_archive_keys(config, digest, archs, *target)
    else:
        result = {a: p.archive_key(config, digest, a, *target) for a in archs}
    assert calls == before + int(installed)
    assert json.dumps(config) == wire and set(result) == set(archs)
    assert len(set(result.values())) == len(archs)
    return result

for i in range(224):
    tag = ['plain', 'é', 'e\u0301', '雪🚀', 'a"b\\c', '\t\n\x7f', '\u2028'][i % 7]
    labels = ['vertex' + tag, 'fragment' + str(i)]
    libs = [dict(label=n, path=f'/first/{n}.metallib') for n in labels]
    functions = [dict(label=n, name='entry', library='lib:' + n) for n in labels]
    base = dict(vertex_function_descriptor='fnd:' + labels[0],
                fragment_function_descriptor='fnd:' + labels[1],
                color_attachments=[dict.fromkeys(p.COLOUR, 'Unspecialized') for _ in range(8)])
    pipes = dict(render_pipeline_descriptors=[base] * (1024 if i == 223 else 1 + i % 4))
    if i & 1:
        pipes['compute_pipeline_descriptors'] = [dict(compute_function_descriptor='fnd:kernel')]
        functions.append(dict(label='kernel', name='cs', library='lib:' + labels[0]))
    config = dict(libraries=libs, function_descriptors=dict(library_function_descriptors=functions),
                  pipeline_descriptors=pipes)
    # Future descriptor fields must participate even if the planner does not emit them.
    if i & 2:
        base['extra'] = {tag: [None, False, True, -0.0, 1e-7, 1e20, 2**80+i, 0xffffffff]}
    digest = f'{i:064x}'
    archs = ['applegpu_g16s'] if i % 3 else ['applegpu_g14s', 'applegpu_g16s']
    target = ('macos', ['26.6', '27.0'][i % 2], 'metal-tt ' + tag)
    result = keys(config, digest, archs, target)
    if i % 8 == 0:
        # Only library paths are normalized. Dictionary order does not matter,
        # but the order of a descriptor list and each descriptor's values do.
        moved = dict(reversed(config.items()))
        moved['libraries'] = [dict(path=f'/moved/{n}.metallib', label=n) for n in labels]
        assert keys(moved, digest, archs, target) == result
        moved['libraries'].reverse()
        assert keys(moved, digest, archs, target) != result
        base['raster_sample_count'] = 4
        assert keys(config, digest, archs, target) != result
        # One differing attachment must prevent template reuse. Keep number
        # spellings distinct even when Python compares their values as equal.
        other = dict(base, color_attachments=[dict(entry) for entry in base['color_attachments']])
        pipes['render_pipeline_descriptors'].append(other)
        uniform = keys(config, digest, archs, target)
        cell = other['color_attachments'][-1]
        cell['write_mask'] = 1
        changed = keys(config, digest, archs, target)
        assert changed != uniform
        cell['write_mask'] = 1.0
        assert changed != keys(config, digest, archs, target)
        cell['write_mask'] = True
        assert changed != keys(config, digest, archs, target)
    print(json.dumps(result, sort_keys=True))
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} archive identity failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed Mac archive identity adapter"]
fn pso_identity() -> Result<()> {
    let harness = Harness::load(&[(".feo-pso", "dm/gfx/tools/pso_offline.py")])?;
    let reference = run(&harness, "reference")?;
    let installed = run(&harness, "installed")?;
    ensure!(
        reference.lines().count() == 224 && installed.lines().count() == 224,
        "Incomplete archive identity comparison"
    );
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Metal archive identity differs in case {i}");
    }
    println!("224 single and multi-architecture Metal archive identities matched the pinned tool");
    Ok(())
}
