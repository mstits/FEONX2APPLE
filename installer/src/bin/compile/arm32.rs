// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Convert host hook declarations into the guest's 32-bit ABI descriptors.
use anyhow::{Result, ensure};
use regex::Regex;
use std::{
    collections::BTreeMap,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
};

const HANDLES: &[&str] = &[
    "FileHandle",
    "DirectoryHandle",
    "CacheStorageListHandle",
    "AudioRendererHandle",
    "AudioOutHandle",
    "AudioInHandle",
];
const SEPARATE: &[&str] = &["NVNseparateTextureHandle", "NVNseparateSamplerHandle"];
const WIDE: &[&str] = &[
    "int64_t",
    "long long",
    "NVNtextureHandle",
    "NVNimageHandle",
    "NVNcommandHandle",
    "NVNbufferAddress",
    "NVNtextureAddress",
];
// Aggregate results use a hidden r0 pointer under AAPCS32.
const SRET_U64_FUNCS: &[&str] = &[
    "_ZN2nn2oe18GetDesiredLanguageEv",
    "_ZN2nn8settings12LanguageCode4MakeENS0_8LanguageE",
    "_ZN2nn2oe25GetProgramTotalActiveTimeEv",
    "_ZN2nn5codec36GetHardwareOpusDecoderProcessingTimeEPKNS0_23HardwareOpusDecoderTypeE",
    "_ZN2nn5codec47GetHardwareOpusMultiStreamDecoderProcessingTimeEPKNS0_34HardwareOpusMultiStreamDecoderTypeE",
    "_ZN2nn4time19ToCalendarTimeInUtcERKNS0_9PosixTimeE",
    "_ZN2nn4time18ToPosixTimeFromUtcERKNS0_12CalendarTimeE",
    "_ZN2nn4time19StandardSteadyClock3nowEv",
    "_ZN2nn4time23StandardUserSystemClock3nowEv",
    "_ZN2nn4time26StandardNetworkSystemClock3nowEv",
    "_ZN2nn4time25AdjustableUserSystemClock3nowEv",
    "_ZN2nn4time28AdjustableNetworkSystemClock3nowEv",
    "_ZN2nn4time48CalculateStandardUserSystemClockDifferenceByUserERKNS0_13ClockSnapshotES3_",
];
// These forced hooks call back into 64-bit guest code.
const SKIP_FORCE: &[&str] = &[
    "_ZN2nn3mem17StandardAllocator8AllocateEm",
    "_ZN2nn3mem17StandardAllocator8AllocateEmm",
    "_ZN2nn6fontll18ScalableFontEngine8LoadFontEPcPKvjj",
    "_ZN2nn5audio30GetAudioRendererWorkBufferSizeERKNS0_22AudioRendererParameterE",
    "_ZN2nn5audio17OpenAudioRendererEPNS0_19AudioRendererHandleEPNS_2os11SystemEventERKNS0_22AudioRendererParameterEPvm",
    "_ZN2nn5audio17OpenAudioRendererEPNS0_19AudioRendererHandleERKNS0_22AudioRendererParameterEPvm",
    "_ZN2nn5audio18CloseAudioRendererENS0_19AudioRendererHandleE",
    "_ZN2nn5audio6server16UpsamplerManager8AllocateEv",
    "_ZN2nn5audio6server24AudioRendererManagerImpl17AudioRendererImpl29ExecuteAudioRendererRenderingEv",
    "_ZN2nn5audio6server17AudioRenderSystem29ExecuteAudioRendererRenderingEv",
    "_ZN2nn5audio6server17AudioRenderSystem6UpdateEPvmS3_mPKvm",
    "glslcCompile",
    "_ZN2nn2os6detail21AddressSpaceAllocatorC1Emmm",
    "_ZN2nn2os6detail21AddressSpaceAllocatorC2Emmm",
    "_ZN2nn2os6detail25AddressSpaceAllocatorBaseImmEC2EmmmPKNS1_36AddressSpaceAllocatorForbiddenRegionEm",
    "_ZN2nn2os6detail21AddressSpaceAllocator13AllocateSpaceEmm",
    "_ZN2nn2os6detail25AddressSpaceAllocatorBaseImmE13AllocateSpaceEmmm",
    "_ZN2nn2os6detail25AddressSpaceAllocatorBaseImmE13AllocateSpaceEmmmPFmmE",
];

fn params(s: &str) -> Vec<&str> {
    let s = s.trim();
    if matches!(s, "" | "void") {
        return vec![];
    }
    let mut depth = 0;
    s.split(|ch| match ch {
        '(' | '[' => {
            depth += 1;
            false
        }
        ')' | ']' => {
            depth -= 1;
            false
        }
        ',' => depth == 0,
        _ => false,
    })
    .map(str::trim)
    .collect()
}
fn normalize(t: &str) -> String {
    t.replace('*', " * ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
fn has(t: &str, types: &[&str]) -> bool {
    types.iter().any(|v| t.contains(v))
}
fn wide(t: &str) -> bool {
    has(t, WIDE) || has(t, SEPARATE)
}
fn handle(name: &str, prefix: &str) -> bool {
    HANDLES.iter().any(|t| {
        ["NS0_", "NS_"]
            .iter()
            .any(|n| name.contains(&format!("{prefix}{n}{}{t}E", t.len())))
    })
}
fn result(ty: &str, name: &str) -> char {
    let t = normalize(ty);
    match t.as_str() {
        _ if SRET_U64_FUNCS.contains(&name) => 'R',
        "void" => 'v',
        t if t.contains('*') => {
            if t.contains("char") {
                'S'
            } else {
                'P'
            }
        }
        t if SEPARATE.contains(&t) => 'R',
        t if wide(t) || t.contains("off_t") => 'l',
        "float" => 'f',
        "double" => 'd',
        _ => 'i',
    }
}
fn argument(raw: &str, name: &str, index: usize) -> Option<char> {
    let ty = normalize(raw);
    let t = ty.as_str();
    Some(if t.contains("...") {
        return None;
    } else if raw.contains("(*") {
        'i'
    } else if t.matches('*').count() >= 2 {
        'Q'
    } else if t.contains('*') {
        if t.contains("size_t *") && !t.contains("const") {
            'Z'
        } else if index == 0 && !t.contains("const") && handle(name, "EP") {
            'Q'
        } else {
            'P'
        }
    } else if t.starts_with("float") {
        'f'
    } else if t.starts_with("double") {
        'd'
    } else if has(t, &["size_t", "uintptr_t", "intptr_t", "ptrdiff_t"]) {
        'i'
    } else if wide(t) {
        if t.contains("uint64_t") && handle(name, "") {
            if has(
                name,
                &["CloseFile", "CloseDirectory", "CloseCacheStorageList"],
            ) {
                'X'
            } else {
                'H'
            }
        } else {
            'l'
        }
    } else if has(t, &["int32_t", "int ", "short", "signed"]) && !has(t, &["unsigned", "uint"]) {
        's'
    } else {
        'i'
    })
}

// Itanium mangling uses byte-counted identifiers and S..._ substitutions.
// Preserve their contents when rewriting long / unsigned long on ILP32.
fn ident(s: &[u8], i: usize) -> usize {
    let end = i + s[i..].iter().take_while(|c| c.is_ascii_digit()).count();
    let n = std::str::from_utf8(&s[i..end])
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(s.len());
    end.saturating_add(n).min(s.len())
}
fn subst(s: &[u8], i: usize) -> usize {
    s[i..]
        .iter()
        .position(|&c| c == b'_')
        .map_or(s.len(), |n| i + n + 1)
}
fn nested(s: &[u8], mut i: usize, head: bool) -> usize {
    let mut depth = 0;
    while i < s.len() {
        match s[i] {
            b'N' | b'I' => {
                depth += 1;
                i += 1;
            }
            b'E' => {
                depth -= 1;
                i += 1;
                if depth == 0 {
                    break;
                }
            }
            b'L' if head => {
                i += 1;
                if s.get(i).is_some_and(u8::is_ascii_alphabetic) {
                    i += 1;
                }
                while i < s.len() && (s[i].is_ascii_digit() || s[i] == b'n') {
                    i += 1;
                }
            }
            b'0'..=b'9' => i = ident(s, i),
            b'S' => i = subst(s, i),
            _ => i += 1,
        }
    }
    i
}
fn mangled_params(tail: &str) -> Vec<&str> {
    let s = tail.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let start = i;
        let mut funcs = 0;
        // An entire function pointer counts as one argument. Iterate over
        // nested F...E signatures without consuming process stack.
        loop {
            while i < s.len() && b"PRKVO".contains(&s[i]) {
                i += 1;
            }
            if i == s.len() {
                break;
            }
            match s[i] {
                b'N' => i = nested(s, i, false),
                b'S' if s.get(i + 1).is_some_and(|c| b"tabdio".contains(c)) => i += 2,
                b'S' => i = subst(s, i),
                b'D' => i = (i + 2).min(s.len()),
                b'F' => {
                    funcs += 1;
                    i += 1;
                }
                b'E' if funcs > 0 => {
                    funcs -= 1;
                    i += 1;
                }
                b'0'..=b'9' => i = ident(s, i),
                _ => i += 1,
            }
            if funcs == 0 {
                break;
            }
        }
        out.push(&tail[start..i]);
    }
    out
}
fn rewrite(tail: &str, unsigned: char) -> String {
    let s = tail.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let start = i;
        match s[i] {
            b'0'..=b'9' => i = ident(s, i),
            b'S' => i = subst(s, i),
            b'I' if s[i..].starts_with(b"ILm") => {
                out.push_str("ILj");
                i += 3;
                while i < s.len() && s[i].is_ascii_digit() {
                    out.push(s[i] as char);
                    i += 1;
                }
                continue;
            }
            ch => {
                out.push(match ch {
                    b'm' => unsigned,
                    b'l' => 'x',
                    c => c as char,
                });
                i += 1;
                continue;
            }
        }
        out.push_str(&tail[start..i]);
    }
    out
}

struct Descriptor {
    host: String,
    signature: String,
    force: bool,
}

#[derive(Default)]
struct Table(BTreeMap<String, Descriptor>);

impl Table {
    fn add(&mut self, name: &str, host: &str, ret: char, args: &str, force: bool) {
        self.0.entry(name.to_owned()).or_insert_with(|| Descriptor {
            host: host.to_owned(),
            signature: format!("{ret}:{args}"),
            force,
        });
    }

    // The host uses this sorted static table directly, without parsing its
    // C counterpart at startup. Both outputs come from the same scan.
    fn rust_table(&self) -> String {
        let mut s = String::from("&[\n");
        for (name, d) in &self.0 {
            writeln!(
                s,
                "    Bridge::signature(c{name:?}, c{:?}, c{:?}, {}),",
                d.host, d.signature, d.force
            )
            .unwrap();
        }
        s.push_str("]\n");
        s
    }

    fn hook(&mut self, name: &str, ty: &str, raw: &str, force: bool, nvn: bool) {
        if force && SKIP_FORCE.contains(&name) {
            return;
        }
        let params = params(raw);
        if params.len() > 12 {
            return;
        }
        let Some(args) = params
            .iter()
            .enumerate()
            .map(|(i, p)| argument(p, name, i))
            .collect::<Option<String>>()
        else {
            return;
        };
        let ret = result(ty, if nvn { "" } else { name });
        self.add(name, name, ret, &args, force);
        if nvn || !name.is_ascii() {
            return;
        }
        let end = if name.starts_with("_ZN") {
            nested(name.as_bytes(), 2, true)
        } else {
            name.len()
        };
        let (head, tail) = name.split_at(end);
        static TEMPLATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"ILm(\d+)E").unwrap());
        let head = TEMPLATE.replace_all(head, "ILj${1}E");
        let types = mangled_params(tail);
        let offset = usize::from(params.len() == types.len() + 1);
        let has_pm = types.contains(&"Pm");
        let narrow: String = params
            .iter()
            .zip(args.chars())
            .enumerate()
            .map(|(i, (p, ch))| {
                let t = i
                    .checked_sub(offset)
                    .and_then(|k| types.get(k))
                    .copied()
                    .unwrap_or("");
                if p.contains("uint64_t") {
                    if t == "m" && !p.contains('*') && ch == 'l' {
                        return 'i';
                    }
                    if (t == "Pm" || t.starts_with('S') && has_pm)
                        && p.contains('*')
                        && !p.contains("const")
                        && ch == 'P'
                    {
                        return 'Z';
                    }
                }
                ch
            })
            .collect();
        for (unsigned, signature) in [('j', &narrow), ('y', &args)] {
            let candidate = format!("{head}{}", rewrite(tail, unsigned));
            if candidate != name {
                self.add(&candidate, name, ret, signature, force);
            }
        }
    }

    fn scan(&mut self, text: &str, nops: bool) -> Result<()> {
        static PATTERNS: LazyLock<[Regex; 3]> = LazyLock::new(|| {
            [
            r#"(?s)HLE_FORCE\s*\(\s*"([^"]+)"\s*,\s*"(?:[^"\\]|\\.)*"\s*,\s*([^,]+?)\s*,\s*\w+\s*,\s*([^)]*)\)"#,
            r#"(?s)HLE\s*\(\s*"([^"]+)"\s*,\s*([^,]+?)\s*,\s*\w+\s*,\s*([^)]*)\)"#,
            r"NVN(?:_NOPROTO)?\s*\(\s*(\w+)\s*,\s*([^,]+?)\s*,\s*([^)]*)\)",
        ].map(|s|Regex::new(s).unwrap())
        });
        for (index, pat) in PATTERNS.iter().enumerate() {
            for c in pat.captures_iter(text) {
                let at = c.get(0).unwrap().start();
                if at > 0 && matches!(text.as_bytes()[at - 1], b'A'..=b'Z' | b'_') {
                    continue;
                }
                ensure!(!c[1].contains(['\n', '\r', '\\']), "Invalid bridge name");
                self.hook(&c[1], &c[2], &c[3], index == 0, index == 2);
            }
        }
        if nops
            && let Some(list) =
                Regex::new(r"static const char \*const g_nops\[\]\s*=\s*\{([^}]+)\}")?
                    .captures(text)
        {
            for c in Regex::new(r#""(nvn\w+)""#)?.captures_iter(&list[1]) {
                self.add(&c[1], &c[1], 'v', "", false);
            }
        }
        Ok(())
    }
    fn header(&self) -> String {
        // Preserve the exact upstream file format for binary comparisons.
        let mut s = String::from(
            "// Auto-generated by dm/tools/gen_arm32_bridges.py — do not edit by hand.\nstatic const arm32_bridge_ent g_gen_bridges[] = {\n",
        );
        for (name, d) in &self.0 {
            let field = if *name == d.host {
                "NULL".to_owned()
            } else {
                format!("\"{}\"", d.host)
            };
            writeln!(
                s,
                "    {{ \"{name}\", {field}, \"{}\", NULL, {} }},",
                d.signature,
                u8::from(d.force)
            )
            .unwrap();
        }
        writeln!(
            s,
            "}};\nstatic const size_t g_ngen_bridges = {};",
            self.0.len()
        )
        .unwrap();
        s
    }
}

fn sources(dir: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in dir.read_dir()? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() && entry.file_name() != "tests" {
            sources(&path, files)?;
        } else if kind.is_file()
            && entry.file_name() != "hle_arm32.c"
            && matches!(path.extension().and_then(|v| v.to_str()), Some("c" | "m"))
        {
            files.push(path);
        }
    }
    Ok(())
}

pub fn generate(out: &Path) -> Result<()> {
    let mut table = Table::default();
    for root in [Path::new("."), Path::new("../gfx")] {
        let mut paths = Vec::new();
        sources(root, &mut paths)?;
        paths.sort();
        for path in paths {
            table.scan(
                &String::from_utf8_lossy(&fs::read(&path)?),
                path.ends_with("hle_nvn.c"),
            )?;
        }
    }
    if out.extension().is_some_and(|s| s == "h") {
        super::save(&out.with_extension("rs"), &table.rust_table())?;
    }
    super::save(out, &table.header())?;
    eprintln!(
        "ARM32: {} bridge entries in {}",
        table.0.len(),
        out.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggregate_and_handle_types() {
        for handle in SEPARATE {
            assert_eq!(result(handle, ""), 'R');
            assert_eq!(argument(&format!("{handle} h"), "nvnBind", 3), Some('l'));
        }
        for symbol in SRET_U64_FUNCS {
            assert_eq!(result("uint64_t", symbol), 'R');
        }
        assert_eq!(result("NVNtextureHandle", ""), 'l');
        assert_eq!(
            argument("uint64_t h", "_ZN2nn2fs9CloseFileENS0_10FileHandleE", 0),
            Some('X')
        );
        assert_eq!(
            argument("uint64_t *h", "_ZN2nn2fs8OpenFileEPNS0_10FileHandleE", 0),
            Some('Q')
        );
        let mut t = Table::default();
        t.hook(
            "_ZN2nn2fs15MountSystemDataEPKcNS_3ncm12SystemDataIdEPvm",
            "int",
            "const char *name, uint64_t id, void *cache, size_t sz",
            false,
            false,
        );
        assert!(
            t.0["_ZN2nn2fs15MountSystemDataEPKcNS_3ncm12SystemDataIdEPvj"]
                .signature
                .contains("i:PlPi")
        );
        t.hook(
            "_ZN2nn2fs29QueryMountSystemDataCacheSizeEPmNS_3ncm12SystemDataIdE",
            "int",
            "size_t *out, uint64_t id",
            false,
            false,
        );
        assert!(
            t.0["_ZN2nn2fs29QueryMountSystemDataCacheSizeEPjNS_3ncm12SystemDataIdE"]
                .signature
                .contains("i:Zl")
        );
    }

    #[test]
    fn generated_declarations() -> Result<()> {
        let mut t = Table::default();
        for i in 0..200 {
            let label = format!("MixedLong{i}");
            let head = format!("_ZN2nn{}{label}E", label.len());
            let name = format!("{head}mPmS0_l");
            let (kind, code) = match i % 5 {
                0 => ("float", "f"),
                1 => ("void", "v"),
                2 => ("char *", "S"),
                3 => ("uint64_t", "l"),
                _ => ("int", "i"),
            };
            let declaration = format!(
                r#"
                HLE("{name}", void, other, void)
                HLE_FORCE("{name}", "note", {kind}, hook, uint64_t a, uint64_t *p, uint64_t *q, int64_t n)
                NVN_NOPROTO(nvnTest{i}, NVNseparateSamplerHandle, NVNtextureHandle t, size_t *s)
                SKIP_HLE("ignored{i}", int, skip, int ignored)
                HLE("variadic{i}", int, skip, int n, ...)
            "#
            );
            t.scan(&declaration, false)?;
            assert!(t.0[&name].force);
            assert_eq!(t.0[&name].signature, format!("{code}:lPPl"));
            assert!(
                t.0[&format!("{head}jPjS0_x")]
                    .signature
                    .contains(&format!("{code}:iZZl"))
            );
            assert!(
                t.0[&format!("{head}yPyS0_x")]
                    .signature
                    .contains(&format!("{code}:lPPl"))
            );
            assert!(t.0[&format!("nvnTest{i}")].signature.contains("R:lZ"));
        }
        assert_eq!(t.0.len(), 800);
        let table = t.rust_table();
        assert_eq!(table.matches("Bridge::signature(").count(), 800);
        for (name, d) in t.0 {
            assert!(table.contains(&format!(
                "(c{name:?}, c{:?}, c{:?}, {})",
                d.host, d.signature, d.force
            )));
        }
        Ok(())
    }
}
