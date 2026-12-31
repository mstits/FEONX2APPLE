#!/bin/sh
# Exercise the frame limiter's one-time reflection scan without booting the
# host. Reuse the pinned synthetic module constructors and vary their layouts.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
host=engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# Compile just the pinned reflection scanner and the fixture constructors.
sed -n '/^static struct { int n; .* } fb;/,/^static uint64_t fb_lookup_inline/{ /^static uint64_t fb_lookup_inline/!p; }' \
    "$host/hle_fpslock.c" >"$work/detector.h"
sed -n '/^static void adrp_add(/,/^static void check_frostbite_indirect(/{ /^static void check_frostbite_indirect(/!p; }
    /^static void frostbite_inline_lookup(/,/^}/p' "$host/tests/t_fpslock.c" >"$work/fixtures.h"
cat >"$work/check.c" <<'C'
#define DM_GAME_PROFILE_IMPL
#define DM_LOG_IMPL
#include "hle.h"
#include <assert.h>
#include <stdarg.h>
#include <sys/mman.h>

static module_t module;
module_t *g_mod=&module;
int g_nmod=1;
static char trace[4096], expected_trace[4096];

void dm_log(const char *fmt, ...) {
    size_t n = strlen(trace);
    va_list ap; va_start(ap,fmt);
    int len = vsnprintf(trace+n,sizeof(trace)-n,fmt,ap);
    va_end(ap);
    assert(len>=0 && len+n<sizeof(trace)-1);
}
void compare_log(void){
    if (strcmp(trace,expected_trace)) {
        fprintf(stderr,"Got %s, expected %s\n",trace,expected_trace);
        abort();
    }
}
#include "detector.h"
#include "fixtures.h"

static struct {
    size_t base,size,text,ro,data,file,back;
    int blocked;
} desc;
void *prepare(unsigned n, uintptr_t *out) {
    static uint64_t storage[0x50000/8],instance[16];
    uint8_t *base=(uint8_t*)storage;
    uintptr_t b=(uintptr_t)base;
    uint32_t *t=(uint32_t *)base;
    memset(base,0,sizeof storage);
    memset(&module,0,sizeof module);
    memset(&fb,0,sizeof fb);
    strcpy(module.name,"main");
    module.base=base;
    frostbite(base,(uint8_t*)instance);
    module.data_off=0x40000;
    module.size=sizeof storage;
    module.file_image_len=0x40000;
    if(n%7==0)module.back_off=0x48000;
    int mode=n%32;
    uintptr_t rec=b+0x3008;
    storage[0x40000/8]=rec;
    storage[0x40008/8]=rec;
    uint32_t speed=0x38+(n/32)*4;
    t[0x3130/4]=speed;
    uint64_t reg=0x48000+8*(n/32);
    if (mode<=7) {
        if (mode==1) module.native_fps_blocked=1;
        if (mode==2) module.file_image_len=0x2010;
        if (mode==3) t[0x3130/4]=0;
        if (mode==4) storage[0x3008/8+8]=b+sizeof storage-1;
        if (mode==5) storage[0x3100/8]=b+sizeof storage+1;
        if (mode==6) t[104]=0;
        if (mode==7) t[222]=0;
    } else if (mode<16) {
        frostbite_reg(base,300,reg,mode!=8);
        if (mode==9 || mode==10) frostbite_reg(base,320,reg+(mode==9?8:0),1);
        if (mode==11) t[0x3170/4]=0x2000;
        if (mode==12) t[301]=0;
        if (mode==13 || mode==14) {
            for (int k=0;k<12;k++) {
                adrp_add(t,300+k*30,1,0x40000);
                adrp_add(t,302+k*30,2,0x41000+8*(mode==13?k:1));
            }
        }
    } else {
        memset(t+100,0,5*sizeof *t);
        if(mode<21) {
            adrp_add(t,100,mode==16?0:20,0x40000);
            adrp_add(t,102,1,0x3008);
            t[104]=mode==16?0x94000000:0xaa1403e0;
            t[106]=0x94000000;
            if(mode==17) storage[0x40000/8]=rec+8;
            if(mode==18 || mode==19) {
                adrp_add(t,120,0,mode==18?0x40008:0x40000);
                adrp_add(t,122,1,0x3008);
                t[124]=0x94000000;
            }
        } else if (mode<25) {
            storage[0x42018/8]=b+0x40000;
            for(int k=300;k<=320;k+=20){
                adrp_add(t,k,1,0x42018);
                t[k+1]=0xf9400108;
                adrp_add(t,k+2,2,mode==22 && k==320?0x41008:0x41000);
                int j=k+4;
                if (k==300)t[j++]=0xf9400100;
                t[j++]=0xf9400c21;t[j]=0x94000000;
            }
            if(mode==23) storage[0x40000/8]=0;
            if(mode==24) storage[0x42018/8]=0;
        } else {
            frostbite_inline_lookup(t,300,0x42000);
            if(mode==25)frostbite_inline_lookup(t,330,0x42008);
            adrp_add(t,400,8,0x43000);
            t[402]=0xf9400108;
            t[403]=0x5e21d800;
            t[404]=0x1e201820;
            t[405]=0x6f01f7c1;
            t[406]=0x3c808101;
            t[407]=0xb869691f;
            t[408]=mode==26?0:0xbc296900;
            if(mode==27)t[305]=0;
            if(mode==28)storage[0x40000/8]=rec+8;
            if(mode==29 || mode==30){
                memcpy(t+440,t+400,9*sizeof *t);
                adrp_add(t,440,8,mode==29?0x43008:0x43000);
            }
        }
    }
    trace[0]=0;
    fb_find();
    strcpy(expected_trace,trace);trace[0]=0;
    out[0]=fb.n;out[1]=(uintptr_t)fb.base;out[2]=fb.ti;
    out[3]=fb.registry;out[4]=fb.reg_ptr;out[5]=fb.ncache;
    out[6]=fb.off_rate;out[7]=fb.off_max;
    memcpy(out+8,fb.cache,sizeof fb.cache);
    desc=(typeof(desc)){b,module.size,module.text_end,module.ro_off,module.data_off,module.file_image_len,module.back_off,module.native_fps_blocked};
    return &desc;
}
C
"$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -I"$host" -c "$work/check.c" -o "$work/check.o"
# Keep the private scanner private. Replace only its surrounding host bindings.
sed -n '/^mod fb {$/,/^}$/p' native/fpslock.rs >"$work/fb.rs"
grep -q '^mod fb {' "$work/fb.rs"
FEO_FB_SOURCE="$work/fb.rs" rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    native/checks/fps_settings.rs -Clink-arg="$work/check.o" -o "$work/check"
"$work/check"
