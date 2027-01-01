// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Shader tables, Metal functions and linked programs. Vertex-only programs
// use an empty fragment stage so they can still write depth and stencil.
static mut g_sh: *mut shinfo = null_mut();
static mut g_nsh: i32 = 0;
static mut g_compiles: u64 = 0;
static mut g_capture_stages: *mut capture_stage = null_mut();
static g_tenums: [u32; 30] = [
    GL_FLOAT,
    GL_FLOAT_VEC2,
    GL_FLOAT_VEC3,
    GL_FLOAT_VEC4,
    GL_INT,
    GL_INT_VEC2,
    GL_INT_VEC3,
    GL_INT_VEC4,
    GL_UNSIGNED_INT,
    GL_UNSIGNED_INT_VEC2,
    GL_UNSIGNED_INT_VEC3,
    GL_UNSIGNED_INT_VEC4,
    GL_BOOL,
    GL_FLOAT_MAT2,
    GL_FLOAT_MAT3,
    GL_FLOAT_MAT4,
    GL_FLOAT_MAT2x3,
    GL_FLOAT_MAT2x4,
    GL_FLOAT_MAT3x2,
    GL_FLOAT_MAT3x4,
    GL_FLOAT_MAT4x2,
    GL_FLOAT_MAT4x3,
    GL_SAMPLER_2D,
    GL_SAMPLER_CUBE,
    GL_SAMPLER_3D,
    GL_SAMPLER_2D_ARRAY,
    GL_SAMPLER_2D_SHADOW,
    GL_SAMPLER_BUFFER,
    GL_UNSIGNED_INT_SAMPLER_2D,
    GL_FLOAT,
];
fn is_samp(t: i32) -> i32 {
    i32::from((T_SAMP2D as i32..T_OTHER as i32).contains(&t))
}

#[repr(C)]
struct ShaderMapping {
    data: *const u8,
    size: usize,
    base: Id,
    len: usize,
}
unsafe extern "C" {
    fn NSTemporaryDirectory() -> Id;
    fn CC_SHA256(data: *const c_void, n: u32, digest: *mut u8) -> *mut u8;
    fn strlcpy(dst: *mut c_char, src: *const c_char, len: usize) -> usize;
    fn access(path: *const c_char, mode: i32) -> i32;
    fn fmemopen(data: Id, len: usize, mode: *const c_char) -> Id;
    fn dm_msl_trailer_read(name: *const c_char, data: *mut Id, len: *mut usize) -> i32;
    fn dm_msl_trailer_map(name: *const c_char, out: *mut c_void) -> i32;
    fn dispatch_get_global_queue(qos: isize, flags: usize) -> Id;
    fn dispatch_data_create(bytes: *const u8, len: usize, queue: Id, destructor: Id) -> Id;
    fn dispatch_release(data: Id);
    fn munmap(addr: Id, len: usize) -> i32;
}
unsafe fn sh_free(s: *mut shinfo) {
    free((*s).a.cast());
    free((*s).u.cast());
    free((*s).t.cast());
    free((*s).b.cast());
    free((*s).m.cast());
}
unsafe fn sh_library(path: *const c_char) -> Id {
    let mut err = null_mut();
    let url = send!(class(c"NSURL"),c"fileURLWithPath:",Id=>ns(CStr::from_ptr(path));Id);
    let lib = send!(g_dev,c"newLibraryWithURL:error:",Id=>url,*mut Id=>&mut err;Id);
    if lib.is_null() {
        log!(
            "[RED] shader library failed to load %s: %s",
            path,
            error_text(err)
        )
    }
    lib
}
unsafe fn sh_function(lib: Id, s: *const shinfo, no_depth: *mut Id) -> Id {
    let mut buf = [0; 32];
    snprintf(
        buf.as_mut_ptr(),
        buf.len(),
        c"gl_%s_%c".as_ptr(),
        (*s).key.as_ptr(),
        if (*s).frag != 0 { 102i32 } else { 118i32 },
    );
    let name = ns(CStr::from_ptr(buf.as_ptr()));
    if (*s).depth_output == 0 {
        return send!(lib,c"newFunctionWithName:",Id=>name;Id);
    }
    let values = Owned(send!(class(c"MTLFunctionConstantValues"),c"new";Id));
    let mut err = null_mut();
    for write in [false, true] {
        send!(values.0,c"setConstantValue:type:atIndex:",*const bool=>&write,usize=>MTLDataTypeBool,usize=>0;());
        let f = send!(lib,c"newFunctionWithName:constantValues:error:",Id=>name,Id=>values.0,*mut Id=>&mut err;Id);
        if f.is_null() {
            break;
        }
        if write {
            return f;
        }
        take(no_depth, f);
    }
    log!(
        "[RED] cannot specialize depth output of %s: %s",
        (*s).key.as_ptr(),
        error_text(err)
    );
    null_mut()
}

// The trailer may start partway through a page. Dispatch owns the whole
// mapping until Metal releases its last reference to the library bytes.
#[repr(C)]
struct Unmap {
    isa: *const c_void,
    flags: i32,
    reserved: i32,
    invoke: unsafe extern "C" fn(*const Unmap),
    descriptor: *const [usize; 2],
    base: Id,
    len: usize,
}
unsafe extern "C" fn release_mapping(block: *const Unmap) {
    munmap((*block).base, (*block).len);
}
unsafe fn sh_trailer() -> Option<Id> {
    let mut m: ShaderMapping = zeroed();
    if dm_msl_trailer_map(c"gl/gl_shaders.metallib".as_ptr(), (&raw mut m).cast()) == 0 {
        return None;
    }
    static DESC: [usize; 2] = [0, size_of::<Unmap>()];
    let block = Unmap {
        isa: (&raw const _NSConcreteStackBlock).cast(),
        flags: 0,
        reserved: 0,
        invoke: release_mapping,
        descriptor: &DESC,
        base: m.base,
        len: m.len,
    };
    let data = dispatch_data_create(
        m.data,
        m.size,
        dispatch_get_global_queue(0x11, 0),
        (&raw const block).cast_mut().cast(),
    );
    if data.is_null() {
        release_mapping(&block);
        return Some(null_mut());
    }
    let mut err = null_mut();
    let lib = send!(g_dev,c"newLibraryWithData:error:",Id=>data,*mut Id=>&mut err;Id);
    dispatch_release(data);
    if lib.is_null() {
        log!(
            "[RED] shader library failed to load trailer gl/gl_shaders.metallib: %s",
            error_text(err)
        )
    }
    Some(lib)
}
unsafe fn sh_load() {
    let dir = getenv(c"DM_MSL_DIR".as_ptr());
    let local = !dir.is_null() && *dir != 0;
    let mut path = [0; 1024];
    let mut f = null_mut();
    let mut buf = null_mut();
    let mut len = 0;
    if local {
        snprintf(
            path.as_mut_ptr(),
            path.len(),
            c"%s/gl/gl_shaders.tsv".as_ptr(),
            dir,
        );
        f = fopen(path.as_ptr(), c"r".as_ptr());
    }
    let trailer = f.is_null();
    if trailer {
        let missing = std::io::Error::last_os_error().kind() == std::io::ErrorKind::NotFound;
        if dm_msl_trailer_read(c"gl/gl_shaders.tsv".as_ptr(), &mut buf, &mut len) == 0 {
            if !local {
                log!("[RED] DM_MSL_DIR not set and DM_ROMFS has no gl/gl_shaders.tsv trailer")
            } else if g_capture_compiler.is_null() || !missing {
                log!(
                    "[RED] cannot open %s (run dm/gfx/tools/gl_shaders.py first)",
                    path.as_ptr()
                )
            }
            return;
        }
        f = if len == 0 {
            fopen(c"/dev/null".as_ptr(), c"r".as_ptr())
        } else {
            fmemopen(buf, len, c"r".as_ptr())
        };
        if f.is_null() {
            free(buf);
            log!("[RED] cannot read the shader table of the RomFS trailer");
            return;
        }
    }
    let ok = feo_gl_shader_table(f, &raw mut g_sh, &raw mut g_nsh);
    if ferror(f) != 0 {
        log!(
            "[RED] failed reading %s",
            if trailer {
                c"gl/gl_shaders.tsv trailer".as_ptr()
            } else {
                path.as_ptr()
            }
        )
    }
    fclose(f);
    free(buf);
    if ok == 0 {
        log!(
            "[RED] GL shader table has an incompatible ABI; rebuild with dm/gfx/tools/gl_shaders.py"
        );
        return;
    }
    if g_nsh > 1 {
        std::slice::from_raw_parts_mut(g_sh, g_nsh as usize)
            .sort_unstable_by(|a, b| a.key[..16].cmp(&b.key[..16]).then(a.frag.cmp(&b.frag)));
    }
    if local {
        snprintf(
            path.as_mut_ptr(),
            path.len(),
            c"%s/gl/gl_shaders.metallib".as_ptr(),
            dir,
        );
        if access(path.as_ptr(), 0) == 0 {
            g_lib = sh_library(path.as_ptr());
            return;
        }
    }
    if let Some(lib) = sh_trailer() {
        g_lib = lib
    } else if local {
        log!("[RED] shader library failed to open %s", path.as_ptr())
    } else {
        log!("[RED] DM_MSL_DIR not set and DM_ROMFS has no gl/gl_shaders.metallib trailer")
    }
}
unsafe fn sh_find(key: &[c_char; 17], frag: i32) -> *const shinfo {
    if g_nsh == 0 {
        return null();
    }
    let shaders = std::slice::from_raw_parts(g_sh, g_nsh as usize);
    shaders
        .binary_search_by(|s| s.key[..16].cmp(&key[..16]).then(s.frag.cmp(&frag)))
        .map_or(null(), |i| g_sh.add(i))
}
unsafe extern "C" fn capture_temp_dir() -> *const c_char {
    send!(NSTemporaryDirectory(),c"fileSystemRepresentation";*const c_char)
}
unsafe extern "C" fn capture_load(
    table: *const c_char,
    library: *const c_char,
    key: *const c_char,
    frag: i32,
) -> Id {
    let _pool = Pool::new();
    let f = fopen(table, c"r".as_ptr());
    if f.is_null() {
        return null_mut();
    }
    let mut info: shinfo = zeroed();
    let ok = feo_gl_shader_capture(f, &mut info);
    fclose(f);
    if ok == 0 {
        return null_mut();
    }
    if info.frag == frag && CStr::from_ptr(info.key.as_ptr()) == CStr::from_ptr(key) {
        let lib = Owned(sh_library(library));
        let mut no_depth = null_mut();
        let function = sh_function(lib.0, &info, &mut no_depth);
        if !function.is_null() {
            let c = zalloc(size_of::<capture_stage>()).cast::<capture_stage>();
            c.write(capture_stage {
                info,
                r#fn: function,
                no_depth,
                next: g_capture_stages,
            });
            g_capture_stages = c;
            return c.cast();
        }
        objc_release(no_depth);
    }
    sh_free(&mut info);
    null_mut()
}
unsafe fn sh_capture(s: *mut shader_t) {
    let args = feo_gl_capture_args {
        directory: g_capture_dir,
        compiler: if (*s).r#fn.is_null() {
            g_capture_compiler
        } else {
            null()
        },
        head: g_capture_stages,
        temp_dir: capture_temp_dir,
        load: capture_load,
    };
    let c = feo_gl_capture(args, (*s).key.as_ptr(), (*s).src, (*s).len, (*s).r#type)
        .cast::<capture_stage>();
    if !c.is_null() {
        (*s).si = &raw const (*c).info;
        store(&raw mut (*s).r#fn, (*c).r#fn);
        store(&raw mut (*s).no_depth, (*c).no_depth)
    }
}
unsafe fn new_sp() -> u32 {
    name_new(
        (&raw mut g_sps).cast(),
        &raw mut g_nsps,
        &raw mut g_capsps,
        size_of::<sp_t>(),
    )
}
unsafe extern "C" fn h_glCreateShader(kind: u32) -> u32 {
    let n = new_sp();
    (*shader_of(n)).r#type = kind;
    n
}
unsafe extern "C" fn h_glCreateProgram() -> u32 {
    let n = new_sp();
    (*sp_of(n)).is_prog = 1;
    n
}
unsafe extern "C" fn h_glIsProgram(pr: u32) -> u32 {
    u32::from(!prog_of(pr).is_null())
}
unsafe fn gl_program_view(p: *mut prog_t) -> feo_gl_program_view {
    feo_gl_program_view {
        stages: (*p).si,
        u: (*p).u,
        blocks: (*p).blk,
        members: (*p).bm,
        bindings: (*p).bind,
        map: (*p).amap.as_mut_ptr(),
        log: (*p).validation_log.as_ptr(),
        nu: (*p).nu,
        nb: (*p).nblk,
        nm: (*p).nbm,
        nbind: (*p).nbind,
        linked: (*p).linked,
        validated: (*p).validated,
        deleted: (*p).deleted,
        attached: [(*p).vs, (*p).fs, (*p).other],
    }
}
unsafe extern "C" fn gl_program_encoder(context: Id, st: usize, slot: i32) -> i32 {
    let p = context.cast::<prog_t>();
    let encoder =
        send!((*p).r#fn[st],c"newArgumentEncoderWithBufferIndex:",usize=>slot as usize;Id);
    take(&raw mut (*p).ae[st], encoder);
    i32::from(
        send!(encoder,c"encodedLength";usize) != 0 && send!(encoder,c"alignment";usize) <= 256,
    )
}
unsafe extern "C" fn h_glShaderSource(
    sh: u32,
    count: i32,
    strings: *const *const c_char,
    lengths: *const i32,
) {
    if !sp_check(sh, false) {
        return;
    }
    if count < 0 {
        gl_error(GL_INVALID_VALUE);
        return;
    }
    let s = shader_of(sh);
    let data = feo_gl_program_source(count, strings, lengths, &raw mut (*s).len, zalloc);
    if data.is_null() {
        gl_error(GL_OUT_OF_MEMORY);
        return;
    }
    free((*s).src.cast());
    (*s).src = data;
    (*s).compiled = 0;
}
unsafe extern "C" fn h_glShaderBinary(n: i32, _: *const u32, _: u32, _: *const c_void, len: i32) {
    gl_error(if n < 0 || len < 0 {
        GL_INVALID_VALUE
    } else {
        GL_INVALID_ENUM
    })
}
// The compiler is offline and has no state to release in the game process.
unsafe extern "C" fn h_glReleaseShaderCompiler() {}
unsafe extern "C" fn h_glCompileShader(sh: u32) {
    if !sp_check(sh, false) {
        return;
    }
    let s = shader_of(sh);
    if (*s).src.is_null() {
        return;
    }
    g_compiles += 1;
    let mut hash = [0; 32];
    CC_SHA256((*s).src.cast(), (*s).len as u32, hash.as_mut_ptr());
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for (i, &b) in hash[..8].iter().enumerate() {
        (*s).key[i * 2] = HEX[(b >> 4) as usize] as c_char;
        (*s).key[i * 2 + 1] = HEX[(b & 15) as usize] as c_char;
    }
    (*s).key[16] = 0;
    let _pool = Pool::new();
    take(&raw mut (*s).no_depth, null_mut());
    take(&raw mut (*s).r#fn, null_mut());
    let frag = match (*s).r#type {
        GL_VERTEX_SHADER => 0,
        GL_FRAGMENT_SHADER => 1,
        other => {
            (*s).si = null();
            (*s).compiled = 0;
            red!(
                "shader stage %#x (%s) is not implemented",
                other,
                (*s).key.as_ptr()
            );
            return;
        }
    };
    (*s).si = sh_find(&(*s).key, frag);
    if !(*s).si.is_null() && !g_lib.is_null() {
        (*s).r#fn = sh_function(g_lib, (*s).si, &raw mut (*s).no_depth)
    }
    if !g_capture_dir.is_null() {
        sh_capture(s)
    }
    (*s).compiled = i32::from(!(*s).r#fn.is_null());
    if (*s).compiled != 0 {
        olog!("CompileShader %s", (*s).key.as_ptr())
    } else if g_capture_compiler.is_null() {
        static mut MISSING: u32 = 0;
        if MISSING < 50 {
            MISSING += 1;
            log!(
                "[RED] %s shader %s (%zu bytes of GLSL) is not in the library (DM_GL_CAPTURE collects it)",
                if frag == 0 { c"vertex" } else { c"fragment" }.as_ptr(),
                (*s).key.as_ptr(),
                (*s).len
            )
        }
    }
}
unsafe extern "C" fn h_glGetShaderiv(sh: u32, p: u32, v: *mut i32) {
    if !sp_check(sh, false) {
        *v = 0;
        return;
    }
    let s = shader_of(sh);
    if feo_gl_program_shader_query(
        (*s).r#type,
        (*s).len,
        (*s).compiled,
        (*s).deleted,
        i32::from(!g_capture_compiler.is_null()),
        p,
        v,
    ) == 0
    {
        red!("glGetShaderiv(%#x) not implemented", p)
    }
}
unsafe extern "C" fn h_glGetShaderInfoLog(_: u32, size: i32, len: *mut i32, out: *mut c_char) {
    feo_gl_program_text(null(), size.max(0), len, out);
}
unsafe extern "C" fn h_glGetShaderSource(sh: u32, size: i32, len: *mut i32, out: *mut c_char) {
    if sp_check(sh, false) {
        check_status(feo_gl_program_text((*shader_of(sh)).src, size, len, out))
    }
}
unsafe extern "C" fn shader_free(sh: u32) {
    let s = shader_of(sh);
    free((*s).src.cast());
    objc_release((*s).r#fn);
    objc_release((*s).no_depth);
    free(g_sps.add(sh as usize).replace(null_mut()).cast())
}
unsafe fn gl_objects() -> feo_gl_objects {
    feo_gl_objects {
        entries: g_sps,
        count: g_nsps,
        verbose: g_log,
        free_shader: shader_free,
        free_program: prog_free,
        is_current: program_current,
    }
}
#[track_caller]
unsafe fn check_status(e: u32) {
    if e != 0 {
        gl_error(e)
    }
}
unsafe extern "C" fn h_glDeleteShader(sh: u32) {
    check_status(feo_gl_delete_shader(gl_objects(), sh))
}
unsafe extern "C" fn h_glAttachShader(pr: u32, sh: u32) {
    check_status(feo_gl_shader_attachment(gl_objects(), pr, sh, 1))
}
unsafe extern "C" fn h_glDetachShader(pr: u32, sh: u32) {
    check_status(feo_gl_shader_attachment(gl_objects(), pr, sh, 0))
}
unsafe fn prog_clear(p: *mut prog_t) {
    for i in 0..(*p).nu as usize {
        free((*(*p).u.add(i)).array_units.cast())
    }
    for i in 0..(*p).npc as usize {
        objc_release((*(*p).pc.add(i)).pso)
    }
    (*p).validated = 0;
    (*p).validation_log[0] = 0;
    free((*p).pc.cast());
    (*p).pc = null_mut();
    (*p).npc = 0;
    (*p).cappc = 0;
    free((*p).u.cast());
    (*p).u = null_mut();
    (*p).nu = 0;
    free((*p).blk.cast());
    (*p).blk = null_mut();
    (*p).nblk = 0;
    free((*p).bm.cast());
    (*p).bm = null_mut();
    (*p).nbm = 0;
    for st in 0..2 {
        free((*p).ub[st].cast());
        (*p).ub[st] = null_mut();
        take(&raw mut (*p).r#fn[st], null_mut());
        take(&raw mut (*p).ae[st], null_mut());
        take(&raw mut (*p).ub_buf[st], null_mut());
        (*p).ub_serial[st] = 0;
        (*p).ub_written_gen[st] = 0;
    }
    take(&raw mut (*p).no_depth, null_mut());
    (*p).linked = 0;
}
unsafe extern "C" fn h_glLinkProgram(pr: u32) {
    static mut SERIAL: u32 = 0;
    static mut NO_FRAGMENT: shinfo = shinfo {
        key: [110, 111, 110, 101, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        frag: 1,
        ub_slot: -1,
        arg_slot: -1,
        ..unsafe { zeroed() }
    };
    if !sp_check(pr, true) {
        return;
    }
    let p = prog_of(pr);
    prog_clear(p);
    if (*p).other != 0 {
        let s = shader_of((*p).other);
        red!(
            "program %u: unsupported shader stage %#x attached, its draws are skipped",
            pr,
            if s.is_null() { 0 } else { (*s).r#type }
        );
        return;
    }
    let vs = shader_of((*p).vs);
    let fs = shader_of((*p).fs);
    if vs.is_null() || (*vs).r#fn.is_null() || (!fs.is_null() && (*fs).r#fn.is_null()) {
        red!(
            "program %u: a shader is missing from the library, its draws are skipped",
            pr
        );
        return;
    }
    (*p).si[0] = (*vs).si;
    (*p).si[1] = if fs.is_null() {
        &raw const NO_FRAGMENT
    } else {
        (*fs).si
    };
    store(&raw mut (*p).r#fn[0], (*vs).r#fn);
    if !fs.is_null() {
        store(&raw mut (*p).r#fn[1], (*fs).r#fn);
        store(&raw mut (*p).no_depth, (*fs).no_depth)
    }
    let mut view = gl_program_view(p);
    let mut why = null();
    let result = feo_gl_program_build(
        &mut view,
        (*p).ub.as_mut_ptr(),
        p.cast(),
        gl_program_encoder,
        zalloc,
        &mut why,
    );
    (*p).u = view.u;
    (*p).nu = view.nu;
    (*p).blk = view.blocks;
    (*p).nblk = view.nb;
    (*p).bm = view.members;
    (*p).nbm = view.nm;
    match result {
        1 => {
            red!("shader %s: invalid argument buffer layout", why);
            return;
        }
        2 => {
            red!("shader %s: invalid uniform buffer size", why);
            return;
        }
        3 => {
            red!("uniform block %s: conflicting bindings across stages", why);
            return;
        }
        _ => {}
    }
    SERIAL = SERIAL.wrapping_add(1);
    (*p).serial = SERIAL;
    (*p).ub_gen[0] += 1;
    (*p).ub_gen[1] += 1;
    (*p).linked = 1;
    olog!(
        "LinkProgram %u: vs %s fs %s, %d uniforms",
        pr,
        (*vs).key.as_ptr(),
        (*(*p).si[1]).key.as_ptr(),
        (*p).nu
    );
}
unsafe extern "C" fn h_glBindAttribLocation(pr: u32, index: u32, name: *const c_char) {
    if !sp_check(pr, true) {
        return;
    }
    let p = prog_of(pr);
    check_status(feo_gl_program_bind(
        &raw mut (*p).bind,
        &raw mut (*p).nbind,
        &raw mut (*p).capbind,
        index,
        name,
    ))
}
unsafe extern "C" fn h_glValidateProgram(pr: u32) {
    if !sp_check(pr, true) {
        return;
    }
    let p = prog_of(pr);
    let why = feo_gl_program_validate(gl_program_view(p));
    (*p).validated = i32::from(why.is_null());
    strlcpy(
        (*p).validation_log.as_mut_ptr(),
        if why.is_null() { c"".as_ptr() } else { why },
        160,
    );
}
unsafe extern "C" fn h_glGetProgramiv(pr: u32, param: u32, v: *mut i32) {
    if !sp_check(pr, true) {
        *v = 0;
        return;
    }
    if feo_gl_program_query(
        gl_program_view(prog_of(pr)),
        i32::from(!g_capture_compiler.is_null()),
        param,
        v,
    ) == 0
    {
        red!("glGetProgramiv(%#x) not implemented", param)
    }
}
unsafe extern "C" fn prog_free(pr: u32) {
    let p = prog_of(pr);
    for i in 0..(*p).nbind as usize {
        free((*(*p).bind.add(i)).name.cast())
    }
    free((*p).bind.cast());
    prog_clear(p);
    feo_gl_release_attachments(gl_objects(), pr);
    free(g_sps.add(pr as usize).replace(null_mut()).cast())
}
unsafe extern "C" fn h_glDeleteProgram(pr: u32) {
    check_status(feo_gl_delete_program(gl_objects(), pr))
}
unsafe extern "C" fn h_glUseProgram(pr: u32) {
    check_status(feo_gl_use_program(gl_objects(), &raw mut S.prog, pr))
}
unsafe extern "C" fn h_glGetAttribLocation(pr: u32, name: *const c_char) -> i32 {
    if sp_check(pr, true) {
        feo_gl_program_location(gl_program_view(prog_of(pr)), name)
    } else {
        -1
    }
}
unsafe extern "C" fn h_glGetActiveAttrib(
    pr: u32,
    i: u32,
    size: i32,
    len: *mut i32,
    count: *mut i32,
    kind: *mut u32,
    name: *mut c_char,
) {
    if sp_check(pr, true) {
        check_status(feo_gl_program_attribute(
            gl_program_view(prog_of(pr)),
            i,
            size,
            len,
            count,
            kind,
            name,
            g_tenums.as_ptr(),
        ))
    }
}
unsafe extern "C" fn h_glGetProgramInfoLog(pr: u32, size: i32, len: *mut i32, out: *mut c_char) {
    if !len.is_null() {
        *len = 0
    }
    if sp_check(pr, true) {
        check_status(feo_gl_program_text(
            (*prog_of(pr)).validation_log.as_ptr(),
            size,
            len,
            out,
        ))
    }
}
unsafe fn shaders_teardown() {
    for i in 0..g_nsh as usize {
        sh_free(g_sh.add(i))
    }
    free(g_sh.cast());
    g_sh = null_mut();
    g_nsh = 0;
    while !g_capture_stages.is_null() {
        let c = g_capture_stages;
        g_capture_stages = (*c).next;
        sh_free(&raw mut (*c).info);
        objc_release((*c).r#fn);
        objc_release((*c).no_depth);
        free(c.cast())
    }
    g_capture_dir = null();
    g_capture_compiler = null();
    g_compiles = 0;
}

unsafe fn uniforms(pr: u32) -> feo_gl_uniform_view {
    let p = prog_of(pr);
    if p.is_null() {
        return zeroed();
    }
    feo_gl_uniform_view {
        u: (*p).u,
        blocks: (*p).blk,
        members: (*p).bm,
        types: g_tenums.as_ptr(),
        buffers: (*p).ub,
        generation: (*p).ub_gen.as_mut_ptr(),
        linked: (*p).linked,
        nu: (*p).nu,
        nb: (*p).nblk,
        nm: (*p).nbm,
        size: if (*p).linked != 0 {
            (*p).si.map(|s| (*s).ub_size)
        } else {
            [0; 2]
        },
    }
}
unsafe extern "C" fn h_glGetActiveUniform(
    pr: u32,
    index: u32,
    size: i32,
    len: *mut i32,
    count: *mut i32,
    kind: *mut u32,
    name: *mut c_char,
) {
    feo_gl_uniform_active(uniforms(pr), index, size, len, count, kind, name, 0);
}
unsafe extern "C" fn h_glGetActiveUniformName(
    pr: u32,
    index: u32,
    size: i32,
    len: *mut i32,
    name: *mut c_char,
) {
    if sp_check(pr, true) {
        check_status(feo_gl_uniform_active(
            uniforms(pr),
            index,
            size,
            len,
            null_mut(),
            null_mut(),
            name,
            1,
        ))
    }
}
unsafe extern "C" fn h_glGetUniformIndices(
    pr: u32,
    count: i32,
    names: *const *const c_char,
    indices: *mut u32,
) {
    if sp_check(pr, true) {
        check_status(feo_gl_uniform_indices(uniforms(pr), count, names, indices))
    }
}
unsafe extern "C" fn h_glGetActiveUniformsiv(
    pr: u32,
    n: i32,
    indices: *const u32,
    param: u32,
    out: *mut i32,
) {
    if !sp_check(pr, true) {
        return;
    }
    let e = feo_gl_uniform_properties(uniforms(pr), n, indices, param, out);
    if e == u32::MAX || e == GL_INVALID_ENUM {
        red!("glGetActiveUniformsiv(%#x) not implemented", param)
    }
    if e != u32::MAX {
        check_status(e)
    }
}
unsafe extern "C" fn h_glGetShaderPrecisionFormat(
    _: u32,
    precision: u32,
    range: *mut i32,
    out: *mut i32,
) {
    feo_gl_uniform_precision(precision, range, out)
}
unsafe extern "C" fn h_glGetUniformLocation(pr: u32, name: *const c_char) -> i32 {
    feo_gl_uniform_location(uniforms(pr), name)
}
unsafe extern "C" fn h_glGetUniformBlockIndex(pr: u32, name: *const c_char) -> u32 {
    if sp_check(pr, true) {
        feo_gl_uniform_block_index(uniforms(pr), name)
    } else {
        u32::MAX
    }
}
unsafe extern "C" fn h_glUniformBlockBinding(pr: u32, index: u32, binding: u32) {
    if sp_check(pr, true) {
        check_status(feo_gl_uniform_bind(uniforms(pr), index, binding))
    }
}
unsafe extern "C" fn h_glGetActiveUniformBlockName(
    pr: u32,
    index: u32,
    size: i32,
    len: *mut i32,
    name: *mut c_char,
) {
    if sp_check(pr, true) {
        check_status(feo_gl_uniform_block_name(
            uniforms(pr),
            index,
            size,
            len,
            name,
        ))
    }
}
unsafe extern "C" fn h_glGetActiveUniformBlockiv(pr: u32, index: u32, param: u32, out: *mut i32) {
    if !sp_check(pr, true) {
        return;
    }
    let e = feo_gl_uniform_block_property(uniforms(pr), index, param, out);
    if e == u32::MAX {
        red!("glGetActiveUniformBlockiv(%#x) not implemented", param)
    } else {
        check_status(e)
    }
}

// The advertised ARB compatibility extension tracks names only. The host
// always renders with the current GLSL program.
unsafe extern "C" fn h_glGenProgramsARB(n: i32, out: *mut u32) {
    static mut NEXT: u32 = 1;
    for i in 0..n {
        out.add(i as usize).write(NEXT);
        NEXT = NEXT.wrapping_add(1)
    }
}
unsafe extern "C" fn h_glDeleteProgramsARB(_: i32, _: *const u32) {}
unsafe extern "C" fn h_glBindProgramARB(target: u32, pr: u32) {
    if pr != 0 {
        red!(
            "glBindProgramARB(%#x, %u): ARB assembly programs are not implemented",
            target,
            pr
        )
    }
}
unsafe extern "C" fn h_glProgramStringARB(target: u32, _: u32, len: i32, _: *const c_void) {
    red!(
        "glProgramStringARB(%#x, %d bytes): ARB assembly programs are not implemented",
        target,
        len
    )
}
unsafe extern "C" fn h_glProgramEnvParameter4fvARB(_: u32, _: u32, _: *const f32) {}
unsafe extern "C" fn h_glProgramLocalParameter4fvARB(_: u32, _: u32, _: *const f32) {}
unsafe extern "C" fn h_glGetProgramivARB(_: u32, param: u32, v: *mut i32) {
    *v = i32::from(param == 0x88b6)
}

macro_rules! vector_uniform {
    ($name:ident,$count:expr,$ty:ty,$kind:expr) => {
        unsafe extern "C" fn $name(loc: i32, n: i32, v: *const $ty) {
            feo_gl_uniform_write(uniforms(S.prog), loc, n, v.cast(), $count, $kind, 0, 0, 0);
        }
    };
}
vector_uniform!(h_glUniform1fv, 1, f32, GL_FLOAT);
vector_uniform!(h_glUniform2fv, 2, f32, GL_FLOAT);
vector_uniform!(h_glUniform3fv, 3, f32, GL_FLOAT);
vector_uniform!(h_glUniform4fv, 4, f32, GL_FLOAT);
vector_uniform!(h_glUniform1iv, 1, i32, GL_INT);
vector_uniform!(h_glUniform2iv, 2, i32, GL_INT);
vector_uniform!(h_glUniform3iv, 3, i32, GL_INT);
vector_uniform!(h_glUniform4iv, 4, i32, GL_INT);
vector_uniform!(h_glUniform1uiv, 1, u32, GL_UNSIGNED_INT);
vector_uniform!(h_glUniform2uiv, 2, u32, GL_UNSIGNED_INT);
vector_uniform!(h_glUniform3uiv, 3, u32, GL_UNSIGNED_INT);
vector_uniform!(h_glUniform4uiv, 4, u32, GL_UNSIGNED_INT);
unsafe extern "C" fn h_glUniform1f(loc: i32, x: f32) {
    h_glUniform1fv(loc, 1, &x)
}
unsafe extern "C" fn h_glUniform2f(loc: i32, x: f32, y: f32) {
    h_glUniform2fv(loc, 1, [x, y].as_ptr())
}
unsafe extern "C" fn h_glUniform3f(loc: i32, x: f32, y: f32, z: f32) {
    h_glUniform3fv(loc, 1, [x, y, z].as_ptr())
}
unsafe extern "C" fn h_glUniform4f(loc: i32, x: f32, y: f32, z: f32, w: f32) {
    h_glUniform4fv(loc, 1, [x, y, z, w].as_ptr())
}
unsafe extern "C" fn h_glUniform1i(loc: i32, x: i32) {
    h_glUniform1iv(loc, 1, &x)
}
macro_rules! matrix_uniform {
    ($name:ident,$cols:expr,$rows:expr) => {
        unsafe extern "C" fn $name(loc: i32, n: i32, transpose: u32, v: *const f32) {
            feo_gl_uniform_write(
                uniforms(S.prog),
                loc,
                n,
                v.cast(),
                $cols * $rows,
                GL_FLOAT,
                i32::from(transpose & 255 != 0),
                $cols,
                0,
            );
        }
    };
}
matrix_uniform!(h_glUniformMatrix2fv, 2, 2);
matrix_uniform!(h_glUniformMatrix3fv, 3, 3);
matrix_uniform!(h_glUniformMatrix4fv, 4, 4);
matrix_uniform!(h_glUniformMatrix2x3fv, 2, 3);
matrix_uniform!(h_glUniformMatrix2x4fv, 2, 4);
matrix_uniform!(h_glUniformMatrix3x2fv, 3, 2);
matrix_uniform!(h_glUniformMatrix3x4fv, 3, 4);
matrix_uniform!(h_glUniformMatrix4x2fv, 4, 2);
matrix_uniform!(h_glUniformMatrix4x3fv, 4, 3);
unsafe extern "C" fn h_glProgramUniform1i(pr: u32, loc: i32, v: i32) {
    if sp_check(pr, true) {
        check_status(feo_gl_uniform_write(
            uniforms(pr),
            loc,
            1,
            (&raw const v).cast(),
            1,
            GL_INT,
            0,
            0,
            1,
        ))
    }
}
unsafe extern "C" fn h_glProgramUniform4fv(pr: u32, loc: i32, n: i32, v: *const f32) {
    if sp_check(pr, true) {
        check_status(feo_gl_uniform_write(
            uniforms(pr),
            loc,
            n,
            v.cast(),
            4,
            GL_FLOAT,
            0,
            0,
            1,
        ))
    }
}
unsafe extern "C" fn h_glProgramUniform4f(pr: u32, loc: i32, x: f32, y: f32, z: f32, w: f32) {
    h_glProgramUniform4fv(pr, loc, 1, [x, y, z, w].as_ptr())
}
unsafe extern "C" fn h_glGetUniformfv(pr: u32, loc: i32, v: *mut f32) {
    feo_gl_uniform_read(uniforms(pr), loc, v.cast(), 0)
}
unsafe extern "C" fn h_glGetUniformiv(pr: u32, loc: i32, v: *mut i32) {
    feo_gl_uniform_read(uniforms(pr), loc, v.cast(), 1)
}
unsafe extern "C" fn h_glGetUniformuiv(pr: u32, loc: i32, v: *mut u32) {
    feo_gl_uniform_read(uniforms(pr), loc, v.cast(), 1)
}
