// Exercise the real Objective-C caller ABI, including all pointed-to storage.
// The Rust reader borrows Foundation objects and must return malloc-owned data.
#import "nvn_refl.h"
#include "dmsh_abi.h"
#include <dispatch/dispatch.h>
#include <stdio.h>

int reference(NSDictionary *, nvn_refl *, char *, int);

static void require(int condition, int trial, const char *what) {
    if (!condition) {
        fprintf(stderr, "reflection trial %d failed at %s\n", trial, what);
        exit(1);
    }
}

static void compare(const void *a, const void *b, size_t n, int trial, const char *what) {
    require((a != NULL) == (b != NULL), trial, what);
    if (!a) return;
    const unsigned char *x = a, *y = b;
    for (size_t i = 0; i < n; i++) {
        if (x[i] != y[i]) {
            fprintf(stderr, "reflection trial %d, %s byte %zu, expected %#x, got %#x\n",
                    trial, what, i, x[i], y[i]);
            exit(1);
        }
    }
}

static void record(const nvn_refl *a, const nvn_refl *b, int trial) {
    nvn_refl x, y;
    memcpy(&x, a, sizeof x);
    memcpy(&y, b, sizeof y);
    x.b = y.b = NULL;
    x.bf = y.bf = NULL;
    x.c1 = y.c1 = NULL;
    x.gptr = y.gptr = NULL;
    x.pos_expr = y.pos_expr = NULL;
    compare(&x, &y, sizeof x, trial, "record");
    compare(a->b, b->b, a->b_cap * sizeof *a->b, trial, "bindings");
    compare(a->gptr, b->gptr, a->gptr_cap * sizeof *a->gptr, trial, "pointer table");
    compare(a->bf, b->bf, sizeof *a->bf, trial, "fetch");
    compare(a->pos_expr, b->pos_expr, sizeof *a->pos_expr, trial, "position expression");
    compare(a->c1, b->c1, a->c1_len, trial, "uniform data");
}

static void check(NSDictionary *j, int trial, int expected, int capacity) {
    nvn_refl a, b;
    memset(&a, 0x5a, sizeof a);
    memset(&b, 0xa5, sizeof b);
    char left[513], right[513];
    memset(left, 0x5a, sizeof left);
    memset(right, 0x5a, sizeof right);
    int rc = reference(j, &a, left, capacity);
    int actual = nvn_refl_from_json(j, &b, right, capacity);
    if (rc != expected || actual != rc) {
        fprintf(stderr, "reflection trial %d expected %d, reference %d (%.*s), Rust %d (%.*s)\n",
                trial, expected, rc, rc ? capacity : 0, left, actual, actual ? capacity : 0, right);
        exit(1);
    }
    compare(left, right, sizeof left, trial, "error buffer and canary");
    if (!rc) {
        record(&a, &b, trial);
        nvn_refl_reset(&a);
        nvn_refl_reset(&b);
        record(&a, &b, trial);
    } else {
        require(!b.b && !b.c1 && !b.gptr && !b.bf && !b.pos_expr, trial, "failure cleanup");
    }
    nvn_refl_free(&a);
    nvn_refl_free(&b);
    nvn_refl_free(&b);
}

static NSArray *copies(id obj, unsigned n) {
    NSMutableArray *result = [NSMutableArray arrayWithCapacity:n];
    for (unsigned i = 0; i < n; i++) [result addObject:obj];
    return result;
}

static NSDictionary *binding(NSString *kind, int i, NSDictionary *fields) {
    NSMutableDictionary *b = [@{
        @"kind": kind, @"arg_id": @(251 * i), @"reg": @(i % 5), @"off": @(i * 4),
        @"msl_name": @"resource_λ", @"raw_id": @((i & 1) != 0)
    } mutableCopy];
    [b addEntriesFromDictionary:fields];
    return b;
}

static NSArray *bindings(int i) {
    NSArray *types = @[@"texture2d<float>", @"texture2d_ms_array<int>", @"depth2d_ms<float>",
        @"texture2d_array<uint>", @"texturecube_array<float>", @"depthcube<float>",
        @"texture3d<int>", @"texture1d_array<float>", @"texture1d<uint>", @"texture_buffer<uint>",
        @"depth2d_ms_array<float>", @"texture2d<ulong, access::read_write>",
        @"texture2d<uint, access::write>", @"texture2d<float, access::read>"];
    NSString *type = types[i % types.count];
    int n = i % 32 + 1;
    NSString *arr = [NSString stringWithFormat:@"array<%@, %d>", type, n];
    NSString *samp = [NSString stringWithFormat:@"array<sampler, %d>", n];
    NSDictionary *img = @{@"msl_type": type, @"atomic": @(i % 3 != 0), @"tbx": @(i)};
    NSDictionary *table = @{@"elem": type, @"sreg": @255, @"soff": @(i)};
    NSMutableArray *out = [NSMutableArray array];
    for (NSString *kind in @[@"samp_tex", @"support", @"c1", @"geometry", @"tex_query",
             @"cbsize", @"border", @"sblen", @"gmem_log", @"rt_scene", @"rt_parameters",
             @"rt_errors", @"rt_instance_sbt", @"rt_bank0", @"rt_bank3", @"rt_vft"]) {
        [out addObject:binding(kind, i, @{})];
    }
    for (NSNumber *bank in @[@0, @2, @DMSH_PUSH_BANK])
        [out addObject:binding(@"drvcb", i, @{@"bank": bank})];
    for (NSString *kind in @[@"sbuf", @"sbuf_push", @"sbuf_ubo", @"ubo_ptr"]) {
        NSDictionary *rw = (i & 2) ? @{@"rw": @(i & 1)} :
            @{@"msl_type": (i & 1) ? @"const device uint*" : @"device uint*"};
        NSMutableDictionary *row = [rw mutableCopy];
        row[@"sbx"] = @(i % DMSH_SBLEN_SLOTS);
        [out addObject:binding(kind, i, row)];
    }
    for (NSString *kind in @[@"img", @"img_ubo", @"img_push", @"tbuf"])
        [out addObject:binding(kind, i, img)];
    [out addObjectsFromArray:@[
        binding(@"cbuf", i, @{@"fixed": @(i == 0 ? 65536 : i * 4)}),
        binding(@"tex", i, @{@"msl_name": @"col", @"msl_type": type, @"fetch1d": @(i & 1)}),
        binding(@"samp", i, @{@"msl_name": @"colSmplr_w", @"border_bit": @(i % 32)}),
        binding(@"samp_id", i, @{@"msl_name": @"colSmplr"}),
        binding(@"tex_meta", i, @{@"reg": @(i)}),
        binding(@"tex_ubo", i, @{@"msl_name": @"arr", @"msl_type": arr, @"sreg": @5, @"soff": @0}),
        binding(@"samp_ubo", i, @{@"msl_name": @"arrSmplr", @"msl_type": samp, @"sreg": @5, @"soff": @0}),
        binding(@"tex_htab", i, table), binding(@"samp_htab", i, table),
        binding(@"tbuf_ubo", i, @{@"msl_type": type, @"sreg": @255, @"soff": @12, @"tbx": @511}),
        binding(@"tex_c2a", i, @{@"msl_type": type, @"off": @DMSH_C2_SAMP}),
        binding(@"samp_c2a", i, @{@"msl_type": @"array<sampler, 301>", @"soff": @8}),
        binding(@"img_pool", i, @{@"elem": type, @"atomic": @(i & 1)}),
        binding(@"gmem_map", i, @{@"pointers": copies(@[@(i % 16), @(65528 - i)], i % 65), @"rw": @(i & 1)}),
        binding(@"as_slot", i, @{@"reg": @(i % DMSH_C0_AS_SLOTS)}),
        binding(@"tbias", i, @{@"n": @DMSH_TBIAS_SLOTS})
    ]];
    if (i & 1) {
        [out addObject:binding(@"tex_pool", i, @{@"elem": type, @"fetch1d": @YES})];
        [out addObject:binding(@"samp_pool", i, @{})];
    } else {
        [out addObject:binding(@"tex_c2d", i, @{@"msl_type": arr})];
        [out addObject:binding(@"samp_c2d", i, @{@"msl_type": samp})];
    }
    if (i & 2) return out.reverseObjectEnumerator.allObjects;
    return out;
}

static NSDictionary *fixture(int i) {
    NSArray *uv = @[@(i % 16), @(4095 - i), @(i % 4)];
    NSArray *hi = @[@15, @4095, @3];
    NSDictionary *affine = @{@"attr": @(i % 16), @"sx": uv, @"ox": hi, @"sy": uv,
        @"oy": (i & 2) ? hi : @[@0, @4096, @0]};
    NSArray *expr = @[
        @[@[@"c", @(i / 7.0)], @[@"n"]],
        @[@[@"a", @1], @[@"u", @15, @65532], @[@"*"]],
        @[@[@"a", @0], @[@"a", @1], @[@"c", @0.125], @[@"f"]],
        (i & 1) ? @[@[@"a", @3], @[@"a", @2], @[@"-"], @[@"c", @0.5], @[@"+"]] : @[@[@"f"]]
    ];
    NSMutableArray *calls = [NSMutableArray array];
    for (int k = 0; k < 1 + i % 32; k++) {
        NSMutableDictionary *call = [@{@"fc": @(k), @"tex_reg": @(255 - k), @"proj": @(k & 1)} mutableCopy];
        if (k % 3 == 0) call[@"frag_pos"] = @[uv, hi];
        if (k % 3 == 1) call[@"tiled"] = @YES;
        if (k % 3 == 2) call[@"varying_locn"] = @(31 - k);
        [calls addObject:call];
    }
    NSDictionary *raster = @{
        @"pos_attr": @(i % 18), @"pos_w": i & 1 ? @"one" : @"other",
        @"discard": @(i & 1), @"sample_mask": @(i & 2), @"primitive_id": @(i & 4),
        @"early_z": @(i & 8), @"writes_depth": @(i & 16), @"far": @(i & 32), @"fs_tri": @(i),
        @"fs_tri_z_ubo": @[@(i % 16), @(i % 2 ? 65532 : 2), @(1.0 + i / 8.0), @(i & 2)],
        @"pos_expr": @{@"attr": @(i % 16), @"ops": expr, @"z_remap": @(i & 4)},
        @"colors": @[@-1, @(i % 8), @7, @8], @"float_colors": @(i), @"uint_colors": @(i ^ 255),
        @"sint_colors": @(i >> 1), @"omap": @(0xf0000000u + i),
        @"screen": @[@(i % 32), @31, @32],
        @"uv_from_attr": @{@"0": @15, @"1": @16, @"-1": @2, @"31": @(i % 16)},
        @"uv_affine": @{@"31": affine}
    };
    NSDictionary *j = @{
        @"route": @"B", @"bindings": bindings(i),
        @"vertex_inputs": @[@{@"location": @0, @"msl_type": @"uint4"},
                            @{@"location": @1, @"msl_type": @"int2"},
                            @{@"location": @2, @"msl_type": @"half2"}],
        @"vin": @{@"shadow": @[@{@"location": @0, @"float": @3, @"sint": @30},
                                @{@"location": @1, @"uint": @4}]},
        @"raster": raster,
        @"fetch": @{@"calls": calls, @"mixed_regs": @[@-1, @0, @63, @64, @129, @255, @256],
                     @"outputs": copies(@{@"color": @(i % 8)}, i % 9)},
        @"threadgroup_size": @[@1, @(i + 1), @64], @"tg_spill": @(i * 65537),
        @"loop_sites": copies(@1, i % 9), @"mesh_spill": @(i & 1),
        @"per_vertex": @[@-1, @31, @32, @(i % 31)], @"per_vertex_lib": @(i & 2),
        @"pvm": @{@"locs": @[@0, @30, @31], @"prims": @(i % 34), @"pull": @(i & 1)},
        @"first_store": copies(@{@"reg": @(i % 16), @"word": @(65535 - i), @"value": @(UINT32_MAX - i)}, i % 5),
        @"c1": [NSString stringWithFormat:@"%08xFeCA", i * 6791],
    };
    // Exercise Foundation's JSON number, string and container representations.
    if (i & 8) {
        NSData *data = [NSJSONSerialization dataWithJSONObject:j options:0 error:NULL];
        return [NSJSONSerialization JSONObjectWithData:data options:NSJSONReadingMutableContainers error:NULL];
    }
    return j;
}

static NSDictionary *bad(int i) {
    NSDictionary *border = binding(@"border", i, @{});
    NSDictionary *tex = binding(@"tex_c2d", i, @{@"msl_type": @"array<texture2d<float>, 1>"});
    NSDictionary *ptr = binding(@"gmem_map", i, @{@"pointers": @[@[@0, @4]]});
    NSArray *errors = @[
        @{}, @{@"route": @"B"}, @{@"bindings": copies(border, NVN_REFL_MAXB + 1)},
        @{@"bindings": @[border, border]},
        @{@"bindings": @[binding(@"cbuf", i, @{@"fixed": @(i * 4 + 1)})]},
        @{@"bindings": @[binding(@"samp_ubo", i, @{@"msl_type": @"array<sampler, 33>"})]},
        @{@"bindings": @[binding(@"tex_meta", i, @{@"reg": @256})]},
        @{@"bindings": @[binding(@"tex_c2d", i, @{@"msl_type": @"array<float, 3>"})]},
        @{@"bindings": @[binding(@"samp_c2d", i, @{@"msl_type": @"sampler"})]},
        @{@"bindings": @[binding(@"tex_c2a", i, @{@"msl_type": @"array<float, 2>", @"soff": @3})]},
        @{@"bindings": @[binding(@"img_push", i, @{@"off": @2045})]},
        @{@"bindings": @[binding(@"geometry", i, @{@"reg": @5})]},
        @{@"bindings": @[ptr, ptr]},
        @{@"bindings": @[binding(@"gmem_map", i, @{@"pointers": @[@[@0, @4], @[@1]]})]},
        @{@"bindings": @[binding(@"gmem_map", i, @{@"pointers": @[@[@16, @4]]})]},
        @{@"bindings": @[binding(@"as_slot", i, @{@"reg": @32})]},
        @{@"bindings": @[binding(@"tbias", i, @{@"n": @17})]},
        @{@"bindings": @[binding(@"unknown", i, @{})]},
        @{@"bindings": @[binding(@"samp", i, @{@"tbx": @1})]},
        @{@"bindings": @[binding(@"tex", i, @{@"sbx": @2})]},
        @{@"bindings": @[binding(@"img", i, @{@"border_bit": @10})]},
        @{@"bindings": @[binding(@"cbuf", i, @{@"reg": @"7"})]},
        @{@"bindings": @[binding(@"tbuf", i, @{@"tbx": @511})]},
        @{@"bindings": @[binding(@"sbuf", i, @{@"sbx": @31})]},
        @{@"bindings": @[tex, binding(@"tex_pool", i, @{})]},
        @{@"drv_unfillable": @[@"slot", @"λ"]}, @{@"c1": @"a"},
        @{@"vertex_inputs": @[@{@"location": @32}]},
        @{@"vin": @{@"shadow": @[@{@"location": @31}]}},
        @{@"vin": @{@"shadow": @[@{@"location": @0, @"uint": @4}]}},
        @{@"fetch": @{@"calls": @[@{@"fc": @1}]}},
        @{@"fetch": @{@"calls": @[@{@"fc": @0, @"frag_pos": @[]}]}},
        @{@"fetch": @{@"calls": @[@{@"fc": @0, @"frag_pos": @[@[@0, @1, @0], @[@0, @4096, @0]]}]}},
        @{@"fetch": @{@"outputs": copies(@{}, 9)}},
        @{@"first_store": copies(@{}, 5)}, @{@"first_store": @[@{@"reg": @16}]}
    ];
    unsigned which = i % errors.count;
    if (which < 2) return errors[which];
    NSMutableDictionary *broken = [fixture(i) mutableCopy];
    [broken addEntriesFromDictionary:errors[which]];
    return broken;
}

// These arguments violate the old reader's preconditions. Exercise only
// Rust so the reference never indexes an array with a negative call id.
static void invalid_arguments(void) {
    nvn_refl out;
    char buffer[64] = "unchanged";
    NSDictionary *empty = @{@"route": @"B", @"bindings": @[]};
    require(nvn_refl_from_json(empty, NULL, buffer, sizeof buffer) != 0, -4, "null output");
    require(nvn_refl_from_json(@{}, &out, NULL, 4) != 0, -5, "null diagnostic");
    strcpy(buffer, "unchanged");
    require(nvn_refl_from_json(@{}, &out, buffer, -1) != 0 &&
            !strcmp(buffer, "unchanged"), -6, "negative capacity");
    NSArray *pair = @[@[@0, @0, @0], @[@1, @1, @1]];
    for (NSDictionary *call in @[@{@"fc": @-1, @"tiled": @YES}, @{@"fc": @-1, @"frag_pos": pair}]) {
        NSDictionary *j = @{@"route": @"B", @"bindings": @[], @"fetch": @{@"calls": @[call]}};
        require(nvn_refl_from_json(j, &out, buffer, sizeof buffer) != 0 && !out.bf, -7, "negative fetch");
        nvn_refl_free(&out);
    }
    // An invalid array length must never be decoded as a scalar binding.
    NSArray *invalid = @[@"0", @"-1", @"", @"4x", @"18446744073709551616"];
    for (int i = 0; i < 256 + (int)invalid.count; i++) {
        NSString *element = i & 1 ? @"texture2d<float>" : @"sampler";
        NSString *kind = i & 1 ? @"tex_ubo" : @"samp_ubo";
        NSString *size = i < 256 ? [NSString stringWithFormat:@"%llu", 2147483648ULL + i] : invalid[i - 256];
        NSString *type = [NSString stringWithFormat:@"array<%@, %@>", element, size];
        NSDictionary *j = @{@"route": @"B", @"bindings": @[binding(kind, i, @{@"msl_type": type})]};
        require(nvn_refl_from_json(j, &out, buffer, sizeof buffer) != 0 && !out.b,
                i, "invalid array length");
        nvn_refl_free(&out);
    }
}

int main(void) {
    @autoreleasepool {
        check(@{@"route": @"B", @"bindings": @[]}, -1, 0, 512);
        check(@{@"route": @"B", @"bindings": copies(binding(@"tex", 1, @{}), NVN_REFL_MAXB),
                @"vertex_inputs": copies(@{@"location": @31}, NVN_REFL_MAXV),
                @"c1": [@"a5" stringByPaddingToLength:131070 withString:@"a5" startingAtIndex:0]}, -2, 0, 512);
        check(@{@"route": @"B", @"bindings": @[],
                @"c1": [@"a5" stringByPaddingToLength:131072 withString:@"a5" startingAtIndex:0]}, -3, 1, 512);
        invalid_arguments();
        dispatch_apply(256, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^(size_t i) {
            @autoreleasepool {
                check(fixture((int)i), (int)i, 0, 512);
                NSDictionary *invalid = bad((int)i);
                check(invalid, 256 + (int)i, 1, 512);
                check(invalid, 512 + (int)i, 1, i % 61);
            }
        });
        puts("Shader reflection matched 256 concurrent inputs, 256 invalid records, truncated diagnostics and allocation limits");
    }
    return 0;
}
