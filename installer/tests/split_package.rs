//! Byte-for-byte publication parity for mixed resident and spooled shaders.
//! Also verify rollback after a later record fails validation.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r##"
import ast, collections, hashlib, io, json, os, random, struct, sys
from pathlib import Path
tools=Path(sys.argv[1])/'dm/gfx/tools'
sys.path.insert(0,str(tools))
from shader_binary import CTL_MAGIC, nvn2_ctl, red
__file__=str(tools/'shader_split.py')
script=Path(__file__).read_text()
ast.parse(script)
def block(a,b):
    p=script.index(a)
    exec(script[p:script.index(b,p)],globals())
block('STAGE_NAME = ','\n')
block('SpoolRef = ','\n')
block('def _load_payload(', 'def same_shader(')
block('def group(label):','\n\ndef ')
block('def write_packages(', 'def source_files(')
if sys.argv[2]=='installed': assert 'lib.feo_split_write(' in script

GROUPS=[('Ω','extra'),('ζ','otherX'),('grp','set'),('grp/n','unused')]
rng=random.Random(943340)
stages=list(STAGE_NAME)
pkg=Path('generated shader packages')
pkg.mkdir()
(pkg/'note.txt').write_text('keep')
_SPOOL_FH=None
_SPOOL_PATH='spool'
def data(i,j,amp):
    c=bytearray(0x70+i%22 if amp else 0x760+i%278)
    c[:4]=CTL_MAGIC
    if amp: c[4]=0xc9
    at=0x58 if amp else 0x748
    struct.pack_into('<4I',c,at,1+i%32,1+j%8,1+i%7,0xffffffff if i==22 else i*7+j)
    c[-4:]=b'tail'
    k=rng.randbytes((69000 if not i%31 and j==2 else 13+i+j*3))
    return bytes(c),k
def contents():
    return [(p.name,hashlib.sha256(p.read_bytes()).hexdigest()) for p in sorted(pkg.iterdir())]
def publish(keys):
    (pkg/'stale.bin').write_bytes(b'old')
    rows,facts,stat=write_packages(pkg,keys)
    assert all(isinstance(r,tuple) for r in rows) and isinstance(stat,collections.Counter)
    assert not (pkg/'stale.bin').exists()
    return rows,facts,sorted(stat.items()),contents()
for i in range(224):
    result=[]
    with open(_SPOOL_PATH,'wb') as _SPOOL_FH:
        items=[]
        for j in range(i%22):
            label=('main','/ζ/x','/grp/n','/Ω/ζ','/zzz','/grp/\t')[j%6]+str(j%3)
            stage='cs' if j%5==0 else stages[(i+j)%len(stages)]
            key=f'{(i<<16)+j:016x}'
            c,k=data(i,j,(i+j)%2)
            if (i+j)%3==0:
                ref=SpoolRef(_SPOOL_PATH,_SPOOL_FH.tell(),len(c),len(k),b'',bool((i+j)%2),None)
                _SPOOL_FH.write(c+k)
                c,k=ref,None
            elif i%2: c,k=bytearray(c),bytearray(k)
            items.append((key,(label,stage,c,k)))
        rng.shuffle(items)
        result.append(publish(dict(items)))
    _SPOOL_FH=None
    c,k=data(i,5,i%2)
    keys={'0101010101010101':('/grp/n','vs',c,k)}
    mode=i%5
    if mode==0: k=k+CTL_MAGIC
    if mode==1: k=b'BTCDBTCD'+k
    if mode==2: c=c[:0x58 if i%2 else 0x748]+bytes(16)
    if mode==3: c=c[:0x5a if i%2 else 0x749]
    if mode==4: c=bytes(len(c))
    keys['0123456789abcdef']=('main/final','cs',c,k)
    try: publish(keys)
    except (SystemExit,struct.error) as e: result.append((type(e).__name__,str(e)))
    else: raise AssertionError('bad shader accepted')
    assert [p.name for p in pkg.iterdir()]==['note.txt']
    print(json.dumps(result,separators=(',',':'),sort_keys=True))
"##;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn split_package() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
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
        ensure!(text.lines().count() == 224, "Missing {mode} package rounds");
        Ok(text)
    };
    let expected = compare("reference")?;
    let actual = compare("installed")?;
    for (i, (left, right)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(left, right, "writer round {i}");
    }
    println!("224 rounds matched package bytes, shader maps, compute facts and rollback");
    Ok(())
}
