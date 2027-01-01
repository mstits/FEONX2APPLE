//! Exercise the immutable RT planner with the pinned synthetic serializer.
//! No graphics device, translator or packaged shaders are involved.
mod support;
use anyhow::{Result, ensure};
use std::path::Path;
use support::Harness;

const TRIALS: &str = r#"
import collections, dataclasses, hashlib, json, sys
from pathlib import Path

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path[:0] = [str(tools), sys.argv[3]]
import dmsh_rt_build as build
from test_dmsh_rt_build import record, replace
assert Path(build.__file__) == tools / 'dmsh_rt_build.py'
installed = sys.argv[2] == 'installed'
if installed:
    calls = collections.Counter()
    bridge = build._feo_shader
    def observe(stage, action, **fields):
        assert stage == 'rt_build'
        calls[action] += 1
        return bridge(stage, action, **fields)
    build._feo_shader = observe

def capture(fn, *args):
    try:
        return fn(*args)
    except build.InvalidModule as error:
        return ['InvalidModule', str(error)]

def group(records):
    groups, errors = build.group_records(iter(records))
    assert list(groups) == sorted(groups)
    assert all(isinstance(error, tuple) for error in errors)
    return list(groups.items()), errors

def outcome(records):
    job = build.make_job(iter(records))
    assert all(m.address % 256 == 0 and isinstance(m.entries, tuple) for m in job.modules)
    assert all(hashlib.sha256(job.code[m.address:m.address+m.length]).hexdigest() == m.code_sha256
               for m in job.modules)
    manifest = job.manifest
    job.rt['entries'].clear()
    job.manifest['resources'].clear()
    assert manifest == job.manifest and job.rt == manifest['rt']
    assert list(job.module_entries) == sorted(job.module_entries)
    return dataclasses.astuple(job), manifest

def generated(i, key, entries, fp, resources, kind):
    item, marks = record(key, entries=entries, fingerprint=fp, resources=resources)
    ctl = replace(item['control'], marks['fixed'] + 8, 'I', i % 67)
    ctl = replace(ctl, marks['entry0'] + 4, 'I', (i * 17) % 197)
    if kind:
        # The serializer supplies a fixed 16-byte test template. Supply an
        # extra data-only tail and describe its low or high half in metadata.
        tail = bytes([i % 256]) * 32
        offset = len(item['code'])
        item['code'] += tail
        for at, value in ((0x44, offset+32), (0x64, offset+32),
                          (marks['reloc']+24, kind), (marks['reloc']+32, offset + i%32)):
            ctl = replace(ctl, at, 'I', value)
    item['control'] = ctl
    return item, marks

def invalid(i, a, b, marks, fp):
    index = i % 32
    changes = [(0,'I',0), (4,'I',1), (0x56,'B',5), (0x5c,'I',0), (0x60,'I',0x69),
               (0x64,'I',17), (0x44,'I',1), (marks['fixed']+8,'I',65537),
               (marks['entry0']+4,'I',65537), (marks['entry0']+8,'I',65537),
               (marks['entry0']+8,'I',65536), (marks['selector'],'i',0),
               (marks['reloc']+8,'Q',1), (marks['reloc']+24,'i',99),
               (marks['resource1']+16,'Q',0), (marks['resource0'],'Q',0x123)]
    if index < len(changes):
        return [b,dict(a,control=replace(a['control'], *changes[index]))]
    if index < 21:
        return [dict(a,key=(-1,True,2**64,'001','f'*15+'z')[index-16])]
    if index == 21: return []
    if index == 22: return [None]
    if index == 23: return [dict(key=9)]
    if index == 24: return [dict(a,control=13)]
    if index == 25: return [dict(a,code='')]
    if index == 26: return [a,dict(a,code=b'')]
    if index == 27: return [a,dict(b,control=b'x'*(i%104))]
    if index == 28: return [b]
    if index == 29: return [a,record(0, fingerprint=fp)[0]]
    if index == 30: return [a,record(0, fingerprint=bytes(16))[0]]
    return [record(0,entries=((('bad','resume'),5,32),))[0]]

def boundary(i, fp):
    # The continuation arena and native stack are independently rounded to
    # 32 bytes, then share exactly 64 KiB. Exercise both sides of that split.
    stack = 32 * (1 + i // 2)
    frame = 65536 - stack + (i % 2)
    item, marks = record(i,entries=(((f'gen{i}',),0,frame),), fingerprint=fp)
    ctl = replace(item['control'], marks['fixed'] + 8, 'I', stack - 31)
    result = capture(build.make_job,[dict(item,control=ctl)])
    if i % 2:
        assert result == ['InvalidModule','RT continuation arena exceeds 64 KiB']
        return result
    assert result.native_stack_bytes == stack and result.local_memory_bytes == 65536
    return result.native_stack_bytes, result.local_memory_bytes

for i in range(320):
    fp = (i+1).to_bytes(16, 'little')
    base = 64 * (i % 7)
    resources = [('coreParams',0x140,64,base,bytes(range(i%40))),
                 ('descriptorBaseArray',0x1430,16,base+0x140+16*(i%4),bytes(range(i%13)))]
    if i%2: resources.reverse()
    names = tuple(f'part{j}_λ' for j in range(1 + i % 11))
    entries = ((names,0,7*i), (('second',),0,13*i))
    a, marks = generated(i, 1+i, entries, fp, resources, [0,56,57][i%3])
    b, _ = generated(i+1, 2**64-1-i, ((('callback',),[5,7,8][i%3],31*i),), fp,
                     resources[::-1], [57,0,56][i%3])
    duplicate = dict(b, key=f"{b['key']:016X}", control=memoryview(b['control']), code=bytearray(b['code']))
    valid = [b, a, duplicate]
    module = build._module(a['control'],a['code'])
    assert module == build._parse_record(a['control'],a['code'])
    assert build._key(duplicate['key']) == b['key']
    assert list(build._dedupe(iter(valid))) == [b['key'],a['key']]
    layout = [dataclasses.astuple(r) for r in build._layout(module)]
    result = outcome(valid)
    assert result == outcome(valid[::-1])
    duplicate['code'][:] = bytes(len(duplicate['code']))
    assert result == outcome([a,b])
    bad = invalid(i,a,b,marks,fp)
    failure = capture(outcome, bad)
    assert failure[0] == 'InvalidModule', (i,failure)
    summary = (layout,result,group(valid[:2]),capture(group,bad),failure,boundary(i,fp))
    data = json.dumps(summary, separators=(',',':'), default=bytes.hex).encode()
    print(hashlib.sha256(data).hexdigest())
if installed:
    assert calls == dict(job=1600, group=640, record=640, layout=320, key=320, dedupe=320), calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../engine/dm/gfx/tests")
        .canonicalize()?;
    let output = harness
        .command(work.path(), TRIALS, mode)?
        .arg(fixtures)
        .output()?;
    ensure!(
        output.status.success(),
        "{mode} RT planning failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
#[ignore = "requires pinned and installed shader tools"]
fn shader_rt_build() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-rt", "dm/gfx/tools/dmsh_rt.py"),
        (".feo-shader-rt-build", "dm/gfx/tools/dmsh_rt_build.py"),
    ])?;
    let expected = run(&harness, "reference")?;
    let actual = run(&harness, "installed")?;
    ensure!(
        expected.lines().count() == 320 && actual.lines().count() == 320,
        "Incomplete RT planner comparison"
    );
    for (i, (a, b)) in expected.lines().zip(actual.lines()).enumerate() {
        ensure!(a == b, "RT library planning mismatch in trial {i}");
    }
    Ok(())
}
