//! Startup inventory consumed by the host's bug-report tool. Preserve raw path
//! bytes, but leave packing-machine paths out of the patch list.
use std::{
    env,
    ffi::{CStr, OsStr, c_char},
    fs::File,
    io::{BufRead, BufReader},
    mem::{MaybeUninit, offset_of},
    os::unix::ffi::OsStrExt,
    path::Path,
};

const CHEAT_LINES: i32 = 32;

// Only the immutable startup fields of the pinned dm.h module_t are needed.
#[repr(C)]
struct Module {
    name: [u8; 16],
    dir: *const c_char,
    _image: MaybeUninit<[u8; 2296]>,
    build_id: [u8; 33],
    _symbols: MaybeUninit<[u8; 103]>,
    nro: i32,
    _runtime: MaybeUninit<[u8; 156]>,
}

const _: () = {
    assert!(size_of::<Module>() == 2616 && align_of::<Module>() == 8);
    assert!(offset_of!(Module, dir) == 16);
    assert!(offset_of!(Module, build_id) == 2320);
    assert!(offset_of!(Module, nro) == 2456);
};

unsafe extern "C" {
    static mut g_mod: *const Module;
    static mut g_nmod: i32;
    fn dm_module_dir() -> *const c_char;
    fn dm_log(format: *const c_char, ...);
    fn dm_cheats_found() -> i32;
    fn dm_cheats_master() -> i32;
    fn dm_cheats_safe() -> i32;
    fn dm_cheats_ncheats() -> i32;
    fn dm_cheat_kind_at(i: i32) -> i32;
    fn dm_cheat_on_at(i: i32) -> i32;
    fn dm_cheat_name_at(i: i32) -> *const c_char;
}

fn log(parts: &[&[u8]]) {
    let mut line = Vec::with_capacity(1 + parts.iter().map(|p| p.len()).sum::<usize>());
    for part in parts {
        line.extend_from_slice(part);
    }
    line.push(0);
    // SAFETY: one terminated string, borrowed only for this call. File names
    // and other user-controlled bytes never form part of the format string.
    unsafe { dm_log(c"[dm] %s".as_ptr(), line.as_ptr().cast::<c_char>()) };
}

fn field(buf: &[u8]) -> &[u8] {
    buf.split(|b| *b == 0).next().unwrap_or_default()
}

// Match the 63-byte module and hex fields in the pinned table reader.
fn header_build(header: &[u8]) -> &[u8] {
    // scanf also treats a vertical tab as whitespace.
    fn space(byte: u8) -> bool {
        byte.is_ascii_whitespace() || byte == 0x0b
    }
    fn skip_space(bytes: &[u8]) -> &[u8] {
        &bytes[bytes.iter().take_while(|b| space(**b)).count()..]
    }
    let header = skip_space(header);
    let module = header.iter().take(63).take_while(|b| !space(**b)).count();
    let tail = skip_space(&header[module..]);
    let digits = tail
        .iter()
        .take(63)
        .take_while(|b| b.is_ascii_hexdigit())
        .count();
    &tail[..digits]
}

fn patches(dir: &[u8], name: &[u8], build: &[u8]) -> usize {
    let mut path = [dir, b"/", name, b".exefs.tsv"].concat();
    path.truncate(1099);
    let Ok(file) = File::open(OsStr::from_bytes(&path)) else {
        return 0;
    };
    let mut reader = BufReader::new(file);
    let mut count = 0;
    let mut line = Vec::with_capacity(1399);
    loop {
        // Preserve fgets boundaries, including continuation records after
        // 1399 bytes and embedded NULs. Never buffer an unbounded line.
        line.clear();
        if !matches!(
            std::io::Read::take(&mut reader, 1399).read_until(b'\n', &mut line),
            Ok(1..)
        ) {
            break;
        }
        let line = line
            .split(|b| matches!(b, 0 | b'\r' | b'\n'))
            .next()
            .unwrap_or_default();
        if let Some(header) = line.strip_prefix(b"#") {
            let bid = header_build(header);
            if !bid.is_empty() && !build.is_empty() && !bid.eq_ignore_ascii_case(build) {
                log(&[
                    b"[RED] mods: ",
                    name,
                    b".exefs.tsv is for build ",
                    bid,
                    b", the module is build ",
                    build,
                    b": its patches are not listed",
                ]);
                break;
            }
            continue;
        }
        let mut fields = line.split(|b| *b == b'\t');
        if let (Some(hash), Some(file)) = (fields.next(), fields.next())
            && !file.is_empty()
        {
            log(&[
                b"mods: ExeFS patch ",
                file,
                b" baked into ",
                name,
                b" (fnv64 ",
                hash,
                b")",
            ]);
            count += 1;
        }
    }
    count
}

fn overlays(what: &[u8], spec: &OsStr) -> usize {
    let mut count = 0;
    for dir in spec
        .as_bytes()
        .split(|b| *b == b':')
        .filter(|d| !d.is_empty())
    {
        if Path::new(OsStr::from_bytes(dir)).is_dir() {
            log(&[b"mods: ", what, b" ", dir]);
            count += 1;
        } else {
            log(&[
                b"[RED] mods: ",
                what,
                b" ",
                dir,
                b" is not a folder: nothing is read from it",
            ]);
        }
    }
    count
}

fn addons() -> usize {
    let mut entries: Vec<_> = env::vars_os()
        .filter_map(|(key, dirs)| {
            let id = key.as_bytes().strip_prefix(b"DM_AOC_OVERLAY_")?;
            if dirs.is_empty()
                || (id.len() > 1 && id[0] == b'0')
                || !id.iter().all(u8::is_ascii_digit)
            {
                return None;
            }
            Some((str::from_utf8(id).ok()?.parse::<i32>().ok()?, dirs))
        })
        .collect();
    entries.sort_unstable_by_key(|entry| entry.0);
    entries
        .into_iter()
        .map(|(id, dirs)| overlays(format!("add-on content {id} overlay").as_bytes(), &dirs))
        .sum()
}

fn enabled_cheats() -> i32 {
    // SAFETY: the preload has completed and the guest has not started. Names
    // returned by the menu accessors are stable throughout this enumeration.
    unsafe {
        if dm_cheats_found() == 0 {
            return 0;
        }
        if dm_cheats_master() == 0 {
            log(&[b"mods: cheats: the master switch is off, so no cheat runs"]);
            return 0;
        }
        let safe = dm_cheats_safe() != 0;
        let mut count = 0;
        for i in 0..dm_cheats_ncheats() {
            let prefix: &[u8] = match dm_cheat_kind_at(i) {
                1 if !safe => b"mods: master code on: ",
                0 if dm_cheat_on_at(i) != 0 => b"mods: cheat on: ",
                _ => continue,
            };
            count += 1;
            if count <= CHEAT_LINES {
                let name = dm_cheat_name_at(i);
                let text = if name.is_null() {
                    c"(null)"
                } else {
                    CStr::from_ptr(name)
                };
                log(&[prefix, text.to_bytes()]);
            }
        }
        if count > CHEAT_LINES {
            dm_log(
                c"[dm] mods: %d more cheats on".as_ptr(),
                count - CHEAT_LINES,
            );
        }
        count
    }
}

/// Write the loaded module, overlay and cheat inventory to the host log.
///
/// # Safety
/// The host must finish preload and keep the module list, path strings and
/// cheat state alive and unchanged until the report completes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_mods_report() {
    // SAFETY: the host calls this once after joining preload, before running
    // the game. The module list and its NUL-terminated paths are stable.
    let (modules, root) = unsafe {
        let root = dm_module_dir();
        let root = (!root.is_null()).then(|| CStr::from_ptr(root).to_bytes());
        let modules = if g_nmod <= 0 || g_mod.is_null() {
            &[]
        } else {
            std::slice::from_raw_parts(g_mod, g_nmod as usize)
        };
        (modules, root)
    };
    let loaded = modules.iter().filter_map(|m| {
        if m.nro != 0 || m.dir.is_null() {
            return None;
        }
        // SAFETY: per-module paths share the lifetime of the list above.
        let dir = unsafe { CStr::from_ptr(m.dir) }.to_bytes();
        Some((dir, field(&m.name), field(&m.build_id)))
    });
    let baked: usize = loaded.clone().map(|(d, n, b)| patches(d, n, b)).sum();
    let rom = env::var_os("DM_ROMFS_OVERLAY").map_or(0, |dirs| overlays(b"RomFS overlay", &dirs));
    let aoc = addons();
    let mut plugins = 0;
    for (dir, name, _) in loaded {
        if Some(dir) != root {
            log(&[b"mods: code plugin ", dir, b"/", name]);
            plugins += 1;
        }
    }
    let cheats = enabled_cheats();
    if baked == 0 && rom == 0 && aoc == 0 && plugins == 0 && cheats == 0 {
        log(&[b"mods: none (no ExeFS patch baked in, no RomFS or add-on content overlay, no code plugin, no cheat on)"]);
    } else {
        let plural = |one| if one { "" } else { "s" };
        log(&[format!(
            "mods: {baked} ExeFS patch{} baked in, {rom} RomFS overlay{}, {aoc} add-on content overlay{}, {plugins} code plugin{}, {cheats} cheat{} on",
            if baked == 1 { "" } else { "es" }, plural(rom == 1), plural(aoc == 1), plural(plugins == 1), plural(cheats == 1),
        ).as_bytes()]);
    }
}
