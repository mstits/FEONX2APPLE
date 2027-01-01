//! Compare the worker's complete ordered compile trace, reflection, stale
//! libraries, diagnostics and dependency maps without invoking Metal.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import ast, collections, contextlib, io, json, os, random, re, subprocess, sys
from pathlib import Path
from types import SimpleNamespace

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
source = (tools / 'dmsh_build.py').read_text()
installed = sys.argv[2] == 'installed'
if installed:
    from dmsh_abi import _feo_shader as bridge
    calls = collections.Counter()
    def _feo_shader(stage, action, **fields):
        assert stage in ('groups','compile_stages')
        calls[action] += 1
        return bridge(stage, action, **fields)
    def scan(action, data, **fields):
        calls[action] += 1
        return bridge.groups(action, data, **fields)
    _feo_shader.groups = scan
    _feo_shader.reads = bridge.reads
ast.parse(source)
exec(source[source.index('VIN_STATS ='):source.index('pc_of, loc, RT_KEYS =')])
exec(source[source.index('def partner_inputs('):source.index('def gs_slice(')])

def stage_dir(t): return t if t == 'mac' or IOSOUT else ''
def pull(src):
    if mode == 0: return None, 'no stage input'
    if mode == 1: return None, 'synthetic failure'
    return 'pull', dict(entry='main0', entry_z=None, slot=23, inputs=[1,5], option=None)

def vin(src):
    if shadow == 0: return None, 'no integer input'
    if shadow == 1: return None, 'no free attribute slots'
    return 'vin', [dict(location=j, **[{},{'sint':j+5},{'uint':j+7}][j%3]) for j in range(shadow)]

def vs_unit(full, pv, vv, *, with_bias):
    assert with_bias
    trace.append(['unit',pv,vv])
    if failure == 1 or (failure == 2 and not pv): raise ValueError('bad unit ' + 'λ'*140)
    p = {'entry':'main0_p','entry_z':'main0_pz'} if pv else {}
    if pv and i%3: p['entry_wl'] = 'main0_wl'
    v = {'entry':'main0_v','entry_z':'main0_vz'} if vv else {}
    b = {'entry':'main0_d'} if bias else {}
    if vv and b: b['entry_v'] = 'main0_dv'
    return ('whole' if pv else 'rest'), p, v, b
def unit(full):
    return ('side',dict(alpha=alpha,logic=logic)) if alpha or logic else (None,{'why':'absent'})
def fold(src, bindings, om_only_ok):
    trace.append(['fold',src,bindings,om_only_ok])
    if i%5 and (i%2 or om_only_ok): return 'folded', dict(calls=[i],mixed_regs=[],outputs=[{'color':2,'type':'float4'}])
    return None, 'not folded'
def per_vertex(full):
    assert 'vertex_value<' in full
    if i%5 == 0: raise ValueError('malformed declaration')
    return ('pv',[i%8,9]) if i%5 != 1 else (None, [])
def compile_metal(t, path, libs, split=None):
    src = Path(path).read_text()
    groups = split(b'library') if split else None
    names = [Path(lib).name for lib in libs]
    trace.append(['compile',t,Path(path).name,src,names,groups])
    if (failure in (3,4) and split and t==('mac' if failure==3 else 'ios')) or (
        failure==5 and src in ('folded','whole','rest')) or (
        failure==6 and src in ('vin','pv','side')) or (
        failure==7 and src in ('pull','pv','folded')) or (
        failure==8 and (split or src==full)):
        raise subprocess.CalledProcessError(1, 'metal')
    if failure==9 and split: raise ValueError('invalid cut')
    for n,lib in enumerate(libs): Path(lib).write_text(src+str(n))

dmsh_pull = SimpleNamespace(variant=pull)
dmsh_vin = SimpleNamespace(variant=vin)
dmsh_side = SimpleNamespace(vs_unit=vs_unit, unit=unit, cut=lambda lib,*groups:[sorted(g) for g in groups])
dmsh_fetch = SimpleNamespace(fold=fold)
dmsh_rewrite = SimpleNamespace(METAL4='vertex_value<',per_vertex_prim=per_vertex)
MTL = SimpleNamespace(compile=lambda t,src,lib:compile_metal(t,src,[lib]),compile_split=compile_metal)
def pixel_reads(sph):
    return {n:sum(1<<c for c in range(4) if v>>(2*c)&3) for n,v in enumerate(sph[24:56]) if v}
dmsh_meshstage = SimpleNamespace(pixel_reads=pixel_reads)
dmsh_ampere = SimpleNamespace(is_nvn2=lambda ctl:ctl[4]==0xc9)
def rec_of(ps): return 'ps',loc[ps]
def output(t, file):
    assert t=='mac'
    return cached.get(file)
def locn(n): return '[[user(locn%d)]]' % n
rng = random.Random(10173)
def dependencies():
    global loc, cached, PAIRS
    loc, cached = {}, {}
    PAIRS = {'vs':[str(j) for j in range(i%7)]}
    for j,ps in enumerate(PAIRS['vs']):
        if (i+j)%4:
            amp = bool((i+j)%2)
            sph = bytes(24) + bytes(rng.choice([0,0,1,4,16,64,255]) for _ in range(32)) + bytes(72 if amp else 24)
            loc[ps] = bytes(0x38 if amp else 0x68) + sph + bytes.fromhex('34127698') + bytes([0xc9 if amp else 0])
        if (i+j)%5:
            cached[ps+'_b.metal'] = ('// λ\n'+', '.join(locn((i+k*k+j)%43) for k in range(6))).encode()
    src = 'struct main0_out\n{\n    float4 old '+locn(i%43)+';\n};\nmain0_out out = {};'
    if i%11==0: src = src[:-2]
    if i%13==0: src = src[1:]
    # Consumers use get(location) and sorted locations. Only the mask
    # map is unordered. Keep the actual reflection byte order intact.
    masks = partner_reads('vs')
    return sorted(partner_inputs('vs')),None if masks is None else sorted(masks.items()),vs_pad('vs',src)

w = 'work'
for name in (w,'mac','ios'): Path(name).mkdir()
key = 'a01'
msl = 'plain.metal'
for i in range(256):
    TARGETS = [{'mac'},{'ios'},{'mac','ios'}][i%3]
    IOSOUT, IOS_PULL = ('ios' if 'ios' in TARGETS else None), bool(i&4)
    BF_WANT = {key} if i%3 == 1 else set()
    mode, shadow, failure = rng.randrange(5),rng.randrange(7),rng.randrange(11)
    bias = bool(i&2)
    alpha = ['a1','a0','a0'] if i&4 else []
    logic = ['l1','l0'] if i&8 else []
    dep = dependencies()
    for stage in ('vs','ps'):
        trace = []
        counters = (PULL_STATS,VIN_STATS,BC_STATS,SIDE_STATS,BF_STATS,PV_STATS)
        for counter in counters: counter.clear()
        full = 'plain\n'
        if stage=='vs': full += 'vertex main0_out main0_l(' if i%4 == 0 else ' vertex main0_out main0_l('
        else:
            full += ['fragment main0_out_u main0_u(', 'fragment\tmain0_out_u\nmain0_u (', 'xfragment main0_out_u main0_u(', 'empty'][i%4]
            if i%3: full += ' vertex_value<float4>'
        Path(msl).write_text(full)
        for t in ('mac','ios'):
            for suffix in ('_b','_bv','_bp','_bd','_bf','_bx','_bpv'):
                file = Path(t)/(key+suffix+'.metallib')
                if i%4: file.write_text('old')
                else: file.unlink(missing_ok=True)
        with contextlib.redirect_stdout(io.StringIO()) as messages:
            try:
                if stage=='vs':
                    refl, cuts = vs_libraries(key,msl,full)
                    result = [refl,sorted(cuts)]
                else: result = ps_libraries(key,msl,full,[i])
            except subprocess.CalledProcessError as e: result = ['failed',str(e)]
        assert not list(Path(w).iterdir())
        files = [(str(p),p.read_text()) for p in sorted(Path('.').glob('*/*.metallib'))]
        print(json.dumps([i,stage,dep,trace,result,[sorted(c.items()) for c in counters],files,messages.getvalue()],
                         separators=(',',':'),default=str))
if installed:
    for action in ('vertex','shape','pixel','pixel_jobs','reads'): assert calls[action]==256,calls
    assert calls['pad'] >= 200 and calls['locations'] >= 200, calls
"#;

#[test]
#[ignore = "requires pinned and installed shader tools"]
fn shader_groups() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-batch", "dm/gfx/tools/dmsh_build.py"),
    ])?;
    let run = |mode: &str| -> Result<String> {
        let home = tempfile::tempdir()?;
        let result = harness.command(home.path(), TRIALS, mode)?.output()?;
        ensure!(
            result.status.success(),
            "{mode} shader groups: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(String::from_utf8(result.stdout)?)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    ensure!(
        reference.lines().count() == 512 && installed.lines().count() == 512,
        "Incomplete shader group trials"
    );
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        ensure!(a == b, "Shader group mismatch at trial {i}");
    }
    Ok(())
}
