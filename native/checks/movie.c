// Synthetic SDK clients and codec backends. No media or hardware access.
#define DM_LOG_IMPL
#define DM_ARM32_IMPL
#include "hle.h"
#include "hle_movie_avc.h"
#include "hle_movie_vt.h"
#include "hle_movie_yuv.h"
#include "vpx/vp8dx.h"
#include <assert.h>
#include <pthread.h>
#include <stdatomic.h>
#include <time.h>

#ifdef RUST
extern const hle_force_ent feo_movie_services[26];
static void *lookup(const char *name, const char *why) {
    for (int i = 0; i < 26; ++i) {
        const hle_force_ent *e = &feo_movie_services[i];
        if (!strcmp(e->name, name)) {
            assert(!strcmp(e->why, why) && e->fn && !e->to);
            return e->fn;
        }
    }
    abort();
}
#include "calls.h"
void dm_movie_stop_all(void);
void dm_movie_teardown_post(void);
#else
#undef HLE_FORCE
#define HLE_FORCE(name, why, ret, handler, ...) static ret handler(__VA_ARGS__)
#include "hle_movie.c"
#endif
#include "client.h"

_Static_assert(sizeof(module_t)==2616 && offsetof(module_t,base)==24 && offsetof(module_t,size)==32, "module");
_Static_assert(offsetof(module_t,ro_off)==72 && offsetof(module_t,data_off)==80, "segments");
_Static_assert(offsetof(module_t,movie_native_color_keys)==2268, "color key");
_Static_assert(sizeof(vpx_codec_ctx_t)==56 && _Alignof(vpx_codec_ctx_t)==8 && VPX_IMG_FMT_I420==258, "VPx");
_Static_assert(offsetof(arm32_ctx_t,r)==0, "ARM register file");

static pthread_t events;
static void (*process_events)(void *);
static void *event_body(void *arg) { process_events(arg); return NULL; }
void *dm_guest_thread_spawn(void (*fn)(void *), void *arg, int prio, size_t stack) {
    assert(!events && prio == 16 && stack == 65536);
    process_events = fn;
    assert(!pthread_create(&events, NULL, event_body, arg));
    return calloc(1, 64);
}
static void teardown(void) {
    dm_movie_stop_all();
    if (events) assert(!pthread_join(events, NULL));
    events = NULL;
    dm_movie_teardown_post();
}
static module_t modules[2];
module_t *g_mod = modules;
int g_nmod = 2;
module_t *module_of(const void *p) { return &modules[1]; }
__thread _Atomic int dm_host_work;
void dm_host_lock(pthread_mutex_t *mu) { assert(!pthread_mutex_lock(mu)); }
void dm_thread_native_wait(int active) {}
void dm_host_helper_qos(qos_class_t q) { assert(q == QOS_CLASS_USER_INITIATED); }
void dm_log(const char *s, ...) {}
uint64_t now_ns(void) { return clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW); }

static char table[32];
static int deletes, syncs;
static void free_obj(void *obj) { assert(!((void **)obj)[1]); deletes++; }
static void *get_sync(const void *buf) { return &syncs; }
static void mime(void *md, const char *k, const char *s) {
    assert(!strcmp(k,"mime") && (!strcmp(s,"audio/raw") || !strcmp(s,"video/raw")));
}
void *guest_sym(const char *k) {
    if (!strcmp(k, "_ZTVN5movie7DecoderE")) return table;
    if (!strcmp(k, "_ZdlPv")) return free_obj;
    if (strstr(k,"convertMessageToMediaData")) return table;
    if (strstr(k,"SignalEvent")) return mc_signal;
    if (strstr(k,"SetDataAndCapacity")) return mc_set_data;
    if (strstr(k,"SetRange")) return mc_set_range;
    if (strstr(k,"4DataEv")) return mc_get_data;
    if (strstr(k,"CapacityEv")) return mc_cap;
    if (strstr(k,"4SizeEv")) return mc_size;
    if (strstr(k,"SetInt32")) return mc_set_i32;
    if (strstr(k,"SetString")) return mime;
    if (strstr(k,"SetRect")) return mc_set_rect;
    if (strstr(k,"FindInt32")) return mc_find_i32;
    if (strstr(k,"FindBuffer")) return mc_find_buf;
    if (strstr(k,"GetNvnSync")) return get_sync;
    abort();
}

static uint8_t planes[3][16*16];
static vpx_image_t image;
static int vp8, vp9;
vpx_codec_iface_t *vpx_codec_vp8_dx(void) { return (void *)&vp8; }
vpx_codec_iface_t *vpx_codec_vp9_dx(void) { return (void *)&vp9; }
vpx_codec_err_t vpx_codec_dec_init_ver(vpx_codec_ctx_t *ctx, vpx_codec_iface_t *iface,
        const vpx_codec_dec_cfg_t *cfg, vpx_codec_flags_t flags, int version) {
    assert(cfg->w > 0 && cfg->h > 0 && version == VPX_DECODER_ABI_VERSION);
    return VPX_CODEC_OK;
}
vpx_codec_err_t vpx_codec_control_(vpx_codec_ctx_t *ctx, int id, ...) { return VPX_CODEC_OK; }
vpx_codec_err_t vpx_codec_destroy(vpx_codec_ctx_t *ctx) { return VPX_CODEC_OK; }
const char *vpx_codec_error(const vpx_codec_ctx_t *ctx) { return "test"; }
const char *vpx_codec_error_detail(const vpx_codec_ctx_t *ctx) { return NULL; }
const char *vpx_codec_err_to_string(vpx_codec_err_t status) { return "test"; }
const char *vpx_codec_version_str(void) { return "test"; }
vpx_codec_err_t vpx_codec_decode(vpx_codec_ctx_t *ctx, const uint8_t *p, unsigned n, void *user, long deadline) {
    assert(n == 4);
    image = (vpx_image_t){.fmt=VPX_IMG_FMT_I420, .cs=p[0]%3, .range=(p[0]/3)%2, .d_w=16, .d_h=16,
        .planes={planes[0],planes[1],planes[2]}, .stride={16,8,8}};
    for (int i=0; i<3; ++i) memset(planes[i], p[i], sizeof planes[i]);
    return p[3] == 255 ? VPX_CODEC_ERROR : VPX_CODEC_OK;
}
vpx_image_t *vpx_codec_get_frame(vpx_codec_ctx_t *ctx, vpx_codec_iter_t *it) {
    if (*it) return NULL;
    *it = &image; return &image;
}

struct mavc { int rgba, n; int64_t pts[4]; };
mavc *mavc_new(struct movie_vt_control *control) { return calloc(1,sizeof(mavc)); }
void mavc_free(mavc *a) { free(a); }
void mavc_param_sets(mavc *a, const uint8_t *p, size_t n) { assert(n); }
void mavc_avcc(mavc *a, const uint8_t *p, size_t n) { assert(n); }
void mavc_set_rgba(mavc *a) { a->rgba=1; }
void mavc_drop(mavc *a) { a->n=0; }
int mavc_bt709(const mavc *a, int h) { return h%4==0; }
int mavc_ready(const mavc *a) { return a->n >= 2; }
int mavc_decode(mavc *a, const uint8_t *p, int n, int64_t pts) {
    assert(n == 4 && a->n < 4);
    a->pts[a->n++] = pts; return 0;
}
int mavc_take(mavc *a, int flush, uint8_t *dst, int w, int h, int64_t *pts) {
    if (!a->n || (!flush && !mavc_ready(a))) return 0;
    *pts = a->pts[0];
    memmove(a->pts, a->pts+1, --a->n * sizeof *pts);
    int n = a->rgba ? 4*w*h : 3*w*h/2;
    for (int i=0; i<n; i++) dst[i] = (uint8_t)(*pts+i);
    return 1;
}
static int tex_format;
static uint8_t pixels[64*64*4+64];
int nvn_host_write_texture(const void *tex, const void *src, int w, int h, size_t row, int *tw, int *th) {
    assert(tex == pixels);
    if (!src) { *tw=24; *th=24; return tex_format; }
    for (int i=0; i<h; ++i) memcpy(pixels+i*24*4, (const char *)src+i*row, w*4);
    return 0;
}
int nvn_host_signal_sync(void *sync) { assert(sync == &syncs); syncs++; return 0; }
static unsigned digest(void) {
    unsigned sum = 0;
    for (size_t i=0; i<sizeof pixels; i++) sum = sum*31 + pixels[i];
    return sum;
}

// A CPU client can still read an acquired output after a seek. The first
// post-Flush packet primes the mock AVC decoder without producing a frame.
static void held_picture_after_flush(int k) {
    void *obj[2];
    mc_data md={.in={.w=16+2*(k%16),.h=16+2*(k/16)}};
    h_movie_Decoder(obj,1,4,1,0);
    assert(!h_movie_Configure(obj,&md) && !h_movie_Start(obj));
    int idx,left;
    int64_t pts;
    uint32_t flags;
    for (int i=0;i<2;i++) {
        mc_buf in={0};
        assert(!h_movie_AcqIn(obj,&idx,&left) && !h_movie_GetIn(obj,idx,&in));
        memset(in.data,i,4);
        assert(!h_movie_SendIn(obj,idx,0,4,k+i,0));
    }
    int ret=0x100e;
    for (int i=0;i<5000 && ret==0x100e;i++) {
        ret=h_movie_AcqOut(obj,&idx,&pts,&flags,&left);
        if (ret==0x100e) usleep(100);
    }
    assert(!ret && !idx && pts==k && !flags);
    uint8_t before[48*48*3/2], after[sizeof before];
    mc_buf first={before,sizeof before,0}, late={after,sizeof after,0};
    assert(!h_movie_GetOut(obj,0,&first) && first.size==(size_t)md.in.w*md.in.h*3/2);
    assert(!h_movie_Flush(obj));
    mc_buf in={0};
    assert(!h_movie_AcqIn(obj,&idx,&left) && idx==0 && !h_movie_GetIn(obj,idx,&in));
    memset(in.data,2,4);
    assert(!h_movie_SendIn(obj,idx,0,4,k+2,0));
    // Exhaust the other nine inputs. Reacquiring input zero guarantees the
    // worker has completed the priming job, independent of event timing.
    for (int i=1;i<10;i++) assert(!h_movie_AcqIn(obj,&idx,&left) && idx==i);
    ret=0x1011;
    for (int i=0;i<5000 && ret==0x1011;i++) {
        ret=h_movie_AcqIn(obj,&idx,&left);
        if (ret==0x1011) usleep(100);
    }
    assert(!ret && !idx && !left);
    assert(h_movie_AcqOut(obj,&idx,&pts,&flags,&left)==0x100e);
    assert(!h_movie_GetOut(obj,0,&late) && late.size==first.size);
    assert(!memcmp(before,after,first.size));
    printf("held %d %zu\n",k,first.size);
    h_movie_DecD2(obj);
}

static void trial(int k) {
    int ctor=k%6, type=(k/6)%5+1, audio=type>3, old=ctor%3==2;
    int mode=(!old && !audio && (k/30)%2) ? 2 : 1;
    int fmt=audio ? 1 : old ? 3 : mode==2 ? 3 : 4;
    tex_format=k%4<2 ? 0x99 : 0x38;
    mc c={0};
    void *obj=c.self;
    for (int i=0;i<4;i++) c.evs[i]=&c.ev[i];
    switch (ctor) {
        case 0: h_movie_Decoder(obj,type,fmt,mode,k); break;
        case 1: h_movie_Decoder4(obj,type,fmt,mode); break;
        case 2: h_movie_Decoder3(obj,type,fmt); break;
        case 3: h_movie_Decoder_C2(obj,type,fmt,mode,k); break;
        case 4: h_movie_Decoder4_C2(obj,type,fmt,mode); break;
        case 5: h_movie_Decoder3_C2(obj,type,fmt); break;
    }
    assert(c.self[0]==table+16 && c.self[1]);
    assert(!h_movie_RegEv(obj,c.evs));
    if (k&1) c.evs[2]=(void *)1; // unreadable late replacement uses the saved event
    uint8_t asc[5]={0x13,0x10,0x56,0xe5,0x98};
    mc_data data={.in={.w=16+2*(k%9),.h=16+2*(k%5),.rate=24000,.ch=k%8+1,
        .csd={{asc,5,k%2?5:2},{0}}}};
    int size, port, idx, left;
    int64_t pts;
    uint32_t flags;
    assert(!h_movie_Configure(obj,&data));
    assert(!h_movie_OutSize(obj,&size,&port));
    assert(!h_movie_OutFmt(obj,&data));
    assert(!h_movie_BufFmt(obj,-1,&data));
    assert(port==(old?32:mode));
    assert(h_movie_AcqIn(obj,&idx,&left)==0x1011 && idx==-1 && left==0);
    assert(h_movie_AcqIn(obj,NULL,&left)==0x100b);
    assert(h_movie_GetIn(obj,-1,&data)==0x100b);
    assert(h_movie_GetOut(obj,64,&data)==0x100b);
    assert(h_movie_RelOut(obj,-1)==0x100b);
    assert(h_movie_AcqOut(obj,&idx,&pts,&flags,NULL)==0x100b);
    assert(h_movie_OutSize(obj,NULL,NULL)==0x100b);
    assert(h_movie_SendIn(obj,0,1<<22,1,0,0)==0x100b);
    assert(!h_movie_Start(obj));
    if (k%32==0) {
        for (int i=0;i<5000&&!mc_count(&c,0);i++) usleep(100);
        assert(mc_count(&c,0));
    }
    int nin=type==1 && mode==1 ? 10 : 4;
    for (int i=0;i<nin;++i) {
        assert(!h_movie_AcqIn(obj,&idx,&left) && idx==i && left==nin-i-1);
    }
    assert(h_movie_AcqIn(obj,&idx,&left)==0x1011);
    assert(!h_movie_Flush(obj));
    assert(h_movie_AcqIn(obj,&idx,&left)==0x1011);
    int n=audio?0:1+k%3;
    for (int i=0;i<=n;++i) {
        mc_buf b={0};
        assert(!h_movie_GetIn(obj,i,&b) && b.cap==(4<<20) && b.size==b.cap);
        int off=k%29;
        memcpy(b.data+off,(uint8_t[]){k,i+31,k+i+70,0},4);
        assert(!h_movie_SendIn(obj,i,off,i==n?0:4,i==n?-1:k*1000+i*33,i==n?4:0));
    }
    assert(mc_count(&c,2)==1 && h_movie_AcqIn(obj,&idx,&left)==0x1011);
    printf("%d %d %d %d %d %d %d %d\n",k,size,port,data.w,data.h,data.rate,data.ch,data.color);
    for (int i=0;i<=n;i++) {
        int ret=0x100e;
        for (int j=0;j<5000&&ret==0x100e;++j) {
            ret=h_movie_AcqOut(obj,&idx,&pts,&flags,&left);
            if (ret==0x100e) usleep(100);
        }
        assert(!ret && flags==(i==n?4:0));
        memset(pixels,0xa5,sizeof pixels);
        mc_buf out={pixels,mode==2?0:sizeof pixels,123};
        if (mode==1 && !audio) {
            out.cap=(size_t)size-1;
            assert(h_movie_GetOut(obj,idx,&out)==(old?0:0x100b));
            out.cap=sizeof pixels;
        }
        assert(!h_movie_GetOutFmt(obj,idx,&out,&data));
        printf("%lld %u %zu %x %d %d %d %d %d\n",(long long)pts,flags,out.size,digest(),data.color,data.uv,data.right,data.bottom,syncs);
        if (mode!=2 || k%2) {
            assert(!h_movie_RelOut(obj,idx));
            assert(!h_movie_RelOut(obj,idx));
        }
    }
    assert(!h_movie_Flush(obj));
    assert(!h_movie_AcqIn(obj,&idx,&left));
    assert(!h_movie_Stop(obj));
    assert(!h_movie_SendIn(obj,idx,0,0,0,0));
    assert(h_movie_SendIn(obj,idx,0,0,0,0)==0x100b);
    assert(!h_movie_Reset(obj) && !h_movie_LastErr(obj));
    if (k%3==0) h_movie_DecD0(obj);
    else if (k%3==1) h_movie_DecD1(obj);
    else h_movie_DecD2(obj);
    assert(!c.self[1] && h_movie_Start(obj)==0x2002 && h_movie_Stop(obj)==0x2003 && h_movie_Flush(obj)==0x1000);
}

// ARM32 uses a guest stack slot for Find* results. The mock maps function
// addresses to callbacks explicitly, just as the host's ARM bridge does.
int g_is_arm32;
uint8_t *g_guest32_base;
static uint32_t aux=1<<20;
static arm32_ctx_t ctx;
arm32_ctx_t *arm32_thread_ctx(void) { return &ctx; }
uint32_t arm32_alloc_aux(size_t n, size_t align) {
    assert(n==(4<<20) && align==4096);
    assert(aux+n<=17<<20);
    aux+=n;
    return aux-(uint32_t)n;
}
uint32_t arm32_dup_str(const char *s) {
    static int i;
    uint32_t at=0x50000 + (i++%4)*64;
    assert(strlen(s)<64);
    strcpy(arm32_ptr(at),s);
    return at;
}
uint32_t arm32_call(uint32_t f, uint32_t a, uint32_t b, uint32_t c, uint32_t d) {
    void *x=arm32_ptr(a);
    if (f==arm32_addr(mc_signal)) mc_signal(x);
    else if (f==arm32_addr(mc_set_data)) mc_set_data(x, arm32_ptr(b), c);
    else if (f==arm32_addr(mc_set_range)) mc_set_range(x, b, c);
    else if (f==arm32_addr(mc_get_data)) return arm32_addr(mc_get_data(x));
    else if (f==arm32_addr(mc_cap)) return (uint32_t)mc_cap(x);
    else if (f==arm32_addr(mc_size)) return (uint32_t)mc_size(x);
    else if (f==arm32_addr(mc_set_i32)) mc_set_i32(x,arm32_ptr(b),c);
    else if (f==arm32_addr(mime)) mime(x,arm32_ptr(b),arm32_ptr(c));
    else if (f==arm32_addr(mc_find_i32)) {
        assert(c==ctx.r[13]);
        return mc_find_i32(x,arm32_ptr(b),arm32_ptr(c));
    } else if (f==arm32_addr(mc_find_buf)) {
        void *buf=NULL;
        assert(c==ctx.r[13]);
        int found=mc_find_buf(x,arm32_ptr(b),&buf);
        *(uint32_t *)arm32_ptr(c)=arm32_addr(buf);
        return found;
    } else abort();
    return 0;
}
uint32_t arm32_call6(uint32_t f, uint32_t a, uint32_t b, uint32_t l, uint32_t t, uint32_t r, uint32_t h) {
    assert(f==arm32_addr(mc_set_rect));
    mc_set_rect(arm32_ptr(a), arm32_ptr(b), l, t, r, h);
    return 0;
}
static void arm_trials(void) {
    g_is_arm32=1;
    g_guest32_base=calloc(1,17<<20);
    assert(g_guest32_base);
    ctx.r[13]=0x70000;
    uint32_t *obj=arm32_ptr(0x11000), *slots=arm32_ptr(0x12000);
    uint64_t *counts=arm32_ptr(0x13000);
    mc_data *md=arm32_ptr(0x14000);
    mc_buf *buf=arm32_ptr(0x15000);
    uint8_t *asc=arm32_ptr(0x16000);
    memcpy(asc,(uint8_t[]){0x13,0x10,0x56,0xe5,0x98},5);
    for (int i=0; i<4; ++i) slots[i]=arm32_addr(&counts[i]);
    for (int k=0;k<32;++k) {
        int audio=k%2, idx,left,size,port;
        uint32_t flags;
        int64_t pts;
        *md=(mc_data){.in={.w=16+2*(k%8),.h=18,.ch=k%4+1,.rate=24000,.csd={{asc,5,5},{0}}}};
        obj[2]=0xcafef00d;
        h_movie_Decoder4(obj,audio?4:3,audio?1:4,1);
        assert(obj[0]==arm32_addr(table+8) && obj[1]==0x5d000001 && obj[2]==0xcafef00d);
        assert(!h_movie_RegEv(obj,slots));
        assert(!h_movie_Configure(obj,md) && ctx.r[13]==0x70000);
        assert(!h_movie_OutSize(obj,&size,&port) && port==1);
        assert(!h_movie_Start(obj) && !h_movie_AcqIn(obj,&idx,&left));
        assert(!h_movie_GetIn(obj,idx,buf) && buf->cap==(4<<20));
        assert(!h_movie_SendIn(obj,idx,0,0,k,4));
        int ret=0x100e;
        for (int j=0;j<5000&&ret==0x100e;++j) {
            ret=h_movie_AcqOut(obj,&idx,&pts,&flags,&left);
            if (ret==0x100e) usleep(100);
        }
        assert(!ret && flags==4 && pts==k);
        assert(!h_movie_GetOutFmt(obj,idx,buf,md));
        assert(__atomic_load_n(&counts[2],__ATOMIC_SEQ_CST)==k+1);
        printf("arm %d %d %d %d %d %d %zu\n",k,size,md->right,md->bottom,md->ch,md->rate,buf->size);
        h_movie_DecD2(obj);
        assert(!obj[1] && obj[2]==0xcafef00d);
    }
    assert(aux==17<<20);
    teardown();
    free(g_guest32_base);
}

int main(int argc, char **argv) {
    if (argc>1) { arm_trials(); return 0; }
    modules[1].movie_native_color_keys=1;
    for (int k=0; k<256; ++k) trial(k);
    assert(deletes==86);
    for (int k=0;k<256;k++) held_picture_after_flush(k);
    void *obj[2];
    h_movie_Decoder(obj,99,0,1,0);
    assert(!obj[1] && h_movie_Start(obj)==0x2002);
    h_movie_Decoder(obj,1,4,1,0);
    assert(!h_movie_Start(obj)); // Session teardown also destroys a live decoder.
    teardown();
    return 0;
}
