//! Compare guest memory layouts and file bytes with the pinned rewriter.
//! Only sizing and output code runs. All module contents are synthetic.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const PROBE: &str = r#"
import json, random, sys
from pathlib import Path
from types import SimpleNamespace

root, mode = Path(sys.argv[1]), sys.argv[2]
installed = mode == 'installed'
path = root / 'dm/tools/patch_nso.py'
source = path.read_text()
def block(start, end):
    lo = source.index(start)
    return compile(source[lo:source.index(end, lo)], str(path), 'exec')

seen = set()
def audit(event, args):
    assert event != 'subprocess.Popen', 'module sizing must stay in process'
    if event == 'ctypes.dlsym' and args[1].startswith('feo_module_'):
        seen.add(args[1])
sys.addaudithook(audit)
if installed:
    _FEO_PACK = root / 'dm/mac/feo-pack'
    exec(block('def _feo_bind_module():', 'MOD = _feo_load_module(src)'))
    assert Path(_feo_module._name) == _FEO_PACK.with_name('libfeo_module.dylib')

layout = block('class _FeoModuleInfo(' if installed else '# Every jump between the patch area',
               '# ---- Registered patches')
timing = block('TIMING_PAGE = ', 'if LIQUID_SITES and TIMING_PAGE')
pages = block('_feo_pages = ' if installed else 'if HAS_FRAME_STEP or LIQUID_SITES or LEVEL5_STARTUP or FPS_CUTS or HAS_STUB_SCRATCH:',
              'ALIAS_APPLIED = ')
if not installed:
    state = block('CHEAT_STATE_OFF = 0\nif HAS_CHEAT_BAKE', 'CHEAT_CAVE_ADDRS = set()')
writer = block('patch = patch_front\n', 'import hashlib\ndef movie_native_color_keys()')

# Vary address ranges into the gigabytes without allocating the image.
class Span:
    def __init__(self, n): self.n = n
    def __len__(self): return self.n
    def extend(self, tail): self.n += len(tail)

class Retry(Exception): pass
def retry(executable, args, env):
    raise Retry(env['DM_PATCH_FRONT'])

os = SimpleNamespace(environ={}, execve=retry)
cheat_bake = SimpleNamespace(CHEAT_STATE_PAGE_SIZE=0x4000)
NAME = 'main'
MiB = 1 << 20
shapes = set()
for i in range(640):
    rng = random.Random(71000 + i)
    delta = (-0x4001, -0x4000, -1, 0, 1, 0x3fff, 0x4000, 0x4001)[i//10 % 8]
    text, size, bss = [
        (4, 0x8000 + delta, i * 7),
        (4, 112*MiB - 0x4000 + delta, 0),
        (4, 0x10000 + delta, 0xffffffff),
        (96*MiB - 0x10000 + delta, 113*MiB, 0),
        (128*MiB - 0x10000 + delta, 129*MiB, 0),
        (130*MiB, 200*MiB + delta, i * 30),
        (142*MiB, 239*MiB + delta, 0),
        (180*MiB, 253*MiB - 0x8000 + delta, 0),
        (180*MiB, 300*MiB + delta, 0),
        (rng.randrange(129,256)*MiB, (1 << 32) + delta, 0xffffffff),
    ][i % 10]
    MOD = SimpleNamespace(image=Span(size), bss=bss, text_end=text, segments=((0,text),(text,0),(size,0)))
    DATA_END = size + bss
    HAS_CHEAT_BAKE = bool(i // 80 & 1)
    HAS_FRAME_STEP = i % 7 == 0
    LIQUID_SITES = (42,) if i % 7 == 1 else ()
    LEVEL5_STARTUP = 42 if i % 7 == 2 else None
    FPS_CUTS = [1] if i % 7 == 3 else []
    HAS_STUB_SCRATCH = i % 7 == 4
    os.environ = {} if i // 160 % 2 == 0 else {'DM_PATCH_FRONT': hex((i % 32) * 65536)}
    env = dict(globals())
    exec(layout, env)
    exec(timing, env)
    keys = 'FAR BIG_TEXT TWO GAP FRONT BACK_MIN SPLIT KEY_PAGE_OFF PATCH_OFF BACK_OFF IMAGE_SIZE TIMING_PAGE TEXT_END RO_OFF DATA_OFF'.split()
    shapes.add(tuple(env[k] for k in keys[:4]))
    report = [*[env[k] for k in keys], len(env['IMG']), env['FILE_IMAGE_LEN'] if env['FAR'] else None]
    assert env['IMG'] is MOD.image
    exec(pages, env)
    if not installed: exec(state, env)
    print(json.dumps(report + [env[k] for k in ('PATCH_OFF','IMAGE_SIZE','CHEAT_STATE_OFF')]))
    del env
assert len(shapes) == 5, shapes

# Exercise the writer separately with small real buffers, including retry
# and rejection when a previously requested front size is still too small.
for i in range(256):
    rng = random.Random(3000 + i)
    IMG = bytearray(rng.randbytes(1 + rng.randrange(0x4000)))
    FILE_IMAGE_LEN, PATCH_OFF, BACK_OFF = 0x4000, 0x10000, 0x30000
    FAR, BIG_TEXT, TWO = i%4 >= 1, i%4 >= 2, i%4 == 3
    FRONT = 0x10000
    IMAGE_SIZE = 0x20000 if FAR else 0
    os.environ = {'DM_PATCH_FRONT': '0x10000'} if i & 32 else {}
    n = (0, 1, 0x3fff, 0x4000, 0x4001, 0xc000, 0xc001, 0x10001)[i//4 % 8]
    patch_front = bytearray(rng.randbytes(n))
    patch_back = bytearray(rng.randbytes((0, 1, 0x4000, 0x4001)[i//64])) if TWO else bytearray()
    def P(ext): return Path(f'{mode}-{i}.{ext}')
    out = P('patched.bin')
    messages = []
    env = dict(globals(), print=lambda message, **opts: messages.append(message))
    try: exec(writer, env)
    except Retry as e:
        assert BIG_TEXT and 'DM_PATCH_FRONT' not in os.environ and not out.exists()
        assert len(messages) == 1
        print('retry', str(e), messages[0])
    except AssertionError as e:
        assert FAR and n > FRONT - 0x4000 and not out.exists()
        print('oversize', str(e))
    else:
        assert not FAR or n <= FRONT - 0x4000
        print('written', env['BACK_LEN'], env['IMAGE_SIZE'], out.stat().st_size)
        if installed:
            assert out.read_bytes() == Path(f'reference-{i}.patched.bin').read_bytes(), i
    del env
assert seen.issuperset({'feo_module_info','feo_module_pages','feo_module_output'}) if installed else not seen
"#;

#[test]
#[ignore = "requires pinned checkout and installed Mac rewriter"]
fn module_info() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-rewrite", "dm/tools/patch_nso.py"),
        (".feo-module", "dm/mac/libfeo_module.dylib"),
    ])?;
    let work = tempfile::tempdir()?;
    let trial = |mode| -> Result<String> {
        let out = harness.command(work.path(), PROBE, mode)?.output()?;
        ensure!(
            out.status.success(),
            "Module layout {mode} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?)
    };
    let reference = trial("reference")?;
    let installed = trial("installed")?;
    ensure!(
        reference.lines().count() == 896 && installed.lines().count() == 896,
        "Incomplete guest layout comparison"
    );
    for (case, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Guest module sizing differs at line {case}");
    }
    println!("640 guest memory layouts and 256 file output cases matched");
    Ok(())
}
