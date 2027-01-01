//! Compare registration preferences, source ownership, ordered conflict checks,
//! spooled payloads, and all four variation row shapes with the pin.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r##"
import ast, collections, hashlib, io, json, os, random, struct, sys
from pathlib import Path

tools=Path(sys.argv[1])/'dm/gfx/tools'
sys.path.insert(0,str(tools))
from shader_binary import CTL_MAGIC, ctl_len, nvn2_ctl, red
source=(tools/'shader_split.py').read_text()
tree=ast.parse(source)
installed=sys.argv[2]=='installed'
wanted=set(('key_ctl skey _spool_digest _load_payload same_shader _source_tier merge_keys group '
            '_split_plan var_pairs uniq_keys _variation _select _checked_programs').split())
for n in tree.body:
    if isinstance(n,ast.FunctionDef) and n.name in wanted:
        exec(compile(ast.Module(body=[n],type_ignores=[]),'split','exec'))
    if isinstance(n,ast.Assign) and isinstance(n.targets[0],ast.Name) and n.targets[0].id in {
        'SpoolRef','MODS_SOURCE','STAGE_NAME'}:
        exec(compile(ast.Module(body=[n],type_ignores=[]),'split','exec'))

calls=set()
if installed:
    import dmsh_abi
    original=dmsh_abi._feo_shader
    def audit(stage,action,**fields):
        assert stage=='split'
        calls.add(action)
        return original(stage,action,**fields)
    dmsh_abi._feo_shader=audit
    assert source.count('*_checked_programs(found),')>=70

_SPOOL_FH=None
BAHS_VAR={}
GROUPS=(('aoc','extra'),('var','variations'),('grp','set'),('mods','mod'))
rng=random.Random(459130)
def shader(i,j,amp=False):
    c=bytearray(0x90 if amp else 0x900)
    c[:4]=CTL_MAGIC
    if amp:
        c[4]=0xc9
        struct.pack_into('<I',c,0x30,len(c))
    else:
        struct.pack_into('<I',c,0x20,len(c))
    k=rng.randbytes(50+i%89)+bytes([j])
    return bytes(c),k

def spool(row):
    label,st,c,k=row
    path='synthetic.dat'
    with open(path,'ab') as f:
        ref=SpoolRef(path,f.tell(),len(c),len(k),_spool_digest(c,k),nvn2_ctl(c),None)
        f.write(c+k)
    return label,st,ref,None

def signature(keys):
    return [(k,row[0],row[1],isinstance(row[2],SpoolRef)) for k,row in keys.items()]

def conflict(f,*args):
    try: f(*args)
    except SystemExit as e:
        assert str(e).startswith('[RED] key ')
        return str(e)
    raise AssertionError('silent conflicting copy')

stages=('vs','ts','ms','gs','ps','cs','hs','ds')
roots=('main','/grp/','/aoc/','/program/','/mods/','/glslc_play/')
for i in range(272):
    KEY_SKIP=(0x50,i%13)
    BAHS_VAR.clear()
    Path('synthetic.dat').unlink(missing_ok=True)
    results=[]
    registered={}
    found=[]
    for j in range(1+i%10):
        c,k=shader(i,j,bool((i+j)%2))
        key=skey(c,k)
        root=roots[(i+j)%6]
        stage=stages[(i+j)%8]
        copies=[]
        for n in range(2+(i+j)%5):
            prefix=root if n==0 or n%2==1 else rng.choice(roots)
            label=prefix+f'Ω/{i}/copy{n}'
            if n%3==0: label+='#var'+str(j%2)
            else: BAHS_VAR[label]='/grp#BAHS#prog'+str(n%2)
            control=bytearray(c)
            if nvn2_ctl(c): control[0x30]=n
            elif KEY_SKIP[1]: control[KEY_SKIP[0]]=n
            st=stage if n%4!=3 else rng.choice(stages)
            row=(label,st,bytes(control),k)
            assert skey(row[2],k)==key
            if n==1 or n==4: registered[key,STAGE_NAME[st]]=label
            copies.append(row)
            results.append((label,{key:spool(row) if n%2 else row},{('k'+str(j),key)},{}))
        found.extend(copies)
    # Include a group with competing vertex stages and a mesh with no
    # pixel or task neighbor in a separate group.
    for j,st in enumerate(('vs','ms','ps','ts','gs','vs','ms')):
        found.append(('/fixture#var'+str(int(j==6)),st,*shader(i,j)))
    rng.shuffle(found)
    rng.shuffle(results)
    if not i%11: registered={}
    pairs=var_pairs(found)
    uniq=uniq_keys(found,registered)
    if installed:
        count=0
        original_key=skey
        def skey(*a):
            global count
            count+=1
            return original_key(*a)
        together=_checked_programs(found,registered)
        assert together==(uniq,pairs) and count==len(found)
        skey=original_key
        assert _checked_programs([])==({},set())
    keys,merged,counts=merge_keys(results,registered)
    out=[signature(uniq),sorted(pairs),signature(keys),sorted(merged),counts.most_common()]
    c,k=shader(i,0)
    key=skey(c,k)
    left=('/mods/one','ps',c,k)
    right=('/grp/two','ps',c[:-1]+b'x',k)
    assert skey(right[2],k)==key
    out.append(conflict(uniq_keys,[left,right]))
    out.append(conflict(merge_keys,[('one',{key:spool(left)},set(),{}),('two',{key:right},set(),{})]))
    if installed:
        assert calls=={'unique','variations','merge'}
        calls.clear()
    print(json.dumps(out,separators=(',',':')))
"##;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn split_sources() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
    ])?;
    let compare = |mode| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let output = harness.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout)?;
        ensure!(text.lines().count() == 272, "Missing {mode} split rounds");
        Ok(text)
    };
    let expected = compare("reference")?;
    let actual = compare("installed")?;
    for (i, (left, right)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(left, right, "source selection round {i}");
    }
    println!("272 rounds matched source selection and variation pairs");
    Ok(())
}
