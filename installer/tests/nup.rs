//! Compare the installed package handles with the original NUP reader.
//! Build all fixtures here, independently of either implementation.
mod support;
use anyhow::{Result, ensure};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};
use support::Harness;

const TRIALS: usize = 256;

fn u32_at(dst: &mut [u8], at: usize, value: usize) {
    dst[at..at + 4].copy_from_slice(&(value as u32).to_le_bytes());
}

fn u64_at(dst: &mut [u8], at: usize, value: usize) {
    dst[at..at + 8].copy_from_slice(&(value as u64).to_le_bytes());
}

fn record(dst: &mut Vec<u8>, tag: u16, bytes: &[u8]) {
    dst.extend(u32::from(tag).to_le_bytes());
    dst.extend((bytes.len() as u32).to_le_bytes());
    dst.extend(bytes);
}

fn metadata(i: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    let shift = (i % 2) as u16;
    let icon: &[u8] = match i % 3 {
        0 => b"RIFF\x00\x00\x00\x00WEBP data",
        1 => b"\xff\xd8 img",
        _ => b"\x89PNG title",
    };
    let mut nacp = vec![0; [0, 1, 1023, 0x3fff, 0x4000, 0x4001][(i / 2) % 6]];
    if nacp.len() >= 4 {
        nacp[..4].copy_from_slice(b"META");
    }
    if i & 8 != 0 {
        record(&mut bytes, 0, b"marker");
    }
    record(&mut bytes, 2 - shift, &nacp);
    if i & 16 != 0 {
        record(&mut bytes, 3 - shift, icon);
    }
    record(&mut bytes, 7 - shift, &[0; 32][..(i % 33)]);
    record(&mut bytes, u16::MAX, &[i as u8]);
    record(&mut bytes, 2 - shift, b"ignored second record");
    record(&mut bytes, u16::MAX, b"ignored duplicate");
    if i & 32 != 0 {
        bytes.extend([1, 2, 3]);
    }
    bytes
}

fn fixture(folder: &Path, i: usize) -> Result<()> {
    const PKG: usize = 48;
    const DIR: usize = PKG + 64;
    const FILE: usize = DIR + 2 * 24;
    const SLOTS: usize = FILE + 4 * 80;
    const POOL: usize = SLOTS + 6 * 4; // Five real children and an unnamed-root padding slot.
    let trailing = i & 64 != 0;
    let mut toc = vec![0; POOL];
    let meta = metadata(i);
    let mut control = vec![0; 0x4000];
    control[..4].copy_from_slice(if i & 128 == 0 { b"TEST" } else { b"\x89PNG" });
    control[0x3060] = b'5';
    let payload = vec![i as u8; i * 3];
    let marker: &[u8] = if i % 3 == 1 {
        b"REMOVED-FILES.txt"
    } else {
        b"marker"
    };
    let files: [(&[u8], &[u8]); 4] = [
        (b"control.nacp", &control),
        (marker, b"v1"),
        (b"\x80raw", &payload),
        (b".listing", b"not counted"),
    ];
    toc[..4].copy_from_slice(b"TOC\x01");
    u32_at(&mut toc, 4, 1);
    u64_at(&mut toc, 8, 2);
    u64_at(&mut toc, 16, 4);
    u64_at(&mut toc, 24, POOL);
    u64_at(&mut toc, PKG, 0x8123_4567_89ab_0000 + i);
    u32_at(&mut toc, PKG + 12, u32::MAX as usize);
    u32_at(&mut toc, PKG + 16, 1);
    u32_at(&mut toc, PKG + 20, i);
    toc[PKG + 24] = (i % 5) as u8;
    toc[PKG + 25] = (i % 2) as u8;
    u32_at(&mut toc, DIR + 12, 3);
    u32_at(&mut toc, DIR + 24 + 4, 5);
    u32_at(&mut toc, DIR + 24 + 8, 3);
    u32_at(&mut toc, DIR + 24 + 12, 2);
    toc.extend(b"romfs");
    for (j, (name, _)) in files.iter().enumerate() {
        let offset = toc.len() - POOL;
        u32_at(&mut toc, FILE + j * 80, offset);
        u32_at(&mut toc, FILE + j * 80 + 4, name.len());
        toc.extend(*name);
    }
    for (j, child) in [3, 1, 2, 5, 4].into_iter().enumerate() {
        u32_at(&mut toc, SLOTS + j * 4, child);
    }
    let pool_size = toc.len() - POOL;
    u64_at(&mut toc, 32, pool_size);
    toc.resize(toc.len().next_multiple_of(16), 0);
    let mut nup = vec![0; 128 + if trailing { 0 } else { toc.len() }];
    u64_at(&mut toc, PKG + 32, nup.len());
    u32_at(&mut toc, PKG + 40, meta.len());
    nup.extend(&meta);
    nup.resize(nup.len().next_multiple_of(16), 0);
    let blob = nup.len();
    for (j, (_, bytes)) in files.into_iter().enumerate() {
        let f = FILE + j * 80;
        u64_at(&mut toc, f + 8, bytes.len());
        toc[f + 32..f + 64].copy_from_slice(&Sha256::digest(bytes));
        if !bytes.is_empty() {
            u64_at(&mut toc, f + 16, nup.len());
            u64_at(&mut toc, f + 24, bytes.len());
            nup.extend(bytes);
            nup.resize(nup.len().next_multiple_of(16), 0);
        }
    }
    let offset = if trailing { nup.len() } else { 128 };
    if trailing {
        nup.extend(&toc);
    } else {
        nup[128..128 + toc.len()].copy_from_slice(&toc);
    }
    nup[..4].copy_from_slice(b"NUP\x01");
    nup[4] = 128;
    u64_at(&mut nup, 8, offset);
    u64_at(&mut nup, 16, toc.len());
    nup[24..56].copy_from_slice(&Sha256::digest(&toc));
    u64_at(&mut nup, 56, blob);
    let size = nup.len();
    u64_at(&mut nup, 64, size);
    u32_at(&mut nup, 72, 1);
    nup[80..96].fill(i as u8);
    fs::write(folder.join(format!("{i}.nup")), &nup)?;

    // Reseal damaged records so bounds and tree checks must run.
    match i % 16 {
        0 => nup[0] = 0,
        1 => nup[3] = 3,
        2 => nup[4] = 8,
        3 => nup[76] = 2,
        4 => nup.truncate(24),
        5 => nup.push(1),
        6 => nup[24] ^= 1,
        _ => {
            match i % 16 {
                7 => toc[PKG + 24] = 5,
                8 => toc[PKG + 26] = 1,
                9 => u32_at(&mut toc, PKG + 8, 3),
                10 => u32_at(&mut toc, DIR + 8, 7),
                11 => u32_at(&mut toc, SLOTS, 10),
                12 => u32_at(&mut toc, SLOTS + 12, 1),
                13 => toc[POOL + 2] = b'/',
                14 => toc[FILE + 64] = 3,
                _ => u64_at(&mut toc, FILE + 16, 1),
            }
            nup[24..56].copy_from_slice(&Sha256::digest(&toc));
            nup[offset..offset + toc.len()].copy_from_slice(&toc);
        }
    }
    fs::write(folder.join(format!("bad{i}.nup")), nup)?;
    Ok(())
}

const PROBE: &str = r#"
import hashlib, io, json, sys
from pathlib import Path
root = Path(sys.argv[1])
sys.path.insert(0,str(root / 'scripts'))
import pack_nup as p
assert Path(p.__file__) == root / 'scripts/pack_nup.py'
actions = set()
def audit(event,args):
    if event == 'subprocess.Popen' and args[1][1] == 'nup-index':
        assert Path(args[0]) == root / 'dm/mac/feo-pack'
        actions.add('open' if len(args[1]) == 3 else args[1][4])
sys.addaudithook(audit)
for i in range(int(sys.argv[3])):
    with p.Nup(f'{i}.nup') as n:
        k, = n.packages
        if sys.argv[2] == 'installed':
            assert not {'files','dirs','slots'}.intersection(vars(n))
        said = []
        meta = k.meta(say=said.append)
        if i % 16 == 0:
            assert meta == k.meta(say=said.append)
        result = [n.uuid.hex(),n.toc_sha.hex(),n.blob,n.ndirs,k.name,k.index,k.root,k.title_id,
                  k.version,k.kind,k.exefs,k.romfs,k.flags,k.meta_off,k.meta_size,k.lists_changes,
                  [(t,hashlib.sha256(b).hexdigest()) for t,b in meta.items()],said]
        if i % 7 == 0:
            sink = io.BytesIO()
            result.extend([n.tree_bytes(k.root),repr(n.dirs),repr(n.files),n.slots,repr(n.children(k.romfs)),
                           n.copy(2,sink),sink.getvalue().hex(),n.head(2,i).hex()])
        print(json.dumps(result))
    assert n.mm.closed
    try:
        with p.Nup(f'bad{i}.nup'): raise AssertionError(f'accepted malformed case {i}')
    except p.Error as e:
        assert str(e).startswith(f'bad{i}.nup:')
        print(json.dumps([i, str(e)]))
if sys.argv[2] == 'installed':
    assert actions == {'open','meta','tree','dirs','files','slots','copy','head'}, actions
    # Race a replaced source against every inspection API. No query may
    # silently substitute a different valid table after the handle opens.
    with p.Nup('0.nup') as n:
        Path('1.nup').replace('0.nup')
        for action in (lambda: n.files,lambda: n.tree_bytes(0),n.packages[0].meta,
                       lambda: n.head(0),lambda: n.copy(0,io.BytesIO())):
            try: action()
            except p.Error as e: assert 'changed since selection' in str(e)
            else: raise AssertionError('accepted a replacement container')
"#;

#[test]
#[ignore = "requires the pinned engine and installed NUP adapter"]
fn nup() -> Result<()> {
    let harness = Harness::load(&[(".feo-nup", "scripts/pack_nup.py")])?;
    let folder = tempfile::tempdir()?;
    for i in 0..TRIALS {
        fixture(folder.path(), i)?;
    }
    let probe = |mode: &str| -> Result<String> {
        let output = harness
            .command(folder.path(), PROBE, mode)?
            .arg(TRIALS.to_string())
            .output()?;
        ensure!(
            output.status.success(),
            "{mode} NUP probe failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    };
    let expected = probe("reference")?;
    let actual = probe("installed")?;
    ensure!(
        expected.lines().count() == TRIALS * 2 && actual.lines().count() == TRIALS * 2,
        "Incomplete NUP trials"
    );
    for (i, (want, got)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(want, got, "NUP trial {}", i / 2);
    }
    println!("{TRIALS} NUP inventories and {TRIALS} malformed inputs matched");
    Ok(())
}
