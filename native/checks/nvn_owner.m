// SPDX-License-Identifier: MIT
// Synthetic replay hooks and Objective-C resource stand-ins. No Metal device.
#import <Metal/Metal.h>
#include "nvn_owner.h"
#include <assert.h>
#include <stddef.h>
#include <stdio.h>
_Static_assert(sizeof(tex_t)==128 && offsetof(tex_t,pool)==96 && offsetof(tex_t,serial)==120,"tex_t");
_Static_assert(sizeof(prog_t)==112 && offsetof(prog_t,serial)==104,"prog_t");
_Static_assert(sizeof(alias_key)==56 && sizeof(own_use)==24 && sizeof(own_stats)==24,"owner");
_Static_assert(sizeof(own_alias_stats)==48 && sizeof(own_dead_stats)==24 && sizeof(own_alias_unheld)==72,"stats");
_Static_assert(sizeof(MTLTextureSwizzleChannels)==4 && NVN_TEXTURE_TARGET_BUFFER==10 && NVN_TEXTURE_FLAGS_SPARSE==32,"texture");

@interface Mock : NSObject
@property(nonatomic) unsigned tag;
@property(nonatomic,strong) Mock *parentTexture,*buffer,*heap,*part;
@property(nonatomic) NSUInteger allocatedSize,usage,arrayLength,mipmapLevelCount,parentRelativeLevel,parentRelativeSlice;
@property(nonatomic) BOOL isSparse;
@property(nonatomic) MTLTextureType textureType;
@property(nonatomic) MTLPixelFormat pixelFormat;
@property(nonatomic) MTLTextureSwizzleChannels swizzle;
@end
@implementation Mock
-(BOOL)conformsToProtocol:(Protocol *)p {
    return p==@protocol(MTLTexture) || [super conformsToProtocol:p];
}
-(id)newTextureViewWithPixelFormat:(MTLPixelFormat)fmt textureType:(MTLTextureType)t levels:(NSRange)l slices:(NSRange)s swizzle:(MTLTextureSwizzleChannels)sw {
    assert(fmt==MTLPixelFormatRGBA8Unorm && l.location==1 && l.length==2 && s.location==2);
    assert(s.length==(t==MTLTextureType3D?1:t==MTLTextureTypeCubeArray?12:2));
    assert(sw.red==MTLTextureSwizzleBlue && sw.alpha==MTLTextureSwizzleAlpha);
    Mock *v=[Mock new]; v.parentTexture=self; v.tag=42;
    return v;
}
@end
static Mock *mock(unsigned tag) {
    Mock *o=[Mock new]; o.tag=tag; o.allocatedSize=tag*128; o.usage=tag&7;
    return o;
}

#define EXT_SERIAL (1ull << 62)
static pthread_mutex_t g_pq_mu = PTHREAD_MUTEX_INITIALIZER;
static uint64_t g_pq_in;
static int g_pq_inflight;
static NSMutableArray *g_ext_retire;
void mtl_present_wait(uint64_t ticket) { assert(ticket == g_pq_in); }
static void ext_retire(NSArray *textures) { assert(textures.count == 1); }
#include "ext_release.inc"

// The caller's pool may live until thread exit. Check immediately after
// retirement, before the outer pool can hide an extra autoreleased hold.
static void external_image(uint64_t serial, int inflight) {
    __weak Mock *observer;
    @autoreleasepool {
        Mock *image = [Mock new];
        observer = image;
        serial_put(serial, image);
    }
    assert(observer);
    g_pq_inflight = inflight;
    mtl_ext_tex_release(serial);
    assert(!own_live_ref(serial));
    if (inflight) {
        assert(observer && g_ext_retire.count == 1);
        g_pq_inflight = 0;
        g_ext_retire = nil;
    }
    assert(!observer);
}

static uint64_t frame,sub,digest;
static uint32_t drops;
static uint64_t dropped[1024],noted;
static unsigned ndropped;
static int compare(const void *a,const void *b) {
    uint64_t x=*(const uint64_t *)a,y=*(const uint64_t *)b;
    return (x>y)-(x<y);
}
static void add(uint64_t v) { digest=digest*0x9e3779b97f4a7c15ull+v; }
// The reference enumerates a pointer-keyed CFSet during bulk removal.
// Compare all serials, note flags and (object, residency) pairs within each
// batch, independent of ASLR. The LRU tests below check generation order.
static void batch(uint64_t *items,size_t n) {
    if(n)qsort(items,n,sizeof *items,compare);
    add(n);
    for(size_t i=0;i<n;i++)add(items[i]);
}
static void events(void) {
    uint64_t notes[1024];
    size_t n=0;
    batch(dropped,ndropped);ndropped=0;
    while(noted<g_ser_gen){
        uint64_t s=0;uint8_t f=0;
        int present=own_note_info_at(++noted,&s,&f);
        assert(n<1024);
        notes[n++]=(s<<2)|(f<<1)|present;
    }
    batch(notes,n);
}
void own_hook_drop(id o,int keep) {
    if(!keep) assert(!own_holds_locked((__bridge const void *)o));
    assert(ndropped<1024);dropped[ndropped++]=((Mock *)o).tag*2+keep;drops++;
}
uint64_t own_hook_submission(void) { return sub; }
uint64_t own_hook_frame(void) { return frame; }
void own_hook_parts(id o,void (^cb)(id)) { cb(((Mock *)o).part); }
static int stamps(id o,own_use *u) {
    unsigned tag=((Mock *)o).tag;
    *u=(own_use){.use=tag,.wr=tag*3,.unheld_only=tag%2};
    return tag!=0;
}
static void check(void) {
    events();
    char why[256]={0};
    if(!own_check_locked(why,sizeof why)){fprintf(stderr,"%s\n",why);abort();}
    own_stats s=own_stats_locked();
    add(s.live);add(s.live_cap);add(s.ghost);add(s.retire_wait);add(s.ghost_puts);
    own_alias_stats a=own_alias_stats_locked();
    add(a.n);add(a.cap);add(a.cells);add(a.evicted);add(a.taken);add(a.pool_entries);add(a.looks);
    own_alias_unheld u=own_alias_unheld_locked();
    add(u.entries);add(u.heaps);add(u.heap_entries);add(u.sparse_entries);add(u.plain_entries);
    add(u.buf_entries);add(u.bytes);add(u.writable_bytes);add(u.heap_bytes);add(u.sparse_bytes);add(u.plain_bytes);add(u.oldest_idle);
    add(g_ser_gen);add(g_prog_ser_gen);add(own_self_notes());
    own_each_locked(^(uint64_t k,id o,int ghost){add(k);add(((Mock *)o).tag);add(ghost);});
    own_ghost_each_locked(^(uint64_t k,id o){add(k);add(((Mock *)o).tag);});
    own_alias_each_locked(^(const alias_key *k,id o){add(k->off);add(((Mock *)o).tag);});
}
static alias_key key(uint64_t pool,int64_t off,int width) {
    return (alias_key){pool,off,{.target=NVN_TEXTURE_TARGET_2D,.format=NVN_FORMAT_RGBA8,.samples=1,.width=width,.height=256,.depth=1,.levels=1}};
}
static void roundtrip(unsigned i) {
    uint64_t k=100+i*1337,pool=0x4000+16*i;
    frame=(uint64_t)i*100;sub=frame+1;digest=i;drops=0;
    Mock *a=mock(1), *b=mock(2), *v=mock(3), *buf=mock(4), *h=mock(5);
    a.buffer=buf; v.parentTexture=a; v.pixelFormat=MTLPixelFormatRGBA8Unorm;
    v.textureType=i%3==0?MTLTextureTypeCubeArray:i%3==1?MTLTextureType3D:MTLTextureType2DArray;
    v.arrayLength=2; v.parentRelativeLevel=1; v.mipmapLevelCount=2;v.parentRelativeSlice=2;
    v.swizzle=MTLTextureSwizzleChannelsMake(MTLTextureSwizzleBlue,MTLTextureSwizzleGreen,MTLTextureSwizzleRed,MTLTextureSwizzleAlpha);
    alias_key ak=key(pool,0,64+i);
    tex_t tex={.magic=MAGIC('T','E','X',0),.serial=k,.pool=(void *)pool},copy=tex;
    own_tex_live_put_locked(&tex);assert(own_tex_live(k)&&own_tex_end_locked(&copy)==-1);
    mtl_tex_pin(k);mtl_tex_pin(k);tex_put(k,a);
    assert(own_alias_publish(k,&ak,a)==a && own_alias_publish(k,&ak,b)==a);
    assert(own_alias_take(k,&ak)==a && own_view_put(k+1,&ak,(id)v));
    alias_key twin=ak;twin.d.format=NVN_FORMAT_RGBA8_SRGB;
    uint8_t twins[]={0xfe,NVN_FORMAT_RGBA8,0};
    assert(own_alias_has_any(&twin,twins)&&own_alias_overlaps(&twin));
    assert(own_alias_touch_serial_locked(k,&twin,twins));
    assert(!own_retire_locked(buf));own_view_mark_direct(v);
    check();
    assert(own_upgrade(a,b,k,b));
    Mock *rebuilt=tex_get(k+1);
    assert(rebuilt.parentTexture==b && own_view_is_direct(rebuilt));
    mtl_tex_unpin(k);mtl_tex_unpin(k);
    assert(own_tex_end_locked(&tex)==1);
    serial_del(k);
    own_alias_del_locked(&ak);
    assert(!own_view_drop_stale(k+1,rebuilt));
    own_drop_object(b);
    check();
    // A retired registration has no ghost, and a retired view may
    // remain usable while pinned after the alias table lets go.
    assert(own_alias_publish_retired(&ak,a)==a);
    assert(own_alias_take_retired(&ak)==a);
    assert(own_alias_peek(&ak)==a && own_alias_get_locked(&ak)==a);
    Mock *child=mock(3);child.parentTexture=a;
    assert(own_view_put(k+2,&ak,(id)child));
    mtl_tex_pin(k+2);
    assert(own_alias_del_locked(&ak));
    assert(!own_view_drop_stale(k+2,child));
    mtl_tex_unpin(k+2);
    assert(own_view_drop_stale(k+2,child));
    assert(!own_ghost_ref_locked(k+2) && !own_peek_ref_locked(k+2));
    assert(!own_alias_has_any(NULL,NULL) && !own_alias_overlaps(NULL));
    assert(!own_alias_take_over_range(NULL,0,1));
    check();
    uint64_t external=(1ull<<62)|k;
    tex_put(external,a);assert(own_ext_take(external)==a);
    external_image(external, 0);
    external_image(external + 1, 1);
    prog_t p={.magic=MAGIC('P','R','O','G'),.serial=k,.nstage=2};
    const prog_t *record=own_prog_record(&p);assert(record==own_prog_find(k)&&record!=&p);
    p.nstage=1;
    assert(own_prog_record(&p)!=record && record->nstage==2);
    own_prog_pin(k);prog_serial_put(k,a);mtl_prog_release(&p);assert(serial_get(k)==a);
    mtl_prog_unpin(&p);assert(!serial_get(k));
    prog_serial_put(k,b);prog_serial_del(k);
    // Verify that the ownership layer releases a last reference even
    // when no deferred hook keeps the previous object.
    __weak Mock *observer;
    @autoreleasepool {
        Mock *temporary=mock(43);observer=temporary;
        serial_put(k,temporary);
    }
    assert(observer && own_live_ref(k)==own_live_ref_locked(k));
    serial_del(k);assert(!observer);
    assert(own_object_free(b));
    for(unsigned j=0;j<18+(i%23);j++) {
        Mock *o=mock(j+6);
        if(j%5==0)o.heap=h;
        o.isSparse=j%7==0;
        alias_key x=key(pool,(j*8192+i*31)%131072,32+i+j);
        if(j%4==0){x.d.target=NVN_TEXTURE_TARGET_BUFFER;o.buffer=buf;x.d.height=1;}
        if(j%7==0)x.d.flags=NVN_TEXTURE_FLAGS_SPARSE;
        own_alias_put_locked(&x,o,j%3?sub:0);
        if(j%3==0)tex_put(k+j,o);
        if(j%7==0)serial_put(k+j,o);
        if(j==0){o.part=v;tex_put(k+41,v);}
        if(j==4)own_treg_hold((__bridge const void *)o,1);
    }
    assert(own_alias_buf_any());
    check();
    frame+=i%19;sub+=i%3?64:1024;
    uint64_t touched[]={k+3,0,k+9};
    own_ghost_touch_batch(touched,3);
    own_alias_at_locked((void *)pool,i*31,^(const alias_key *x,id o){add(x->pool);add(((Mock *)o).tag);});
    add(own_alias_trim_buf_locked(i%9,512,i%6));
    uint64_t *serials=NULL; uint32_t n=0;
    own_dead_stats dead=own_alias_dead_locked(100,50,i%11,stamps,i%13,&serials,&n);
    add(dead.n);add(dead.serials);add(dead.pinned);add(dead.bytes);
    batch(serials,n);free(serials);events();
    check();
    add(own_pool_unmap_range_locked((void *)pool,0,16384+i*71,&serials,&n));
    batch(serials,n);free(serials);events();
    add(own_alias_take_over_range((void *)pool,0,65536+i*19));
    events();add(own_alias_take_over_locked(&ak));
    check();
    add(own_pool_finalize_locked((void *)pool,NULL));events();
    add(own_drop_where_locked(^int(id o){return ((Mock *)o).tag%2;},^(uint64_t s){add(s);}));
    const void *const *gone;unsigned ngone;
    add(own_gone_take_locked(&gone,&ngone));add(ngone);
    check();
    printf("%u %u %llx\n",i,drops,digest);
    own_teardown(); noted=1; assert(!own_prog_find(k)); check();
}
static void *record_programs(void *ctx) {
    uint64_t start=(uintptr_t)ctx;
    uint64_t before=own_self_notes();
    for(uint64_t i=1;i<=4096;i++){
        uint64_t serial=(i+start)%4096+1;
        prog_t p={.magic=MAGIC('P','R','O','G'),.serial=serial,.nstage=3};
        p.sd[1].data=serial*17;
        const prog_t *v=own_prog_record(&p);
        assert(v==own_prog_find(serial) && v->sd[1].data==serial*17);
        own_note(serial);
    }
    assert(own_self_notes()==before+4096);
    return NULL;
}
int main(void) {
    for(unsigned i=0;i<256;i++) @autoreleasepool{roundtrip(i);}
    @autoreleasepool{
        Mock *o=mock(1);
        for(unsigned k=1;k<=600;k++)tex_put(k,o);
        assert(own_ghost_over_cap()&&own_resolve_ref(1)&&own_peek_ref(2));
        frame+=GHOST_IDLE;
        own_ghost_trim();assert(own_stats_locked().ghost==568);
        uint64_t key=0;uint8_t flags=0;
        assert(own_note_info_at(g_ser_gen,&key,&flags)&&flags==OWN_NOTE_GHOST_EVICT && key==33);
        own_ghost_trim();own_ghost_trim();assert(!own_ghost_over_cap());
        check();
        own_teardown();
        for(uint64_t k=0;k<=SER_LOG;k++)own_note(k);
        assert(!own_note_at(2,&key)&&own_note_at(g_ser_gen,&key)&&key==SER_LOG);
        own_teardown();
        pthread_t worker;
        assert(!pthread_create(&worker,NULL,record_programs,(void *)101));
        record_programs(NULL);
        assert(!pthread_join(worker,NULL));
        assert(g_ser_gen==8193);
        for(unsigned k=1;k<=4096;k++)assert(own_prog_find(k)->sd[1].data==k*17);
        own_teardown();
    }
}
