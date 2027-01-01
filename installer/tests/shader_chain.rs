//! A private revision change must invalidate both cache levels. Leave
//! the installed files untouched and check the separate translator lock.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const CHECK: &str = r#"
import re, sys
from pathlib import Path
from concurrent.futures import ThreadPoolExecutor
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_abi as abi, dmsh_chain as chain, tool_lock
assert not (bad := tool_lock.check_tools(False)), bad
revision = abi._FEO_SHADER_REVISION
assert re.fullmatch('[a-f0-9]{64}', revision)
source = Path(abi.__file__).read_text()
assert source.count(revision) == 1
assert 'tools/dmsh_abi.py' in chain.FILES
expected = chain.version()
assert f'#define DMSH_CHAIN "{expected}"' in Path(chain.HEADER).read_text()
replacement = source.replace(revision, 'f' * 64)
assert chain.code_form(replacement) != chain.code_form(source)
# The native reader opens its own files. Give it the full inventory with
# a private, writable ABI module, and verify the unchanged digest first.
original = chain.GFX
shadow = Path.cwd() / 'alternate/gfx'
shadow.mkdir(parents=True)
for name in set(chain.FILES) - {'tools/dmsh_abi.py'}:
    link = shadow / name
    link.parent.mkdir(exist_ok=True, parents=True)
    link.symlink_to(Path(original) / name)
copy = shadow / 'tools/dmsh_abi.py'
copy.write_text(source)
try:
    chain.GFX = str(shadow)
    assert chain.version() == expected
    copy.write_text(replacement)
    assert chain.version() != expected
finally:
    chain.GFX = original
assert chain.version() == expected
def check(i):
    name = 'field_λ_' + str(i)
    args = [name, 'func(7, 8)', name + '_last']
    result = abi._feo_shader('atomic', '_split_args', source=', '.join(args))
    assert result == args, (args, result)
    try: abi._feo_shader('unknown', name)
    except ValueError as e: assert 'Unknown shader stage' in str(e)
    else: raise AssertionError('unknown pass accepted')
# The pinned translator forks its finish workers before creating threads.
import multiprocessing
worker = multiprocessing.get_context('fork').Process(target=check, args=(300,))
worker.start()
worker.join(timeout=15)
if worker.is_alive():
    worker.kill()
    worker.join()
    raise RuntimeError('shader worker failed to return after fork')
assert worker.exitcode == 0, worker.exitcode
with ThreadPoolExecutor(max_workers=8) as pool:
    list(pool.map(check,range(256)))

# Exercise direct driver use with options that select a different tag.
# An installed host can only consume its original chain.
from unittest.mock import patch
from types import SimpleNamespace
root = Path(sys.argv[1])
sys.path.insert(0,str(root / 'scripts'))
import build_ipa_from_nsp as driver
scratch = Path.cwd()
header = scratch / driver.CHAIN_H
header.parent.mkdir(parents=True,exist_ok=True)
def check_driver(repo, env, valid):
    try: driver.chain_header(sys.executable, repo, env, scratch)
    except driver.BuildError:
        assert not valid
    else:
        assert valid
with patch.object(driver,'run',side_effect=AssertionError('attempted header write')):
    check_driver(root, {}, True)
    for key, value in [('XLATE_DEBUG','0'),('XLATE_REDUCED','0'),('DMSH_SCONST','alternate')]:
        check_driver(root, {key:value}, False)
    for i in range(224):
        tag = f'{i:012x}'
        actual = tag if i%2 else f'{i+1:012x}'
        before = f'#define DMSH_CHAIN "{actual}"\n'
        header.write_text(before)
        with patch.object(driver.subprocess,'run',return_value=SimpleNamespace(stdout=tag+'\n',returncode=0)):
            check_driver(scratch, {}, tag == actual)
        assert header.read_text() == before

"#;

#[test]
#[ignore = "requires setup and pinned translator tools"]
fn shader_chain() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-chain", "dm/gfx/tools/dmsh_chain.py"),
        (".feo-shader-header", "dm/gfx/nvn/dmsh_chain.h"),
    ])?;
    let dir = tempfile::tempdir()?;
    let out = h.command(dir.path(), CHECK, "installed")?.output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    println!(
        "Shader tag, cache revision, translator lock and 256 concurrent result/error pairs verified"
    );
    Ok(())
}
