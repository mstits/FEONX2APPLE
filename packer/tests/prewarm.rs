//! Exercise the same command used when deriving a profile for a second title.
use anyhow::{Result, ensure};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::Path,
    process::Command,
};

const PLAIN: &str = "pso_manifest.tsv";
const GZIP: &str = "pso_manifest.tsv.gz";

fn command(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_feo-pack"));
    cmd.arg("prewarm")
        .arg(dir.join("own"))
        .arg(dir.join("title list"))
        .arg("0000000000ABCDEF")
        .arg(dir.join("derived"));
    cmd
}

fn run(dir: &Path) -> Result<String> {
    let out = command(dir).output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

fn gzip(text: &str) -> Result<Vec<u8>> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(text.as_bytes())?;
    Ok(enc.finish()?)
}

fn manifest(dir: &Path) -> Result<String> {
    let mut text = String::new();
    GzDecoder::new(fs::File::open(dir.join("derived").join(GZIP))?).read_to_string(&mut text)?;
    Ok(text)
}

#[test]
fn merge_preserves_order_and_replaces_only_the_manifest() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let out = dir.join("derived");
    fs::create_dir(&out)?;
    let own = "# profile\r\nR\t1a000\r\nC\tbb\nM\t-\ta1";
    fs::write(dir.join("own"), own)?;
    fs::copy(dir.join("own"), out.join(PLAIN))?;
    fs::write(out.join("shader_map.tsv"), "# keep\n")?;
    let mut title = gzip("# skipped\nR\t1a\rM\t-\ta100\nC\tbb0\n\nR\t22\n")?;
    title.extend(gzip("R\t220\nC\tbb0\nM\t1a00\nG\tcc")?);
    fs::write(dir.join("title list"), &title)?;
    assert!(run(dir)?.is_empty());
    assert_eq!(
        manifest(dir)?,
        format!(
            "{own}\n# From the list of title 0000000000ABCDEF.\nC\tbb0\nR\t22\nM\t1a00\nG\tcc\n"
        )
    );
    assert!(!out.join(PLAIN).exists());
    assert_eq!(fs::read_to_string(out.join("shader_map.tsv"))?, "# keep\n");
    assert_eq!(fs::read_to_string(dir.join("own"))?, own);
    assert_eq!(fs::read(dir.join("title list"))?, title);

    let packed = fs::read(out.join(GZIP))?;
    assert_eq!(&packed[4..8], &[0; 4]); // reproducible gzip timestamp
    fs::remove_file(out.join(GZIP))?;
    run(dir)?;
    assert_eq!(fs::read(out.join(GZIP))?, packed);
    Ok(())
}

#[test]
fn no_new_rows_keeps_the_copied_file_in_place() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let out = dir.join("derived");
    fs::create_dir(&out)?;
    let own = "M\t-\taba0\nR\tbb\n";
    fs::write(
        dir.join("title list"),
        "# empty delta\nR\tbb0000\nM\t-\taba\n",
    )?;
    for (name, raw) in [(PLAIN, own.as_bytes().to_vec()), (GZIP, gzip(own)?)] {
        fs::write(dir.join("own"), &raw)?;
        let copy = out.join(name);
        fs::write(&copy, &raw)?;
        let before = fs::metadata(&copy)?;
        assert!(run(dir)?.is_empty());
        assert_eq!(fs::metadata(&copy)?.ino(), before.ino());
        assert_eq!(fs::metadata(&copy)?.modified()?, before.modified()?);
        assert_eq!(fs::read(&copy)?, raw);
        assert_eq!(fs::read_dir(&out)?.count(), 1);
        fs::remove_file(copy)?;
    }
    Ok(())
}

#[test]
fn missing_profile_list_uses_the_title_verbatim() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    fs::create_dir(dir.join("derived"))?;
    let title = "# seed\n\nC\tab\nC\tab";
    fs::write(dir.join("title list"), title)?;
    assert!(run(dir)?.is_empty());
    assert_eq!(manifest(dir)?, title);
    Ok(())
}

#[test]
fn damage_warns_and_keeps_the_other_list() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let out = dir.join("derived");
    fs::create_dir(&out)?;
    let title = "# seed\nC\tab\n";
    let mut corrupt = gzip(title)?;
    let crc = corrupt.len() - 8;
    corrupt[crc] ^= 1;
    for damage in [&corrupt[..4], &corrupt[..crc], &corrupt[..], b"C\t\xff\n"] {
        let own = gzip("C\tcd\n")?;
        fs::write(dir.join("own"), &own)?;
        fs::write(out.join(GZIP), &own)?;
        fs::write(dir.join("title list"), damage)?;
        let warning = run(dir)?;
        assert!(
            warning.starts_with("[RED] ") && warning.contains("title list"),
            "{warning}"
        );
        assert_eq!(fs::read(out.join(GZIP))?, own);

        fs::write(dir.join("title list"), title)?;
        fs::write(dir.join("own"), damage)?;
        fs::remove_file(out.join(GZIP))?;
        fs::hard_link(dir.join("own"), out.join(GZIP))?;
        let warning = run(dir)?;
        assert!(
            warning.starts_with("[RED] ") && warning.contains("/own"),
            "{warning}"
        );
        assert_eq!(manifest(dir)?, title);
        assert_eq!(fs::read(dir.join("own"))?, damage);
    }
    Ok(())
}

#[test]
fn failed_publication_preserves_the_plain_copy() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let out = dir.join("derived");
    fs::create_dir_all(out.join(GZIP))?;
    fs::write(dir.join("title list"), "C\tbb\n")?;
    fs::write(dir.join("own"), "C\taa\n")?;
    fs::copy(dir.join("own"), out.join(PLAIN))?;
    assert!(!command(dir).output()?.status.success());
    assert_eq!(fs::read_to_string(out.join(PLAIN))?, "C\taa\n");
    assert!(out.join(GZIP).is_dir());
    assert_eq!(fs::read_dir(out)?.count(), 2);
    Ok(())
}
