"""Build an isolated host tree. Never rewrite the upstream checkout."""
import argparse
from hashlib import sha256
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import shutil
import fcntl
import integrate_audio
import integrate_pacing
import integrate_mapping
import integrate_primitive
import integrate_profile
import integrate_capture
import integrate_formats
import integrate_metal

HERE = Path(__file__).resolve().parent
REPO = HERE.parent
PINS = {
    'gfx/nvn/nvn_arch_trim.c': '5caa8f846066c6f4dfa68c56c47c0ac55f55d24e2a4576db38e81f139d7c3bdc',
    'gfx/tex/nvn_fmt_mtl.c': '3da6ccc395bfab3c652db10b86a5d7c3b22a8ccc55f734096ad7427cc0784b1d',
    'gfx/tex/nvn_deswizzle_gpu.m': '20c46528eac446e577bae50158afa397d1db14e1c72426e2b7991af7fac76b7a',
    'host/Makefile': '686511b26914560abd7d32b6608474d1d991047861240275146e1a0b953bbe17',
    'host/romfs_image.h': 'ecdf8f4f307f5884bce58aec9d4bcc4d859a8b690eb98816fb3382f7b2fa9333',
    'host/front_mac_present.h': 'd58f7f576aef0348f978134c8697bc4232d7f39528170004bdb3294c89d8157d',
    'host/motion_fusion.h': 'caac0cc3a56ed28118fff165f2eb21ae266adf3ef1d7c99a7ff4134af22cb233',
    'host/stick_deadzone.h': '3351f67e2a6f225d3347e26c19ec65456201488c72d94139bd206a5073dbe454',
    'gfx/nvn/nvn_tex.c': '19d90322b16101858887a908586aee01369c966dfc3edb95e36a135ea167b3cd',
    'gfx/tex/nvn_deswizzle.c': '58dea01b1f308ead23a72fca24af3a9cb07649cc414f83420ae720bf8b02cf02',
}

def run(*args, cwd=REPO):
    subprocess.run(args, cwd=cwd, check=True)

def once(text, old, new):
    if text.count(old) != 1:
        raise ValueError(f'Expected one match for {old}')
    return text.replace(old, new)

def redirect(header, names):
    """Use upstream declarations verbatim so Clang still checks every caller."""
    text = header.read_text()
    for name in names:
        pattern = r'(?m)^static inline ([^\n{]*?\b' + name + r'\([^\n{]*\)) \{'
        match = re.search(pattern, text)
        if not match:
            raise ValueError(f'No declaration for {name}')
        depth = 1
        end = match.end()
        while depth:
            depth += (text[end] == '{') - (text[end] == '}')
            end += 1
        text = text[:match.start()] + 'extern ' + match[1] + ';' + text[end:]
    header.write_text(text)

def archives(header):
    # The standalone Mac app wrapper also includes this header. Only dmhost
    # links the Rust archive, so retain inline validation for standalone tools.
    text = header.read_text()
    for first, after, code in [
        ('    if (memcmp(f.magic,', '    if (out_footer) *out_footer = f;', '''
    extern int feo_trailer(const void *, uint64_t, uint64_t);
    if (!feo_trailer(&f, base_end, footer_off)) { errno = EINVAL; return 0; }
'''),
        ('    uint64_t pool = isz', '    m->fd = fd;', '''
    extern int feo_index(const void *, size_t, size_t, uint64_t, uint64_t *);
    errno = EINVAL;
    if (!feo_index(m->e, (size_t)isz, n, ioff, &m->damaged)) goto bad;
''')]:
        a, b = text.index(first), text.index(after)
        text = text[:a] + '#ifdef FEO_HOST\n' + code + '#else\n' + text[a:b] + '#endif\n' + text[b:]
    header.write_text(text)

def prepare(tree, cpu):
    host = tree / 'dm/host'
    for name, digest in PINS.items():
        path = tree / 'dm' / name
        if path.is_symlink() or sha256(path.read_bytes()).hexdigest() != digest:
            raise ValueError('Host ABI changed: ' + name)
    integrate_audio.apply(tree)
    integrate_pacing.apply(tree)
    integrate_mapping.apply(tree)
    integrate_primitive.apply(tree)
    integrate_profile.apply(tree)
    integrate_capture.apply(tree)
    integrate_formats.apply(tree)
    integrate_metal.apply(tree)
    redirect(host/'front_mac_present.h', ['front_mac_'+name for name in (
        'drawable_scale composited_mode layer_opaque layer_opaque_why screen_match_mode '
        'keep_vrr window_top want_fullscreen present_queue_mode present_queue_want pick_screen'
    ).split()])
    redirect(host/'motion_fusion.h', ['motion_update','motion_rest_update','motion_lag_add'])
    with (host/'motion_fusion.h').open('a') as fp:
        fp.write('''
_Static_assert(sizeof(motion_map) == 32 && sizeof(motion_state) == 76 &&
               sizeof(motion_rest) == 136 && sizeof(motion_lag) == 144,
               "Unexpected controller ABI");
''')
    redirect(host/'stick_deadzone.h', ['stick_deadzone_apply_f'])
    archives(host/'romfs_image.h')
    lib = host/'libfeo.a'
    run('rustc','--edition=2024','--crate-name=feo','--crate-type=staticlib',
        '-Copt-level=3','-Cpanic=abort','-Ccodegen-units=1','-Ctarget-cpu='+cpu,
        '--remap-path-prefix',str(REPO)+'=.',HERE/'lib.rs','-o',lib)
    # The host builder fingerprints the dry-run link line. Address the
    # archive by content there so an old cached executable cannot be reused.
    archive = 'feo-' + sha256(lib.read_bytes()).hexdigest()[:24] + '.a'
    lib.rename(host/archive)
    (tree/'.feo-library').write_text(archive+'\n')
    make = host/'Makefile'
    text = once(make.read_text(), 'HOST_SRC = $(SRC) $(GFX)',
        'HOST_SRC = $(SRC) $(filter-out ../gfx/nvn/nvn_tex.c ../gfx/tex/nvn_deswizzle.c ../gfx/nvn/nvn_arch_trim.c ../gfx/tex/nvn_fmt_mtl.c,$(GFX))')
    text = once(text,'HOST_CFLAGS = $(CFLAGS)',f'HOST_CFLAGS = $(CFLAGS) -DFEO_HOST -mcpu={cpu}')
    text = once(text,'HOST_CXXFLAGS = $(CFLAGS)',f'HOST_CXXFLAGS = $(CFLAGS) -mcpu={cpu}')
    text = once(text,'$(UNIVERSAL_BIN): $(HOST_OBJ)', '$(UNIVERSAL_BIN): $(HOST_OBJ) '+archive)
    text = once(text,'-lc++ $(HOST_FRAMEWORKS)',archive+' -Wl,-dead_strip -lc++ $(HOST_FRAMEWORKS)')
    make.write_text(text)

def revision():
    return subprocess.check_output(['/bin/sh', HERE/'id.sh'], text=True).strip()


def reusable(base, key):
    try:
        tree = (base/'runtime').resolve(strict=True)
        if tree.parent != base or not tree.name.startswith('host-'):
            return False
        if (tree/'.feo-setup').read_text().strip() != key:
            return False
        archive = (tree/'.feo-library').read_text().strip()
        if not re.fullmatch('feo-[0-9a-f]{24}[.]a', archive):
            return False
        host = tree/'dm/host'
        if sha256((host/archive).read_bytes()).hexdigest()[:24] != archive[4:-2]:
            return False
        return (tree/'.feo-executable').read_text().strip() == sha256((host/'gen/dmhost').read_bytes()).hexdigest()
    except (OSError, UnicodeError, RuntimeError):
        return False


def install(base):
    base.mkdir(exist_ok=True,parents=True,mode=0o700)
    if base.is_symlink() or base.stat().st_uid != os.getuid():
        raise ValueError('Expected private application support folder')
    base=base.resolve()
    flags=os.O_CREAT|os.O_RDWR|os.O_NOFOLLOW
    with os.fdopen(os.open(base/'build.lock', flags, 0o600),'r+') as lock:
        fcntl.flock(lock,fcntl.LOCK_EX | fcntl.LOCK_NB)
        brand = subprocess.check_output(['/usr/sbin/sysctl','-n','machdep.cpu.brand_string'],text=True).strip()
        cpu='apple-m4' if brand=='Apple M4 Max' else 'apple-m1'
        stamp = revision()
        sdk = subprocess.check_output(['xcrun', '--show-sdk-build-version'], text=True).strip()
        rust = subprocess.check_output(['rustc', '-V'], text=True).strip()
        key = f'{stamp} {cpu} {sdk} {rust}'
        if reusable(base, key):
            print(f'Reusing verified {cpu} host')
            return
        temp=Path(tempfile.mkdtemp(prefix='host-',dir=base))
        try:
            run(sys.executable,'tools/engine.py','tree','--out',temp)
            engine_id = (temp/'.engine-id').read_text().strip()
            if engine_id != (HERE/'engine-id').read_text().strip():
                raise ValueError('Unrecognized host revision')
            prepare(temp,cpu)
            host=temp/'dm/host'
            run('make','-s','-j12','gen/dmhost',cwd=host)
            run('gen/dmhost','--check-tables',cwd=host)
            symbols=subprocess.check_output(['nm','-gU',host/'gen/dmhost'],text=True)
            for symbol in ['nvn_geo_assemble','nvn_expand_primitive','key_state_event','nvn_link_drain_next','feo_profile','feo_index','feo_metal_plan','feo_capture_process','nvn_fmt_to_mtl','arch_trim','feo_audio_fold','nvn_tex_layout','nvn_deswizzle','motion_update','front_mac_pick_screen']:
                if ' _'+symbol+'\n' not in symbols:
                    raise ValueError(f'Missing linked kernel {symbol}')
            (temp/'.feo-cpu').write_text(cpu+'\n')
            subprocess.run([sys.executable, '-I', temp/'scripts/build_ipa_from_nsp.py', '--help'],
                           cwd=temp, stdout=subprocess.DEVNULL, check=True)
            if revision() != stamp:
                raise RuntimeError('Native sources changed during compilation')
            (temp/'.feo-revision').write_text(stamp+'\n')
            (temp/'.feo-setup').write_text(key+'\n')
            (temp/'.feo-executable').write_text(sha256((host/'gen/dmhost').read_bytes()).hexdigest()+'\n')
            link=temp/'publish'
            link.symlink_to(temp.name,target_is_directory=True)
            os.replace(link,base/'runtime')
        except BaseException:
            if (base/'runtime').resolve()!=temp:
                shutil.rmtree(temp)
            raise
        print(f'Installed {cpu} engine at {temp}')

if __name__=='__main__':
    p=argparse.ArgumentParser()
    p.add_argument('base',type=Path)
    install(p.parse_args().base)
