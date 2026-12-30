//! Bundle metadata for the macOS game runner and its data-only plug-ins.
use crate::capabilities::microphone;
use anyhow::{Context, Result, ensure};
use flate2::{Decompress, FlushDecompress, Status};
use plist::{Dictionary, Value};
use regex::Regex;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{BufReader, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::LazyLock,
};

pub struct Info<'a> {
    pub title: &'a str,
    pub name: &'a str,
    pub bundle: &'a str,
    pub options: &'a BTreeMap<String, String>,
    pub modules: &'a [PathBuf],
    pub extra_modules: &'a [PathBuf],
    pub runner: &'a Path,
}

pub(crate) fn regular(path: &Path) -> Result<File> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("Cannot read {}", path.display()))?;
    ensure!(
        file.metadata()?.is_file(),
        "Not a regular file: {}",
        path.display()
    );
    Ok(file)
}

// The control-data ordering is independent of the SDK language enum.
pub(crate) const LANGS: [&str; 18] = [
    "en-US", "en-GB", "ja", "fr", "de", "es-419", "es", "it", "nl", "fr-CA", "pt", "ru", "ko",
    "zh-Hant", "zh-Hans", "pt-BR", "pl", "th",
];

// Empty slots and invalid text have different meanings to the app title
// selector. Keep all 32 compressed slots even though only 18 have locale tags.
pub(crate) fn control_titles(path: &Path) -> Result<Vec<Option<String>>> {
    static INVALID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\pL\pM\pN\pP\pS ]").unwrap());
    let mut data = Vec::new();
    regular(path)?
        .take(u64::from(u16::MAX) + 2)
        .read_to_end(&mut data)?;
    // Older control files have 16 fixed entries. Newer files store 32 using
    // raw DEFLATE. Require an end marker at exactly the expected output size.
    let mut area = &data[..data.len().min(0x3000)];
    let mut inflated = [0u8; 0x6001];
    if let Some(prefix) = data.get(..2) {
        let size = u16::from_le_bytes(prefix.try_into()?) as usize;
        let mut decoder = Decompress::new(false);
        if let Some(stream) = data.get(2..2 + size)
            && matches!(
                decoder.decompress(stream, &mut inflated, FlushDecompress::Finish),
                Ok(Status::StreamEnd)
            )
            && decoder.total_out() == 0x6000
        {
            area = &inflated[..0x6000];
        }
    }
    Ok(area
        .chunks_exact(0x300)
        .map(|entry| {
            let bytes = entry[..0x200].split(|b| *b == 0).next().unwrap();
            std::str::from_utf8(bytes)
                .ok()
                .filter(|s| !INVALID.is_match(s))
                .map(str::to_owned)
        })
        .collect())
}

fn names(path: &Path) -> Result<Dictionary> {
    let mut result = Dictionary::new();
    for (lang, entry) in LANGS.into_iter().zip(control_titles(path)?) {
        if let Some(name) = entry
            && !name.is_empty()
        {
            result.insert(lang.into(), name.into());
        }
    }
    result.sort_keys();
    Ok(result)
}

fn convert(src: &Path, dst: &Path, ops: &[&str]) -> Result<()> {
    let out = Command::new("/usr/bin/sips")
        .args(["-s", "format", "png"])
        .args(ops)
        .arg(src)
        .arg("--out")
        .arg(dst)
        .output()?;
    ensure!(
        out.status.success() && dst.is_file() && dst.metadata()?.len() > 24,
        "Cannot convert icon {}: {}",
        src.display(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(())
}

fn icon(input: &Path, res: &Path) -> Result<()> {
    regular(input)?;
    let input = input.canonicalize()?;
    fs::create_dir_all(res)?;
    ensure!(
        res.symlink_metadata()?.is_dir(),
        "Invalid Resources directory"
    );
    let tmp = tempfile::tempdir_in(res)?;
    let set = tmp.path().join("AppIcon.iconset");
    fs::create_dir(&set)?;
    let mut source = tmp.path().join("full.png");
    convert(&input, &source, &[])?;
    let mut header = [0; 24];
    File::open(&source)?.read_exact(&mut header)?;
    ensure!(
        &header[..8] == b"\x89PNG\r\n\x1a\n" && &header[12..16] == b"IHDR",
        "Invalid icon PNG"
    );
    let width = u32::from_be_bytes(header[16..20].try_into()?);
    let height = u32::from_be_bytes(header[20..24].try_into()?);
    ensure!(width.min(height) > 0, "Empty icon");
    // sips scales before cropping when both are requested at once.
    if width != height {
        let side = width.min(height).to_string();
        let square = tmp.path().join("square.png");
        convert(&source, &square, &["-c", &side, &side])?;
        source = square;
    }
    for size in [16, 32, 128, 256, 512] {
        for (factor, suffix) in [(1, ""), (2, "@2x")] {
            let pixels = (size * factor).to_string();
            let target = set.join(format!("icon_{size}x{size}{suffix}.png"));
            convert(&source, &target, &["-z", &pixels, &pixels])?;
        }
    }
    let output = tmp.path().join("AppIcon.icns");
    let status = Command::new("/usr/bin/iconutil")
        .args(["-c", "icns"])
        .arg(set)
        .arg("-o")
        .arg(&output)
        .status()?;
    ensure!(status.success(), "iconutil failed for {}", input.display());
    let bytes = fs::read(output)?;
    ensure!(
        bytes.starts_with(b"icns")
            && bytes.len() > 8
            && u32::from_be_bytes(bytes[4..8].try_into()?) as usize == bytes.len(),
        "Invalid generated icon"
    );
    File::create_new(res.join("AppIcon.icns"))?.write_all(&bytes)?;
    Ok(())
}

fn write_plist(contents: &Path, mut info: Dictionary) -> Result<()> {
    info.sort_keys();
    let mut xml = Vec::new();
    Value::Dictionary(info).to_writer_xml(&mut xml)?;
    File::create_new(contents.join("Info.plist"))?.write_all(&xml)?;
    Ok(())
}

pub fn data_bundle(contents: &Path, bundle: &str, name: &str) -> Result<()> {
    fs::create_dir_all(contents)?;
    ensure!(contents.symlink_metadata()?.is_dir(), "Invalid data bundle");
    let mut p = Dictionary::new();
    p.insert(
        "CFBundleIdentifier".into(),
        format!("{bundle}.data.{}", name.to_lowercase()).into(),
    );
    p.insert("CFBundleName".into(), name.into());
    p.insert("CFBundlePackageType".into(), "BNDL".into());
    p.insert("CFBundleInfoDictionaryVersion".into(), "6.0".into());
    write_plist(contents, p)
}

fn language(path: &Path) -> Result<Option<String>> {
    let data: serde_json::Value = serde_json::from_reader(BufReader::new(regular(path)?))?;
    let settings = data["settings"]
        .as_array()
        .context("Missing launcher settings")?;
    Ok(settings
        .iter()
        .find(|s| s["env"] == "DM_LANG")
        .and_then(|s| s["default"].as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned))
}

pub fn write(contents: &Path, info: &Info) -> Result<()> {
    ensure!(
        contents.symlink_metadata()?.is_dir(),
        "Invalid application Contents"
    );
    let option = |key: &str| {
        info.options
            .get(key)
            .map(String::as_str)
            .filter(|s| !s.is_empty())
    };
    let version = option("version").unwrap_or("1.0");
    let lang = option("settings")
        .map(|s| language(Path::new(s)))
        .transpose()?
        .flatten();
    let mut p = Dictionary::new();
    for (key, value) in [
        ("CFBundleName", info.name),
        ("CFBundleDisplayName", info.name),
        ("CFBundleIdentifier", info.bundle),
        ("CFBundleVersion", version),
        ("CFBundleShortVersionString", version),
        ("CFBundlePackageType", "APPL"),
        ("CFBundleExecutable", "nxnative"),
        ("CFBundleInfoDictionaryVersion", "6.0"),
        ("LSMinimumSystemVersion", "26.6"),
        (
            "NSBluetoothAlwaysUsageDescription",
            "Connect Switch 2 Joy-Con and Pro Controllers over Bluetooth.",
        ),
        (
            "NSLocalNetworkUsageDescription",
            "Finds other players on this Wi-Fi for local play.",
        ),
        (
            "LSApplicationCategoryType",
            option("category").unwrap_or("public.app-category.games"),
        ),
        ("DMRomfsMarker", option("marker").unwrap_or("")),
        (
            "DMLanguage",
            lang.as_deref()
                .or_else(|| option("lang"))
                .unwrap_or("en-US"),
        ),
    ] {
        p.insert(key.into(), value.into());
    }
    p.insert(
        "LSArchitecturePriority".into(),
        Value::Array(vec!["arm64".into()]),
    );
    p.insert("NSHighResolutionCapable".into(), true.into());
    p.insert(
        "NSBonjourServices".into(),
        Value::Array(vec!["_http._tcp".into()]),
    );
    p.insert("LSSupportsGameMode".into(), false.into());
    p.insert("DMTitleID".into(), info.title.to_ascii_uppercase().into());
    p.insert("DMSaveSyncChoice".into(), 1i64.into());
    p.insert("DMControllerMappings".into(), 1i64.into());
    for (flag, key) in [
        ("version", "DMDisplayVersion"),
        ("package-version", "DMPackageVersion"),
    ] {
        if let Some(value) = option(flag) {
            p.insert(key.into(), value.into());
        }
    }
    if let Some(control) = option("control").or_else(|| option("control-nacp"))
        && Path::new(control).is_file()
    {
        let titles = names(Path::new(control))?;
        if !titles.is_empty() {
            p.insert("DMTitleNames".into(), titles.into());
        }
    }
    let modules = info
        .modules
        .iter()
        .map(|path| {
            path.file_name()
                .and_then(|s| s.to_str())
                .map(Value::from)
                .context("Invalid module name")
        })
        .collect::<Result<Vec<_>>>()?;
    p.insert("DMModuleFiles".into(), Value::Array(modules));
    if microphone(info.modules.iter().chain(info.extra_modules))? {
        p.insert(
            "NSMicrophoneUsageDescription".into(),
            format!("{} uses the microphone for in-game audio input.", info.name).into(),
        );
    }
    let dm = info
        .runner
        .parent()
        .and_then(Path::parent)
        .context("Missing runner directory")?;
    let patches = fs::read_to_string(dm.join("fork_patches.txt")).unwrap_or_default();
    p.insert(
        "DMForkPatches".into(),
        patches
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(",")
            .into(),
    );
    if let Some(root) = dm.parent()
        && let Ok(stamp) = fs::read_to_string(root.join(".nxnative-commit"))
        && !stamp.trim().is_empty()
    {
        p.insert("DMCommit".into(), stamp.trim().into());
    }
    let msl = option("msl").unwrap_or_default().replace('\\', "/");
    let folder = msl.strip_suffix(".img").unwrap_or(&msl);
    if let Some(chain) = option("msl-name")
        .or_else(|| Path::new(folder).file_name()?.to_str())
        .and_then(|n| n.strip_prefix("b-"))
    {
        p.insert("DMChain".into(), chain.into());
    }
    if let Some(image) = option("icon") {
        icon(Path::new(image), &contents.join("Resources"))?;
        p.insert("CFBundleIconFile".into(), "AppIcon".into());
    }
    write_plist(contents, p)?;
    File::create_new(contents.join("PkgInfo"))?.write_all(b"APPL????")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capabilities::{OPENS, module};
    use flate2::{Compression, write::DeflateEncoder};

    fn control(size: usize, compressed: bool) -> Result<Vec<u8>> {
        let mut titles = vec![0; size];
        titles[..5].copy_from_slice(b"Title");
        titles[0x300] = 0xff;
        titles[0x600..0x606].copy_from_slice("試験".as_bytes());
        titles[0x900] = b'\t';
        if size > 0x3000 {
            titles[0x3000..0x3004].copy_from_slice(b"Test");
        }
        if !compressed {
            return Ok(titles);
        }
        let mut deflate = DeflateEncoder::new(Vec::new(), Compression::fast());
        deflate.write_all(&titles)?;
        let bytes = deflate.finish()?;
        let mut data = (bytes.len() as u16).to_le_bytes().to_vec();
        data.extend(bytes);
        Ok(data)
    }

    #[test]
    fn metadata_round_trips() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let runner = dir.join("dm/mac/feo-runner");
        fs::create_dir_all(runner.parent().unwrap())?;
        fs::write(dir.join("dm/fork_patches.txt"), " one \n\ntwo\n")?;
        fs::write(dir.join(".nxnative-commit"), "fixture\n")?;
        let settings = dir.join("settings.json");
        fs::write(
            &settings,
            r#"{"settings":[{"env":"DM_LANG","default":"ja"}]}"#,
        )?;
        let nacp = dir.join("control.nacp");
        let modules = [dir.join("main.bin"), dir.join("main.tr.bin")];
        let extra = [dir.join("other.bin")];
        fs::write(&modules[1], module(8, true, false, OPENS[1]))?;
        for i in 0..200usize {
            let content = dir.join(format!("app-{i}"));
            fs::create_dir(&content)?;
            let mut opts = BTreeMap::from([
                ("control-nacp".into(), nacp.to_string_lossy().into_owned()),
                ("marker".into(), "marker.bin".into()),
                ("lang".into(), "fr".into()),
                ("prewarm-upload-url".into(), "unused".into()),
                (
                    "msl".into(),
                    if i % 3 == 0 { "lib/b-abc.img" } else { "gl" }.into(),
                ),
                ("package-version".into(), format!("v{i}")),
            ]);
            if i % 2 == 1 {
                opts.insert("settings".into(), settings.to_string_lossy().into_owned());
            }
            if i % 5 == 0 {
                opts.insert("version".into(), "1.2.3".into());
            }
            let compressed = i % 2 == 1;
            fs::write(
                &nacp,
                control(if compressed { 0x6000 } else { 0x3000 }, compressed)?,
            )?;
            let has_input = i % 5 < 3;
            let symbol = if i % 5 == 4 {
                "ListAudioIns"
            } else {
                OPENS[(i / 4) % OPENS.len()]
            };
            let image = module(
                if i % 2 == 0 { 4 } else { 8 },
                i % 4 < 2,
                i % 5 == 3,
                symbol,
            );
            let (main, other) = if i % 7 < 3 {
                (&modules[0], &extra[0])
            } else {
                (&extra[0], &modules[0])
            };
            fs::write(main, image)?;
            fs::write(other, b"not a module")?;
            let info = Info {
                title: "010000000000abcd",
                name: "A & B",
                bundle: "org.example.fixture",
                options: &opts,
                modules: &modules,
                extra_modules: &extra,
                runner: &runner,
            };
            write(&content, &info)?;
            let p = Value::from_file(content.join("Info.plist"))?;
            let p = p.as_dictionary().unwrap();
            assert_eq!(p["DMTitleID"].as_string(), Some("010000000000ABCD"));
            assert_eq!(p["CFBundleName"].as_string(), Some("A & B"));
            assert_eq!(p["LSMinimumSystemVersion"].as_string(), Some("26.6"));
            assert_eq!(p["DMForkPatches"].as_string(), Some("one,two"));
            assert_eq!(p["DMCommit"].as_string(), Some("fixture"));
            assert_eq!(
                p["DMLanguage"].as_string(),
                Some(if i % 2 == 1 { "ja" } else { "fr" })
            );
            assert_eq!(p.contains_key("DMChain"), i % 3 == 0);
            assert_eq!(p.contains_key("DMDisplayVersion"), i % 5 == 0);
            assert_eq!(
                p.contains_key("NSMicrophoneUsageDescription"),
                has_input,
                "round {i}"
            );
            assert_eq!(p["DMModuleFiles"].as_array().unwrap().len(), 2);
            assert!(!p.contains_key("DMPrewarmUploadURL") && !p.contains_key("DMLauncherCommands"));
            let names = p["DMTitleNames"].as_dictionary().unwrap();
            assert_eq!(names["ja"].as_string(), Some("試験"));
            assert_eq!(names.contains_key("pl"), compressed);
            assert_eq!(names.len(), if compressed { 3 } else { 2 });
            assert_eq!(fs::read(content.join("PkgInfo"))?, b"APPL????");
            let bundle = content.join("PlugIns/GameData.bundle/Contents");
            data_bundle(&bundle, info.bundle, "GameData")?;
            let data = Value::from_file(bundle.join("Info.plist"))?;
            assert_eq!(
                data.as_dictionary().unwrap()["CFBundleIdentifier"].as_string(),
                Some("org.example.fixture.data.gamedata")
            );
        }
        Ok(())
    }

    #[test]
    fn malformed_input_is_bounded() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("fixture.bin");
        fs::write(&path, control(0x7000, true)?)?;
        assert!(names(&path)?.is_empty());
        let mut data = module(8, true, false, OPENS[0]);
        data[132..136].copy_from_slice(&u32::MAX.to_le_bytes());
        fs::write(&path, data)?;
        assert!(!microphone(std::iter::once(&path))?);
        Ok(())
    }

    #[test]
    fn non_square_icon() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let input = tmp.path().join("cover.bmp");
        // A tiny solid 8x12, 24-bit BMP with no scanline padding.
        let mut bmp = vec![0u8; 54 + 8 * 12 * 3];
        bmp[..2].copy_from_slice(b"BM");
        let n = bmp.len() as u32;
        for (at, v) in [
            (2, n),
            (10, 54),
            (14, 40),
            (18, 8),
            (22, 12),
            (26, 1 | (24 << 16)),
        ] {
            bmp[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        bmp[54..].fill(123);
        fs::write(&input, bmp)?;
        let res = tmp.path().join("Resources");
        icon(&input, &res)?;
        assert!(res.join("AppIcon.icns").is_file());
        fs::write(&input, [])?;
        assert!(icon(&input, &tmp.path().join("bad")).is_err());
        Ok(())
    }
}
