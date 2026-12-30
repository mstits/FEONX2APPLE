use super::*;
use objc2_foundation::NSUserDefaults;
use serde_json::Value;
use std::collections::BTreeMap;

#[path = "../../native/mapping.rs"]
mod mapping;

pub type Settings = BTreeMap<String, String>;
pub fn saved(key: &str) -> Option<String> {
    let data = NSUserDefaults::standardUserDefaults().objectForKey(&NSString::from_str(key))?;
    let value = data.downcast_ref::<NSString>()?.to_string();
    (!value.contains('\0') && value.len() <= 4096).then_some(value)
}
fn safe(key: &str) -> bool {
    key.starts_with("DM_")
        && key.len() <= 128
        && key
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && !matches!(
            key,
            "DM_ENV_FILE_KEYS"
                | "DM_ENV_LAUNCH_KEYS"
                | "DM_NVN_RUNTIME_PYTHON"
                | "DM_NVN_RUNTIME_COMPILER"
                | "DM_NVN_RUNTIME_SOURCE"
        )
}
fn accepts(row: &Value, v: &str) -> bool {
    match row["kind"].as_str() {
        Some("toggle") => {
            v == row["on"].as_str().unwrap_or("1") || v == row["off"].as_str().unwrap_or("0")
        }
        Some("choice") => row["options"]
            .as_array()
            .is_some_and(|items| items.iter().any(|opt| opt[0].as_str() == Some(v))),
        Some("range") => match (row["min"].as_f64(), row["max"].as_f64(), v.parse::<f64>()) {
            (Some(lo), Some(hi), Ok(n)) => {
                n.is_finite()
                    && (lo..=hi).contains(&n)
                    && row["step"].as_f64().unwrap_or(0.05) > 0.0
            }
            _ => false,
        },
        _ => false,
    }
}
fn apply_file(vars: &mut Settings, text: &str, names: &mut Vec<String>) {
    for line in text.lines() {
        let Some((name, value)) = line.trim().split_once('=') else {
            continue;
        };
        let key = name.trim_end();
        if !safe(key) || value.len() > 4096 || value.contains('\0') || vars.contains_key(key) {
            continue;
        }
        vars.insert(key.into(), value.into());
        names.push(key.into());
    }
}
fn resolve(
    vars: &mut Settings,
    rows: &[Value],
    get: impl Fn(&str) -> Option<String>,
) -> Result<()> {
    let ignore = vars.get("DM_SAVED_CHOICES").is_some_and(|s| s == "0");
    for row in rows {
        let name = row["env"].as_str().context("Missing setting name")?;
        ensure!(safe(name), "Invalid setting name");
        if vars.contains_key(name) {
            continue;
        }
        let default = row["default"].as_str().context("Missing default")?;
        ensure!(
            default.len() <= 4096 && !default.contains('\0'),
            "Invalid default"
        );
        let val = (!ignore)
            .then(|| get(&format!("launcher.{name}")))
            .flatten()
            .filter(|v| accepts(row, v))
            .unwrap_or_else(|| default.into());
        vars.insert(name.into(), val);
    }
    // A launch that ignores UI preferences must still select the same saves.
    if !vars.contains_key("DM_USER")
        && let Some(v) = get("account.user")
        && matches!(v.parse::<u8>(), Ok(1..=8))
    {
        vars.insert("DM_USER".into(), v);
    }
    if !ignore {
        for name in ["DM_PAD_MAP", "DM_KEYMAP", "DM_MIC_DEVICE", "DM_SHOW_FPS"] {
            if vars.contains_key(name) {
                continue;
            }
            let key = format!("launcher.{name}");
            let Some(v) = get(&key) else { continue };
            if v.is_empty() {
                continue;
            }
            if matches!(name, "DM_PAD_MAP" | "DM_KEYMAP") {
                let s = std::ffi::CString::new(v.as_bytes())?;
                // SAFETY: the parser reads this NUL-terminated buffer during the call.
                if unsafe { mapping::input_map_valid(s.as_ptr(), i32::from(name == "DM_PAD_MAP")) }
                    == 0
                {
                    continue;
                }
            }
            vars.insert(name.into(), v);
        }
    }
    Ok(())
}
pub fn load(dm: &Path, sup: &Path) -> Result<Settings> {
    let mut vars: Settings = env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .filter(|(k, _)| safe(k))
        .collect();
    let initial = vars.keys().cloned().collect::<Vec<_>>().join(" ");
    let mut names = Vec::new();
    for path in [sup.join("env.txt"), dm.join("env.txt")] {
        if let Some(text) = optional(&path)? {
            apply_file(&mut vars, &text, &mut names)
        }
    }
    vars.insert("DM_ENV_LAUNCH_KEYS".into(), initial);
    vars.insert("DM_ENV_FILE_KEYS".into(), names.join(" "));
    let json = optional(&dm.join("launcher.json"))?.unwrap_or_else(|| r#"{"settings":[]}"#.into());
    let document: Value = serde_json::from_str(&json)?;
    resolve(
        &mut vars,
        document["settings"]
            .as_array()
            .context("Invalid settings list")?,
        saved,
    )?;
    Ok(vars)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resetting_preferences_preserves_account() {
        let mut vars = Settings::from([("DM_SAVED_CHOICES".into(), "0".into())]);
        resolve(&mut vars, &[], |k| {
            (k == "account.user").then(|| "3".into())
        })
        .unwrap();
        assert_eq!(vars["DM_USER"], "3");
    }
    #[test]
    fn saved_options_and_precedence() {
        let rows = serde_json::json!([
            {"env":"DM_A","kind":"toggle","default":"0"},
            {"env":"DM_B","kind":"choice","options":[["ok","Accepted"]],"default":"old"},
            {"env":"DM_C","kind":"range","min":0.2,"max":1.0,"default":"1"},
            {"env":"DM_D","kind":"toggle","on":"lan","off":"off","default":"off"}
        ]);
        for i in 0..200 {
            let mut vars = Settings::from([("DM_A".into(), "1".into())]);
            let mut keys = vec![];
            apply_file(
                &mut vars,
                "DM_A=0\nDM_Z=first\nDM_Z=last\nPATH=/tmp\nDYLD_INSERT_LIBRARIES=x\nDM_NVN_RUNTIME_PYTHON=/x",
                &mut keys,
            );
            let choices = ["NaN", "inf", "0.5", "0x1", "-0.1"];
            resolve(&mut vars, rows.as_array().unwrap(), |k| {
                Some(
                    match k {
                        "launcher.DM_B" => {
                            if i % 2 == 0 {
                                "ok"
                            } else {
                                "removed"
                            }
                        }
                        "launcher.DM_C" => choices[i % 5],
                        "launcher.DM_D" => "lan",
                        _ => return None,
                    }
                    .into(),
                )
            })
            .unwrap();
            assert_eq!(keys, ["DM_Z"]);
            assert_eq!(vars["DM_A"], "1");
            assert_eq!(vars["DM_Z"], "first");
            assert_eq!(vars["DM_B"], if i % 2 == 0 { "ok" } else { "old" });
            assert_eq!(vars["DM_C"], if i % 5 == 2 { "0.5" } else { "1" });
            assert_eq!(vars["DM_D"], "lan");
        }
    }
}
