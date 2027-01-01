//! Exercise both GLSLC header layouts, multi-stage pairing, ray tracing
//! rejection, noncontiguous buffers, explicit offsets and range reporting.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import hashlib,json,mmap,re,struct,sys,tempfile
from pathlib import Path

tools=Path(sys.argv[1])/'dm/gfx/tools'
sys.path.insert(0,str(tools))
from shader_binary import CTL_MAGIC, GFX_MAGIC, CS_MAGIC, check, red, nvn2_ctl, nvn2_stage, sph_stage
__file__=str(tools/'shader_split.py')
script=Path(__file__).read_text()
def block(start,end):
    pos=script.index(start)
    exec(script[pos:script.index(end,pos)],globals())
installed=sys.argv[2]=='installed'
if installed:
    block('def _scan_data(', '\nSTAGES = ')
    dispatch=_scan_data
    calls=set()
    def _scan_data(kind,data,**fields):
        calls.add(fields['op'])
        return dispatch(kind,data,**fields)
block('def glslc_stage(', 'def ycd_shaders(')
block('def glslc_layout(', 'def parc_shaders(')

# A ray-tracing candidate goes through the same final validation callback.
# Model valid and rejected metadata without any external module.
ordinary=check
def check(label,st,c,k):
    return (None if k[-1] else 'invalid') if st=='rt' else ordinary(label,st,c,k)

def fixture(seed,stages,ampere,table=True):
    first,stride=(0xa8,0x98) if ampere else (0x90,0x90)
    count=len(stages)
    result=bytearray(first+stride*(count+1))
    result[:4]=GLSLC_MAGIC
    if ampere: struct.pack_into('<I',result,0x30,0xc9)
    if table:
        struct.pack_into('<I',result,0x64 if ampere else 0x4c,count+1)
        struct.pack_into('<I',result,first+stride*count+8,1)
    for i,stage in enumerate(stages):
        nc=0x90 if ampere else 0x790+4*(seed%48)
        nk=0x80+4*(seed%31)
        pad=0 if not table else 4*(seed%21)
        c,k=bytearray(nc),bytearray(nk)
        c[:4]=CTL_MAGIC
        if ampere:
            c[4]=0xc9
            struct.pack_into('<I',c,0x44,nk)
            if stage in (5,6,7,8): c[0x56]=stage
            else: struct.pack_into('<I',k,0,stage<<10)
        else:
            struct.pack_into('<I',c,0x20,nc)
            struct.pack_into('<I',c,0x704,nk)
            if stage==6:
                if seed&1: struct.pack_into('<3I',c,0x748,2,2,2)
                else: k[:4]=CS_MAGIC
            else:
                k[:4]=GFX_MAGIC
                struct.pack_into('<I',k,0x30,stage<<10)
        k[-1]=(seed+i)%3
        if table:
            at=first+i*stride
            struct.pack_into('<3I',result,at,nc+nk+pad,len(result),0)
            struct.pack_into('<4I',result,at+0x30,0,nc+pad,nk,nc)
        result+=c+bytes(pad)+k
    struct.pack_into('<I',result,0x5c if ampere else 0x44,len(result))
    return bytes(result)

def signature(rows):
    if rows is None: return None
    return [[hashlib.sha256(bytes(f)).hexdigest() if not isinstance(f,str) else f for f in row] for row in rows]

def trial(d,positions,skip):
    spans=[]
    out=glslc_shaders(d,'Ω',need=False,skip=skip,ranges=spans,offsets=iter(positions))
    return [signature(out),spans]

for i in range(256):
    a=fixture(i,[6],False,i%2==0)
    b=fixture(i,([1,5],[1,1],[3,4],[6,6])[i%4],False)
    c=fixture(i,([1,2],[5],[6,7],[8,8],[1,1],[8,3])[i%6],True)
    malformed=bytearray((a,b,c)[i%3])
    if i%4==0: del malformed[20+i%18:]
    elif i%4==1: malformed[0x44:0x48]=bytes([255])*4
    elif i%4==2: malformed[0x4c:0x50]=bytes([255])*4
    else: malformed[0x90:0x94]=bytes([255])*4
    body=b'X'*(i%17)+a+b+c+malformed
    offsets=[m.start() for m in re.finditer(re.escape(GLSLC_MAGIC),body)]
    h=offsets[i%4]
    layout=glslc_layout(body,h)
    results=[layout,signature(glslc_section(body,h,layout[0])),signature(glslc_program(body,h,layout[0],'X'))]
    spans=[]
    results.extend((signature(glslc_shaders(body,'Ω',ranges=spans)),spans))
    positions=[*reversed(offsets),offsets[0],len(body),len(body)+1]
    skip=[(offsets[1],offsets[2])] if i%3==0 else []
    expected=trial(body,positions,skip)
    results.append(expected)
    if installed:
        assert trial(bytearray(body),positions,skip)==expected
        spaced=bytearray(len(body)*2); spaced[::2]=body
        assert trial(memoryview(spaced)[::2],positions,skip)==expected
    with tempfile.TemporaryFile() as file:
        file.write(body); file.flush()
        with mmap.mmap(file.fileno(),0,access=mmap.ACCESS_READ) as view:
            assert trial(view,positions,skip)==expected
    try: glslc_shaders(b'none','invalid')
    except SystemExit as e: results.append(str(e))
    else: raise AssertionError('no required-output error')
    print(json.dumps(results,separators=(',',':')))
if installed: assert calls=={'layout','section','program','scan'}
"#;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn glslc_sections() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
    ])?;
    let compare = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let out = h.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode} GLSLC failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows = String::from_utf8(out.stdout)?;
        ensure!(rows.lines().count() == 256, "Incomplete {mode} programs");
        Ok(rows)
    };
    let reference = compare("reference")?;
    let actual = compare("installed")?;
    for (i, (want, got)) in reference.lines().zip(actual.lines()).enumerate() {
        assert_eq!(want, got, "GLSLC round {i}");
    }
    println!("256 synthetic GLSLC groups matched on byte buffers and read-only mappings");
    Ok(())
}
