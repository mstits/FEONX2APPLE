//! Plan the guest's in-memory offsets separately from the bytes that need
//! storing on disk. Large BSS ranges stay entirely out of the file.
const PAGE: i64 = 0x4000;
const AREA: i64 = 0x10000;
const MIB: i64 = 1 << 20;
const REACH: i64 = 128 * MIB;
const MARGIN: i64 = MIB;

// Sizes are nonnegative. Offsets, in particular the front area, are signed.
// A valid plan always has a positive timing_page, including an empty image.
#[derive(Default, Clone, Copy)]
#[repr(C)]
pub struct ModuleInfo {
    key_page: i64,
    timing_page: i64,
    patch_off: i64,
    image_size: i64,
    file_image_len: i64,
    front: i64,
    back_off: i64,
    back_min: i64,
    split: i64,
    append: i64,
    state_off: i64,
    far: bool,
    big: bool,
    two: bool,
    gap: bool,
}

fn round_up(value: i64, alignment: i64) -> i64 {
    (value + alignment - 1) & -alignment
}

/// Initial placement, before the profile selects optional writable pages.
/// The retry size only participates when a large text needs a closer area.
#[unsafe(no_mangle)]
pub extern "C" fn feo_module_info(
    image: i64,
    bss: u32,
    text: u32,
    state: bool,
    retry: i64,
) -> ModuleInfo {
    let text = i64::from(text);
    let bss = i64::from(bss);
    // Leave room for all alignments even if called outside the module loader.
    if image < text || image > i64::MAX - bss - 4 * AREA || retry < 0 {
        return ModuleInfo::default();
    }
    let key_page = round_up(image + bss, PAGE);
    let timing_page = key_page + PAGE;
    let near = round_up(timing_page, AREA);
    let far = near > 112 * MIB;
    let mut front = 32 * MIB;
    let big = far && text + front > REACH - AREA;
    let two = big && text > REACH - AREA;
    let mut back_off = 0;
    let mut back_min = 0;
    let mut gap = false;
    if two {
        // Reserve both writable pages here, even before the profile is
        // known. Changing the split later would invalidate the first pass.
        let tail = if state { 3 * PAGE } else { 2 * PAGE };
        back_off = round_up(key_page + tail, AREA);
        back_min = back_off - REACH + MARGIN;
        gap = back_min >= REACH - 2 * MARGIN;
        front = if gap {
            16 * MIB
        } else {
            (16 * MIB).min((REACH - MARGIN - back_min) & -AREA)
        };
    } else if big {
        front = (REACH - AREA - text) & -AREA;
    }
    if big && retry != 0 {
        front = retry;
    }
    let reach = REACH - MARGIN - front;
    ModuleInfo {
        key_page,
        timing_page,
        patch_off: if far { -front } else { near },
        image_size: if far { timing_page } else { 0 },
        file_image_len: if far { round_up(image, PAGE) } else { 0 },
        front,
        back_off,
        back_min,
        split: if gap { reach } else { reach.max(back_min) },
        append: if far { 0 } else { bss + PAGE },
        state_off: 0,
        far,
        big,
        two,
        gap,
    }
}

/// Finalize writable page placement after matching the profile. A timing
/// consumer needs a separate state page. A scratch-only use does not.
#[unsafe(no_mangle)]
pub extern "C" fn feo_module_pages(
    mut info: ModuleInfo,
    timing: bool,
    scratch: bool,
    state: bool,
) -> ModuleInfo {
    if !(PAGE..=i64::MAX - 2 * PAGE - AREA).contains(&info.timing_page) {
        return ModuleInfo::default();
    }
    let mut end = info.timing_page;
    if timing || scratch {
        end += PAGE;
    }
    if state {
        info.state_off = info.timing_page + if timing { PAGE } else { 0 };
        end = end.max(info.state_off + PAGE);
    }
    if info.far {
        info.image_size = end;
    } else {
        info.patch_off = round_up(end, AREA);
    }
    info
}

#[derive(Default)]
#[repr(C)]
pub struct ModuleOutput {
    required_front: i64,
    front_pad: i64,
    back_len: i64,
    back_pad: i64,
}

/// Size the output without materializing or concatenating its buffers.
#[unsafe(no_mangle)]
pub extern "C" fn feo_module_output(front: i64, back: i64) -> ModuleOutput {
    if !(0..=i64::MAX - PAGE - AREA).contains(&front) || !(0..=i64::MAX - PAGE).contains(&back) {
        return ModuleOutput::default();
    }
    let back_len = round_up(back, PAGE);
    ModuleOutput {
        required_front: round_up(front + PAGE, AREA),
        front_pad: round_up(front, PAGE) - front,
        back_len,
        back_pad: back_len - back,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bss_does_not_inflate_a_far_file() {
        let info = feo_module_info(PAGE + 1, u32::MAX, 8, false, 0);
        assert!(info.far && !info.big);
        assert_eq!(info.append, 0);
        assert_eq!(info.file_image_len, 2 * PAGE);
        assert_eq!(info.key_page, (1 << 32) + PAGE);
    }

    #[test]
    fn timing_and_scratch_have_different_state_page_placement() {
        let info = feo_module_info(2 * PAGE, 0, 1, true, 0);
        let scratch = feo_module_pages(info, false, true, true);
        let timing = feo_module_pages(info, true, false, true);
        assert_eq!(scratch.state_off, 3 * PAGE);
        assert_eq!(scratch.patch_off, AREA);
        assert_eq!(timing.state_off, AREA);
        assert_eq!(timing.patch_off, 2 * AREA);
    }

    #[test]
    fn rejects_unrepresentable_layouts() {
        for (image, retry) in [(i64::MAX, 0), (0, 0), (16, -1)] {
            assert_eq!(feo_module_info(image, 0, 4, false, retry).timing_page, 0);
        }
        assert_eq!(feo_module_output(i64::MAX, 0).required_front, 0);
        assert_eq!(feo_module_output(0, -1).required_front, 0);
    }
}
