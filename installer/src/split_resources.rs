//! Staged RomFS adapters for native IDCL, RES and Tiger resource readers.
//! Resolve only files named by the validated indices, including when the
//! RomFS itself is an image rather than a directory.
use crate::shader_split::section;
use anyhow::{Context, Result};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def idtech_res_jobs(",
        "def idtech_res_shaders(",
        r#"def idtech_res_jobs(files, heads):
    import idtech_res
    labels = dict(files)
    scan = [(p, heads[p][:4] == idtech_res.MAGIC) for p, _ in files
            if p.endswith(('.index', '.pindex', '.resources', '.patch'))]
    (groups, taken), _ = _scan_data('resources', b'', op='id.jobs', files=scan)
    jobs = []
    for index, parts in groups:
        try: jobs.extend((p, labels[p], (idtech_res.MAGIC, rows))
                         for p, rows in idtech_res._directory(index, parts))
        except (OSError, ValueError, struct.error) as error:
            jobs.append((index, labels[index], (idtech_res.MAGIC, None, str(error))))
    return jobs, set(taken)


"#,
    )
}

pub(crate) fn idcl(script: &mut String) -> Result<()> {
    section(
        script,
        "import struct",
        "from romfs import",
        "from decomp import _scan_data\n",
    )?;
    let start = script.find("def shaders(").context("Missing IDCL reader")?;
    script.truncate(start);
    script.push_str(
        r#"def _shader_entries(archive, path, *, probe=False):
    rows, _ = _scan_data('resources', archive, op='id.idcl', label=str(path), probe=probe)
    return rows if probe else list(map(tuple, rows))

def shaders(path, *, probe=False):
    with open(path, 'rb') as f:
        if f.read(len(MAGIC)) not in MAGICS: return False if probe else []
        with mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as archive:
            return _shader_entries(archive, path, probe=probe)

def needs_oodle(path):
    try: return shaders(path, probe=True)
    except (OSError, ValueError): return False
"#,
    );
    Ok(())
}

pub(crate) fn idtech_res(script: &mut String) -> Result<()> {
    section(
        script,
        "from romfs import open",
        "MAGIC = ",
        "from decomp import _scan_data\nfrom romfs import mmap, open\n\n\n",
    )?;
    let start = script
        .find("def shader_entries(")
        .context("Missing RES reader")?;
    script.truncate(start);
    script.push_str(r#"def _directory(index, patches=None):
    with open(index, 'rb') as f:
        if not f.seek(0, 2): raise ValueError(f'{index}: invalid RES index header')
        with mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as data:
            (rows, error), _ = _scan_data('resources', data, op='id.directory', label=str(index), patches=patches)
    yield from map(tuple, rows)
    if error:
        if error.startswith('struct: '): raise struct.error(error[8:])
        raise ValueError(error)

def shader_entries(index):
    yield from _directory(index)

def read_shader(archive, offset, stored, size):
    archive.seek(offset)
    try: return _scan_data('resources', archive.read(stored), op='id.shader', stored=stored, size=size)[1]
    except ValueError as e:
        if str(e).startswith('zlib: '): raise zlib.error(str(e)[6:]) from None
        raise
"#);
    Ok(())
}

pub(crate) fn tiger(script: &mut String) -> Result<()> {
    section(
        script,
        "import zlib",
        "TAFS3 = ",
        r#"from itertools import groupby

from decomp import _scan_data
from romfs import mmap, open
from shader_binary import red


"#,
    )?;
    let start = script
        .find("            libraries = library_locations(")
        .context("Missing Tiger reader")?;
    script.truncate(start);
    script.push_str(r#"            maps = [stack.enter_context(mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ)) if size else b''
                    for f, size in zip(files, sizes)]
            libraries = _locations(index, count, maps, sizes, label)
            found = []
            for (part, offset), size in sorted(libraries.items()):
                where = f'{label[:-len("000.tiger")]}{part:03}{suffix}#TIGER@{offset:#x}'
                with memoryview(maps[part])[offset:offset+size] as member:
                    found.extend(_sections(member, where, 'library'))
            return found


def _tiger(op, data, label, **fields):
    try: return _scan_data('resources', data, op='tiger.'+op, label=label, **fields)
    except ValueError as e: red(str(e))

def _locations(index, count, maps, sizes, label):
    libraries = {}
    while count:
        batch = min(count, 4096)
        (ranges, error), _ = _tiger('locations', index.read(16*batch), label, sizes=sizes)
        for part, group in groupby(ranges, key=lambda row: row[0]):
            (rows, problem), _ = _tiger('locations', maps[part], label, sizes=sizes, ranges=list(group))
            for part_id, offset, stored in rows:
                if libraries.setdefault((part_id, offset), stored) != stored:
                    red(f'{label}: conflicting sizes for the Tiger shader library at {offset|part_id:#x}')
            if problem: red(problem)
        if error: red(error)
        count -= batch
    return libraries

def cdrm(data, label):
    return bytearray(_tiger('cdrm', data, label)[1])

def _sections(data, label, op):
    (rows, error), body = _tiger(op, data, label)
    if op == 'sections': body = data
    for at, code, ctl, end in rows:
        yield f'{label}+{at:#x}', bytes(body[ctl:end]), bytes(body[code:ctl])
    if error: red(error)

def library_sections(data, label):
    yield from _sections(data, label, 'sections')
"#);
    Ok(())
}
