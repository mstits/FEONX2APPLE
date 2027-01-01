//! Compare whole reports and the shader split's short diagnostics. Only the
//! tool outputs, package handles and module metadata are synthetic.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const PROBE: &str = r#"
import json, subprocess, sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path[:0] = [str(root / p) for p in ('scripts', 'dm/tools', 'dm/games')]
import build_ipa_from_nsp as d
import profile_guess as pg
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
d.pg = pg
d.PROG = Mock()
calls = []
cli = False
def audit(event, args):
    if event == 'subprocess.Popen' and args[1][1:2] == ['build-plan']:
        assert cli and Path(args[0]) == root / 'dm/mac/feo-pack', args
sys.addaudithook(audit)
if installed:
    plan = d._driver_plan
    def track(stage, **facts):
        global survey, notes
        value = plan(stage, **facts)
        if stage == 'profileplan' and facts['op'] == 'survey':
            calls.append('survey')
            survey, notes = facts, value
        return value
    d._driver_plan = track
    def headers_done(result, function, args):
        calls.append('headers')
        return result
    d._driver_library().feo_profile_headers.errcheck = headers_done

read_facts = pg.facts_of
def facts(code, manifest):
    f = read_facts(code, manifest)
    if i%4: (code / 'main.npdm').touch()
    imports = [set(),{'nvnBootstrapLoader'},{'vkCreateInstance'},{'eglCreateWindowSurface'},
               {'nvnBootstrapLoader','glslcCompile'}][i%5]
    names = ['main','rtld','sdk','subsdk1','subsdk2'][:1+i%5]
    mods = {name:dict(kind='type '+name,bid=f'{i+j:032x}',bss=1234567*i,sizes=[i,1<<20,i<<18],
                      imports=imports,exports={'glslcCompile'}) for j,name in enumerate(names)}
    markers = {'MonoGame':['main','sdk']} if i%3 else {}
    if i%11==0: markers['Unity IL2CPP']=['main']
    f.update(mods=mods, sdkver=[set(),{'16_0'},{'9_4','13_2','9_3'}][i%3],
             unity=[set(),{'2018.4.1','2018.4.3'},{'9000.2.1'}][i%3],
             program=(1<<64)-1-i if i%3 else None, sysres=i<<19, glslc=i%2,
             gl_names=(i//5)%2,gl_fixed_calls=True,glsl_src=i%3,dxlib_glsl=i%4,
             main_markers={'Unreal'},markers=markers,comps={'Z','Aa'} if i%3 else set())
    return f
pg.facts_of = facts
pg.guess = lambda f: {'modules':('main', 'generated'), 'alpha':('ü',''), 'z':('1','reason')}
pg.nro_modules = lambda *a: {m:1 for m in ('subsdk1','subsdk2')[:1+i%2]}
pg.romfs_nro_imports = lambda p: ()
def dump(src,out,**kwargs):
    (out / 'ExeFS').mkdir(parents=True)
    if i%5==4:
        (out/'romfs_nro').mkdir()
        (out/'romfs_nro/sample.nro').touch()
    lines=['# path\tbytes\thead']
    for j,(p,n,h) in enumerate(files):
        lines.append(f'{p}\t{n}\t{h.hex()}' + ('\tprogram:3' if j%2 else ''))
    (out/'romfs_manifest.tsv').write_text('\n'.join(lines)+'\n')
    return len(files)
d.survey_dump=dump
d.nacp=SimpleNamespace(name=lambda p: 'Test Ω' if i%3 else '',display_version=lambda p: str(i) if i%2 else '')
d.check_aarch64=lambda *a: None
d.package_size=lambda fam,p:p
def run(cmd,log,**kwargs):
    log.parent.mkdir(parents=True,exist_ok=True)
    text = [b'',b' \r\n nn::ro symbol \n\xff\r\n',b'nn::roX\n',b'one\rtwo\x0bthree  '][i%4]
    log.write_bytes(log.name.encode()+b'\n'+text)
d.run=run
for i in range(224):
    app = 0xff00000000000000 + i
    folder=Path.cwd()/'case'
    folder.mkdir(exist_ok=True)
    base=('base', (1<<30)+i) if i%4 else None
    update=('selected ü',i<<25)
    fam=dict(dump=True, base=base, updates=[(100,update),(2,('small',12)),(2,update)],
             dlc=[(0,0,('extra',n)) for n in (1024,1<<20,(1<<20)-1,1536)[:i%5]])
    files=[(f'/dir{j}/ñ|`{j}.un{j}',(j+i)%17<<20,bytes([j,124,96,127,255,64])*3)
           for j in range(i%27)]
    magic=pg.MAGICS[i%len(pg.MAGICS)][0]
    files.append(('/known.pak',i,magic))
    if i%2: files.append(('/path/a.nrr',100,b'abcd'))
    if i%4==3: files.append(('/path/a.nro',1024,b'abcd'))
    if i%7==0: files.extend([('/a.ABC',500,b'abcd'),('/b.abc',500,b'abcd'),('/.hidden',100,b'z')])
    if i==223: files.extend([('/x.h',1,b'x')]*1234)
    messages=[]
    d.say=messages.append
    result=d.survey(folder,app,fam,None,root,sys.executable,{},requested='v0' if base and i%3==0 else None)
    report=(folder / f'{app:016X}_survey' / 'survey.md').read_bytes().decode()
    short=d.unknown_headers(iter(files),i%9,pg.MAGICS[::2])
    # The Mac-only driver already replaces these two upstream packaging references.
    def mac(text):
        if installed: return text
        return text.replace('embedded in the iOS app (gen_embed.py)','packaged in the Mac app').replace('extracted into the IPA','extracted into the Mac app')
    assert messages[-1].startswith('survey report: ')
    print(json.dumps([i,result['version'],mac(report),[mac(s) for s in messages[3:-1]],short]))
assert calls==(['survey','headers']*224 if installed else [])
if installed:
    # A failed provider after a full batch must retain its original exception.
    failure = RuntimeError('interrupted stream')
    def interrupted():
        yield from files
        raise failure
    try: d.unknown_headers(interrupted(), 4, pg.MAGICS)
    except RuntimeError as e: assert e is failure
    else: raise AssertionError('lost provider exception')
    # Exercise both public CLI commands separately against the same inputs.
    cli = True
    def command(args, data):
        output = subprocess.run([d._FEO_PACK,'build-plan',*args], input=data,
                                capture_output=True, encoding='utf-8', check=True)
        return json.loads(output.stdout)
    assert command(['survey',survey['work']],json.dumps(survey['request'])) == notes
    assert (survey['work']/'survey.md').read_bytes().decode() == report
    rows = [d._header_rules(pg.MAGICS[::2], i%9), *((p,n,h.hex()) for p,n,h in files)]
    assert command(['headers'], ''.join(json.dumps(row)+'\n' for row in rows)) == short
"#;

fn run(h: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = h.command(work.path(), PROBE, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} survey probe failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed Mac build driver"]
fn build_plan() -> Result<()> {
    let h = Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let expected = run(&h, "reference")?;
    let actual = run(&h, "installed")?;
    ensure!(
        expected.lines().count() == 224 && actual.lines().count() == 224,
        "Incomplete survey comparisons"
    );
    for (a, b) in expected.lines().zip(actual.lines()) {
        assert_eq!(a, b, "Survey or shader diagnostics diverged");
    }
    println!("224 full Mac survey reports, console notes and header summaries matched");
    Ok(())
}
