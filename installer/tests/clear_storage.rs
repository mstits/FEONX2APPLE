//! Generate only synthetic, already indexed images. Check the entire survey
//! tree, including manifest order, byte prefixes, program tags and sidecars.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const CASES: &str = r#"
import hashlib, json, os, sys, tempfile
from pathlib import Path
root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
sys.path.insert(0, str(root / "dm/games"))
import profile_guess
d.pg = profile_guess
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'

calls = []
def audit(event, args):
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
        assert args[1][1] == 'clear-storage'
        calls.append(args[1][2:])
sys.addaudithook(audit)

def put(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)

def image(path, tree):
    rows = [[b'', tree, True, 0, 0]]
    for row in rows:
        if row[2]:
            row[3:] = [len(rows), len(row[1])]
            for name, value in sorted(row[1].items()):
                rows.append([name.encode(), value, isinstance(value, dict), 0, 0])
    path.parent.mkdir(parents=True, exist_ok=True)
    part = d.romfs_image.write(rows, str(path), lambda data, f: f.write(data))
    os.replace(part, path)

def result(out):
    return [(str(p.relative_to(out)), hashlib.sha256(p.read_bytes()).hexdigest() if p.is_file() else None)
            for p in sorted(out.rglob('*'))]

for i in range(224):
    with tempfile.TemporaryDirectory(dir='.') as folder:
        src, out = Path(folder) / f'build {i}/extract/v{i}', Path(folder) / 'survey/extract.partial'
        payload = bytes((i + j) % 256 for j in range(100))
        put(src / 'ExeFS/main', payload)
        put(src / 'ExeFS/main.npdm', b'synthetic')
        if i % 3: put(src / 'ExeFS/more/info', payload[:i%32])
        if i & 1: put(src / 'control.nacp', payload[::-1])
        if i & 2: put(src / 'icon.jpg', payload[i%33:])
        module = ['code.nro','Module.NrO','data.nro.bin','file.NRO'][i%4]
        length = [0,1,15,31,32,33,63,99][i%8]
        data = payload * 2700 if i % 29 == 0 else payload[:length]
        tree = {'.listing':b'ignored', 'A':{'x':{'sub':payload}, 'inner':payload[:i%64]},
                'Z ü':{module:data,'empty':{}},'root':payload[:length], 'null':b''}
        if i % 11 == 0: tree = {}
        image(src / 'RomFS.img', tree)
        if i % 5:
            siblings = src / d.pack_nup.PROGRAMS
            for j in range(i % 3 + 1):
                name = ['2.img','10.IMG','0.iMg'][j]
                image(siblings / name, {'root':b'other', 'Z ü':{module:b'shadow'},
                    'side.nro':bytes([j]),f'side {j}':{'extra':payload[:j]}})
            put(siblings / '._0.img', b'ignored')
            put(siblings / 'other.bin', b'ignored')
            (siblings / 'folder.img').mkdir()
        n = d.survey_extracted(src, out)
        manifest = (out / 'romfs_manifest.tsv').read_bytes()
        assert n == manifest.count(b'\n') - 1 and b'.listing' not in manifest
        print(json.dumps([n,result(out)]))
assert len(calls) == (224 if installed else 0)

if installed:
    def rejected(src, out):
        try: d.survey_extracted(src, out)
        except d.BuildError: pass
        else: raise AssertionError(('accepted unsafe input',src,out))
        assert not out.exists()
    src, out = Path('source'), Path('out')
    put(src / 'ExeFS/main', b'data')
    rom = src / 'RomFS.img'
    for bad in ['..','a/b','a\\b','a\tb','a\nb','a\u2028b']:
        image(rom, {bad:{'file.nro':b'synthetic'}})
        rejected(src,out)
    image(rom, {'module.nro':b'valid'})
    rejected(src,src / 'ExeFS/output')
    (src / 'icon.jpg').symlink_to('RomFS.img')
    rejected(src,out)
    (src / 'icon.jpg').unlink()
    put(src / d.pack_nup.PROGRAMS / '0.img', b'truncated')
    rejected(src,out)
    (src / d.pack_nup.PROGRAMS / '0.img').unlink()
    put(out / 'preserve', b'keep')
    try: d.survey_extracted(src,out)
    except d.BuildError: pass
    else: raise AssertionError('replaced existing output')
    assert (out / 'preserve').read_bytes() == b'keep'
"#;

fn check(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let output = harness.command(work.path(), CASES, mode)?.output()?;
    ensure!(
        output.status.success(),
        "{mode} indexed survey failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed Mac build driver"]
fn clear_storage() -> Result<()> {
    let harness = Harness::load(&[])?;
    let reference = check(&harness, "reference")?;
    let installed = check(&harness, "installed")?;
    ensure!(
        reference.lines().count() == 224 && installed.lines().count() == 224,
        "Incomplete survey fixtures"
    );
    for (i, (expected, actual)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(expected, actual, "Existing build survey mismatch {i}");
    }
    println!("224 indexed surveys matched the pinned driver and 10 unsafe cases were rejected");
    Ok(())
}
