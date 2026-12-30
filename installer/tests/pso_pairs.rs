//! Check Mac pipeline inputs against the pinned offline compiler without
//! loading Metal or any game assets. Input order affects archive identity.
mod support;
use anyhow::{Result, ensure};
use std::{fs, path::Path};
use support::Harness;

const CASES: usize = 256;

fn fixtures(root: &Path) -> Result<()> {
    for i in 0..CASES {
        let dir = root.join(format!("pairs ü {i}"));
        fs::create_dir(&dir)?;
        let cover = [
            "# cover",
            "# cover:",
            "# cover hidden",
            "# cover\t",
            "# coverage",
            "# cover!",
            "# cover\r",
            " # cover",
        ][i % 8];
        let row = format!("v-{i}\tf-{}", i % 11);
        // Repeated complete lines disappear within a file. The two lists
        // together deduplicate by pair and must reset the cover section.
        fs::write(
            dir.join("first"),
            format!(
                "# header\n{row}\n{row}\nnot a pair\n{row}\tthird\n{cover}\nmaybe\tf\n# kind: real\n\tv\n w\tx\r\n# cover\nhidden\ty"
            ),
        )?;
        fs::write(
            dir.join("second"),
            format!("λ\tf-{i}\n{row}\n\n{row}\tother\n"),
        )?;
        let end = ["\r", "\n", "\r\n", "\n\n"][i / 8 % 4];
        fs::write(
            dir.join("map"),
            format!(
                "p\t1\tcompute\ts{i}\tflags{end}p\t2\tvertex\ts{i}{end}x\t3\tcompute\tλ{end}p\t4\tcompute\t{end}x\t5\tcompute\ts{i}"
            ),
        )?;
        fs::write(
            dir.join("extra"),
            format!("x\t0\tcompute\tλ\nx\t0\tcompute\textra{i}\n"),
        )?;
        fs::write(
            dir.join("one.gz"),
            format!(
                "C\tfirst{i}_b\r\nC\t\nM\t{i}\tλ\r\nC\ts{i}_b\tmore\nR\tgroup-{i}\r\nM\t{i}\tλ\n"
            ),
        )?;
        fs::write(
            dir.join("two.tsv"),
            format!("λ ignored\nC\ts{i}_b\nC\tsecond{i}_b\nR\tgroup-{i}\nM\t\r\nC\tlast{i}_b"),
        )?;
    }
    fs::write(root.join("invalid"), b"v\tf\n\xff")?;
    fs::write(root.join("truncated"), b"\x1f\x8b\x08\x00")?;
    Ok(())
}

const PROBE: &str = r#"
import gzip, hashlib, json, sys
from pathlib import Path
from types import SimpleNamespace
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
tools = root / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import pso_offline as p
assert Path(p.__file__) == tools / 'pso_offline.py'

calls = []
def audit(event, args):
    if event == 'subprocess.Popen' and args[1][1:2] == ['pso-pairs']:
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
        calls.append(args[1][1])
sys.addaudithook(audit)

for i in range(int(sys.argv[3])):
    d = Path(f'pairs ü {i}')
    a, b = d / 'first', d / 'second'
    one, two = d / 'one.gz', d / 'two.tsv'
    if not installed:
        # Compression is identified from bytes, even for a misleading suffix.
        if i & 1:
            one.write_bytes(gzip.compress(one.read_bytes(), mtime=0))
        if i & 2:
            # A multibyte character straddles the gzip member boundary.
            data = two.read_bytes()
            two.write_bytes(gzip.compress(data[:1], mtime=0) + gzip.compress(data[1:], mtime=0))
    pairs = [a, d / 'missing', None, b, '', a]
    maps = [d / 'map', d / 'absent', d / 'extra']
    lists = [one, None, two, d / 'absent', one]
    if i & 4: pairs = pairs[3:] + pairs[:3]
    if i & 8: maps.reverse()
    if i & 16: lists = lists[2:] + lists[:2]
    if i & 32: lists = []
    if i & 64: maps = []
    if i & 128: pairs = [a, b]
    compute, prewarm = i % 5 != 0, i % 7 != 0
    data = p.pair_text(pairs)
    identity = (len(data), hashlib.sha256(data).hexdigest(), tuple(f.stat().st_size for f in pairs if f and f.is_file()))
    rows = p.read_pairs_files(pairs)
    shaders = p.read_computes(maps, lists)
    marked = p.read_manifest_computes(lists)
    warm = p.prewarm_rows(lists)
    assert isinstance(data, bytes) and isinstance(marked, set)
    assert isinstance(rows, list) and all(isinstance(r, tuple) for r in rows)
    assert isinstance(shaders, list) and len(shaders) == len(set(shaders))
    assert marked.issubset(shaders)
    raw = p.read_pairs(a.read_bytes())
    text = p.read_manifest_text(one if i & 4 else two)
    zero = bool(i & 1)
    stamp = p.stamp('trial', zero, data)
    if installed:
        calls.clear()
        defer = i % 3 == 0
        found, pairs_out, keys, recorded, pre = p._feo_pso_inputs(
            pairs, maps, lists, compute=compute, prewarm=prewarm, defer_pairs=defer)
        assert calls == ['pso-pairs'], (i, calls)
        assert found == identity and p.stamp('trial', zero, found) == stamp
        assert (p._feo_pair_rows(pairs_out) if defer else pairs_out) == rows
        assert keys == (shaders if compute else [])
        assert recorded == (marked if compute else set())
        assert pre == (warm if prewarm else '')
        if i < 8:
            # Reusing the combined result must produce the same lookup key
            # without another reader invocation or a real compiler probe.
            image = d / 'b-trial.img'
            image.write_bytes(b'synthetic')
            p.tool_version = lambda platform: 'test'
            options = SimpleNamespace(msl=image, shader_map=maps, manifest=lists,
                platform='macos', depth='gl', no_compute=not compute,
                batch_size=128, part_pipelines=None)
            old = p.run_key(options, ['trial'], identity, '26.6')
            calls.clear()
            new = p.run_key(options, ['trial'], found, '26.6', compute_inputs=(keys, recorded))
            assert new and new == old and not calls, (i, old, new, calls)
            if i == 0:
                # Identical host stamp, but moving a row across a file boundary
                # changes whether the per-file cover section suppresses it.
                paths = [d / 'cover', d / 'next']
                paths[0].write_bytes(b'# cover\n')
                paths[1].write_bytes(b'v\tf\n')
                split, split_rows, *_ = p._feo_pso_inputs(paths, (), ())
                paths[0].write_bytes(b'# cover\nv\tf\n')
                paths[1].write_bytes(b'')
                whole, whole_rows, *_ = p._feo_pso_inputs(paths, (), ())
                quick, *_ = p._feo_pso_inputs(paths, (), (), digest_only=True)
                assert split_rows == [('v', 'f')] and whole_rows == []
                assert quick == whole and whole != split
                assert p.stamp('trial', zero, split) == p.stamp('trial', zero, whole)
                assert p.run_key(options, ['trial'], split, '26.6') != p.run_key(options, ['trial'], whole, '26.6')
    print(json.dumps([i, data.hex(), rows, shaders, sorted(marked), raw, text, warm, stamp]))

bad = Path('invalid')
if installed:
    # An explicitly disabled pass must never read its invalid inputs.
    empty = p._feo_pso_inputs([], [bad], [bad], compute=False, prewarm=False)
    assert empty == ((0, hashlib.sha256(b'').hexdigest(), ()), [], [], set(), '')
for fn, args in [
    (p.read_pairs, (bad.read_bytes(),)), (p.read_pairs_files, ([bad],)),
    (p.read_computes, ([bad], [])), (p.read_manifest_computes, ([bad],)),
    (p.read_manifest_text, (Path('truncated'),)), (p.prewarm_rows, ([Path('truncated')],)),
]:
    try: fn(*args)
    except (OSError, ValueError, EOFError): pass
    else: raise AssertionError(f'{fn.__name__} accepted invalid input')
"#;

#[test]
#[ignore = "requires the pinned engine and installed Mac PSO input reader"]
fn pso_pairs() -> Result<()> {
    let harness = Harness::load(&[(".feo-pso", "dm/gfx/tools/pso_offline.py")])?;
    let work = tempfile::tempdir()?;
    fixtures(work.path())?;
    let probe = |mode: &str| -> Result<String> {
        let out = harness
            .command(work.path(), PROBE, mode)?
            .arg(CASES.to_string())
            .output()?;
        ensure!(
            out.status.success(),
            "{mode} PSO input check failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?)
    };
    let expected = probe("reference")?;
    let actual = probe("installed")?;
    assert_eq!(expected.lines().count(), CASES);
    assert_eq!(actual.lines().count(), CASES);
    for (want, got) in expected.lines().zip(actual.lines()) {
        assert_eq!(
            want, got,
            "PSO input selection differs from the pinned Mac compiler"
        );
    }
    println!("{CASES} PSO pair, compute and prewarm selections matched the pinned compiler");
    Ok(())
}
