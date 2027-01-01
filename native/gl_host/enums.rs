// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// GL tokens and Metal values used by the renderer.
const GL_NO_ERROR: u32 = 0;
const GL_INVALID_ENUM: u32 = 0x500;
const GL_INVALID_VALUE: u32 = 0x501;
const GL_INVALID_OPERATION: u32 = 0x502;
const GL_OUT_OF_MEMORY: u32 = 0x505;
#[cfg(test)]
const GL_TRIANGLES: u32 = 4;
#[cfg(test)]
const GL_TRIANGLE_FAN: u32 = 6;
#[cfg(test)]
const GL_QUADS: u32 = 7;
const GL_FRONT: u32 = 0x404;
const GL_BACK: u32 = 0x405;
const GL_FRONT_AND_BACK: u32 = 0x408;
#[cfg(test)]
const GL_DEPTH_TEST: u32 = 0xb71;
#[cfg(test)]
const GL_STENCIL_TEST: u32 = 0xb90;
#[cfg(test)]
const GL_BLEND: u32 = 0xbe2;
#[cfg(test)]
const GL_SCISSOR_TEST: u32 = 0xc11;
const GL_TEXTURE_2D: u32 = 0xde1;
const GL_BYTE: u32 = 0x1400;
const GL_UNSIGNED_BYTE: u32 = 0x1401;
#[cfg(test)]
const GL_UNSIGNED_SHORT: u32 = 0x1403;
const GL_INT: u32 = 0x1404;
const GL_UNSIGNED_INT: u32 = 0x1405;
const GL_FLOAT: u32 = 0x1406;
const GL_RED: u32 = 0x1903;
#[cfg(test)]
const GL_GREEN: u32 = 0x1904;
#[cfg(test)]
const GL_BLUE: u32 = 0x1905;
#[cfg(test)]
const GL_ALPHA: u32 = 0x1906;
const GL_RGBA: u32 = 0x1908;
const GL_KEEP: u32 = 0x1e00;
#[cfg(test)]
const GL_REPLACE: u32 = 0x1e01;
const GL_LOWER_LEFT: u32 = 0x8ca1;
const GL_NEGATIVE_ONE_TO_ONE: u32 = 0x935e;
const GL_ZERO_TO_ONE: u32 = 0x935f;
#[cfg(test)]
const GL_NEAREST: u32 = 0x2600;
const GL_LINEAR: u32 = 0x2601;
const GL_NEAREST_MIPMAP_LINEAR: u32 = 0x2702;
#[cfg(test)]
const GL_TEXTURE_MAG_FILTER: u32 = 0x2800;
#[cfg(test)]
const GL_TEXTURE_MIN_FILTER: u32 = 0x2801;
#[cfg(test)]
const GL_TEXTURE_WRAP_S: u32 = 0x2802;
const GL_REPEAT: u32 = 0x2901;
const GL_FUNC_ADD: u32 = 0x8006;
#[cfg(test)]
const GL_RGBA8: u32 = 0x8058;
#[cfg(test)]
const GL_BGRA: u32 = 0x80e1;
#[cfg(test)]
const GL_CLAMP_TO_EDGE: u32 = 0x812f;
const GL_MAJOR_VERSION: u32 = 0x821b;
const GL_MINOR_VERSION: u32 = 0x821c;
const GL_NUM_EXTENSIONS: u32 = 0x821d;
#[cfg(test)]
const GL_MIRRORED_REPEAT: u32 = 0x8370;
#[cfg(test)]
const GL_COMPRESSED_RGBA_S3TC_DXT5: u32 = 0x83f3;
const GL_TEXTURE0: u32 = 0x84c0;
#[cfg(test)]
const GL_TEXTURE_LOD_BIAS: u32 = 0x8501;
const GL_TEXTURE_CUBE_MAP: u32 = 0x8513;
const GL_TEXTURE_CUBE_MAP_POSITIVE_X: u32 = 0x8515;
const GL_TEXTURE_CUBE_MAP_NEGATIVE_Z: u32 = 0x851a;
#[cfg(test)]
const GL_ARRAY_BUFFER: u32 = 0x8892;
#[cfg(test)]
const GL_ELEMENT_ARRAY_BUFFER: u32 = 0x8893;
const GL_FRAGMENT_SHADER: u32 = 0x8b30;
const GL_VERTEX_SHADER: u32 = 0x8b31;
#[cfg(test)]
const GL_SRGB8_ALPHA8: u32 = 0x8c43;
const GL_TEXTURE_BUFFER: u32 = 0x8c2a;
const GL_MAX_TEXTURE_BUFFER_SIZE: u32 = 0x8c2b;
const GL_SAMPLER_BUFFER: u32 = 0x8dc2;
const GL_UNSIGNED_INT_SAMPLER_2D: u32 = 0x8dd2;
const GL_COLOR_ATTACHMENT0: u32 = 0x8ce0;
#[cfg(test)]
const GL_FRAMEBUFFER: u32 = 0x8d40;
const GL_RENDERBUFFER: u32 = 0x8d41;
#[cfg(test)]
const GL_QUERY_RESULT: u32 = 0x8866;
#[cfg(test)]
const GL_QUERY_RESULT_AVAILABLE: u32 = 0x8867;
#[cfg(test)]
const GL_SAMPLES_PASSED: u32 = 0x8914;
#[cfg(test)]
const GL_TIMESTAMP: u32 = 0x8e28;
#[cfg(test)]
const GL_PIXEL_PACK_BUFFER: u32 = 0x88eb;
const GL_PIXEL_UNPACK_BUFFER: u32 = 0x88ec;
#[cfg(test)]
const GL_ANY_SAMPLES_PASSED: u32 = 0x8c2f;
#[cfg(test)]
const GL_ANY_SAMPLES_PASSED_CONSERVATIVE: u32 = 0x8d6a;
const GL_CCW: u32 = 0x901;
const GL_COLOR: u32 = 0x1800;
const GL_DEPTH: u32 = 0x1801;
#[cfg(test)]
const GL_ZERO: u32 = 0;
#[cfg(test)]
const GL_ONE: u32 = 1;
const GL_TEXTURE_3D: u32 = 0x806f;
const GL_FLOAT_VEC2: u32 = 0x8b50;
const GL_FLOAT_VEC3: u32 = 0x8b51;
const GL_FLOAT_VEC4: u32 = 0x8b52;
const GL_INT_VEC2: u32 = 0x8b53;
const GL_INT_VEC3: u32 = 0x8b54;
const GL_INT_VEC4: u32 = 0x8b55;
const GL_BOOL: u32 = 0x8b56;
const GL_FLOAT_MAT2: u32 = 0x8b5a;
const GL_FLOAT_MAT3: u32 = 0x8b5b;
const GL_FLOAT_MAT4: u32 = 0x8b5c;
const GL_SAMPLER_2D: u32 = 0x8b5e;
const GL_SAMPLER_3D: u32 = 0x8b5f;
const GL_SAMPLER_CUBE: u32 = 0x8b60;
const GL_SAMPLER_2D_SHADOW: u32 = 0x8b62;
const GL_FLOAT_MAT2x3: u32 = 0x8b65;
const GL_FLOAT_MAT2x4: u32 = 0x8b66;
const GL_FLOAT_MAT3x2: u32 = 0x8b67;
const GL_FLOAT_MAT3x4: u32 = 0x8b68;
const GL_FLOAT_MAT4x2: u32 = 0x8b69;
const GL_FLOAT_MAT4x3: u32 = 0x8b6a;
const GL_TEXTURE_2D_ARRAY: u32 = 0x8c1a;
const GL_READ_FRAMEBUFFER: u32 = 0x8ca8;
#[cfg(test)]
const GL_DRAW_FRAMEBUFFER: u32 = 0x8ca9;
#[cfg(test)]
const GL_FRAMEBUFFER_COMPLETE: u32 = 0x8cd5;
#[cfg(test)]
const GL_RENDERBUFFER_WIDTH: u32 = 0x8d42;
#[cfg(test)]
const GL_FRAMEBUFFER_SRGB: u32 = 0x8db9;
const GL_SAMPLER_2D_ARRAY: u32 = 0x8dc1;
const GL_UNSIGNED_INT_VEC2: u32 = 0x8dc6;
const GL_UNSIGNED_INT_VEC3: u32 = 0x8dc7;
const GL_UNSIGNED_INT_VEC4: u32 = 0x8dc8;
const GL_TIMEOUT_EXPIRED: u32 = 0x911b;
const GL_CONDITION_SATISFIED: u32 = 0x911c;
const GL_CONTEXT_PROFILE_MASK: u32 = 0x9126;
const T_VEC4: u8 = 3;
const T_SAMP2D: u8 = 0x16;
const T_SAMPCUBE: u8 = 0x17;
const T_SAMP3D: u8 = 0x18;
const T_SAMP2DARR: u8 = 0x19;
const T_SAMPBUF: u8 = 0x1b;
const T_USAMP2D: u8 = 0x1c;
const T_OTHER: u8 = 0x1d;
const K_COL: u8 = 0;
const K_DEPTH: u8 = 1;
const K_DS: u8 = 2;
const K_BLOCK: u8 = 3;
#[cfg(test)]
const F_RGBA8: i32 = 0;
#[cfg(test)]
const F_RGBA32F: i32 = 9;
const F_RG16: i32 = 0x33;
const F_N: i32 = 0x34;
const GL_VERTEX_ARRAY: u32 = 0x8074;
const GL_NORMAL_ARRAY: u32 = 0x8075;
const GL_COLOR_ARRAY: u32 = 0x8076;
const GL_TEXTURE_COORD_ARRAY: u32 = 0x8078;
const FF_UNITS: usize = 8;
const FEO_VIEWPORT: u32 = 1;
const FEO_SCISSOR: u32 = 2;
const FEO_CULL: u32 = 4;
const FEO_WIND: u32 = 8;
const FEO_FILL: u32 = 0x10;
const FEO_BIAS: u32 = 0x20;
const FEO_STENCIL: u32 = 0x40;
const FEO_BLEND: u32 = 0x80;
const FEO_BOTH_FACES: u32 = 0x100;
const FEO_BUFFER: u32 = 0;
const FEO_CREATED_BUFFER: u32 = 1;
const FEO_VERTEX_ARRAY: u32 = 2;
const FEO_BUF_DATA: u32 = 0;
const FEO_BUF_STORAGE: u32 = 1;
const FEO_BUF_SUB_DATA: u32 = 2;
const FEO_BUF_MAP: u32 = 3;
const FEO_BUF_READ: u32 = 4;
const FEO_BUF_WAIT: u32 = 5;
const FEO_BUF_MISSING: u32 = 1;
const FEO_BUF_OUTSIDE: u32 = 2;
const FEO_BUF_TIMEOUT: u32 = 3;
const FEO_BUF_MAP_ALL: u32 = 6;
const FEO_BUF_NAMED: u32 = 0x10;
const FF_IDENTITY: u32 = 0;
const FF_LOAD: u32 = 1;
const FF_MULTIPLY: u32 = 2;
const FF_PUSH: u32 = 3;
const FF_POP: u32 = 4;
const FF_ROTATE: u32 = 5;
const FF_TRANSLATE: u32 = 6;
const FF_SCALE: u32 = 7;
const FEO_SAMP_F: u32 = 0;
const FEO_SAMP_I: u32 = 1;
const FEO_SAMP_FV: u32 = 2;
const FEO_SAMP_IV: u32 = 3;
const FB_LAYER: u32 = 0;
const FB_IMAGE: u32 = 1;
const FB_BUFFER: u32 = 2;
const FB_NAMED: u32 = 3;
const EGL_SURF_WINDOW: i32 = 1;
const EGL_SURF_PBUFFER: i32 = 2;
const GL_COLOR_BUFFER_BIT: u32 = 0x4000;
const GL_DEPTH_BUFFER_BIT: u32 = 0x100;
const GL_STENCIL_BUFFER_BIT: u32 = 0x400;
const NGL_COLORS: usize = 8;
const NUNITS: usize = 0x60;
const NUBO: usize = 0x48;
const MAXLV: usize = 0x10;
const NCLIP: usize = 8;
const NWIN: usize = 3;
const EGL_TRUE: u32 = 1;
const MTLCommandBufferStatusCompleted: usize = 4;
const MTLCommandBufferStatusError: usize = 5;
const MTLCompareFunctionAlways: usize = 7;
const MTLCullModeNone: usize = 0;
const MTLDataTypeBool: usize = 0x35;
const MTLIndexTypeUInt16: usize = 0;
const MTLIndexTypeUInt32: usize = 1;
const MTLLoadActionClear: usize = 2;
const MTLLoadActionLoad: usize = 1;
const MTLPixelFormatASTC_4x4_LDR: usize = 0xcc;
const MTLPixelFormatASTC_4x4_sRGB: usize = 0xba;
const MTLPixelFormatBC1_RGBA: usize = 0x82;
const MTLPixelFormatBC1_RGBA_sRGB: usize = 0x83;
const MTLPixelFormatBC2_RGBA: usize = 0x84;
const MTLPixelFormatBC2_RGBA_sRGB: usize = 0x85;
const MTLPixelFormatBC3_RGBA: usize = 0x86;
const MTLPixelFormatBC3_RGBA_sRGB: usize = 0x87;
const MTLPixelFormatBC4_RSnorm: usize = 0x8d;
const MTLPixelFormatBC4_RUnorm: usize = 0x8c;
const MTLPixelFormatBC5_RGSnorm: usize = 0x8f;
const MTLPixelFormatBC5_RGUnorm: usize = 0x8e;
const MTLPixelFormatBC6H_RGBFloat: usize = 0x96;
const MTLPixelFormatBC6H_RGBUfloat: usize = 0x97;
const MTLPixelFormatBC7_RGBAUnorm: usize = 0x98;
const MTLPixelFormatBC7_RGBAUnorm_sRGB: usize = 0x99;
const MTLPixelFormatBGRA8Unorm: usize = 0x50;
const MTLPixelFormatDepth16Unorm: usize = 0xfa;
const MTLPixelFormatDepth32Float: usize = 0xfc;
const MTLPixelFormatDepth32Float_Stencil8: usize = 0x104;
const MTLPixelFormatEAC_R11Snorm: usize = 0xac;
const MTLPixelFormatEAC_R11Unorm: usize = 0xaa;
const MTLPixelFormatEAC_RG11Snorm: usize = 0xb0;
const MTLPixelFormatEAC_RG11Unorm: usize = 0xae;
const MTLPixelFormatEAC_RGBA8: usize = 0xb2;
const MTLPixelFormatEAC_RGBA8_sRGB: usize = 0xb3;
const MTLPixelFormatETC2_RGB8: usize = 0xb4;
const MTLPixelFormatETC2_RGB8A1: usize = 0xb6;
const MTLPixelFormatETC2_RGB8A1_sRGB: usize = 0xb7;
const MTLPixelFormatETC2_RGB8_sRGB: usize = 0xb5;
const MTLPixelFormatR16Float: usize = 0x19;
const MTLPixelFormatR16Uint: usize = 0x17;
const MTLPixelFormatR32Float: usize = 0x37;
const MTLPixelFormatR8Unorm: usize = 10;
const MTLPixelFormatRG11B10Float: usize = 0x5c;
const MTLPixelFormatRG16Float: usize = 0x41;
const MTLPixelFormatRG16Unorm: usize = 0x3c;
const MTLPixelFormatRG32Float: usize = 0x69;
const MTLPixelFormatRG32Uint: usize = 0x67;
const MTLPixelFormatRG8Unorm: usize = 0x1e;
const MTLPixelFormatRGB10A2Unorm: usize = 0x5a;
const MTLPixelFormatRGBA16Float: usize = 0x73;
const MTLPixelFormatRGBA16Unorm: usize = 0x6e;
const MTLPixelFormatRGBA32Float: usize = 0x7d;
const MTLPixelFormatRGBA32Uint: usize = 0x7b;
const MTLPixelFormatRGBA8Unorm: usize = 0x46;
const MTLPixelFormatRGBA8Unorm_sRGB: usize = 0x47;
const MTLPixelFormatStencil8: usize = 0xfd;
const MTLPrimitiveTypeTriangle: usize = 3;
const MTLRenderStageFragment: usize = 2;
const MTLRenderStageVertex: usize = 1;
const MTLResourceStorageModeShared: usize = 0;
const MTLResourceUsageRead: usize = 1;
const MTLStencilOperationReplace: usize = 2;
const MTLStorageModePrivate: usize = 2;
const MTLStorageModeShared: usize = 0;
const MTLStoreActionStore: usize = 1;
const MTLTextureType2D: usize = 2;
const MTLTextureType2DArray: usize = 3;
const MTLTextureType3D: usize = 7;
const MTLTextureTypeCube: usize = 5;
const MTLTextureUsageRenderTarget: usize = 4;
const MTLTextureUsageShaderRead: usize = 1;
const MTLTriangleFillModeFill: usize = 0;
const MTLTriangleFillModeLines: usize = 1;
const MTLVertexStepFunctionPerVertex: usize = 1;
const MTLVisibilityResultModeCounting: usize = 2;
const MTLVisibilityResultModeDisabled: usize = 0;
