//! Compare pixel input covers, table contents, kinds and summaries against
//! the pinned splitter. Everything is synthetic, including the spool metadata.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r##"
import ast, collections, contextlib, io, json, os, random, sys, textwrap
from pathlib import Path
from types import SimpleNamespace

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0,str(tools))
from shader_binary import CTL_MAGIC, nvn2_ctl
installed = sys.argv[2] == 'installed'
calls = []
if installed:
    import dmsh_abi
    dispatch = dmsh_abi._feo_shader
    def audit(stage, action, **fields):
        assert stage == 'split'
        calls.append(action)
        return dispatch(stage,action,**fields)
    dmsh_abi._feo_shader = audit

# Use the same helper definitions and final table emission as the CLI.
# Avoid profile discovery, file scans and worker processes.
script = (tools/'shader_split.py').read_text()
ast.parse(script)
def block(start,end):
    at=script.index(start)
    return compile(textwrap.dedent(script[at:script.index(end,at)]),'shader_split.py','exec')
for key in ('STAGE_NAME','SpoolRef','MODS_SOURCE'):
    exec(block(key+' = ','\n'))
exec(block('def group(label):','SMASH_ARC = '))
start = '        keys, pairs, per_src = merge_keys(merged_inputs, registered)\n'
lo = script.index(start)+len(start)
plan = compile(textwrap.dedent(script[lo:script.index('        rows, facts, stat = write_packages(pkg, keys)',lo)]),'shader_split.py','exec')
publish = block("    with open(mapout, 'w') as f:", "if __name__ == '__main__':")
GAME = SimpleNamespace(table=lambda name: Path(name))
NOTE = 'synthetic Ω'
GROUPS = ()
rng = random.Random(739295)
formats = ('#BNSH@','#BAHS@','#HCPS@','#var','#SNVN@','#NVN2@','#PMAP@','#MSHD#','#GLSLC@',
           '#SDF#','#MTSPK@','#MGFX@','#PGSO','#SNOWDROP@','#LIQUID@','#SDC@','#BSHD#',
           '#NEEDLE@','#VC@','#UE','#NXSH@','#TTFX@')
def shader(label,stage,indices,n):
    ampere = bool(n&1)
    if n%3 == 1:
        return label, stage, SpoolRef('unopened',0,128,256,b'',ampere,frozenset(indices)), None
    ctl = CTL_MAGIC + (b'\xc9' if ampere else b'\x01') + bytes(123)
    data = bytearray(160)
    for k in indices: data[(0x18 if ampere else 0x48)+k]=1 << (k%8)
    return label, stage, ctl, bytes(data)

def ident(j): return f'{(i+1)*256+j:016x}'
def render(items):
    return sorted([list(row) for row in items])

for i in range(320):
    # Vary all source markers and stage combinations. Include duplicate
    # input masks, sparse high bits and tie breaks opposite insertion order.
    keys = {}
    for j in range(i%27):
        prefix = rng.choice(('main', '/aoc/', '/mods/', '/glslc_play/', '/program/', '/'))
        name = prefix + 'λ' + formats[(j+i)%len(formats)] + str(j)
        if (i+j)%5==0: name += '#var4'
        stage = rng.choice(('vs','ps','ps','ms','ts','gs','cs','rt'))
        keys[ident(j)] = shader(name,stage,rng.sample(range(32), (i+j)%14),i+j)
    if i%9:
        label = '/group#BNSH@2#var0'
        keys[ident(40)] = shader(label,'vs' if i%3 else 'ms',[],i)
        keys[ident(41)] = shader(label,'ps',[5,9,31],i+1)
        keys[ident(42)] = shader('/solo#BNSH@7#var2','vs',[],i+2)
        keys[ident(43)] = shader('/solo#BNSH@8#var2','ps',[2,5,31],i+3)
    if i%4:
        keys[ident(44)] = shader('/solo'+SINGLE_STAGE[i%len(SINGLE_STAGE)],'vs',[],i)
        keys[ident(45)] = shader('/mods/λ#GLSLC@','ps',[0,1,31],i)
        keys[ident(46)] = shader('/glslc_play/λ#UE','ps',[0,1,31],i+1)
        keys[ident(47)] = shader(('main' if i%2 else '/')+'stem#NXSH@','vs',[],i)
    order=list(keys); rng.shuffle(order)
    keys={k:keys[k] for k in order}
    population=order+[ident(99)]
    pairs=set()
    for j in range(i%33):
        v,p=rng.choices(population,k=2)
        pairs.add((v,p)+rng.choice([(),('prog',),('cover',),('geo',),(rng.choice((p,'-')),'mesh')]))
    if i%4:
        pairs.update({(ident(47),ident(45)),(ident(47),ident(45),'prog'),(ident(47),ident(45),'cover'),
                      (ident(40),ident(41),'prog'),(ident(40),ident(41),'cover'),('-',ident(40),'-','mesh')})
    mod_pairs={(ident(44),ident(45),'geo'),(ident(42),ident(43)),('-',ident(40),ident(45),'mesh')}
    play_pairs={(ident(44),ident(46),'prog'),(ident(44),ident(45),'cover'),(ident(46),ident(43))}
    calls.clear()
    selected = pixel_input_cover({k:v[2:] for k,v in keys.items() if v[1]=='ps'})
    helper_pairs,helper_cover = separable_pairs(keys,{p for p in pairs if len(p)==2})
    assert isinstance(helper_pairs,set) and isinstance(helper_cover,list)
    if installed: assert calls == ['cover','separable']
    calls.clear()
    rows=[('fixture.bin',j,STAGE_NAME[keys[k][1]],k,keys[k][0]) for j,k in enumerate(sorted(keys))]
    stat=collections.Counter(v[1] for v in keys.values())
    per_src=collections.Counter(group(v[0]) for v in keys.values())
    facts={}
    mapout,factsout='shader_map.tsv','shader_facts.tsv'
    pairsout='shader_pairs.tsv' if i%11 else None
    psopairsout='pso_pairs.tsv' if i%13 else None
    paths=[mapout,factsout,'shader_pairs.tsv','pso_pairs.tsv','geo_pairs.tsv','mesh_pairs.tsv']
    for path in paths: Path(path).unlink(missing_ok=True)
    with contextlib.redirect_stdout(io.StringIO()) as captured:
        exec(plan)
        exec(publish)
    if installed: assert calls == ['tables']
    data=[Path(path).read_bytes().decode() if Path(path).exists() else None for path in paths]
    print(json.dumps([i,selected,render(helper_pairs),helper_cover,captured.getvalue(),data],separators=(',',':')))

short={'p':('/p','ps',bytes(128),b'')}
assert separable_pairs(short) == (set(),[])
try: separable_pairs(dict(short,v=('main#UE','vs',b'',b'')))
except IndexError as e: assert str(e)=='index out of range'
else: raise AssertionError('Accepted a truncated pixel input map')
"##;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn split_tables() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
    ])?;
    let compare = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let out = h.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode} split fixtures failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows = String::from_utf8(out.stdout)?;
        ensure!(rows.lines().count() == 320, "Incomplete {mode} pair tables");
        Ok(rows)
    };
    let reference = compare("reference")?;
    let actual = compare("installed")?;
    for (i, (want, got)) in reference.lines().zip(actual.lines()).enumerate() {
        assert_eq!(want, got, "Split table round {i}");
    }
    println!("320 shader covers and split table sets matched the pinned worker");
    Ok(())
}
