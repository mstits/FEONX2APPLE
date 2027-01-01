// SPDX-License-Identifier: MIT
#[repr(C)]
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Format {
    pub vk: u32,
    pub pixel: usize,
    pub vertex: usize,
    pub bytes: u8,
    pub width: u8,
    pub height: u8,
    pub kind: u8,
    pub conversion: u8,
}

// Minimal VkImage_T in the existing vk_format.m reference fixture.
#[repr(C)]
pub struct LinearImage {
    pub format: *const Format,
    pub w: u32,
    pub h: u32,
    pub pitch: u32,
    pub shadow: *mut u8,
}

const _: () = {
    assert!(size_of::<Format>() == 32 && std::mem::offset_of!(Format, conversion) == 28);
    assert!(size_of::<LinearImage>() == 32 && std::mem::offset_of!(LinearImage, pitch) == 16);
};
