//! Compare whole generated entry points and byte-for-byte Metal library
//! splits with the pinned tool. Fixtures are synthetic and need no compiler.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import hashlib, json, struct, sys
from pathlib import Path
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_side as side
assert Path(side.__file__) == tools / 'dmsh_side.py'
installed = sys.argv[2] == 'installed'
if installed:
    bridge = side._feo_shader
    seen = set()
    def audited(stage, action, **fields):
        assert stage == 'side'
        seen.add(action)
        return bridge(stage, action, **fields)
    def split(data, groups):
        seen.add('cut')
        return bridge.cut(data, groups)
    audited.cut = split
    side._feo_shader = audited

def error(fn, *args):
    try: fn(*args)
    except ValueError as exc: return str(exc)
    raise AssertionError('expected rejection by ' + fn.__name__)

def digest(text):
    return hashlib.sha256(text.encode() if isinstance(text, str) else text).hexdigest()

def unit(source):
    result = side.unit(source)
    assert type(result) is tuple
    return digest(result[0]) if result[0] is not None else None, result[1]

def fragment(i):
    args = ['', 'float4 pos [[position]]', 'array<float, 4> a, uint n [[buffer(4)]]',
            'constant T& table [[buffer(0)]], texture2d<float, access::read> tex [[texture(1)]]',
            'float4 p [[position]],\n uint tést [[sample_id]],'][i%5]
    field = ['float4', 'uint4', 'int4', 'half4', 'float3', 'float'][i%6]
    slot = 2 if i%7==0 else 0
    attr = ['','[[early_fragment_tests]] ','[[ early_fragment_tests ]]\n'][i%3]
    prefix = f'// λ {i} 🍏\nstruct main0_out\n{{\n    {field} c{i} [[color({slot})]];\n'
    if i&8: prefix += '    uint4 bits [[color(0), function_constant(active)]];\n'
    prefix += '};\n'
    src = prefix + f'{attr}fragment main0_out main0({args})\n{{\n    if (true) {{ }} return {{}};\n}}\n'
    if i&16: src += 'fragment main0_out copy(uint v) { return {}; }\n'
    if i&32: src += 'fragment main0_out_u main0_u(int a [[function_constant(skip)]]) {}\n'
    if i&64: src += 'fragment main0_out main0_early() {}\n'
    if i&128: src += f'// reserved [[buffer({side.dmsh_abi.ALPHA_BUFFER})]]\n'
    e = side.entry(src, 'main0')
    assert src[e['head']-1]==')' and src[e['end']-1]=='}'
    entries = side.entries(src, ('main0_u','main0_early'))
    call = side.calling(e, f'extra{i}', 'main0_out', 'return out;')
    shared = side.shared_body(src)
    assert side.shared_body(shared) == shared
    span = side.body(shared)
    assert type(span) is tuple and shared[span[0]:].startswith(side.BODY)
    malformed = ['fragment T broken(', 'fragment T broken(float x = ?) {}',
        'fragment T broken('+'α'*90+' [[function_constant(v)]]) {}',
        'fragment T broken() { { }'][i%4]
    return (entries, call, unit(src), digest(shared), span, unit(shared),
            side._params(args), side._close(src,src.index('main0(')+6,'(',')'),
            side._close('(x(y)',1,'(',')'), error(side.entries, malformed), unit(malformed))

def vertex(i):
    args = ['','uint id [[vertex_id]]','main0_in in [[stage_in]], constant T& u [[buffer(4)]]'][i%3]
    fields = ['    float4 gl_Position [[position, invariant]];', '    float4 user [[user(locn7)]];']
    if i&1: fields += ['    uint layer [[render_target_array_index]];']
    if i&2: fields += ['    float clip[3] [[clip_distance]];', '    float c [[clip_distance]] [2];']
    if i%11==0: fields += ['    unknown x;']
    if i%13==0: fields.pop(0)
    header = f'// β {i}\nusing namespace metal;\nstruct main0_out\n{{\n' + '\n'.join(fields) + '\n};\n'
    z = '    main0_out out = {};\n' + ('    if (false) return out;\n' if i&4 else '') + '    return out;\n}\n'
    gl = z.replace('return out;',side.VS_DEPTH+'\n    return out;')
    def vs(name, args, body, ret='main0_out'):
        return f'\nvertex {ret} {name}({args})\n{{\n'+body
    full = header + vs('main0', args, gl) + vs('main0_z', args, z)
    if i&8: full += vs('main0_gs',args,z.replace('return out;', '{ dm_cw(0); return; }'),'void')
    if i&16: full += vs('main0_tf',args,'    return;\n}\n','void')
    variant = vs('main0',args,'    // prologue\n'+gl)
    if i%5: variant += vs('main0_z',args,z)
    pull = variant if i&32 else None
    if pull and i%3:
        pull += '\nstatic inline main0_in dm_wl_in() {}\n' + vs('main0_wl',args,gl) + vs('main0_z_wl',args,z)
    shadow = '\nstruct main0_in_v\n{\n    int a;\n};\n'+variant if i&64 else None
    result = side.vs_unit(full,pull,shadow,with_bias=bool(i&128))
    assert type(result) is tuple and len(result) == 3 + bool(i&128)
    bad = [full.replace('main0_z(', 'main0_y('),full.replace(side.VS_DEPTH,''),
           full+vs('main0_p',args,gl),full+'\nvertex T missing()\n{\n',
           full.replace('main0_z(', 'main0_z(uint diff, ')][i%5]
    return (digest(result[0]), result[1:], list(side.vs_entries(result[0]).items()),
            side._bc_struct(full), error(side.vs_unit,bad),error(side.vs_unit,full,None,full))

def metal(i):
    pack = struct.pack
    def tag(name,data): return name + pack('<H',len(data)) + data
    def sized(data): return pack('<I',len(data)) + data
    names = ['shader_α_'+str(k) for k in range(2+i%7)]
    head = bytearray(88 + i%9)
    head[:4] = b'MTLB'
    entries = pub = priv = code = b''
    for k,name in enumerate(names):
        data = bytes([k,i%256,0]) * (1+(i+k)%43)
        tags = tag(b'NAME',name.encode()+b'\0') + tag(b'TYPE',bytes([k]))
        tags += tag(b'OFFT',pack('<3Q',len(pub),len(priv),len(code))) + tag(b'MDSZ',pack('<Q',len(data)))
        tags += tag(b'ZZZZ',bytes(i%7)) + b'ENDT'
        entries += pack('<I',len(tags)+4) + tags
        pub += sized(bytes((i+2*k)%12))
        priv += sized(b'x'*((3*i+k)%21))
        code += data
    listing = pack('<I',len(names)) + entries + b'ENDT' + bytes(i%5)
    p = len(head)+len(listing)
    q = p+len(pub)
    b = q+len(priv)
    struct.pack_into('<9Q', head,16,b+len(code),len(head),len(entries)+i%5,p,len(pub),q,len(priv),b,len(code))
    lib = bytes(head)+listing+pub+priv+code
    groups = [set(names[1::3]), names[2::3]]
    if i&1: groups.append([])
    pieces = side.cut(lib,*groups)
    assert type(pieces) is tuple and all(type(x) is bytes for x in pieces)
    assert side.cut(lib)==(lib,)
    assert side.cut(lib,[names[0]]*2)==side.cut(lib,{names[0]})
    again = side.cut(pieces[0],{names[0]})
    return (list(map(digest,pieces+again)), error(side.cut,lib,{'z','a'}),
            error(side.cut,lib,*([names]*2)), error(side.cut,lib[:-1]))

for i in range(256):
    print(json.dumps([i,fragment(i),vertex(i),metal(i)],sort_keys=True))
if installed:
    assert seen=={'close','params','entry','entries','body','shared_body','calling','unit',
                  'bc_struct','vs_entries','vs_unit','cut'}, seen
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let result = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        result.status.success(),
        "{mode} side comparison failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(String::from_utf8(result.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed shader library"]
fn shader_side() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-alpha", "dm/gfx/tools/dmsh_alpha.py"),
        (".feo-shader-logic", "dm/gfx/tools/dmsh_logic.py"),
        (".feo-shader-side", "dm/gfx/tools/dmsh_side.py"),
    ])?;
    let expected = run(&harness, "reference")?;
    let actual = run(&harness, "installed")?;
    ensure!(
        expected.lines().count() == 256 && actual.lines().count() == 256,
        "Incomplete side shader comparison"
    );
    for (i, (a, b)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(a, b, "Side library mismatch at case {i}");
    }
    println!("256 fragment units, 256 vertex units and 256 Metal library splits matched");
    Ok(())
}
