//! Infer a provisional profile from a compact survey. Preserve both the
//! profile key order and the reasons written above its settings in game.tsv.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, from_value};
use std::{
    collections::HashSet,
    io::{self, Read},
    path::PathBuf,
};

type Keys = Vec<(&'static str, String, String)>;
// Module name, kind, distant patch area, BSS size, shared import IDs.
type Module = (String, String, bool, u64, Vec<u64>);

pub(crate) fn load_order(name: &str) -> (u8, usize, &str) {
    let group = match name {
        "main" => 0,
        "sdk" => 2,
        _ => 1,
    };
    // Compare the numeric suffix without a machine integer limit. A bare
    // name sorts like subsdk0, retaining its place among ties.
    let number = name
        .strip_prefix("subsdk")
        .filter(|n| n.bytes().all(|c| c.is_ascii_digit()))
        .unwrap_or("")
        .trim_start_matches('0');
    (group, number.len(), number)
}

fn select_modules(keys: &mut Keys, mut modules: Vec<Module>, hooks: HashSet<u64>) -> Result<u64> {
    modules.sort_by(|a, b| load_order(&a.0).cmp(&load_order(&b.0)));
    let mut kept = Vec::new();
    let mut skipped = Vec::new();
    let mut giant = 0u64;
    let mut seen = HashSet::new();
    for (name, kind, far, bss, imports) in &modules {
        ensure!(
            !name.is_empty() && seen.insert(name.as_str()),
            "Invalid survey module"
        );
        if name == "rtld" {
            continue;
        }
        let driver = matches!(kind.as_str(), "NintendoSDK_OpenGL" | "NintendoSDK_Vulkan");
        if matches!(name.as_str(), "main" | "sdk")
            || (!driver && imports.iter().any(|symbol| !hooks.contains(symbol)))
        {
            kept.push(name.as_str());
            if *far {
                giant = giant
                    .checked_add(*bss)
                    .context("Invalid survey BSS total")?;
            }
        } else {
            skipped.push(format!("{name} ({kind})"));
        }
    }
    ensure!(seen.contains("main"), "Missing main survey module");
    let reason = if skipped.is_empty() {
        "every module main imports from".to_owned()
    } else {
        format!(
            "not loaded, main takes nothing from them the host does not supply: {}",
            skipped.join(", ")
        )
    };
    keys.push(("modules", kept.join(" "), reason));
    Ok(giant)
}

fn memory(keys: &mut Keys, sysres: u64, ounce: bool, heap_api: bool, giant: u64) {
    const MIB: u64 = 1 << 20;
    const REGION: u64 = 256 * MIB;
    let pool: u64 = if ounce { 0x240000000 } else { 0xcd500000 };
    let resource = format!("the NPDM declares {} MB of system resource", sysres / MIB);
    let (reserve, alias, reason) = if sysres != 0 {
        // Virtual address memory shares a 5 GiB block. A later heap check
        // can adjust the split using the game's actual request.
        let layout = if heap_api {
            "sets a heap: a 5 GB block with a large alias region; the heap check sizes the heap region from the heap the game asks for"
        } else {
            "never sets a heap: a 5 GB block with a 4.375 GB alias region, where the game maps its memory itself"
        };
        (
            0x140000000,
            0x118000000_u64,
            format!("{resource} (virtual address memory) and main {layout}"),
        )
    } else if heap_api {
        let available = (pool - 64 * MIB).saturating_sub(giant);
        let heap = available.div_ceil(REGION).max(1) * REGION;
        let bss = if giant > 0 {
            format!(" − {} MB of bss (counted as used memory)", giant / MIB)
        } else {
            String::new()
        };
        (
            3 * REGION + heap,
            REGION,
            format!(
                "main sets a heap of at most the pool − 64 MB{bss}: a {} MB heap region",
                heap / MIB
            ),
        )
    } else {
        (
            4 * REGION,
            REGION,
            "main never sets a heap (its memory is its own bss): a 256 MB heap region".to_owned(),
        )
    };
    keys.push(("mem_reserve", format!("{reserve:#x}"), reason));
    keys.push(("mem_alias", format!("{alias:#x}"), String::new()));
    keys.push(("mem_stack", format!("{REGION:#x}"), String::new()));
    let pool_reason = if ounce {
        "the sdk is built for the Switch 2 (spec: Ounce): its 9 GB pool"
    } else {
        ""
    };
    keys.push(("app_pool", format!("0x{pool:X}"), pool_reason.into()));
    let why = if sysres == 0 {
        format!(
            "{resource}: IsVirtualAddressMemoryEnabled is false, as on Horizon (Big Brain Academy: Brain vs. Brain sets a heap only then)"
        )
    } else {
        resource
    };
    keys.push(("sys_resource", format!("{sysres:#x}"), why));
}

fn guess(mut input: Value) -> Result<Keys> {
    ensure!(input.is_object(), "Invalid profile survey");
    let hagi_config: bool = from_value(input["hagi_config"].take())?;
    let engine_only: bool = from_value(input["engine_only"].take())?;
    let mut keys = Vec::with_capacity(9);
    if !engine_only {
        let giant = select_modules(
            &mut keys,
            from_value(input["modules"].take())?,
            from_value(input["hooks"].take())?,
        )?;
        memory(
            &mut keys,
            from_value(input["sysres"].take())?,
            from_value(input["ounce"].take())?,
            from_value(input["heap_api"].take())?,
            giant,
        );
        let markers: Vec<String> = from_value(input["markers"].take())?;
        let pak: bool = from_value(input["pak"].take())?;
        let re_pak: bool = from_value(input["re_pak"].take())?;
        let nvn: bool = from_value(input["nvn"].take())?;
        // The archive-specific signal takes precedence over Unreal strings.
        if re_pak && markers.iter().any(|m| m == "RE Engine") {
            let why = "RE Engine: the shaders are SDF definitions inside the KPKA PAKs (kpka.py), \
                       as in Monster Hunter Rise's and PRAGMATA's profiles";
            keys.push(("shader_groups", "re_chunk=sdf".into(), why.into()));
        } else if pak && nvn && markers.iter().any(|m| m == "Unreal") {
            let groups = "ShaderArchive-Global-=global ShaderArchive-=game";
            let why = "the decoded shader code archives: the engine's global shaders and the \
                       game's material shaders";
            keys.push(("shader_groups", groups.into(), why.into()));
        }
    }
    if hagi_config {
        keys.push((
            "op_mode",
            "handheld".into(),
            "Hagi (hagi.config): the Wii pointer is the touch screen in handheld mode".into(),
        ));
        keys.push((
            "pad_layout",
            "full".into(),
            "Hagi: a 3D game pad (D-pad, right stick)".into(),
        ));
    }
    Ok(keys)
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(
        args.is_empty(),
        "Expected a profile survey on standard input"
    );
    const LIMIT: u64 = 8 << 20;
    let mut bytes = Vec::new();
    io::stdin().lock().take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT, "Oversized profile survey");
    let keys = guess(serde_json::from_slice(&bytes)?)?;
    println!("{}", serde_json::to_string(&keys)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn survey() -> Value {
        json!({
            "engine_only": false, "hagi_config": false, "sysres": 0,
            "heap_api": true, "ounce": false, "hooks": [1],
            "modules": [
                ["subsdk10", "movie", false, 0, [1, 2]],
                ["subsdk02", "snd", false, 0, [3]],
                ["subsdk2", "image", true, 16777216, [4]],
                ["subsdk5", "GLSLC", true, 3000000000_u64, [1]],
                ["subsdk4", "NintendoSDK_Vulkan", true, 3000000000_u64, [3]],
                ["rtld", "", false, 0, []],
                ["sdk", "", false, 0, []],
                ["main", "", true, 0, []]
            ],
            "pak": true, "re_pak": true, "markers": ["Unreal", "RE Engine"], "nvn": true
        })
    }

    #[test]
    fn module_order_and_profile_signals() -> Result<()> {
        let keys = guess(survey())?;
        assert_eq!(keys[0].1, "main subsdk02 subsdk2 subsdk10 sdk");
        assert!(keys[1].2.contains("16 MB of bss"));
        assert_eq!(keys.last().unwrap().1, "re_chunk=sdf");
        let preset = guess(json!({"engine_only":true, "hagi_config":true}))?;
        assert_eq!(preset[0].1, "handheld");
        assert_eq!(preset[1].1, "full");
        Ok(())
    }

    #[test]
    fn bounded_memory_and_malformed_requests() -> Result<()> {
        for i in 0..256_u64 {
            let mut input = survey();
            input["modules"][7][3] = json!(i * (64 << 20));
            input["ounce"] = json!(i % 2 == 0);
            let keys = guess(input)?;
            let reserve = u64::from_str_radix(&keys[1].1[2..], 16)?;
            let pool = u64::from_str_radix(&keys[4].1[2..], 16)?;
            let heap = reserve - (768 << 20);
            let needed = pool.saturating_sub((i + 1) * (64 << 20) + (16 << 20));
            assert!(heap.is_multiple_of(256 << 20));
            assert!(heap >= 256 << 20 && heap >= needed);
            assert!(heap == 256 << 20 || heap - (256 << 20) < needed);
        }
        let mut bad = survey();
        bad["modules"][7][0] = json!("other");
        assert!(guess(bad).is_err());
        let mut bad = survey();
        bad["modules"][0][0] = json!("main");
        assert!(guess(bad).is_err());
        let mut bad = survey();
        bad["modules"][7][3] = json!(u64::MAX);
        assert!(guess(bad).is_err());
        assert!(guess(json!({"engine_only":false})).is_err());
        assert!(guess(Value::Null).is_err());
        Ok(())
    }
}
