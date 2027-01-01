#!/bin/sh
# Exercise the pin's own replay helpers with synthetic reflection records,
# Metal descriptors and replay epochs. No device, shader or guest is needed.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_m6_feedback.XXXXXXXX")
trap 'rm -r "$work"' EXIT
nvn=engine/dm/gfx/nvn
pin="$nvn/nvn_mtl.m"
cpu=${FEO_CPU:-native}
cat > "$work/pin.m" <<'M'
#import <Metal/Metal.h>
#include <os/lock.h>
#include <stdatomic.h>
#include "nvn_obj.h"
#include "nvn_refl.h"
#define MDIE(...) abort()
#define MLOG(...) ((void)0)
#define RED_ONCE(...) ((void)0)
#define res_add(t) ((void)0)
#define defer_obj_unref(t) ((void)0)
#define defer_obj_release(t) ((void)0)
#define rh_place(d) ((id<MTLTexture>)(d))
static id<MTLDevice> g_dev;
typedef struct {
    nvn_refl rf;
    int16_t lists_nb;
    uint8_t *lists_buf, *tex_idx, *buf_idx, *dsr_idx;
    uint8_t tex_n, buf_n, dsr_n, has_unk_buf, dsr_ubo_bad, fb_texu_ok;
    uint16_t dsr_ubo_mask, fb_texu_mask;
} NvShader;
typedef struct { NvShader *sh[5]; } NvProg;
static os_unfair_lock g_rmu = OS_UNFAIR_LOCK_INIT;
static int g_nsreg = 2, g_sreg_ok[2] = {0,1};
static samp_par g_sreg[2];
static uint64_t g_fb_bar, g_fb_tex_bar, g_sub_serial, g_draw_seq;
static const void *fb_ser_root(uint64_t ser) { return (const void *)(uintptr_t)(ser & 3); }
static const char *config;
#define getenv(name) config
static int g_ks_left;
static int g_queue_origin_ll;
static struct {
    int has_vp; uint8_t vp_sw[1][4]; float vp[1][4];
    p_bind_buf ssbo[6][16]; uint8_t push[2][512];
} S;
static _Atomic int g_big_chunked_n = 1;
static uint64_t promotions[256]; static int np;
static int big_gmem_needs_promote(void) { return S.push[0][0]&1; }
static int big_chunk_mem_for_addr(uint64_t a) { return a%29==17; }
static void big_prepare_addr(uint64_t a, const char *why) { promotions[np++]=a; }
static void big_prepare_gmem(void) { promotions[np++]=UINT64_MAX; }
static void ubo_read(int stage,int reg,int off,int n,uint64_t *addr) {
    *addr = (uint64_t)stage<<48 | (uint64_t)reg<<32 | (uint64_t)off;
}
uint64_t feo_m6fb_ubo_addr(int stage, const nvn_rbind *b) {
    uint64_t a; ubo_read(stage,b->reg,b->off,8,&a); return a;
}
int feo_m6fb_promote(uint64_t addr, const char *why, int query) {
    if (query) return why ? big_chunk_mem_for_addr(addr) : big_gmem_needs_promote();
    if (why) big_prepare_addr(addr,why); else big_prepare_gmem();
    return 0;
}
int take_promotions(uint64_t *out) { int count=np; memcpy(out,promotions,count*8); np=0; return count; }
static int vp_origin_ll(void) { return 0; }
static unsigned channels;
static unsigned mtl_pf_chmask(MTLPixelFormat pf) { return channels; }
static struct { p_set_rt rt; } R;
static struct { int sm_pass; } g_rp;
M
awk '
    /^static os_unfair_lock g_sh_lists_lock =/ ||
    /^static int fb_reach\(/ ||
    /^static inline void samp_lod_clamp\(/ ||
    /^static int sw_tile\(/ ||
    /^static int scr_proof\(/ ||
    /^static char g_ks_key\[/ ||
    /^static (void big_prepare_shader|int big_prog_needs_promote)\(/ { emit=1 }
    /^static ks_tex_ent / { emit=0 }
    /^static (uint64_t ucb_handle_addr|inline void sh_lists)\(/ { print }
    /^static void ks_init\(/ { emit=1 }
    /^typedef struct .* ser, bar, tbar, sub, use, draw;/ { emit=1 }
    /^static int fb_mode\(void\) \{/ { emit=0 }
    /^typedef struct .*MTLTextureType type; NSUInteger w, h, arr, nl;/ { emit=1 }
    /^static inline int fb_live\(/ { print }
    /^static fb_cache_t \*fb_snap_(live|shape)\(/ ||
    /^static uint64_t g_fb_dsplit_ser,/ { emit=1 }
    /^typedef struct .*cfmt\[8\], dfmt, sfmt, samples, tw, th;/ {
        print; print "static fb_pinfo g_pass;"; next
    }
    /^static struct .*fb_pinfo pi;.*g_fb_el/ { emit=1 }
    /^static void fb_pinfo_now\(/ { emit=1 }
    emit { print }
    /^}/ { emit=0 }
' "$pin" >>"$work/pin.m"
cat >>"$work/pin.m" <<'M'
int reference_large(nvn_rbind *b,int n,p_bind_buf *slots,uint8_t *push,int stage) {
    NvShader sh={0}; sh.rf.b=b; sh.rf.nb=n;
    memcpy(S.ssbo[stage],slots,sizeof S.ssbo[0]);
    memcpy(S.push[0],push,sizeof S.push[0]);
    NvProg pr={0}; pr.sh[stage]=&sh;
    int need=big_prog_needs_promote(&pr);
    big_prepare_shader(&sh,stage); free(sh.lists_buf);
    return need;
}
const struct {
    fb_cache_t *slots; uint64_t *use, *bar, *tex_bar, *sub, *draw, *split, *split_sub; const void **root;
} feo_m6fb_cache={g_fbc,&g_fbc_use,&g_fb_bar,&g_fb_tex_bar,&g_sub_serial,&g_draw_seq,&g_fb_dsplit_ser,&g_fb_dsplit_sub,&g_fb_dsplit_root};
void feo_m6fb_exhausted(void) {}
int feo_m6fb_allocate(fb_cache_t *e, MTLTextureDescriptor *d) {
    if (d.usage != (MTLTextureUsageShaderRead|MTLTextureUsagePixelFormatView) || d.storageMode != MTLStorageModePrivate) abort();
    e->snap=(id<MTLTexture>)d; return 1;
}
void reference_lists(nvn_rbind *b, int n, int dyn, uint16_t *meta, uint8_t *idx) {
    NvShader sh = {0};
    sh.rf.b = b; sh.rf.nb = n; sh.rf.dyn = dyn;
    sh_lists_make(&sh);
    uint16_t fields[] = {sh.tex_n, sh.buf_n, sh.dsr_n, sh.has_unk_buf, sh.dsr_ubo_mask,
        sh.fb_texu_mask, sh.dsr_ubo_bad, sh.fb_texu_ok, sh.lists_nb};
    memcpy(meta, fields, sizeof fields);
    if (sh.lists_buf) memcpy(idx, sh.lists_buf, sh.tex_n + sh.buf_n + sh.dsr_n);
    free(sh.lists_buf);
}
int reference_reach(samp_par *p, int n, int *out) {
    NvShader sh = {0}; nvn_rbind b = {.kind=NVN_RB_SAMPT};
    sh.rf.b = &b; sh.rf.nb = 1; g_sreg[1] = *p;
    return fb_reach(&sh, 0, 1, n, out, out+1, out+2);
}
int reference_swizzle(MTLTextureSwizzleChannels sw, unsigned has) {
    @autoreleasepool {
        MTLTextureDescriptor *d = [MTLTextureDescriptor new];
        d.swizzle = sw; channels = has;
        return sw_tile((id<MTLTexture>)d);
    }
}
int reference_projective(uint32_t mask, int loc, uint8_t *sw, float *vp, int active, int w, int h) {
    NvShader vs = {0}; vs.rf.scr_locn = mask;
    NvProg pr = {.sh = {&vs}};
    S.has_vp = active; memcpy(S.vp_sw, sw, 4); memcpy(S.vp, vp, 16);
    return scr_proof(&pr,loc,w,h);
}
int reference_capture(const char *spec, uint32_t *format, char *key, char *dir) {
    config = spec; ks_init(); *format = g_ks_fmt;
    strcpy(key,g_ks_key); strcpy(dir,g_ks_dir); return g_ks_left;
}
uint64_t reference_key(void *vs, void *fs, const p_set_rt *rt) {
    R.rt = *rt; NvProg pr = {.sh={vs,fs}}; return fb_early_keyof(&pr);
}
int reference_prediction(void *entry, uint64_t key, const fb_pinfo *info, int merged, int learn) {
    __typeof__(g_fb_el[0]) *row = &g_fb_el[key & 63];
    memcpy(row,entry,sizeof *row);
    g_draw_seq=1; g_fb_early_seq=1; g_fb_learn_seq=learn; g_fb_early_key=key;
    g_pass=*info; g_rp.sm_pass=merged;
    int ok = fb_early_after();
    memcpy(entry,row,sizeof *row); return ok;
}
// Seed all eight entries with borrowed Metal descriptors. No allocation on
// a graphics device is involved, including the reallocation case.
int reference_cache(const uint64_t *rows, uint64_t ser, uintptr_t root, int lv, int sl, int flags) {
    @autoreleasepool {
        fb_shape_t k = {MTLPixelFormatRGBA8Unorm, MTLTextureType2D, 8, 8, 1, 1};
        g_fb_bar=4; g_fb_tex_bar=3; g_sub_serial=2; g_draw_seq=7;
        for (int i=0; i<8; i++,rows+=9) {
            fb_cache_t *e=&g_fbc[i];
            e->ser=rows[0]; e->bar=rows[1]; e->tbar=rows[2]; e->sub=rows[3];
            e->draw=rows[4]; e->use=rows[5]; e->root=(const void *)(uintptr_t)rows[6];
            e->lv=rows[7]&1; e->sl=rows[7]>>1;
            e->snap=nil;
            if (rows[8]) {
                MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:k.pf
                    width:rows[8]==1 ? 8 : 4 height:8 mipmapped:NO];
                e->snap=(id<MTLTexture>)d;
            }
        }
        if (flags&16) return 0;
        if (flags&8) {
            fb_snap_invalidate(ser); int invalid = 0;
            for (int i=0;i<8;i++) if (g_fbc[i].tbar==UINT64_MAX && g_fbc[i].bar==UINT64_MAX) invalid |= 1<<i;
            return invalid;
        }
        int fresh=0;
        fb_cache_t *chosen=(flags&4) ? fb_snap_live(ser,(const void *)root,lv,sl,&k) :
            fb_snap_shape(ser,(const void *)root,lv,sl,&k,flags&1,flags&2,&fresh);
        return chosen ? (int)(chosen-g_fbc)+fresh*8 : -1;
    }
}
M
xcrun clang -fobjc-arc -fblocks -O2 -mcpu="$cpu" -I"$nvn" -I"$nvn/include" -c "$work/pin.m" -o "$work/pin.o"
cp native/metal_m6_feedback.rs "$work/check.rs"
cat >> "$work/check.rs" <<'RS'
#[cfg(test)]
mod pin {
    use super::*;
    unsafe extern "C" {
        fn reference_large(b:*const Binding,n:i32,slots:*const Buffer,push:*const u8,stage:i32)->i32;
        fn take_promotions(out:*mut u64)->i32;
        fn reference_lists(b:*const Binding,n:i32,dynamic:i32,meta:*mut u16,idx:*mut u8);
        fn reference_reach(p:*const Sampler,n:i32,out:*mut i32)->i32;
        fn reference_capture(s:Text,format:*mut u32,key:*mut u8,directory:*mut u8)->i32;
        fn reference_swizzle(sw:Swizzle,present:u32)->i32;
        fn reference_projective(mask:u32,loc:i32,sw:*const u8,vp:*const f32,active:i32,w:i32,h:i32)->i32;
        fn reference_prediction(row:*mut Prediction,key:u64,info:*const Info,merged:i32,learn:i32)->i32;
        fn reference_key(vs:Id,fs:Id,rt:*const Targets)->u64;
        fn reference_cache(rows:*const [u64;9],ser:u64,root:Id,lv:i32,sl:i32,flags:i32)->i32;
    }
    struct Rng(u64);
    impl Rng {
        fn n(&mut self,limit:u64)->u64 {
            self.0=self.0.wrapping_mul(6364136223846793005).wrapping_add(1);
            (self.0>>17)%limit
        }
    }
    #[test]
    fn chunked_pools() {
        let mut rng=Rng(31);
        for i in 0..512 {
            let mut b:[Binding;128]=unsafe{core::mem::zeroed()};
            let mut idx=Vec::new();
            for (index,e) in b.iter_mut().enumerate(){
                e.kind=[GMEM,SBUFP,SBUFU,SBUFQ,CBUF,TEX][rng.n(6) as usize];
                e.reg=rng.n(24) as u16; e.off=rng.n(534) as u16;
                if e.kind!=TEX{idx.push(index as u8);}
            }
            let slots:[Buffer;16]=core::array::from_fn(|_|Buffer{
                stage:i%5,index:0,address:rng.n(65536),size:rng.n(2),
            });
            let push:[u8;512]=core::array::from_fn(|_|rng.n(256) as u8);
            let mut expected=[0;256];
            let mut actual=[0;256];
            unsafe {
                let need=reference_large(b.as_ptr(),128,slots.as_ptr(),push.as_ptr(),i%5);
                let count=take_promotions(expected.as_mut_ptr());
                for query in [1,0] {
                    let result=feo_m6fb_large(i%5,query,b.as_ptr(),idx.as_ptr(),idx.len() as u8,
                        slots.as_ptr(),push.as_ptr(),push.len());
                    assert_eq!(result,need*query);
                }
                assert_eq!(count,take_promotions(actual.as_mut_ptr()));
                assert_eq!(expected,actual);
            }
        }
    }
    #[test]
    fn reflection() {
        let mut rng=Rng(17);
        let mut old=ptr::null_mut();
        for i in 0..1024 {
            let mut b:[Binding;255]=unsafe{core::mem::zeroed()};
            for e in &mut b {
                e.kind=rng.n(49) as u8; e.reg=rng.n(24) as u16;
                e.soff=rng.n(4) as u16;
                e.sreg=if rng.n(5)==0 {255} else {rng.n(24) as u8};
            }
            let n=i%256;
            let mut meta=[0;9];
            let mut indices=[0;765];
            let mut lists=Lists::default();
            unsafe {
                reference_lists(b.as_ptr(),n,i/512,meta.as_mut_ptr(),indices.as_mut_ptr());
                assert_eq!(feo_m6fb_lists(b.as_ptr(),n,i/512,old,&mut lists),1);
                old=lists.data.cast();
                assert_eq!(meta,[lists.tex as u16,lists.buf as u16,lists.dsr as u16,lists.unknown as u16,
                    lists.dsr_mask,lists.fb_mask,lists.dsr_bad as u16,lists.fb_ok as u16,n as u16+1]);
                let len=meta[..3].iter().sum::<u16>() as usize;
                assert_eq!(items(lists.data,len),&indices[..len]);
            }
        }
        unsafe{free(old)}
    }
    #[test]
    fn sampling() {
        let mut rng=Rng(29);
        for i in 0..4096 {
            let mut value=||match rng.n(32) {
                0=>f32::NAN,1=>f32::INFINITY,2=>f32::NEG_INFINITY,_=>rng.n(112) as f32*0.25-6.,
            };
            let sampler=Sampler{min:(i%6) as u8,low:value(),high:value(),..Default::default()};
            let n=(i/6)%21;
            let mut levels=[-1;3];
            let ok=unsafe{reference_reach(&sampler,n,levels.as_mut_ptr())};
            assert_eq!(reach(&sampler,n),(ok!=0).then_some(levels));
            let sw=Swizzle(core::array::from_fn(|j|if rng.n(2)==0{2+j as u8}else{rng.n(6) as u8}));
            let has=rng.n(16) as u32;
            assert_eq!(feo_m6fb_swizzle(sw,has),unsafe{reference_swizzle(sw,has)});
            let (mask,location)=(rng.n(1<<32) as u32,rng.n(36) as i32-2);
            let swizzle=[0,0,0,(rng.n(5)==0) as u8];
            let viewport=[0.,0.,640.,if rng.n(3)==0{479.5}else{480.}];
            assert_eq!(feo_m6fb_projective(mask,location,&swizzle,&viewport,i&1,640,480),
                unsafe{reference_projective(mask,location,swizzle.as_ptr(),viewport.as_ptr(),i&1,640,480)});
        }
    }
    #[test]
    fn configuration() {
        use std::ffi::CString;
        for i in 0..512 {
            let spec=CString::new(format!("{}:{}:{}:fixture{}","a".repeat(i%31+1),
                ["0","077","0xFA","-1","","23","8z","256"][i%8],i as i32%17-5,i)).unwrap();
            let mut capture=Capture::new();
            let mut key=[0;24]; let mut dir=[0;512]; let mut format=0;
            let count=unsafe{reference_capture(spec.as_ptr(),&mut format,key.as_mut_ptr(),dir.as_mut_ptr())};
            assert_eq!(capture.parse(spec.as_bytes()).unwrap(),count);
            assert_eq!((capture.format,capture.key,capture.directory),(format,key,dir));
        }
    }
    #[test]
    fn learned_pass() {
        let mut rng=Rng(1234);
        for i in 0..1024 {
            let textures:[Texture;9]=core::array::from_fn(|_|Texture{serial:rng.n(65536),data:[MaybeUninit::uninit();120]});
            let mut rt:Targets=unsafe{core::mem::zeroed()};
            rt.n=i%9;
            for (k,texture) in textures.iter().enumerate().take(8) {
                if rng.n(5)!=0{rt.colors[k]=texture;}
                rt.active[k]=rng.n(2) as u8;
                rt.views[k].flags=rng.n(64) as u8;
                rt.views[k].base=rng.n(24) as u8;
            }
            if i%2!=0{rt.depth=&textures[8];}
            let (vs,fs)=(rng.n(65536) as Id,rng.n(65536) as Id);
            let key=unsafe{reference_key(vs,fs,&rt)};
            assert_eq!(unsafe{early_key(vs,fs,&rt)},key);
            let now=Info{width:rng.n(4096) as u32,height:720,samples:1,..Default::default()};
            let mut row=Prediction{key:if i%7==0{1}else{key},info:now,ok:1,fails:(i%256) as u8};
            if i%3==0 {row.info.stencil=253;}
            let mut expected=Prediction{..row};
            let merged=i%5==0;
            let learn=i%2==0;
            let result=unsafe{reference_prediction(&mut expected,key,&now,merged.into(),learn.into())};
            let ok=if learn{row.learn(key,now,merged);true}else{row.verify(key,now,merged)};
            assert_eq!(i32::from(ok),result);
            assert_eq!((row.key,row.ok,row.fails),(expected.key,expected.ok,expected.fails));
            assert!(row.info==expected.info);
        }
    }
    #[test]
    fn snapshots() {
        let mut rng=Rng(1121);
        let epoch=Epoch{bar:4,tex_bar:3,submission:2,draw:7};
        for i in 0..8192 {
            let mut cache:[Entry;8]=unsafe{core::mem::zeroed()};
            let mut rows=[[0;9];8];
            for (e,row) in cache.iter_mut().zip(&mut rows) {
                e.serial=rng.n(7); e.bar=rng.n(2)+3; e.tex_bar=rng.n(2)+2; e.submission=rng.n(2)+1;
                e.draw=if i%127==0{7}else{rng.n(8)}; e.last_use=rng.n(100); e.root=rng.n(4) as Id;
                e.level=rng.n(2) as i32; e.layer=rng.n(2) as i32;
                e.snapshot=rng.n(3) as Id;
                *row=[e.serial,e.bar,e.tex_bar,e.submission,e.draw,e.last_use,e.root as u64,
                    e.level as u64 + 2*e.layer as u64,e.snapshot as u64];
            }
            let key=Key{serial:rng.n(7)+1,root:rng.n(4) as Id,level:rng.n(2) as i32,layer:rng.n(2) as i32};
            let flags=i%16;
            let expected=unsafe{reference_cache(rows.as_ptr(),key.serial,key.root,key.level,key.layer,flags)};
            let result=if flags&8!=0{
                let mut split=0;
                let mut root=ptr::null_mut();
                invalidate(&mut cache,&mut split,0,&mut root,2,key.serial,||(key.serial&3) as Id);
                cache.iter().enumerate().fold(0,|x,(slot,e)|x|((e.tex_bar==u64::MAX&&e.bar==u64::MAX) as i32)<<slot)
            }else{
                match select(&mut cache,&epoch,&key,flags&1!=0,flags&2!=0,flags&4!=0,|e|e.snapshot as usize==1){
                    Selection::Reuse(k)=>k as i32,Selection::Copy(k,_)=>k as i32+8,_=>-1,
                }
            };
            assert_eq!(result,expected,"case {i}");
            if flags&8==0 {
                let shape=Shape{format:70,ty:2,width:8,height:8,layers:1,levels:1};
                let mut fresh=0;
                unsafe {
                    reference_cache(rows.as_ptr(),key.serial,key.root,key.level,key.layer,16);
                    let out=if flags&4!=0{ptr::null_mut()}else{&mut fresh};
                    let entry=fb_snap_shape(key.serial,key.root,key.level,key.layer,&shape,flags&1,flags&2,out);
                    let selected=if entry.is_null(){-1}else{
                        assert!(shape.matches((*entry).snapshot));
                        assert_eq!((*entry).draw,7);
                        entry.offset_from(feo_m6fb_cache.slots) as i32+fresh*8
                    };
                    assert_eq!(selected,expected,"Metal descriptor case {i}");
                }
            }
        }
    }
}
RS
rustc "$@" --edition 2024 -O --test -Dwarnings -Ctarget-cpu="$cpu" "$work/check.rs" \
    -Clink-arg="$work/pin.o" -lframework=Metal -lframework=Foundation -o "$work/check"
"$work/check" --test-threads=1
