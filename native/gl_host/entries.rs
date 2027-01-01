// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Direct imports and eglGetProcAddress use the same guarded entry points.
// The guard must preserve integer, FP and indirect-result arguments while
// entering GL, and both return registers while leaving it. Only split entries
// have caller stack arguments, with at most seven 8-byte slots.
#[unsafe(naked)]
unsafe extern "C" fn gl_dispatch() {
    core::arch::naked_asm!(
        "sub sp, sp, #0xf0",
        "stp x29, x30, [sp, #0xe0]",
        "add x29, sp, #0xe0",
        "stp x0, x1, [sp, #0x40]",
        "stp x2, x3, [sp, #0x50]",
        "stp x4, x5, [sp, #0x60]",
        "stp x6, x7, [sp, #0x70]",
        "stp x8, x16, [sp, #0x80]",
        "stp d0, d1, [sp, #0x90]",
        "stp d2, d3, [sp, #0xa0]",
        "stp d4, d5, [sp, #0xb0]",
        "stp d6, d7, [sp, #0xc0]",
        "cbz x17, 3f",
        "add x9, sp, #0xf0",
        "mov x10, sp",
        "2: ldr x11, [x9], #8",
        "str x11, [x10], #8",
        "subs x17, x17, #8",
        "b.ne 2b",
        "3: bl {enter}",
        "ldp x0, x1, [sp, #0x40]",
        "ldp x2, x3, [sp, #0x50]",
        "ldp x4, x5, [sp, #0x60]",
        "ldp x6, x7, [sp, #0x70]",
        "ldp x8, x16, [sp, #0x80]",
        "ldp d0, d1, [sp, #0x90]",
        "ldp d2, d3, [sp, #0xa0]",
        "ldp d4, d5, [sp, #0xb0]",
        "ldp d6, d7, [sp, #0xc0]",
        "blr x16",
        "str x0, [sp, #0x40]",
        "str d0, [sp, #0x90]",
        "bl {leave}",
        "ldr x0, [sp, #0x40]",
        "ldr d0, [sp, #0x90]",
        "ldp x29, x30, [sp, #0xe0]",
        "add sp, sp, #0xf0",
        "ret",
        enter=sym gl_enter,leave=sym gl_leave
    )
}
#[repr(C)]
struct hle_ent {
    name: *const c_char,
    function: *const c_void,
}
// The section contains pointers to text and immutable NUL-terminated names.
unsafe impl Sync for hle_ent {}
macro_rules! entry{
    ($method:ident,$sig:ty,$stack:literal,$big:literal)=>{{
        const _: $sig=$method;
        const _:()=assert!($stack<=56 && $stack%8==0 && (!$big||$stack==0));
        #[unsafe(naked)]
        unsafe extern "C" fn guard(){
            core::arch::naked_asm!(
                "adrp x16, {target}@PAGE","add x16, x16, {target}@PAGEOFF",
                "mov x17, #{stack}","b {call}",
                target=sym $method,stack=const $stack,call=sym gl_dispatch
            );
        }
        bigstack!(on_host_stack,guard);
        hle_ent{name:concat!(stringify!($method),"\0").as_ptr().wrapping_add(2).cast(),
            function:if $big {on_host_stack as *const c_void}else{guard as *const c_void}}
    }}
}

// The full host roots this table with -u. Allow partial links to drop it.
#[unsafe(link_section = "__DATA,swhle")]
#[unsafe(no_mangle)]
static feo_gl_services: [hle_ent; 330] = [
    entry!(h_glDrawArrays, unsafe extern "C" fn(u32, i32, i32), 0, true),
    entry!(
        h_glDrawArraysInstanced,
        unsafe extern "C" fn(u32, i32, i32, i32),
        0,
        true
    ),
    entry!(
        h_glDrawElements,
        unsafe extern "C" fn(u32, i32, u32, *const c_void),
        0,
        true
    ),
    entry!(
        h_glDrawRangeElements,
        unsafe extern "C" fn(u32, u32, u32, i32, u32, *const c_void),
        0,
        true
    ),
    entry!(
        h_glDrawRangeElementsBaseVertex,
        unsafe extern "C" fn(u32, u32, u32, i32, u32, *const c_void, i32),
        0,
        true
    ),
    entry!(
        h_glDrawElementsBaseVertex,
        unsafe extern "C" fn(u32, i32, u32, *const c_void, i32),
        0,
        true
    ),
    entry!(
        h_glDrawElementsInstanced,
        unsafe extern "C" fn(u32, i32, u32, *const c_void, i32),
        0,
        true
    ),
    entry!(
        h_glDrawElementsInstancedBaseVertex,
        unsafe extern "C" fn(u32, i32, u32, *const c_void, i32, i32),
        0,
        true
    ),
    entry!(h_glClear, unsafe extern "C" fn(u32), 0, true),
    entry!(
        h_glClearColor,
        unsafe extern "C" fn(f32, f32, f32, f32),
        0,
        false
    ),
    entry!(h_glClearDepth, unsafe extern "C" fn(f64), 0, false),
    entry!(h_glClearDepthf, unsafe extern "C" fn(f32), 0, false),
    entry!(h_glClearStencil, unsafe extern "C" fn(i32), 0, false),
    entry!(h_glDepthRange, unsafe extern "C" fn(f64, f64), 0, false),
    entry!(h_glDepthRangef, unsafe extern "C" fn(f32, f32), 0, false),
    entry!(
        h_glClearBufferfv,
        unsafe extern "C" fn(u32, i32, *const f32),
        0,
        true
    ),
    entry!(h_glEnable, unsafe extern "C" fn(u32), 0, true),
    entry!(h_glDisable, unsafe extern "C" fn(u32), 0, true),
    entry!(
        h_glPrimitiveRestartIndex,
        unsafe extern "C" fn(u32),
        0,
        false
    ),
    entry!(
        h_glColorMask,
        unsafe extern "C" fn(u32, u32, u32, u32),
        0,
        false
    ),
    entry!(
        h_glColorMaski,
        unsafe extern "C" fn(u32, u32, u32, u32, u32),
        0,
        false
    ),
    entry!(h_glDepthMask, unsafe extern "C" fn(u32), 0, false),
    entry!(h_glDepthFunc, unsafe extern "C" fn(u32), 0, false),
    entry!(h_glBlendFunc, unsafe extern "C" fn(u32, u32), 0, false),
    entry!(
        h_glBlendFuncSeparate,
        unsafe extern "C" fn(u32, u32, u32, u32),
        0,
        false
    ),
    entry!(h_glBlendEquation, unsafe extern "C" fn(u32), 0, false),
    entry!(
        h_glBlendEquationSeparate,
        unsafe extern "C" fn(u32, u32),
        0,
        false
    ),
    entry!(
        h_glBlendColor,
        unsafe extern "C" fn(f32, f32, f32, f32),
        0,
        false
    ),
    entry!(h_glSampleMaski, unsafe extern "C" fn(u32, u32), 0, false),
    entry!(h_glCullFace, unsafe extern "C" fn(u32), 0, false),
    entry!(h_glFrontFace, unsafe extern "C" fn(u32), 0, false),
    entry!(h_glClipControl, unsafe extern "C" fn(u32, u32), 0, false),
    entry!(h_glPointSize, unsafe extern "C" fn(f32), 0, false),
    entry!(h_glLineWidth, unsafe extern "C" fn(f32), 0, false),
    entry!(h_glPolygonMode, unsafe extern "C" fn(u32, u32), 0, false),
    entry!(h_glHint, unsafe extern "C" fn(u32, u32), 0, false),
    entry!(h_glShadeModel, unsafe extern "C" fn(u32), 0, false),
    entry!(
        h_glStencilFunc,
        unsafe extern "C" fn(u32, i32, u32),
        0,
        false
    ),
    entry!(h_glStencilMask, unsafe extern "C" fn(u32), 0, false),
    entry!(h_glStencilOp, unsafe extern "C" fn(u32, u32, u32), 0, false),
    entry!(
        h_glStencilFuncSeparate,
        unsafe extern "C" fn(u32, u32, i32, u32),
        0,
        false
    ),
    entry!(
        h_glStencilOpSeparate,
        unsafe extern "C" fn(u32, u32, u32, u32),
        0,
        false
    ),
    entry!(
        h_glStencilMaskSeparate,
        unsafe extern "C" fn(u32, u32),
        0,
        false
    ),
    entry!(
        h_glStencilOpSeparateATI,
        unsafe extern "C" fn(u32, u32, u32, u32),
        0,
        false
    ),
    entry!(
        h_glStencilFuncSeparateATI,
        unsafe extern "C" fn(u32, u32, i32, u32),
        0,
        false
    ),
    entry!(h_glPolygonOffset, unsafe extern "C" fn(f32, f32), 0, false),
    entry!(
        h_glViewport,
        unsafe extern "C" fn(i32, i32, i32, i32),
        0,
        false
    ),
    entry!(
        h_glScissor,
        unsafe extern "C" fn(i32, i32, i32, i32),
        0,
        false
    ),
    entry!(h_glPixelStorei, unsafe extern "C" fn(u32, i32), 0, false),
    entry!(h_glPixelTransferi, unsafe extern "C" fn(u32, i32), 0, false),
    entry!(
        h_glColorTable,
        unsafe extern "C" fn(u32, u32, i32, u32, u32, *const c_void),
        0,
        false
    ),
    entry!(h_glGetError, unsafe extern "C" fn() -> u32, 0, false),
    entry!(h_glFlush, unsafe extern "C" fn(), 0, true),
    entry!(h_glFinish, unsafe extern "C" fn(), 0, true),
    entry!(
        h_glGenQueries,
        unsafe extern "C" fn(i32, *mut u32),
        0,
        false
    ),
    entry!(
        h_glDeleteQueries,
        unsafe extern "C" fn(i32, *const u32),
        0,
        false
    ),
    entry!(h_glBeginQuery, unsafe extern "C" fn(u32, u32), 0, true),
    entry!(h_glEndQuery, unsafe extern "C" fn(u32), 0, true),
    entry!(h_glQueryCounter, unsafe extern "C" fn(u32, u32), 0, true),
    entry!(
        h_glGetQueryObjectuiv,
        unsafe extern "C" fn(u32, u32, *mut u32),
        0,
        true
    ),
    entry!(
        h_glGetQueryObjecti64v,
        unsafe extern "C" fn(u32, u32, *mut i64),
        0,
        true
    ),
    entry!(
        h_glDebugMessageCallback,
        unsafe extern "C" fn(*mut c_void, *const c_void),
        0,
        false
    ),
    entry!(
        h_glDebugMessageControl,
        unsafe extern "C" fn(u32, u32, u32, i32, *const u32, u32),
        0,
        false
    ),
    entry!(
        h_glPushDebugGroup,
        unsafe extern "C" fn(u32, u32, i32, *const c_char),
        0,
        false
    ),
    entry!(h_glPopDebugGroup, unsafe extern "C" fn(), 0, false),
    entry!(
        h_glPushGroupMarkerEXT,
        unsafe extern "C" fn(i32, *const c_char),
        0,
        false
    ),
    entry!(h_glPopGroupMarkerEXT, unsafe extern "C" fn(), 0, false),
    entry!(
        h_glObjectLabel,
        unsafe extern "C" fn(u32, u32, i32, *const c_char),
        0,
        false
    ),
    entry!(
        h_glGetString,
        unsafe extern "C" fn(u32) -> *const c_char,
        0,
        false
    ),
    entry!(
        h_glGetStringi,
        unsafe extern "C" fn(u32, u32) -> *const c_char,
        0,
        false
    ),
    entry!(
        h_glMaxShaderCompilerThreadsARB,
        unsafe extern "C" fn(u32),
        0,
        false
    ),
    entry!(h_glIsEnabled, unsafe extern "C" fn(u32) -> u32, 0, false),
    entry!(
        h_glGetIntegerv,
        unsafe extern "C" fn(u32, *mut i32),
        0,
        false
    ),
    entry!(
        h_glGetIntegeri_v,
        unsafe extern "C" fn(u32, u32, *mut i32),
        0,
        false
    ),
    entry!(
        h_glGetBooleanv,
        unsafe extern "C" fn(u32, *mut u8),
        0,
        false
    ),
    entry!(h_glGetFloatv, unsafe extern "C" fn(u32, *mut f32), 0, false),
    entry!(
        h_glGenBuffers,
        unsafe extern "C" fn(i32, *mut u32),
        0,
        false
    ),
    entry!(
        h_glCreateBuffers,
        unsafe extern "C" fn(i32, *mut u32),
        0,
        false
    ),
    entry!(
        h_glDeleteBuffers,
        unsafe extern "C" fn(i32, *const u32),
        0,
        false
    ),
    entry!(h_glIsBuffer, unsafe extern "C" fn(u32) -> u32, 0, false),
    entry!(h_glBindBuffer, unsafe extern "C" fn(u32, u32), 0, false),
    entry!(
        h_glBindBufferRange,
        unsafe extern "C" fn(u32, u32, u32, isize, isize),
        0,
        false
    ),
    entry!(
        h_glBindBufferBase,
        unsafe extern "C" fn(u32, u32, u32),
        0,
        false
    ),
    entry!(
        h_glGetBufferParameteriv,
        unsafe extern "C" fn(u32, u32, *mut i32),
        0,
        false
    ),
    entry!(
        h_glGetBufferPointerv,
        unsafe extern "C" fn(u32, u32, *mut *mut c_void),
        0,
        false
    ),
    entry!(
        h_glBufferData,
        unsafe extern "C" fn(u32, isize, *const c_void, u32),
        0,
        true
    ),
    entry!(
        h_glNamedBufferData,
        unsafe extern "C" fn(u32, isize, *const c_void, u32),
        0,
        true
    ),
    entry!(
        h_glBufferStorage,
        unsafe extern "C" fn(u32, isize, *const c_void, u32),
        0,
        true
    ),
    entry!(
        h_glNamedBufferStorage,
        unsafe extern "C" fn(u32, isize, *const c_void, u32),
        0,
        true
    ),
    entry!(
        h_glBufferSubData,
        unsafe extern "C" fn(u32, isize, isize, *const c_void),
        0,
        true
    ),
    entry!(
        h_glNamedBufferSubData,
        unsafe extern "C" fn(u32, isize, isize, *const c_void),
        0,
        true
    ),
    entry!(
        h_glGetBufferSubData,
        unsafe extern "C" fn(u32, isize, isize, *mut c_void),
        0,
        true
    ),
    entry!(
        h_glMapBuffer,
        unsafe extern "C" fn(u32, u32) -> *mut c_void,
        0,
        true
    ),
    entry!(
        h_glMapNamedBuffer,
        unsafe extern "C" fn(u32, u32) -> *mut c_void,
        0,
        true
    ),
    entry!(
        h_glMapBufferRange,
        unsafe extern "C" fn(u32, isize, isize, u32) -> *mut c_void,
        0,
        true
    ),
    entry!(
        h_glMapNamedBufferRange,
        unsafe extern "C" fn(u32, isize, isize, u32) -> *mut c_void,
        0,
        true
    ),
    entry!(h_glUnmapBuffer, unsafe extern "C" fn(u32) -> u32, 0, false),
    entry!(
        h_glUnmapNamedBuffer,
        unsafe extern "C" fn(u32) -> u32,
        0,
        false
    ),
    entry!(
        h_glFlushMappedBufferRange,
        unsafe extern "C" fn(u32, isize, isize),
        0,
        false
    ),
    entry!(
        h_glFlushMappedNamedBufferRange,
        unsafe extern "C" fn(u32, isize, isize),
        0,
        false
    ),
    entry!(
        h_glFenceSync,
        unsafe extern "C" fn(u32, u32) -> *mut c_void,
        0,
        true
    ),
    entry!(h_glDeleteSync, unsafe extern "C" fn(*mut c_void), 0, false),
    entry!(
        h_glIsSync,
        unsafe extern "C" fn(*mut c_void) -> u32,
        0,
        false
    ),
    entry!(
        h_glGetSynciv,
        unsafe extern "C" fn(*mut c_void, u32, i32, *mut i32, *mut i32),
        0,
        false
    ),
    entry!(
        h_glWaitSync,
        unsafe extern "C" fn(*mut c_void, u32, u64),
        0,
        true
    ),
    entry!(h_glMemoryBarrier, unsafe extern "C" fn(u32), 0, false),
    entry!(
        h_glClientWaitSync,
        unsafe extern "C" fn(*mut c_void, u32, u64) -> u32,
        0,
        true
    ),
    entry!(
        h_glGenVertexArrays,
        unsafe extern "C" fn(i32, *mut u32),
        0,
        false
    ),
    entry!(
        h_glDeleteVertexArrays,
        unsafe extern "C" fn(i32, *const u32),
        0,
        false
    ),
    entry!(h_glBindVertexArray, unsafe extern "C" fn(u32), 0, false),
    entry!(
        h_glIsVertexArray,
        unsafe extern "C" fn(u32) -> u32,
        0,
        false
    ),
    entry!(
        h_glEnableVertexAttribArray,
        unsafe extern "C" fn(u32),
        0,
        false
    ),
    entry!(
        h_glDisableVertexAttribArray,
        unsafe extern "C" fn(u32),
        0,
        false
    ),
    entry!(
        h_glEnableVertexArrayAttrib,
        unsafe extern "C" fn(u32, u32),
        0,
        false
    ),
    entry!(
        h_glVertexAttribPointer,
        unsafe extern "C" fn(u32, i32, u32, u32, i32, *const c_void),
        0,
        false
    ),
    entry!(
        h_glVertexAttribIPointer,
        unsafe extern "C" fn(u32, i32, u32, i32, *const c_void),
        0,
        false
    ),
    entry!(
        h_glVertexAttribDivisor,
        unsafe extern "C" fn(u32, u32),
        0,
        false
    ),
    entry!(
        h_glVertexAttribFormat,
        unsafe extern "C" fn(u32, i32, u32, u32, u32),
        0,
        false
    ),
    entry!(
        h_glVertexAttribBinding,
        unsafe extern "C" fn(u32, u32),
        0,
        false
    ),
    entry!(
        h_glBindVertexBuffer,
        unsafe extern "C" fn(u32, u32, isize, i32),
        0,
        false
    ),
    entry!(
        h_glVertexBindingDivisor,
        unsafe extern "C" fn(u32, u32),
        0,
        false
    ),
    entry!(
        h_glVertexAttrib4f,
        unsafe extern "C" fn(u32, f32, f32, f32, f32),
        0,
        false
    ),
    entry!(
        h_glVertexAttrib4fv,
        unsafe extern "C" fn(u32, *const f32),
        0,
        false
    ),
    entry!(
        h_glVertexPointer,
        unsafe extern "C" fn(i32, u32, i32, *const c_void),
        0,
        false
    ),
    entry!(
        h_glColorPointer,
        unsafe extern "C" fn(i32, u32, i32, *const c_void),
        0,
        false
    ),
    entry!(
        h_glNormalPointer,
        unsafe extern "C" fn(u32, i32, *const c_void),
        0,
        false
    ),
    entry!(
        h_glTexCoordPointer,
        unsafe extern "C" fn(i32, u32, i32, *const c_void),
        0,
        false
    ),
    entry!(h_glClientActiveTexture, unsafe extern "C" fn(u32), 0, false),
    entry!(h_glEnableClientState, unsafe extern "C" fn(u32), 0, false),
    entry!(h_glDisableClientState, unsafe extern "C" fn(u32), 0, false),
    entry!(
        h_glColor4f,
        unsafe extern "C" fn(f32, f32, f32, f32),
        0,
        false
    ),
    entry!(h_glColor3f, unsafe extern "C" fn(f32, f32, f32), 0, false),
    entry!(h_glColor4fv, unsafe extern "C" fn(*const f32), 0, false),
    entry!(
        h_glColor4ub,
        unsafe extern "C" fn(u32, u32, u32, u32),
        0,
        false
    ),
    entry!(h_glMatrixMode, unsafe extern "C" fn(u32), 0, false),
    entry!(h_glLoadIdentity, unsafe extern "C" fn(), 0, false),
    entry!(h_glLoadMatrixf, unsafe extern "C" fn(*const f32), 0, false),
    entry!(h_glMultMatrixf, unsafe extern "C" fn(*const f32), 0, false),
    entry!(h_glPushMatrix, unsafe extern "C" fn(), 0, false),
    entry!(h_glPopMatrix, unsafe extern "C" fn(), 0, false),
    entry!(
        h_glRotatef,
        unsafe extern "C" fn(f32, f32, f32, f32),
        0,
        false
    ),
    entry!(
        h_glTranslatef,
        unsafe extern "C" fn(f32, f32, f32),
        0,
        false
    ),
    entry!(h_glScalef, unsafe extern "C" fn(f32, f32, f32), 0, false),
    entry!(
        h_glOrtho,
        unsafe extern "C" fn(f64, f64, f64, f64, f64, f64),
        0,
        false
    ),
    entry!(
        h_glOrthof,
        unsafe extern "C" fn(f32, f32, f32, f32, f32, f32),
        0,
        false
    ),
    entry!(
        h_glFrustum,
        unsafe extern "C" fn(f64, f64, f64, f64, f64, f64),
        0,
        false
    ),
    entry!(h_glTexEnvf, unsafe extern "C" fn(u32, u32, f32), 0, false),
    entry!(h_glTexEnvi, unsafe extern "C" fn(u32, u32, i32), 0, false),
    entry!(
        h_glTexEnvfv,
        unsafe extern "C" fn(u32, u32, *const f32),
        0,
        false
    ),
    entry!(
        h_glTexEnviv,
        unsafe extern "C" fn(u32, u32, *const i32),
        0,
        false
    ),
    entry!(h_glAlphaFunc, unsafe extern "C" fn(u32, f32), 0, false),
    entry!(
        h_glGenTextures,
        unsafe extern "C" fn(i32, *mut u32),
        0,
        false
    ),
    entry!(h_glIsTexture, unsafe extern "C" fn(u32) -> u32, 0, false),
    entry!(
        h_glCreateTextures,
        unsafe extern "C" fn(u32, i32, *mut u32),
        0,
        false
    ),
    entry!(
        h_glDeleteTextures,
        unsafe extern "C" fn(i32, *const u32),
        0,
        true
    ),
    entry!(h_glActiveTexture, unsafe extern "C" fn(u32), 0, false),
    entry!(h_glBindTexture, unsafe extern "C" fn(u32, u32), 0, false),
    entry!(
        h_glBindTextures,
        unsafe extern "C" fn(u32, i32, *const u32),
        0,
        false
    ),
    entry!(h_glTexBuffer, unsafe extern "C" fn(u32, u32, u32), 0, false),
    entry!(
        h_glTextureBuffer,
        unsafe extern "C" fn(u32, u32, u32),
        0,
        false
    ),
    entry!(
        h_glTexParameteri,
        unsafe extern "C" fn(u32, u32, i32),
        0,
        false
    ),
    entry!(
        h_glTexParameterf,
        unsafe extern "C" fn(u32, u32, f32),
        0,
        false
    ),
    entry!(
        h_glTexParameterfv,
        unsafe extern "C" fn(u32, u32, *const f32),
        0,
        false
    ),
    entry!(
        h_glTexParameteriv,
        unsafe extern "C" fn(u32, u32, *const i32),
        0,
        false
    ),
    entry!(
        h_glTextureParameteri,
        unsafe extern "C" fn(u32, u32, i32),
        0,
        false
    ),
    entry!(
        h_glTextureParameterf,
        unsafe extern "C" fn(u32, u32, f32),
        0,
        false
    ),
    entry!(
        h_glTextureParameterfv,
        unsafe extern "C" fn(u32, u32, *const f32),
        0,
        false
    ),
    entry!(
        h_glGenSamplers,
        unsafe extern "C" fn(i32, *mut u32),
        0,
        false
    ),
    entry!(
        h_glDeleteSamplers,
        unsafe extern "C" fn(i32, *const u32),
        0,
        false
    ),
    entry!(h_glIsSampler, unsafe extern "C" fn(u32) -> u32, 0, false),
    entry!(h_glBindSampler, unsafe extern "C" fn(u32, u32), 0, false),
    entry!(
        h_glSamplerParameteri,
        unsafe extern "C" fn(u32, u32, i32),
        0,
        false
    ),
    entry!(
        h_glSamplerParameterf,
        unsafe extern "C" fn(u32, u32, f32),
        0,
        false
    ),
    entry!(
        h_glSamplerParameterfv,
        unsafe extern "C" fn(u32, u32, *const f32),
        0,
        false
    ),
    entry!(
        h_glSamplerParameteriv,
        unsafe extern "C" fn(u32, u32, *const i32),
        0,
        false
    ),
    entry!(
        h_glTexImage2D,
        unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void),
        8,
        false
    ),
    entry!(
        h_glTextureImage2DEXT,
        unsafe extern "C" fn(u32, u32, i32, i32, i32, i32, i32, u32, u64, *const c_void),
        16,
        false
    ),
    entry!(
        h_glTexSubImage2D,
        unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void),
        8,
        false
    ),
    entry!(
        h_glTextureSubImage2D,
        unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void),
        8,
        false
    ),
    entry!(
        h_glCompressedTexImage2D,
        unsafe extern "C" fn(u32, i32, u32, i32, i32, i32, i32, *const c_void),
        0,
        false
    ),
    entry!(
        h_glTextureStorage2D,
        unsafe extern "C" fn(u32, i32, u32, i32, i32),
        0,
        true
    ),
    entry!(
        h_glClearTexImage,
        unsafe extern "C" fn(u32, i32, u32, u32, *const c_void),
        0,
        true
    ),
    entry!(
        h_glTexStorage2D,
        unsafe extern "C" fn(u32, i32, u32, i32, i32),
        0,
        false
    ),
    entry!(
        h_glTexStorage3D,
        unsafe extern "C" fn(u32, i32, u32, i32, i32, i32),
        0,
        false
    ),
    entry!(
        h_glTexSubImage3D,
        unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, i32, i32, u64, u64, *const c_void),
        24,
        false
    ),
    entry!(
        h_glTexImage3D,
        unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, i32, u32, u64, *const c_void),
        16,
        false
    ),
    entry!(
        h_glCompressedTexImage3D,
        unsafe extern "C" fn(u32, i32, u32, i32, i32, i32, i32, i32, *const c_void),
        8,
        false
    ),
    entry!(
        h_glCompressedTexSubImage3D,
        unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, i32, i32, u64, u64, *const c_void),
        24,
        false
    ),
    entry!(
        h_glCompressedTexSubImage2D,
        unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, u32, i32, *const c_void),
        8,
        false
    ),
    entry!(
        h_glCompressedTextureSubImage2D,
        unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, u32, i32, *const c_void),
        8,
        false
    ),
    entry!(h_glGenerateMipmap, unsafe extern "C" fn(u32), 0, true),
    entry!(
        h_glGenerateTextureMipmap,
        unsafe extern "C" fn(u32),
        0,
        true
    ),
    entry!(
        h_glGenFramebuffers,
        unsafe extern "C" fn(i32, *mut u32),
        0,
        false
    ),
    entry!(
        h_glCreateFramebuffers,
        unsafe extern "C" fn(i32, *mut u32),
        0,
        false
    ),
    entry!(
        h_glDeleteFramebuffers,
        unsafe extern "C" fn(i32, *const u32),
        0,
        true
    ),
    entry!(h_glBindFramebuffer, unsafe extern "C" fn(u32, u32), 0, true),
    entry!(
        h_glIsFramebuffer,
        unsafe extern "C" fn(u32) -> u32,
        0,
        false
    ),
    entry!(
        h_glCheckFramebufferStatus,
        unsafe extern "C" fn(u32) -> u32,
        0,
        false
    ),
    entry!(
        h_glCheckNamedFramebufferStatus,
        unsafe extern "C" fn(u32, u32) -> u32,
        0,
        false
    ),
    entry!(
        h_glDrawBuffers,
        unsafe extern "C" fn(i32, *const u32),
        0,
        true
    ),
    entry!(h_glDrawBuffer, unsafe extern "C" fn(u32), 0, true),
    entry!(h_glReadBuffer, unsafe extern "C" fn(u32), 0, false),
    entry!(
        h_glInvalidateFramebuffer,
        unsafe extern "C" fn(u32, i32, *const u32),
        0,
        false
    ),
    entry!(
        h_glInvalidateSubFramebuffer,
        unsafe extern "C" fn(u32, i32, *const u32, i32, i32, i32, i32),
        0,
        false
    ),
    entry!(
        h_glInvalidateTexImage,
        unsafe extern "C" fn(u32, i32),
        0,
        false
    ),
    entry!(
        h_glInvalidateTexSubImage,
        unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, i32, i32),
        8,
        false
    ),
    entry!(
        h_glInvalidateBufferData,
        unsafe extern "C" fn(u32),
        0,
        false
    ),
    entry!(
        h_glInvalidateBufferSubData,
        unsafe extern "C" fn(u32, isize, isize),
        0,
        false
    ),
    entry!(
        h_glDiscardFramebufferEXT,
        unsafe extern "C" fn(u32, i32, *const u32),
        0,
        false
    ),
    entry!(
        h_glGenRenderbuffers,
        unsafe extern "C" fn(i32, *mut u32),
        0,
        false
    ),
    entry!(
        h_glDeleteRenderbuffers,
        unsafe extern "C" fn(i32, *const u32),
        0,
        true
    ),
    entry!(
        h_glBindRenderbuffer,
        unsafe extern "C" fn(u32, u32),
        0,
        false
    ),
    entry!(
        h_glIsRenderbuffer,
        unsafe extern "C" fn(u32) -> u32,
        0,
        false
    ),
    entry!(
        h_glRenderbufferStorage,
        unsafe extern "C" fn(u32, u32, i32, i32),
        0,
        true
    ),
    entry!(
        h_glRenderbufferStorageMultisample,
        unsafe extern "C" fn(u32, i32, u32, i32, i32),
        0,
        true
    ),
    entry!(
        h_glGetRenderbufferParameteriv,
        unsafe extern "C" fn(u32, u32, *mut i32),
        0,
        false
    ),
    entry!(
        h_glFramebufferTexture1D,
        unsafe extern "C" fn(u32, u32, u32, u32, i32),
        0,
        true
    ),
    entry!(
        h_glFramebufferTexture2D,
        unsafe extern "C" fn(u32, u32, u32, u32, i32),
        0,
        true
    ),
    entry!(
        h_glFramebufferTextureLayer,
        unsafe extern "C" fn(u32, u32, u32, i32, i32),
        0,
        true
    ),
    entry!(
        h_glFramebufferTexture3D,
        unsafe extern "C" fn(u32, u32, u32, u32, i32, i32),
        0,
        true
    ),
    entry!(
        h_glFramebufferRenderbuffer,
        unsafe extern "C" fn(u32, u32, u32, u32),
        0,
        true
    ),
    entry!(
        h_glNamedFramebufferTexture,
        unsafe extern "C" fn(u32, u32, u32, i32),
        0,
        true
    ),
    entry!(
        h_glGetFramebufferAttachmentParameteriv,
        unsafe extern "C" fn(u32, u32, u32, *mut i32),
        0,
        false
    ),
    entry!(
        h_glBlitFramebuffer,
        unsafe extern "C" fn(i32, i32, i32, i32, i32, i32, i32, i32, u64, u64),
        16,
        false
    ),
    entry!(
        h_glResolveMultisampleFramebufferAPPLE,
        unsafe extern "C" fn(),
        0,
        false
    ),
    entry!(
        h_glCopyImageSubData,
        unsafe extern "C" fn(
            u32,
            u32,
            i32,
            i32,
            i32,
            i32,
            u32,
            u32,
            i64,
            i64,
            i64,
            i64,
            i64,
            i64,
            i64,
        ),
        56,
        false
    ),
    entry!(
        h_glCopyTexSubImage2D,
        unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, i32, i32),
        0,
        true
    ),
    entry!(
        h_glCopyTexSubImage3D,
        unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, i32, i32, i32),
        8,
        false
    ),
    entry!(
        h_glCopyTexImage2D,
        unsafe extern "C" fn(u32, i32, u32, i32, i32, i32, i32, i32),
        0,
        true
    ),
    entry!(
        h_glReadPixels,
        unsafe extern "C" fn(i32, i32, i32, i32, u32, u32, *mut c_void),
        0,
        true
    ),
    entry!(
        h_glGetTexLevelParameteriv,
        unsafe extern "C" fn(u32, i32, u32, *mut i32),
        0,
        false
    ),
    entry!(
        h_glGetCompressedTexImage,
        unsafe extern "C" fn(u32, i32, *mut c_void),
        0,
        true
    ),
    entry!(
        h_glGetTexImage,
        unsafe extern "C" fn(u32, i32, u32, u32, *mut c_void),
        0,
        true
    ),
    entry!(h_glCreateShader, unsafe extern "C" fn(u32) -> u32, 0, false),
    entry!(h_glCreateProgram, unsafe extern "C" fn() -> u32, 0, false),
    entry!(h_glIsProgram, unsafe extern "C" fn(u32) -> u32, 0, false),
    entry!(
        h_glShaderSource,
        unsafe extern "C" fn(u32, i32, *const *const c_char, *const i32),
        0,
        false
    ),
    entry!(
        h_glShaderBinary,
        unsafe extern "C" fn(i32, *const u32, u32, *const c_void, i32),
        0,
        false
    ),
    entry!(h_glReleaseShaderCompiler, unsafe extern "C" fn(), 0, false),
    entry!(h_glCompileShader, unsafe extern "C" fn(u32), 0, true),
    entry!(
        h_glGetShaderiv,
        unsafe extern "C" fn(u32, u32, *mut i32),
        0,
        false
    ),
    entry!(
        h_glGetShaderInfoLog,
        unsafe extern "C" fn(u32, i32, *mut i32, *mut c_char),
        0,
        false
    ),
    entry!(
        h_glGetShaderSource,
        unsafe extern "C" fn(u32, i32, *mut i32, *mut c_char),
        0,
        false
    ),
    entry!(h_glDeleteShader, unsafe extern "C" fn(u32), 0, false),
    entry!(h_glAttachShader, unsafe extern "C" fn(u32, u32), 0, false),
    entry!(h_glDetachShader, unsafe extern "C" fn(u32, u32), 0, false),
    entry!(h_glLinkProgram, unsafe extern "C" fn(u32), 0, true),
    entry!(
        h_glBindAttribLocation,
        unsafe extern "C" fn(u32, u32, *const c_char),
        0,
        false
    ),
    entry!(h_glValidateProgram, unsafe extern "C" fn(u32), 0, false),
    entry!(
        h_glGetProgramiv,
        unsafe extern "C" fn(u32, u32, *mut i32),
        0,
        false
    ),
    entry!(h_glDeleteProgram, unsafe extern "C" fn(u32), 0, false),
    entry!(h_glUseProgram, unsafe extern "C" fn(u32), 0, false),
    entry!(
        h_glGetAttribLocation,
        unsafe extern "C" fn(u32, *const c_char) -> i32,
        0,
        false
    ),
    entry!(
        h_glGetActiveAttrib,
        unsafe extern "C" fn(u32, u32, i32, *mut i32, *mut i32, *mut u32, *mut c_char),
        0,
        false
    ),
    entry!(
        h_glGetProgramInfoLog,
        unsafe extern "C" fn(u32, i32, *mut i32, *mut c_char),
        0,
        false
    ),
    entry!(
        h_glGetActiveUniform,
        unsafe extern "C" fn(u32, u32, i32, *mut i32, *mut i32, *mut u32, *mut c_char),
        0,
        false
    ),
    entry!(
        h_glGetActiveUniformName,
        unsafe extern "C" fn(u32, u32, i32, *mut i32, *mut c_char),
        0,
        false
    ),
    entry!(
        h_glGetUniformIndices,
        unsafe extern "C" fn(u32, i32, *const *const c_char, *mut u32),
        0,
        false
    ),
    entry!(
        h_glGetActiveUniformsiv,
        unsafe extern "C" fn(u32, i32, *const u32, u32, *mut i32),
        0,
        false
    ),
    entry!(
        h_glGetShaderPrecisionFormat,
        unsafe extern "C" fn(u32, u32, *mut i32, *mut i32),
        0,
        false
    ),
    entry!(
        h_glGetUniformLocation,
        unsafe extern "C" fn(u32, *const c_char) -> i32,
        0,
        false
    ),
    entry!(
        h_glGetUniformBlockIndex,
        unsafe extern "C" fn(u32, *const c_char) -> u32,
        0,
        false
    ),
    entry!(
        h_glUniformBlockBinding,
        unsafe extern "C" fn(u32, u32, u32),
        0,
        false
    ),
    entry!(
        h_glGetActiveUniformBlockName,
        unsafe extern "C" fn(u32, u32, i32, *mut i32, *mut c_char),
        0,
        false
    ),
    entry!(
        h_glGetActiveUniformBlockiv,
        unsafe extern "C" fn(u32, u32, u32, *mut i32),
        0,
        false
    ),
    entry!(
        h_glGenProgramsARB,
        unsafe extern "C" fn(i32, *mut u32),
        0,
        false
    ),
    entry!(
        h_glDeleteProgramsARB,
        unsafe extern "C" fn(i32, *const u32),
        0,
        false
    ),
    entry!(h_glBindProgramARB, unsafe extern "C" fn(u32, u32), 0, false),
    entry!(
        h_glProgramStringARB,
        unsafe extern "C" fn(u32, u32, i32, *const c_void),
        0,
        false
    ),
    entry!(
        h_glProgramEnvParameter4fvARB,
        unsafe extern "C" fn(u32, u32, *const f32),
        0,
        false
    ),
    entry!(
        h_glProgramLocalParameter4fvARB,
        unsafe extern "C" fn(u32, u32, *const f32),
        0,
        false
    ),
    entry!(
        h_glGetProgramivARB,
        unsafe extern "C" fn(u32, u32, *mut i32),
        0,
        false
    ),
    entry!(
        h_glUniform1fv,
        unsafe extern "C" fn(i32, i32, *const f32),
        0,
        false
    ),
    entry!(
        h_glUniform2fv,
        unsafe extern "C" fn(i32, i32, *const f32),
        0,
        false
    ),
    entry!(
        h_glUniform3fv,
        unsafe extern "C" fn(i32, i32, *const f32),
        0,
        false
    ),
    entry!(
        h_glUniform4fv,
        unsafe extern "C" fn(i32, i32, *const f32),
        0,
        false
    ),
    entry!(h_glUniform1f, unsafe extern "C" fn(i32, f32), 0, false),
    entry!(h_glUniform2f, unsafe extern "C" fn(i32, f32, f32), 0, false),
    entry!(
        h_glUniform3f,
        unsafe extern "C" fn(i32, f32, f32, f32),
        0,
        false
    ),
    entry!(
        h_glUniform4f,
        unsafe extern "C" fn(i32, f32, f32, f32, f32),
        0,
        false
    ),
    entry!(h_glUniform1i, unsafe extern "C" fn(i32, i32), 0, false),
    entry!(
        h_glUniform1iv,
        unsafe extern "C" fn(i32, i32, *const i32),
        0,
        false
    ),
    entry!(
        h_glUniform2iv,
        unsafe extern "C" fn(i32, i32, *const i32),
        0,
        false
    ),
    entry!(
        h_glUniform3iv,
        unsafe extern "C" fn(i32, i32, *const i32),
        0,
        false
    ),
    entry!(
        h_glUniform4iv,
        unsafe extern "C" fn(i32, i32, *const i32),
        0,
        false
    ),
    entry!(
        h_glUniform1uiv,
        unsafe extern "C" fn(i32, i32, *const u32),
        0,
        false
    ),
    entry!(
        h_glUniform2uiv,
        unsafe extern "C" fn(i32, i32, *const u32),
        0,
        false
    ),
    entry!(
        h_glUniform3uiv,
        unsafe extern "C" fn(i32, i32, *const u32),
        0,
        false
    ),
    entry!(
        h_glUniform4uiv,
        unsafe extern "C" fn(i32, i32, *const u32),
        0,
        false
    ),
    entry!(
        h_glUniformMatrix2fv,
        unsafe extern "C" fn(i32, i32, u32, *const f32),
        0,
        false
    ),
    entry!(
        h_glUniformMatrix3fv,
        unsafe extern "C" fn(i32, i32, u32, *const f32),
        0,
        false
    ),
    entry!(
        h_glUniformMatrix4fv,
        unsafe extern "C" fn(i32, i32, u32, *const f32),
        0,
        false
    ),
    entry!(
        h_glUniformMatrix2x3fv,
        unsafe extern "C" fn(i32, i32, u32, *const f32),
        0,
        false
    ),
    entry!(
        h_glUniformMatrix2x4fv,
        unsafe extern "C" fn(i32, i32, u32, *const f32),
        0,
        false
    ),
    entry!(
        h_glUniformMatrix3x2fv,
        unsafe extern "C" fn(i32, i32, u32, *const f32),
        0,
        false
    ),
    entry!(
        h_glUniformMatrix3x4fv,
        unsafe extern "C" fn(i32, i32, u32, *const f32),
        0,
        false
    ),
    entry!(
        h_glUniformMatrix4x2fv,
        unsafe extern "C" fn(i32, i32, u32, *const f32),
        0,
        false
    ),
    entry!(
        h_glUniformMatrix4x3fv,
        unsafe extern "C" fn(i32, i32, u32, *const f32),
        0,
        false
    ),
    entry!(
        h_glProgramUniform1i,
        unsafe extern "C" fn(u32, i32, i32),
        0,
        false
    ),
    entry!(
        h_glProgramUniform4fv,
        unsafe extern "C" fn(u32, i32, i32, *const f32),
        0,
        false
    ),
    entry!(
        h_glProgramUniform4f,
        unsafe extern "C" fn(u32, i32, f32, f32, f32, f32),
        0,
        false
    ),
    entry!(
        h_glGetUniformfv,
        unsafe extern "C" fn(u32, i32, *mut f32),
        0,
        false
    ),
    entry!(
        h_glGetUniformiv,
        unsafe extern "C" fn(u32, i32, *mut i32),
        0,
        false
    ),
    entry!(
        h_glGetUniformuiv,
        unsafe extern "C" fn(u32, i32, *mut u32),
        0,
        false
    ),
    entry!(
        h_eglGetDisplay,
        unsafe extern "C" fn(*mut c_void) -> Id,
        0,
        true
    ),
    entry!(
        h_eglInitialize,
        unsafe extern "C" fn(Id, *mut i32, *mut i32) -> u32,
        0,
        true
    ),
    entry!(h_eglTerminate, unsafe extern "C" fn(Id) -> u32, 0, true),
    entry!(h_eglBindAPI, unsafe extern "C" fn(u32) -> u32, 0, true),
    entry!(
        h_eglChooseConfig,
        unsafe extern "C" fn(Id, *const i32, *mut Id, i32, *mut i32) -> u32,
        0,
        true
    ),
    entry!(
        h_eglGetConfigs,
        unsafe extern "C" fn(Id, *mut Id, i32, *mut i32) -> u32,
        0,
        true
    ),
    entry!(
        h_eglGetConfigAttrib,
        unsafe extern "C" fn(Id, Id, i32, *mut i32) -> u32,
        0,
        true
    ),
    entry!(
        h_eglQueryString,
        unsafe extern "C" fn(Id, i32) -> *const c_char,
        0,
        true
    ),
    entry!(h_eglGetError, unsafe extern "C" fn() -> i32, 0, true),
    entry!(h_eglQueryAPI, unsafe extern "C" fn() -> u32, 0, true),
    entry!(h_eglWaitNative, unsafe extern "C" fn(i32) -> u32, 0, true),
    entry!(h_eglWaitGL, unsafe extern "C" fn() -> u32, 0, true),
    entry!(
        h_eglDestroyContext,
        unsafe extern "C" fn(Id, Id) -> u32,
        0,
        true
    ),
    entry!(
        h_eglCreatePbufferSurface,
        unsafe extern "C" fn(Id, Id, *const i32) -> Id,
        0,
        true
    ),
    entry!(
        h_eglCreateContext,
        unsafe extern "C" fn(Id, Id, Id, *const i32) -> Id,
        0,
        true
    ),
    entry!(
        h_eglCreateWindowSurface,
        unsafe extern "C" fn(Id, Id, *mut c_void, *const i32) -> Id,
        0,
        true
    ),
    entry!(
        h_eglQuerySurface,
        unsafe extern "C" fn(Id, Id, i32, *mut i32) -> u32,
        0,
        true
    ),
    entry!(
        h_eglDestroySurface,
        unsafe extern "C" fn(Id, Id) -> u32,
        0,
        true
    ),
    entry!(
        h_eglMakeCurrent,
        unsafe extern "C" fn(Id, Id, Id, Id) -> u32,
        0,
        true
    ),
    entry!(h_eglReleaseThread, unsafe extern "C" fn() -> u32, 0, true),
    entry!(
        h_eglGetCurrentContext,
        unsafe extern "C" fn() -> Id,
        0,
        true
    ),
    entry!(
        h_eglGetCurrentDisplay,
        unsafe extern "C" fn() -> Id,
        0,
        true
    ),
    entry!(
        h_eglGetCurrentSurface,
        unsafe extern "C" fn(i32) -> Id,
        0,
        true
    ),
    entry!(
        h_eglSwapInterval,
        unsafe extern "C" fn(Id, i32) -> u32,
        0,
        true
    ),
    entry!(
        h_eglSwapBuffers,
        unsafe extern "C" fn(Id, Id) -> u32,
        0,
        true
    ),
    entry!(
        h_eglGetProcAddress,
        unsafe extern "C" fn(*const c_char) -> *mut c_void,
        0,
        true
    ),
];

// Optional diagnostics use the same two-instruction slot layout as the
// upstream resolver. The default for an unknown symbol is a null pointer.
core::arch::global_asm!(
    ".text",".p2align 2","_feo_gl_stub_entry:",
    "mov x3, x2","mov x2, x1","mov x1, x0","mov x0, x9","b {report}",
    ".p2align 3",".globl _gl_stubs",".private_extern _gl_stubs","_gl_stubs:",
    ".set gl_stub_k, 0",".rept 4096","mov x9, #gl_stub_k","b _feo_gl_stub_entry",
    ".set gl_stub_k, gl_stub_k + 1",".endr",
    report=sym gl_stub_c
);
unsafe extern "C" {
    static gl_stubs: [c_char; 4096 * 8];
    static __dso_handle: u8;
    fn getsectiondata(
        image: *const u8,
        segment: *const c_char,
        section: *const c_char,
        len: *mut usize,
    ) -> *const u8;
}
#[repr(C)]
struct GlAlias {
    name: *const c_char,
    same: *const c_char,
}
// The pinned registry is immutable. The alias list outlives every session.
unsafe impl Send for GlAlias {}
unsafe impl Sync for GlAlias {}
static mut HISTORY: feo_gl_history = unsafe { zeroed() };
unsafe extern "C" fn gl_stub_c(k: u64, x0: u64, x1: u64, x2: u64) -> u64 {
    let name = feo_gl_lookup_stub(&raw const HISTORY, k);
    if !name.is_null() {
        log!(
            "[RED] %s called: not implemented, returns 0 (x0=%#llx x1=%#llx x2=%#llx)",
            name,
            x0,
            x1,
            x2
        )
    }
    0
}
unsafe extern "C" fn gl_lookup_report(
    name: *const c_char,
    miss: i32,
    asked: i32,
    found: i32,
    nmiss: i32,
) {
    if miss != 0 {
        log!(
            "[RED] eglGetProcAddress(%s): not implemented, the game gets a null pointer",
            name
        )
    } else {
        log!(
            "eglGetProcAddress: %d names asked, %d implemented, %d not implemented (last %s)",
            asked,
            found,
            nmiss,
            name
        )
    }
}
unsafe extern "C" fn h_eglGetProcAddress(name: *const c_char) -> Id {
    static SECTION: OnceLock<(usize, usize)> = OnceLock::new();
    let &(start, count) = SECTION.get_or_init(|| {
        let mut len = 0;
        let p = getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            c"swhle".as_ptr(),
            &mut len,
        );
        (p as usize, len / size_of::<hle_ent>())
    });
    let aliases = gl_aliases();
    feo_gl_lookup(
        &raw mut HISTORY,
        name,
        start as *const hle_ent,
        count,
        aliases.as_ptr(),
        aliases.len(),
        (&raw const gl_stubs).cast(),
        g_log,
        gl_lookup_report,
    )
}
fn gl_aliases() -> &'static [GlAlias] {
    static ALIASES: OnceLock<Vec<GlAlias>> = OnceLock::new();
    ALIASES.get_or_init(|| {
        // Read the pinned Khronos registry once. Only aliases explicitly
        // named there may redirect to an existing core entry.
        let text = include_str!("../../engine/dm/gfx/gl/gl_aliases.h");
        let intern = |name: &str| {
            std::ffi::CString::new(name)
                .unwrap()
                .into_raw()
                .cast_const()
        };
        text.lines()
            .filter_map(|line| {
                let row = line.trim().strip_prefix("{\"")?.strip_suffix("\"},")?;
                let (name, same) = row.split_once("\", \"")?;
                Some(GlAlias {
                    name: intern(name),
                    same: intern(same),
                })
            })
            .collect()
    })
}
