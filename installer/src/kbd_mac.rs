use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

const KEYBOARD: &str = "b41b7d0e68c1339ad64411e1069cba92c3d2699e157e5bd9ac1a488044921647";

// Keep the pinned callback table visible to front_mac.m. The private header
// has no device state or function bodies once the Rust host is installed.
pub fn apply(tree: &Path) -> Result<()> {
    let path = tree.join("dm/host/kbd_hid_mac.h");
    let text = pinned(&path, KEYBOARD)?;
    let (front, _) = text
        .split_once("typedef struct kbd_hid_dev {")
        .context("Missing keyboard device declaration")?;
    fs::write(path, format!("{front}{DECLARATIONS}"))?;
    Ok(())
}

const DECLARATIONS: &str = r#"
_Static_assert(sizeof(kbd_hid_front) == 80 && __builtin_offsetof(kbd_hid_front, keys) == 72, "Keyboard callbacks");
_Static_assert(sizeof(cp_phase) == 4 && CP_IDLE == 0 && CP_OPEN == 1, "Keyboard prompt phases");
_Static_assert(sizeof(key_map) == 128 && DM_BTN_A == 1 && DM_BTN_B == 2, "Keyboard input ABI");
_Static_assert(kIOHIDRequestTypeListenEvent == 1 && kIOHIDAccessTypeGranted == 0, "Keyboard access");
_Static_assert(kIOHIDManagerOptionIndependentDevices == 8 && kHIDPage_KeyboardOrKeypad == 7, "Keyboard manager");
extern int kbd_hid_usage_to_keycode(uint32_t usage);
extern int kbd_hid_is_real_props(int is_virtual, int has_usage7_input, int max_input_report_size);
extern int kbd_hid_should_join(int down, uint32_t held);
extern int kbd_hid_active(void);
extern int kbd_hid_waiting(void);
extern void kbd_hid_ab(int *a, int *b);
extern void kbd_hid_reread(void);
extern void kbd_hid_release_keys(int clear_mods);
extern void kbd_hid_release(void);
extern int kbd_hid_start(const kbd_hid_front *front);
"#;
