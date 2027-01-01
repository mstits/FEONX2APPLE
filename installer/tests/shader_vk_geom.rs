//! Exercise the installed Geometry-to-MeshEXT pass without a driver or GPU.
//! Construct SPIR-V independently of both implementations. Compare metadata,
//! every generated word (including ID order), and rejection messages.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const CASES: &str = r#"
import dataclasses, hashlib, itertools, struct, sys
from pathlib import Path
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import vk_geom as vk
assert Path(vk.__file__).samefile(tools / 'vk_geom.py')

def op(code, *args):
    return [((len(args)+1) << 16) | code, *args]

def literal(s):
    raw = s.encode('utf-8')
    raw += bytes(4 - len(raw)%4)
    return list(struct.unpack(f'<{len(raw)//4}I', raw))

def decode(words):
    i = 5
    while i < len(words):
        width = words[i] >> 16
        assert 1 <= width <= len(words)-i
        yield words[i] & 65535, words[i+1:i+width]
        i += width

# The 9 topology pairs cross 36 variants. The bound, entry name, order of
# declarations, set, invocations and pre-existing type caches vary independently.
def module(seed):
    variant, pair = divmod(seed, 9)
    src, dst = divmod(pair, 3)
    corners = src + 1
    limit = [1, 2, 3, 4, 7, 16, 31, 32, 64, 127, 255, 256][(variant + pair) % 12]
    inv = [1, 1, 2, 3, 7, 16, 32][seed % 7]
    ids = itertools.count(1 + seed % 11, 1 + seed % 5)
    new = ids.__next__
    entry = new()
    name = literal(['a', 'xy', 'xyz', 'main', 'stage', 'mesh_\u03b1'][seed % 6])
    caps = op(17, 1) + op(17, 2)
    extensions = []
    if seed % 4 == 3:
        extensions += op(10, *literal('SPV_EXT_mesh_shader'))
    if seed % 5 == 1:
        extensions += op(11, new(), *literal('GLSL.std.450'))
    modes = op(16, entry, (19,20,22)[src]) + op(16, entry, 27+dst)
    if seed % 7:
        modes += op(16, entry, 0, inv)
    modes += op(16, entry, 26, limit)
    dec, types, variables, interface, body = [], [], [], [], []
    cache = {}
    def intern(code, *args):
        key = (code, args)
        if key not in cache:
            result = cache[key] = new()
            if code in (41, 43, 46): # constants put the type before the result
                types.extend(op(code, args[0], result, *args[1:]))
            else:
                types.extend(op(code, result, *args))
        return cache[key]
    def pointer(sc, ty): return intern(32, sc, ty)
    def const(value): return intern(43, uint, value)
    def variable(sc, ty, *decor, init=()):
        v = new()
        variables.append(op(59, pointer(sc, ty), v, sc, *init))
        if sc in (1,3): interface.append(v)
        if decor: dec.extend(op(71, v, *decor))
        return v
    def access(sc, ty, base, *indices):
        ptr = new()
        body.extend(op(65 + (seed + len(body)) % 2, pointer(sc, ty), ptr, base,
                       *(const(i) for i in indices)))
        return ptr
    def block(reverse):
        members = [(0, vec4), (1, f32)]
        if variant % 3:
            members.append((3 if variant % 3 == 1 else 4, intern(28, f32, const(1))))
        if reverse: members.reverse()
        ty = intern(30, *(t for _, t in members))
        if ty not in blocks:
            blocks.add(ty)
            dec.extend(op(71, ty, 2))
            for n, (builtin, _) in enumerate(members):
                dec.extend(op(72, ty, n, 11, builtin))
        return ty, members.index((0, vec4)), members.index((1, f32))

    void = intern(19)
    signature = intern(33, void)
    locals_, helper, blocks = [], [], set()
    copied = []
    # The first variant has no I/O or numeric types. Others exercise both
    # creation and reuse of scalar, vector, constant, array and pointer IDs.
    if variant:
        uint, sint, f32 = intern(21, 32, 0), intern(21, 32, 1), intern(22, 32)
        vec4 = intern(23, f32, 4)
        if seed % 2:
            intern(20)
            intern(23, uint, 2)
            intern(23, uint, 3)
            pointer(6, uint)
            intern(28, uint, const(limit))
            variable(6, uint, init=(const(seed),))
        for builtin, ty in [(7, uint if variant & 2 else sint),
                            (8, sint if variant & 4 else uint)]:
            if variant % 5 != builtin - 7:
                variable(1, ty, 11, builtin)

        # Independent interface locations, all scalar kinds and widths, and
        # interpolation decorations in both orders. Keep location 31 in use.
        for j in range(1 + variant % 3):
            scalar = (f32, sint, uint)[(variant // 4 + j + pair) % 3]
            width = 1 + (variant + j) % 4
            ty = scalar if width == 1 else intern(23, scalar, width)
            loc = (31, 0, 1 + seed % 30)[j]
            source = variable(1, intern(28, ty, const(corners)), 30, loc)
            target = variable(3, ty, 30, loc)
            interpolation = [(), (13,), (14,), (16,), (13,16), (16,13)][seed % 6]
            if scalar != f32: interpolation = (14,)
            for d in interpolation:
                dec.extend(op(71, target, d))
                copied.append((loc, d))
            if seed % 3 == 0: dec.extend(op(71, target, 0)) # RelaxedPrecision stays
            ptr = access(1, ty, source, seed % corners)
            if variant & 2:
                copy = new()
                body += op(83, pointer(1, ty), copy, ptr)
                ptr = copy
            # The last 36 structural probes cover legacy OpSelect / OpPhi
            # pointer handling. Input pointers in these two operations are
            # outside the Vulkan logical-addressing rules.
            if seed >= 324 and j == 0:
                caps += op(17, 4442) # VariablePointers
                cond = intern(41, intern(20))
                left, right, merge, selected, joined = (new() for _ in range(5))
                p = pointer(1, ty)
                body += op(169, p, selected, cond, ptr, ptr)
                body += op(247, merge, 0) + op(250, cond, left, right)
                body += op(248, left) + op(249, merge) + op(248, right) + op(249, merge)
                body += op(248, merge) + op(245, p, joined, ptr, left, selected, right)
                ptr = joined
            value = new()
            body += op(61, ty, value, ptr) + op(62, target, value)

        caps += op(17, 24) + op(17, 32) + op(17, 33)
        position = intern(46, vec4)
        if variant % 4:
            inp, index, _ = block(variant & 1)
            incoming = variable(1, intern(28, inp, const(corners)))
            src_ptr = access(1, vec4, incoming, 0, index)
            position = new()
            body += op(61, vec4, position, src_ptr)
        if variant % 4 == 1:
            body += op(62, variable(3, vec4, 11, 0), position)
            body += op(62, variable(3, f32, 11, 1), intern(46, f32))
        else:
            out, index, size_index = block(variant & 2)
            target = variable(3, out)
            if variant % 7 == 0:
                body += op(62, target, intern(46, out))
            elif variant % 7 != 1:
                dest = access(3, vec4, target, index)
                body += op(62, dest, position)
                if variant & 1:
                    point = access(3, f32, target, size_index)
                    body += op(62, point, intern(46, f32))

        for n in range(variant % 3):
            locals_ += op(59, pointer(7, uint), new(), 7, const(n))
        if variant % 5:
            helper = op(54, void, new(), 0, intern(33, void, uint))
            helper += op(55, uint, new()) + op(248, new()) + op(253) + op(56)

    returns = 1
    main = op(54, void, entry, 0, signature) + op(248, new()) + locals_
    if variant % 4 == 2:
        merge, early = new(), new()
        main += op(247, merge, 0) + op(250, intern(41, intern(20)), merge, early)
        main += op(248, early) + op(253) + op(248, merge)
        returns += 1
    main += body
    for n in range(min(limit, variant % 8)):
        main += op(218)
        if (n + seed) % 3 == 0: main += op(219)
    main += op(219) + op(253) + op(56)
    entry_op = op(15, 3, entry, *name, *interface)
    funcs = helper + main if seed & 1 else main + helper
    if seed % 3 == 0: variables.reverse()
    header = [0x07230203, (0x10000,0x10300,0x10500,0x10600)[seed%4], seed, new(), 0]
    if seed >= 324: header[1] = max(0x10300, header[1])
    words = header + caps + extensions + op(14, 0, 1) + entry_op + modes
    words += op(5, entry, *name) + dec + types + sum(variables, []) + funcs
    meta = (corners, ('points','lines','triangles')[dst], limit, max(1,limit-dst), inv)
    return words, meta, entry, name, interface, copied, returns

def success(seed):
    words, expected, entry, name, interface, copied, returns = module(seed)
    original = words.copy()
    desc_set = [None, 0, 1, 3, 7, 15][seed % 6]
    options = {} if desc_set is None else {'geom_set': desc_set}
    result = vk.lower_geometry_to_mesh(words, **options)
    assert type(result) is tuple and words == original
    lowered, info = result
    assert type(lowered) is list and isinstance(info, vk.GeomInfo), (seed, info)
    assert dataclasses.astuple(info) == expected, (seed, info, expected)
    assert lowered[:3] == [words[0], max(words[1], 0x10500), words[2]]
    assert lowered[3] > words[3] and lowered[4] == words[4]
    ops = list(decode(lowered))
    assert (17,[5283]) in ops and (17,[2]) not in ops
    assert ops.count((10,literal('SPV_EXT_mesh_shader'))) == 1
    assert not any(code in (218,219) for code, _ in ops)
    assert sum(code == 5295 for code, _ in ops) == returns+1
    entries = [a for code,a in ops if code == 15]
    assert len(entries) == 1 and entries[0][:2+len(name)] == [5365,entry,*name]
    dst = seed % 3
    assert (16,[entry,17,1,1,1]) in ops
    assert (16,[entry,5270,info.max_prims]) in ops
    assert (16,[entry,(27,5269,5298)[dst]]) in ops
    private = {a[1] for code,a in ops if code == 59 and a[2] == 6}
    assert set(interface) <= private
    dec = [a for code,a in ops if code == 71]
    assert any(a[1:] == [11,5294+dst] for a in dec)
    assert not any(a[0] in interface and a[1] in (11,13,14,16,30) for a in dec)
    locations = {a[2]: a[0] for a in dec if a[1] == 30}
    assert all([locations[loc], d] in dec for loc,d in copied)
    bindings = {a[2]:a[0] for a in dec if a[1] == 33}
    assert set(bindings) == {28,29}
    for target in bindings.values():
        assert [target,34,7 if desc_set is None else desc_set] in dec
        assert [target,24] in dec
    binary = struct.pack(f'<{len(lowered)}I', *lowered)
    kind = 'success' if seed < 324 else 'pointer'
    print(kind, seed, dataclasses.astuple(info), len(binary), hashlib.sha256(binary).hexdigest())

for seed in range(324):
    success(seed)
for seed in range(324, 360):
    success(seed)

# Start from complete sections, then isolate one unsupported condition.
# Vary both primitive topologies, opcode variants, types and numeric limits.
def rejected(i):
    n = 1 + i%3
    entry_id = 60 + i
    header = [0x07230203, 0x10000, i, 100+i, 0]
    pre = header + op(17,1) + op(17,2) + op(14,0,1)
    point = op(15, 3, entry_id, *literal('g'+str(i)))
    mode_in = op(16, entry_id, (19,20,22)[i%3])
    mode_out = op(16, entry_id, 27 + i//3%3)
    limit = op(16, entry_id, 26, 1+i)
    prefix = pre + point
    modes = mode_in + mode_out
    base = prefix + modes + limit
    types = op(19,1) + op(33,2,1) + op(22,3,32) + op(21,4,32,0) + op(43,4,5,n)
    start = op(54,1,entry_id,0,2) + op(248,90)
    end = op(253) + op(56)
    main = start + end
    yield 'malformed SPIR-V', base + [i]
    yield 'malformed SPIR-V', base + [((i+3)<<16)|16, entry_id]
    yield 'no geometry entry point', pre + op(15, 4, entry_id, *literal('f'))
    yield 'multiple geometry entry points', base + op(15,3,entry_id+1,*literal('second'))
    yield 'unsupported geometry input primitive', prefix + op(16,entry_id,21+i%2*2) + mode_out + limit
    yield 'unsupported geometry output primitive', prefix + mode_in + op(16,entry_id,5269) + limit
    yield 'missing OutputVertices', prefix + modes + (op(16,entry_id,26) if i%2 else [])
    v = [0, 257+i, 65536+i, 0xffffffff][i%4]
    yield f'unsupported OutputVertices={v} / Invocations=1', prefix + modes + op(16,entry_id,26,v)
    yield f'unsupported OutputVertices={1+i} / Invocations=0', base + op(16,entry_id,0,0)
    yield 'multi-stream geometry emit not supported', base + types + start + op(220+i%2,5) + end
    helper = op(54,1,80,0,2) + op(248,91) + op(218+i%2) + end
    yield 'OpEmitVertex/OpEndPrimitive inside helper function not supported', base + types + main + helper
    helper = op(54,1,80,0,2) + op(55,10,11) + op(248,91) + end
    yield 'helper function parameter with Input/Output pointer not supported', (
        base + types + op(32,10,1 if i%2 else 3,3) + helper + main)

    def interface(sc, ty, decor=(), extra=(), meta=()):
        d = op(71,12,*decor) if decor else []
        return base + d + list(meta) + types + list(extra) + op(32,11,sc,ty) + op(59,11,12,sc) + main
    yield 'invalid interface pointer type', base + types + op(59,3 if i%2 else 55,12,1) + main
    yield 'non-array geometry input variable', interface(1,3,(30,i))
    size = 7 if i%2 else 81
    yield 'geometry input array length mismatch', interface(1,8,(30,i),op(43,4,7,n+1)+op(28,8,3,size))
    unsupported = [op(20,6), op(22,6,16), op(21,6,64,1), op(23,6,3,5),
                   op(23,6,3,1), op(22,7,64)+op(23,6,7,2)][i%6]
    block = op(30,6,3)
    member = op(71,6,2) + op(72,6,0,11,1)
    for sc, side in [(1,'input'), (3,'output')]:
        def channel(elem, decor=(), extra=(), meta=()):
            if sc == 1:
                return interface(sc,8,decor,list(extra)+op(28,8,elem,5),meta)
            return interface(sc,elem,decor,extra,meta)
        bi = ([7,8,0,1,3,4,26,99] if sc == 1 else [7,8,3,4,26,99,101,102])[i%8]
        yield f'unsupported geometry {side} BuiltIn {bi}', interface(sc,3,(11,bi))
        yield f'{side} Block without Position', channel(6,(),block,member)
        yield f'undecorated geometry {side} variable', channel(3)
        yield f'unsupported geometry {side} Location {32+i}', channel(3,(30,32+i))
        yield f'unsupported geometry {side} Location {i}', channel(6,(30,i),unsupported)

for i in range(16):
    for j, (expected, words) in enumerate(rejected(i)):
        original = words.copy()
        result = vk.lower_geometry_to_mesh(words, geom_set=i%8)
        assert type(result) is tuple and result == (None, expected), (i,j,expected,result)
        assert original == words
        print('reject', i, j, result[1])
"#;

#[test]
#[ignore = "requires pinned and installed Vulkan geometry tools"]
fn geometry_to_mesh() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-vk-geom", "dm/gfx/tools/vk_geom.py"),
    ])?;
    let run = |mode| -> Result<String> {
        let work = tempfile::tempdir()?;
        let output = h.command(work.path(), CASES, mode)?.output()?;
        ensure!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let rows = String::from_utf8(output.stdout)?;
        for (prefix, expected) in [("success ", 324), ("pointer ", 36), ("reject ", 400)] {
            ensure!(
                rows.lines().filter(|row| row.starts_with(prefix)).count() == expected,
                "Missing {mode} {prefix}rows"
            );
        }
        Ok(rows)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    assert_eq!(reference.lines().count(), installed.lines().count());
    for (a, b) in reference.lines().zip(installed.lines()) {
        assert_eq!(a, b);
    }
    println!("324 Vulkan geometry shaders, 36 pointer probes and 400 rejections matched");
    Ok(())
}
