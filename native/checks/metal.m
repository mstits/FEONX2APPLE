// Exercise the installed Rust layout and transfer routines against the host's
// Metal kernels with odd pitches, mip maps, array layers and both tile orders.
#define main pinned_metal_tests
#include "t_deswz_gpu.m"
#undef main
int main(void) {
    @autoreleasepool {
        if (pinned_metal_tests()) return 1;
        id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
        id<MTLCommandQueue> queue = [dev newCommandQueue];
        if (!queue) return 2;
        const int fmt[] = {NVN_FORMAT_RGBA8, NVN_FORMAT_R8, NVN_FORMAT_RGBA16F, NVN_FORMAT_RGBA_DXT1, NVN_FORMAT_BPTC_UNORM};
        for (unsigned i = 0; i < 200; i++) {
            @autoreleasepool {
                test_case tc = {"seeded", {4, fmt[i%5], 0, 0,
                    33 + i*43%615, 23 + i*59%307, 1+i%3, 1+i%4, 0}};
                tc.d.gob_order = i%2;
                if (run_case(dev, queue, &tc, i%7 == 0)) {
                    fprintf(stderr, "GPU mismatch in case %u\n",i);
                    return 3;
                }
            }
        }
        puts("200 generated Metal texture round trips passed");
    }
    return 0;
}
