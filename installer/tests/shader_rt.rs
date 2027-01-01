//! Compare opaque record bytes, numeric fields, immutable plans and exact
//! validation errors using the pinned synthetic RTCore serializer.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import collections, dataclasses, json, struct, sys
from pathlib import Path

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path[:0] = [str(tools), sys.argv[3]]
import dmsh_rt as rt
from test_dmsh_rt import fixture, replace
assert Path(rt.__file__) == tools / 'dmsh_rt.py'
installed = sys.argv[2] == 'installed'
if installed:
    bridge = rt._feo_shader
    calls = collections.Counter()
    def audit(stage, action, **fields):
        assert stage == 'rt' and 'code' not in fields
        calls[action] += 1
        return bridge(stage, action, **fields)
    rt._feo_shader = audit

def refused(fn, *args, **kwargs):
    try:
        fn(*args, **kwargs)
    except rt.InvalidModule as exc:
        assert type(exc) is rt.InvalidModule
        return str(exc)
    raise AssertionError('invalid fixture accepted')

def parse_error(i, meta, code, marks, h, base):
    rel = h[base+1]
    first_name = struct.unpack_from('<I', meta, h[7])[0]
    resource = marks['resource0']
    n = i % 32
    if n == 0: return refused(rt.parse_module, meta[:i%55], code)
    if n == 1: return refused(rt.parse_module, meta, code[:-1])
    if n == 2: return refused(rt.parse_module, meta, code, expected_fingerprint=b'')
    if n == 3: return refused(rt.parse_module, meta, code, expected_fingerprint=bytes(16))
    offset, fmt, value = [
        (12,'I',57), (16,'I',0), (20,'I',57), (24,'I',len(meta)+8),
        (h[5],'I',1), (h[6],'I',0), (h[6],'I',len(code)+16),
        (h[7],'I',len(meta)), (first_name,'B',0), (first_name,'B',255),
        (first_name,'B',ord('Q')), (marks['parameters'],'Q',1),
        (marks['parameters'],'Q',2**64-1), (marks['entry0'],'I',99),
        (resource+8,'Q',3), (resource+16,'Q',1), (resource+24,'Q',2**64-1),
        (resource+8,'Q',0), (8,'I',len(meta)), (8,'I',h[2]-1),
        (8,'I',h[2]+1), (h[base+3],'I',0), (4*(base+1),'I',rel-1),
        (4*base,'I',0xffffffff), (rel,'Q',2**64-16), (rel,'Q',1),
        (rel+28,'I',7), (rel+32,'I',len(code))
    ][n-4]
    return refused(rt.parse_module, replace(meta,offset,fmt,value), code)

def plan_error(i, m, ids):
    change = dataclasses.replace
    r = m.relocations[0]
    s, t = m.resources
    a, b, *rest = m.regions
    e, *others = m.entries
    variants = [
        dict(outer_flag=2), dict(module_fields=(0,3,6)),
        dict(entries=(change(e,fields=e.fields[:8]+(19,)), *others)),
        dict(regions=(change(a,selector=1), b, *rest)),
        dict(regions=(a, change(b,offset=a.offset+16), *rest)),
        dict(regions=(a, change(b,name=a.name), *rest)),
        dict(resources=(change(s,kind=9), t)), dict(resources=(change(s,size=2), t)),
        dict(resources=(change(s,name=t.name), t)), dict(relocations=(r,r)),
        dict(relocations=(change(r,addend=2**64-1),)), dict(relocations=(change(r,tail=7),)),
        dict(relocations=(change(r,template=5),)), dict(relocations=(change(r,template=0x1882),)),
        dict(relocations=(change(r,kind=56,target=7),)), dict(relocations=(change(r,kind=-89),))
    ]
    return refused(rt.make_link_plan, change(m, **variants[i%len(variants)]), ids)

def trial(i):
    # Vary both outer layouts independently of the optional inner tag.
    legacy, tagged = bool(i&1), bool(i&2)
    entries = []
    for j in range(1 + (i//4)%3):
        names = tuple(f'μ{i}-{j}-{n}' for n in range((2 if j==0 else 1) + (i+j)%3))
        entries.append((names, (0,5,7,8)[(i+j)%4], (i+1)*32+j))
    meta, code, marks = fixture(entries=entries, resource_name=f'param_{i}',
                                versioned=tagged, legacy_outer=legacy)
    h = struct.unpack_from('<14I', meta)
    base = 8 if legacy else 9
    fp = (2 if i==4 else i).to_bytes(4,'little') + bytes(range(12))
    meta = replace(meta,56+4*tagged,'16s',fp)
    meta = replace(meta,marks['resource0']+40,'Q',2**64-1-i)
    meta = replace(meta,(base+4)*4,'I',(i//9)%2)
    if i%3:
        # The final region ends before a synthetic read-only data extent.
        meta = replace(meta,h[6]+4*(h[4]-1),'I',16)
        meta = replace(meta,h[base+1]+24,'iII',55+i%3,0,len(code)-1)
    mutable = bytearray(meta)
    m = rt.parse_module(mutable,bytearray(code),expected_fingerprint=fp)
    mutable.clear()
    assert m.metadata == meta and m.code == code and m.fingerprint == fp
    assert type(m.metadata) is bytes and type(m.code) is bytes
    assert all(type(seq) is tuple for seq in (m.header,m.entries,m.regions,
        m.entry_region_counts,m.module_fields,m.resources,m.relocations))
    for j,e in enumerate(m.entries):
        assert e.fields_offset == marks[f'entry{j}']
        assert type(e.fields) is tuple and type(e.regions) is tuple
        assert all(type(v.fields) is tuple and type(v.wide_fields) is tuple for v in e.regions)
    assert all(type(r.fields) is tuple for r in m.resources)
    ids = tuple(1+i+j*1000+n for j,e in enumerate(m.entries) for n in range(len(e.regions)))
    plan = rt.make_link_plan(m,iter(ids),expected_fingerprint=fp)
    assert plan.fingerprint is m.fingerprint
    assert all(region.region is m.regions[n] for n,region in enumerate(plan.regions))
    assert (plan.relocations + plan.rodata_relocations)[0].relocation is m.relocations[0]
    try:
        plan.regions = ()
        raise AssertionError('mutable plan')
    except dataclasses.FrozenInstanceError:
        pass
    if i%10 == 9:
        bad_ids = refused(rt.make_link_plan,m,ids,expected_fingerprint=b'no')
    else:
        bad = [ids[1:], (ids[0],ids[1]+10)+ids[2:], (ids[1],)+ids[1:],
               *((x,)+ids[1:] for x in (True, 1.0, 2**144, 0, -7, 32768))][i%10]
        bad_ids = refused(rt.make_link_plan,m,bad)
    return [dataclasses.asdict(dataclasses.replace(m,metadata=b'',code=b'')),
            dataclasses.asdict(plan), parse_error(i,meta,code,marks,h,base),
            plan_error(i,m,ids), bad_ids]

for i in range(256):
    print(json.dumps(trial(i), default=bytes.hex, separators=(',',':')))
if installed:
    assert calls == dict(parse_module=512,make_link_plan=768), calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let output = harness
        .command(work.path(), TRIALS, mode)?
        .arg(harness.graphics_tools(false).join("../tests"))
        .output()?;
    ensure!(
        output.status.success(),
        "{mode} RT metadata comparison failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
#[ignore = "requires pinned and installed shader tools"]
fn shader_rt() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-rt", "dm/gfx/tools/dmsh_rt.py"),
    ])?;
    let expected = run(&harness, "reference")?;
    let actual = run(&harness, "installed")?;
    ensure!(
        expected.lines().count() == 256 && actual.lines().count() == 256,
        "Incomplete RT metadata comparison"
    );
    for (i, (a, b)) in expected.lines().zip(actual.lines()).enumerate() {
        ensure!(a == b, "RT metadata mismatch in trial {i}");
    }
    Ok(())
}
