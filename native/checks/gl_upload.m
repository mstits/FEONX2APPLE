// Pending texture memory, Metal write arguments and data are compared byte for
// byte. The mock pixel converter passes through already-converted source rows.
#import <Metal/Metal.h>
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
typedef void buf_t;
#include "types.inc"
static tex_t texture;
static NSObject *metal;
static struct { struct { void *obj; } unpack_buf; int color_table; struct { int color_table; } transfer; } S;
static struct { int bits; } g_pend_clear;
typedef struct {
    int words[256];
    unsigned count;
    size_t len;
    uint8_t bytes[32768];
} Trace;
static Trace reference, staged, *trace;
static uint8_t input[32768];
static int fault, selected;
static int definition_mode;
static unsigned round_id, writes, definitions, pending;
#define LOG(...) do { int items[] = {__VA_ARGS__}; \
    assert(trace->count + sizeof items / sizeof *items <= 256); \
    memcpy(trace->words + trace->count, items, sizeof items); trace->count += sizeof items / sizeof *items; \
} while (0)
#define RED1(...) do { static int once; if (!once) { once = 1; LOG(1); } if (0) printf(__VA_ARGS__); } while (0)
#define GLOG RED1
#define gl_error(e) LOG(2,e)
static void bytes(const void *data, size_t size) {
    assert(data && size <= sizeof trace->bytes - trace->len);
    memcpy(trace->bytes + trace->len, data, size); trace->len += size;
}
static void *zalloc(size_t n) { void *p = calloc(1,n); assert(p); return p; }
static tex_t *tex_of(GLuint name) { return name == 1 ? &texture : NULL; }
static tex_t *bound_tex(GLenum target) { (void)target; return fault == 1 ? NULL : &texture; }
#define tex_image_bound bound_tex
static int tex_make(tex_t *t, int kind) {
    LOG(3,kind);
    if (fault == 2) return 0;
    t->made = 1; t->tex = (id<MTLTexture>)metal; return 1;
}
static void clears_flush(void) { LOG(4); g_pend_clear.bits = 0; }
static void tex_clear_flush(const tex_t *t) { assert(t); LOG(5); }
static void tex_generate_mipmap(tex_t *t) { assert(t); LOG(6); }
static void tex_storage_set(tex_t *t, GLsizei levels, GLenum fmt, int f, GLsizei w, GLsizei h, GLsizei d) {
    assert(t); LOG(7, levels, fmt, f, w, h, d);
}
static void tex_write(tex_t *t, int face, GLint level, uint32_t x, uint32_t y, uint32_t z, uint32_t w, uint32_t h, const void *data, size_t pitch) {
    LOG(8,face,level,x,y,z,w,h,(int)pitch); ++writes;
    bytes(data, pitch * fmt_rows(t->fmt,h));
}
static void tex_image(tex_t *t, GLenum target, GLint level, int internal, int f, uint32_t w, uint32_t h, uint32_t d, void *data, size_t pitch) {
    if (!t) { LOG(12); free(data); return; }
    LOG(9,target,level,internal,f,w,h,d,data != NULL,(int)pitch); ++definitions;
    if (data) { bytes(data, pitch * fmt_rows(f,h) * d); free(data); }
}
static int fmt_pick(GLint internal, GLenum format, GLenum type, int *cv) {
    (void)internal; (void)format; (void)type; *cv = definition_mode; return selected;
}
#define feo_gl_format fmt_pick
static int sub_cv(int f, GLenum format, GLenum type) { (void)f; (void)format; (void)type; return CV_COPY; }
#define feo_gl_sub_format sub_cv
static size_t unpack_layout(uint32_t w, uint32_t h, GLenum format, GLenum type, int f, int cv) {
    (void)format; (void)type; (void)cv; return fmt_pitch(f,w) * fmt_rows(f,h);
}
static int unpack_resolve(const void *p, size_t need, const void **out) {
    LOG(10,(int)need);
    if (fault == 3) { gl_error(GL_INVALID_OPERATION); return 0; }
    *out = S.unpack_buf.obj ? input : p; return 1;
}
static void *pixels_convert(const void *src, uint32_t w, uint32_t h, GLenum fmt, GLenum type, int f, int cv, size_t *pitch) {
    (void)fmt; (void)type; (void)cv;
    *pitch = fmt_pitch(f,w);
    size_t n = *pitch * fmt_rows(f,h); assert(n <= sizeof input);
    void *p = zalloc(n); if (src) memcpy(p,src,n); return p;
}
static GLenum convert_pixel(int f, GLenum fmt, GLenum type, const void *data, uint8_t *one) {
    (void)fmt; (void)type;
    if (fault == 4) return GL_INVALID_ENUM;
    memset(one,0,16);
    if (data) memcpy(one,data,g_fmt[f].bytes);
    return GL_NO_ERROR;
}

#define GLB(name, ret, ...) static ret ref_##name(__VA_ARGS__)
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wsign-compare"
#define unpack_layout(w,h,fmt,ty,f,cv,...) unpack_layout(w,h,fmt,ty,f,cv)
#include "original.inc"
#undef unpack_layout
#pragma clang diagnostic pop
#undef GLB
#define GLB(name, ret, ...) static ret new_##name(__VA_ARGS__)
#define teximg_impl new_teximg
#define tex3d_impl new_tex3d
#define compressed_impl new_compressed
#include "staged.inc"
#undef teximg_impl
#undef tex3d_impl
#undef compressed_impl

static void begin(int v, GLenum target, int f, unsigned depth, unsigned level, unsigned face) {
    trace = v ? &staged : &reference;
    memset(trace,0,sizeof *trace);
    selected = f;
    texture = (tex_t){.target=target,.fmt=f,.levels=5,.defined=31,.w=16,.h=12,.d=depth,
                     .made=round_id%5==0,.slevels=round_id%7==0 ? 3:0,.gen_mip=round_id%4==1};
    if (texture.made) texture.tex = (id<MTLTexture>)metal;
    S.unpack_buf.obj = round_id % 13 == 0 ? input : NULL;
    g_pend_clear.bits = round_id % 2;
    level_t *l = &texture.pend[face][level];
    l->w = umax(1,texture.w >> level); l->h = umax(1,texture.h >> level);
    l->d = target == GL_TEXTURE_3D ? umax(1,depth >> level) : depth;
    l->pitch = fmt_pitch(f,l->w); l->size = l->pitch * fmt_rows(f,l->h) * l->d;
    if (round_id % 3 != 0) { l->data = zalloc(l->size); memset(l->data,0xa9,l->size); }
}
static void finish(int v, unsigned level, unsigned face, const char *label) {
    level_t *l = &texture.pend[face][level];
    LOG(11,texture.made,l->data != NULL);
    if (l->data) {
        if (v && !texture.made) ++pending;
        bytes(l->data,l->size); free(l->data); l->data = NULL;
    }
    if (v && memcmp(&reference,&staged,sizeof staged)) {
        fprintf(stderr,"%s round %u, reference %u words/%zu bytes, staged %u words/%zu bytes\n",
                label,round_id,reference.count,reference.len,staged.count,staged.len);
        abort();
    }
}
static void blocks(unsigned n) {
    unsigned level = n % 4, face = (n / 4) % 6;
    GLenum target = n % 3 == 0 ? GL_TEXTURE_2D_ARRAY : n % 3 == 1 ? GL_TEXTURE_CUBE_MAP_POSITIVE_X + face : GL_TEXTURE_2D;
    if (target == GL_TEXTURE_2D_ARRAY || target == GL_TEXTURE_2D) face = 0;
    int f = n % 2 ? F_BC1 : F_BC3;
    int d = target == GL_TEXTURE_2D_ARRAY ? 3 : 1;
    compressed_args a = {.target=target,.format=GL_COMPRESSED_RGBA_S3TC_DXT1,.level=(int)level,
                         .w=16 >> level,.h=12 >> level,.d=d,.sub=n%11!=0,.dims=d==1?2:3,.data=input};
    switch ((n / 24) % 18) {
        case 0: a.x = 4; a.w = 4; break;
        case 1: a.w = 3; break;
        case 2: a.z = 1; a.d = 1; break;
        case 3: a.w = 0; break;
        case 4: a.level = 16; break;
        case 5: a.border = 1; break;
        case 6: a.dims = 3; break;
        case 7: a.dsa = 1; a.tex_name = 1; break;
        case 8: a.x = 1; a.w--; break;
        case 9: a.y = -1; break;
        case 10: a.data = NULL; break;
        case 11: a.sub = 0; break;
        case 12: a.h = 1; break;
        case 13: a.d = 0; break;
        case 14: a.dsa = 1; break;
    }
    a.size = (int)(fmt_pitch(f,a.w) * fmt_rows(f,a.h) * a.d);
    if (n % 17 == 0) a.size++;
    for (int v = 0; v < 2; ++v) {
        begin(v,target,f,d,level,face);
        if (n % 19 == 0) selected = F_RGBA8;
        if (n % 23 == 0) selected = -1;
        (v ? new_compressed : compressed_impl)(&a);
        finish(v,level,face,"compressed");
    }
}

static void rows(unsigned n) {
    int formats[] = {F_R8,F_RG8,F_RGBA8,F_RGBA16F,F_RGBA32F};
    int f = formats[n % 5], lv = n % 3;
    int x = (n / 3) % 8, y = (n / 7) % 4;
    teximg_args a = {.target=GL_TEXTURE_2D,.level=lv,.x=x,.y=y,.w=1+(int)(n%4),.h=1+(int)(n%3),
                     .pixels=input,.sub=1,.dsa=(n%2),.tex_name=1};
    tex3d_args b = {.target=n%2 ? GL_TEXTURE_3D : GL_TEXTURE_2D_ARRAY,.level=lv,.x=x,.y=y,.z=(int)(n%3),
                    .w=a.w,.h=a.h,.d=1+(int)(n%2),.pixels=input,.sub=1};
    for (int v = 0; v < 2; ++v) {
        begin(v,a.target,f,1,lv,0); (v ? new_teximg : teximg_impl)(&a); finish(v,lv,0,"2D");
    }
    for (int v = 0; v < 2; ++v) {
        begin(v,b.target,f,4,lv,0); (v ? new_tex3d : tex3d_impl)(&b); finish(v,lv,0,"3D");
    }
}

static void clear_storage(unsigned n) {
    GLenum targets[] = {GL_TEXTURE_2D, GL_TEXTURE_3D, GL_TEXTURE_2D_ARRAY, GL_TEXTURE_CUBE_MAP};
    GLenum formats[] = {1,2,3,4,GL_RED,GL_RG,GL_RGB,GL_RGBA,GL_BGRA,GL_LUMINANCE,GL_ALPHA,GL_LUMINANCE_ALPHA,
                        GL_DEPTH_COMPONENT,GL_DEPTH_STENCIL,GL_RGBA8,GL_RG16,GL_RGBA16F};
    GLenum target = targets[n%4];
    int f = (n/4) % F_N, lv = (int)((n/7)%8)-1;
    for (int v = 0; v < 2; ++v) {
        begin(v,target,f,target == GL_TEXTURE_2D_ARRAY || target == GL_TEXTURE_3D ? 3 : 1,0,0);
        (v ? new_glClearTexImage : ref_glClearTexImage)(n%43 ? 1 : 2,lv,GL_RGBA,GL_UNSIGNED_BYTE,n%3 ? input : NULL);
        finish(v,0,0,"clear");
    }
    for (int v = 0; v < 2; ++v) {
        begin(v,target,f,1,0,0);
        int w = n % 37 ? 16 : 0;
        (v ? new_glTextureStorage2D : ref_glTextureStorage2D)(n%41 ? 1 : 2,lv,formats[n%17],w,n%5 ? w : 7);
        finish(v,0,0,"storage");
    }
}
// Exercise full definitions as well as pending patches. The mocked converter
// copies already-converted bytes, including the null data and zero-fill paths.
static void images(unsigned n) {
    static const int formats[] = {F_R8,F_RGBA8,F_RG16F,F_RGBA32F,F_BC1,F_BC3};
    static const int modes[] = {CV_COPY,CV_NONE,CV_INDEX};
    int f = formats[n % 6], lv = (int)(n / 5 % 3);
    const void *pixels = n % 7 ? input : NULL;
    teximg_args a = {.target=GL_TEXTURE_2D,.level=lv,.w=7,.h=5,.ifmt=GL_RGBA8,.format=GL_RGBA,
                     .type=GL_UNSIGNED_BYTE,.pixels=pixels,.tex_name=1,.dsa=n%3==0,.compressed=n%4==0};
    a.size = (int)(fmt_pitch(f,a.w) * fmt_rows(f,a.h)) - (n % 11 == 0);
    tex3d_args b = {.target=n%2 ? GL_TEXTURE_3D : GL_TEXTURE_2D_ARRAY,.level=lv,.ifmt=GL_RGBA8,
                    .w=5,.h=4,.d=3,.format=GL_RGBA,.type=GL_UNSIGNED_BYTE,.pixels=pixels};
    if (n % 17 == 0) b.target = GL_TEXTURE_2D;
    if (n % 29 == 0) b.d = 0;
    for (int v = 0; v < 2; ++v) {
        begin(v,a.target,f,1,lv,0);
        definition_mode = modes[n / 3 % 3];
        (v ? new_teximg : teximg_impl)(&a);
        finish(v,lv,0,"2D definition");
    }
    for (int v = 0; v < 2; ++v) {
        definition_mode = modes[n / 3 % 3];
        begin(v,b.target,f,4,lv,0);
        (v ? new_tex3d : tex3d_impl)(&b);
        finish(v,lv,0,"3D definition");
        definition_mode = CV_COPY;
    }
}

int main(void) {
    @autoreleasepool {
        metal = [NSObject new];
        for (unsigned i = 0; i < sizeof input; ++i) input[i] = (uint8_t)(i*197 + i/107);
        for (round_id = 0; round_id < 8192; ++round_id) {
            fault = round_id % 29;
            blocks(round_id); rows(round_id); clear_storage(round_id);
            images(round_id);
        }
        assert(definitions && writes && pending);
        printf("GL uploads matched %u rounds with %u definitions, %u writes and %u pending allocations\n",
               round_id,definitions/2,writes/2,pending);
    }
}
