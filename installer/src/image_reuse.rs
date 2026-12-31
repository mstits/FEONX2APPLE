//! The bound seed hooks look up _romfs_image_identity in this driver's
//! globals for both build-seed persistence and fast refresh.
use anyhow::{Result, ensure};

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let old = " _romfs_image_identity, _seed_romfs_candidate_matches, _persist_build_seed, _prepare_from_seed, _seed_pkg_resplit_reason, _seed_resplit_messages) = _seed_hooks.helpers()";
    ensure!(driver.matches(old).count() == 1, "Missing seed image hook");
    *driver = driver.replacen(old, r#" _, _seed_romfs_candidate_matches, _persist_build_seed, _prepare_from_seed, _seed_pkg_resplit_reason, _seed_resplit_messages) = _seed_hooks.helpers()


def _romfs_image_identity(img_path, title='', version='', build=''):
    labels = json.dumps([str(title), str(version), str(build)])
    try: return _feo_pack('image-reuse', img_path, labels)
    except BuildError as e: raise ValueError(str(e)) from e"#, 1);
    Ok(())
}
