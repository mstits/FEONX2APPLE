//! Parse game_profile.tsv into the host's fixed ABI. Pointers refer to the
//! single owned file buffer. Commit only after every section has validated.
use core::{ffi::c_char, mem::offset_of, slice};
type Text = *const c_char;
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Pair {
    pub(crate) key: Text,
    pub(crate) val: Text,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Game {
    pub(crate) program: i32,
    pub(crate) id: Text,
    pub(crate) title_id: Text,
    pub(crate) name: Text,
    pub(crate) program_id: u64,
    pub(crate) modules: [Text; 16],
    pub(crate) nmod: i32,
    pub(crate) builds: [Pair; 64],
    pub(crate) nbuilds: i32,
    pub(crate) versions: [Pair; 64],
    pub(crate) nversions: i32,
    pub(crate) romfs_marker: Text,
    pub(crate) mem_reserve: u64,
    pub(crate) mem_alias: u64,
    pub(crate) mem_alias_align: u64,
    pub(crate) mem_stack: u64,
    pub(crate) app_pool: u64,
    pub(crate) mem_used: u64,
    pub(crate) sys_resource: u64,
    pub(crate) args: Text,
    pub(crate) env: Text,
    pub(crate) launch_param: Text,
    pub(crate) mem_39bit: i32,
    pub(crate) stdalloc_cap: u64,
    pub(crate) snowdrop_large: u64,
    pub(crate) snowdrop_512k: u64,
    pub(crate) snowdrop_64k: u64,
    pub(crate) present_display: i32,
    pub(crate) core_preempt: i32,
    pub(crate) fps_target: i32,
    pub(crate) fps_max: i32,
    pub(crate) fps_hold: i32,
    pub(crate) ue_texture_pool: i32,
    pub(crate) ue_fps_cvar: Text,
    pub(crate) present_snap: i32,
    pub(crate) shared_font_ttf: i32,
    pub(crate) pad_layout: i32,
    pub(crate) opmode: i32,
    pub(crate) perf_boost: i32,
    pub(crate) shader_key_skip_off: u32,
    pub(crate) shader_key_skip_len: u32,
    pub(crate) invalidate_wait: i32,
    pub(crate) upscaler_keys: Text,
    pub(crate) upscaler_n: i32,
    pub(crate) nvn_api_major: i32,
    pub(crate) nvn_api_minor: i32,
}
const _: () = {
    assert!(size_of::<Game>() == 2456);
    assert!(offset_of!(Game, modules) == 40);
    assert!(offset_of!(Game, romfs_marker) == 2240);
    assert!(offset_of!(Game, mem_39bit) == 2328);
    assert!(offset_of!(Game, nvn_api_minor) == 2448);
};

fn split(v: &mut [u8], sep: u8) -> (&mut [u8], Option<&mut [u8]>) {
    let Some(i) = v.iter().position(|&c| c == sep) else {
        return (v, None);
    };
    let (first, rest) = v.split_at_mut(i);
    rest[0] = 0;
    (first, Some(&mut rest[1..]))
}
fn number<T: TryFrom<i128>>(v: &[u8]) -> Option<T> {
    let (negative, v) = match v {
        [b'-', tail @ ..] if T::try_from(-1).is_ok() => (true, tail),
        [b'+', tail @ ..] => (false, tail),
        _ => (false, v),
    };
    let (base, digits) = match v {
        [b'0', b'x' | b'X', rest @ ..] => (16, rest),
        [b'0', ..] => (8, v),
        _ => (10, v),
    };
    if digits.is_empty() || !digits[0].is_ascii_hexdigit() {
        return None;
    }
    let n = i128::from_str_radix(str::from_utf8(digits).ok()?, base).ok()?;
    T::try_from(if negative { -n } else { n }).ok()
}
fn entry(g: &mut Game, line: &mut [u8], required: &mut u8) -> Option<()> {
    let (key, values) = split(line, b'\t');
    let (v, second) = split(values?, b'\t');
    if let Some(value) = second {
        let (pairs, n) = match &*key {
            b"build_module" => (&mut g.builds, &mut g.nbuilds),
            b"display_version" => (&mut g.versions, &mut g.nversions),
            _ => return None,
        };
        if v.is_empty() || value.is_empty() || value.contains(&b'\t') {
            return None;
        }
        *pairs.get_mut(*n as usize)? = Pair {
            key: v.as_ptr().cast(),
            val: value.as_ptr().cast(),
        };
        *n += 1;
        return Some(());
    }
    match &*key {
        b"id" | b"title_id" => {
            if v.len() != 16 || !v.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            v.make_ascii_uppercase();
            if key == b"id" {
                g.id = v.as_ptr().cast();
                *required |= 1
            } else {
                g.title_id = v.as_ptr().cast();
                *required |= 2
            }
        }
        b"name" if !v.is_empty() => {
            g.name = v.as_ptr().cast();
            *required |= 4
        }
        b"program_id" => {
            g.program_id = number(v)?;
            if g.program_id == 0 {
                return None;
            }
            *required |= 8
        }
        b"modules" => {
            let mut rest = Some(v);
            g.nmod = 0;
            while let Some(input) = rest {
                let (name, more) = split(input, b' ');
                rest = more;
                if name.is_empty() {
                    continue;
                }
                *g.modules.get_mut(g.nmod as usize)? = name.as_ptr().cast();
                g.nmod += 1;
            }
            if g.nmod == 0 {
                return None;
            }
            *required |= 16;
        }
        b"romfs_marker" => g.romfs_marker = v.as_ptr().cast(),
        b"args" => g.args = v.as_ptr().cast(),
        b"env" => g.env = v.as_ptr().cast(),
        b"launch_param" => g.launch_param = v.as_ptr().cast(),
        b"ue_fps_cvar" => g.ue_fps_cvar = v.as_ptr().cast(),
        b"upscaler_keys" => g.upscaler_keys = v.as_ptr().cast(),
        b"upscaler_n" => {
            g.upscaler_n = number(v)?;
            if g.upscaler_n < 0 {
                return None;
            }
        }
        b"mem_reserve" => g.mem_reserve = number(v)?,
        b"mem_alias" => g.mem_alias = number(v)?,
        b"mem_alias_align" => g.mem_alias_align = number(v)?,
        b"mem_stack" => g.mem_stack = number(v)?,
        b"app_pool" => g.app_pool = number(v)?,
        b"mem_used" => g.mem_used = number(v)?,
        b"sys_resource" => g.sys_resource = number(v)?,
        b"mem_39bit" => g.mem_39bit = number(v)?,
        b"stdalloc_cap" => g.stdalloc_cap = number(v)?,
        b"snowdrop_large" => g.snowdrop_large = number(v)?,
        b"snowdrop_512k" => g.snowdrop_512k = number(v)?,
        b"snowdrop_64k" => g.snowdrop_64k = number(v)?,
        b"present_display" => g.present_display = number(v)?,
        b"core_preempt" => g.core_preempt = number(v)?,
        b"fps_target" => g.fps_target = number(v)?,
        b"fps_max" => g.fps_max = number(v)?,
        b"fps_hold" => g.fps_hold = number(v)?,
        b"ue_texture_pool" => g.ue_texture_pool = number(v)?,
        b"present_snap" => g.present_snap = number(v)?,
        b"shared_font_ttf" => g.shared_font_ttf = number(v)?,
        b"pad_layout" => g.pad_layout = number(v)?,
        b"opmode" => g.opmode = number(v)?,
        b"perf_boost" => g.perf_boost = number(v)?,
        b"shader_key_skip_off" => g.shader_key_skip_off = number(v)?,
        b"shader_key_skip_len" => g.shader_key_skip_len = number(v)?,
        b"invalidate_wait" => g.invalidate_wait = number(v)?,
        b"nvn_api_major" => g.nvn_api_major = number(v)?,
        b"nvn_api_minor" => g.nvn_api_minor = number(v)?,
        _ => return None,
    }
    Some(())
}
pub(crate) fn parse(text: &mut [u8], programs: &mut [Game; 16]) -> Result<usize, i32> {
    let mut rest = Some(text);
    let mut count = 0;
    let mut required = 0;
    let mut lineno = 0;
    while let Some(input) = rest {
        lineno += 1;
        let (mut line, more) = split(input, b'\n');
        rest = more;
        while let Some((b'\r', head)) = line.split_last() {
            let len = head.len();
            line[len] = 0;
            line = &mut line[..len];
        }
        match line {
            [] | [b'#', ..] => continue,
            [b'[', ..] => {
                let digits = line
                    .strip_prefix(b"[program ")
                    .and_then(|s| s.strip_suffix(b"]"))
                    .ok_or(lineno)?;
                if !digits.iter().all(u8::is_ascii_digit) {
                    return Err(lineno);
                }
                let index = str::from_utf8(digits)
                    .ok()
                    .and_then(|s| s.parse::<i32>().ok())
                    .ok_or(lineno)?;
                if count == programs.len()
                    || (count != 0 && required != 31)
                    || programs[..count].iter().any(|g| g.program == index)
                {
                    return Err(lineno);
                }
                programs[count].program = index;
                programs[count].nmod = 0;
                count += 1;
                required = 0;
            }
            _ if count == 0 => return Err(lineno),
            _ => entry(&mut programs[count - 1], line, &mut required).ok_or(lineno)?,
        }
    }
    if required != 31 || !programs[..count].iter().any(|g| g.program == 0) {
        return Err(lineno);
    }
    Ok(count)
}
/// Validate every section with the host parser and return the base title ID.
/// The runner only needs the ID, so no pointers into the input escape.
#[allow(dead_code)] // Used by the standalone runner, not the host static library.
pub fn primary_title(text: &mut [u8]) -> Result<[u8; 16], i32> {
    if text.len() > 16 << 20 || text.contains(&0) {
        return Err(0);
    }
    // SAFETY: Game consists of integer and raw pointer fields, all valid at zero.
    // Parsing requires an explicit title_id for each program.
    let mut slots = unsafe { core::mem::zeroed::<[Game; 16]>() };
    let count = parse(text, &mut slots)?;
    let primary = slots[..count].iter().find(|g| g.program == 0).ok_or(0)?;
    let start = primary
        .title_id
        .addr()
        .checked_sub(text.as_ptr().addr())
        .ok_or(0)?;
    text.get(start..)
        .and_then(|tail| tail.first_chunk::<16>())
        .copied()
        .ok_or(0)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_profile(text: *mut u8, len: usize, programs: *mut [Game; 16]) -> i32 {
    if text.is_null() || programs.is_null() || len > 16 << 20 {
        return 0;
    }
    // The caller provides a terminated, writable file and 16 records initialized
    // by dm_game_default_fill. The backing file survives until host teardown.
    let (buf, out) = unsafe { (slice::from_raw_parts_mut(text, len), &mut *programs) };
    match parse(buf, out) {
        Ok(n) => n as i32,
        Err(line) => -line,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn run(data: String) -> i32 {
        // Game consists of integer and raw pointer fields. Zero is valid for each.
        let mut slots = unsafe { core::mem::zeroed::<[Game; 16]>() };
        let mut bytes = data.into_bytes();
        bytes.push(0);
        unsafe { feo_profile(bytes.as_mut_ptr(), bytes.len() - 1, &mut slots) }
    }
    #[test]
    fn sections() {
        for i in 1..=200 {
            let body = format!(
                "id\t{i:016x}\ntitle_id\t{i:016X}\r\nprogram_id\t0x{i:x}\nname\tfixture\nmodules\tmain  sdk\nshared_font_ttf\t-1\nbuild_module\t1\tmain\n"
            );
            let first = format!("[program 0]\n{body}");
            assert_eq!(run(format!("{first}[program {i}]\n{body}")), 2);
            for suffix in [
                "[program 0]\n",
                "[program 1]\n",
                "mem_alias\t-1",
                "fps_max\t2147483648",
                "args\ta\tb",
                "upscaler_n\t-1",
                "shader_key_skip_len\t0x100000000",
            ] {
                assert!(run(format!("{first}{suffix}")) < 0)
            }
        }
    }
}
