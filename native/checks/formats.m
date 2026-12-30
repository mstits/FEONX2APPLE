// Compare every output and every nullable-output combination against the pin.
// Exercise all mapped entries on the default GPU, including channel swizzles.
#import <Metal/Metal.h>
#include "nvn_fmt_mtl.h"
#include <limits.h>
#include <stdio.h>
#include <string.h>

extern __typeof__(nvn_fmt_to_mtl) ref_nvn_fmt_to_mtl;

static int compare(int format){
    for(unsigned mask=0;mask<4;mask++){
        uint32_t pixel=UINT32_MAX,reference=UINT32_MAX;
        uint8_t swizzle[6], expected[6];
        memset(swizzle,0xff,sizeof swizzle);
        memset(expected,0xff,sizeof expected);
        int a=nvn_fmt_to_mtl(format,mask&1?&pixel:NULL,mask&2?swizzle+1:NULL);
        int b=ref_nvn_fmt_to_mtl(format,mask&1?&reference:NULL,mask&2?expected+1:NULL);
        if (a!=b || pixel!=reference || memcmp(expected,swizzle,sizeof swizzle)){
            fprintf(stderr,"Mismatch for format %#x outputs %u\n",format,mask);return 1;
        }
    }
    return 0;
}

int main(void){
    @autoreleasepool {
        id<MTLDevice> device=MTLCreateSystemDefaultDevice();
        if(!device) return 1;
        if (compare(INT_MIN)||compare(INT_MAX))return 1;
        for (int f=-256; f<=512;f++)if(compare(f))return 1;
        unsigned created=0;
        for (unsigned pass=0; pass<200;pass++) @autoreleasepool {
            for(int f=1;f<=0xa2;f++){
                uint32_t pixel;
                uint8_t sw[4];
                if (!nvn_fmt_to_mtl(f,&pixel,sw))continue;
                MTLTextureDescriptor *desc=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:(MTLPixelFormat)pixel
                    width:1+(pass*5)%127 height:1+(pass*13)%131 mipmapped:NO];
                BOOL depth=pixel>=250&&pixel<=262;
                desc.storageMode=depth?MTLStorageModePrivate:MTLStorageModeShared;
                desc.usage=MTLTextureUsageShaderRead|(depth?MTLTextureUsageRenderTarget:0);
                if (!depth) desc.swizzle=MTLTextureSwizzleChannelsMake(sw[0],sw[1],sw[2],sw[3]);
                id<MTLTexture> texture=[device newTextureWithDescriptor:desc];
                if(!texture || texture.pixelFormat!=pixel || texture.width!=desc.width || texture.height!=desc.height){
                    fprintf(stderr,"Metal rejected %#x on trial %u\n",f,pass);return 1;
                }
                created++;
            }
        }
        printf("%s: 200 format passes, %u Metal textures created\n",device.name.UTF8String,created);
    }
    return 0;
}
