//! Reuse the existing Mac memory helpers shared with the cheat service.
//! Only the private export gets C linkage for these static header functions.
use anyhow::Result;
use std::{fs, path::Path};

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree.join("dm/host/hle_cheats.c");
    let mut unit = fs::read_to_string(&path)?;
    unit.push_str(BRIDGE);
    fs::write(path, unit)?;
    Ok(())
}

const BRIDGE: &str = r#"
#include <stddef.h>
_Static_assert(sizeof(module_t) == 2616 && _Alignof(module_t) == 8
    && offsetof(module_t, name) == 0 && offsetof(module_t, base) == 24
    && offsetof(module_t, size) == 32 && offsetof(module_t, text_end) == 64
    && offsetof(module_t, ro_off) == 72 && offsetof(module_t, data_off) == 80
    && offsetof(module_t, key_page_off) == 88 && offsetof(module_t, patch_off) == 2272
    && offsetof(module_t, nro) == 2456 && offsetof(module_t, loaded) == 2460, "module ABI");
_Static_assert(sizeof(dm_changed_t) == 16 && _Alignof(dm_changed_t) == 8
    && offsetof(dm_changed_t, run) == 0 && offsetof(dm_changed_t, n) == 8
    && offsetof(dm_changed_t, state) == 12, "changed runs ABI");

uint8_t *feo_exl_open(const module_t *m, dm_changed_t *changes) {
    dm_changed_load(changes, m, m->dir ? m->dir : dm_module_dir(), "exl");
    return dm_code_alias_map(m);
}
int feo_exl_changed(const dm_changed_t *changes, uint64_t offset) {
    return dm_changed_hit(changes, offset, 4) != -1;
}
void feo_exl_close(uint8_t *alias, size_t bytes, dm_changed_t *changes) {
    free(changes->run);
    if (alias && bytes) mach_vm_deallocate(mach_task_self(), (uintptr_t)alias, bytes);
}
"#;
