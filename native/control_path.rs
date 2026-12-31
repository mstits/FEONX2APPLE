// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
use std::{env, ffi::OsString, os::unix::ffi::OsStringExt};

// Resolve control.nacp like dm_control_read in hle.h, including its byte
// limit, explicit empty DM_ROMFS and the trailing slash on directory images.
pub(crate) fn control_path() -> OsString {
    let mut path = if let Some(path) = env::var_os("DM_CONTROL_NACP").filter(|p| !p.is_empty()) {
        path.into_vec()
    } else {
        let mut rom = env::var_os("DM_ROMFS")
            .unwrap_or_else(|| {
                let mut root = env::var_os("DM_ROOT").unwrap_or_else(|| {
                    let mut home = env::var_os("HOME").unwrap_or_default();
                    home.push("/dm-work");
                    home
                });
                root.push("/romfs");
                root
            })
            .into_vec();
        rom.truncate(1099);
        while rom.len() > 1 && rom.last() == Some(&b'/') {
            rom.pop();
        }
        rom.truncate(rom.iter().rposition(|&b| b == b'/').map_or(0, |i| i + 1));
        rom.extend_from_slice(b"control.nacp");
        rom
    };
    path.truncate(1099);
    OsString::from_vec(path)
}
