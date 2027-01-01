// SPDX-License-Identifier: MIT
// Check every sampler implementation through the signature used by the
// pinned engine. The NVN opaque objects themselves require no alignment.
#include <stddef.h>
#include <stdint.h>
#include <string.h>
#include "nvn_protos.h"
#include "nvn_obj.h"

#define NVN(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    static const NVNT_##name chk_##name __attribute__((unused)) = h_##name; \
    ret ref_##name(__VA_ARGS__)
#include "reference.inc"
#undef NVN

_Static_assert(sizeof(samp_builder_t) == 48 && offsetof(samp_builder_t, p) == 8, "builder layout");
_Static_assert(sizeof(samp_t) == 48 && offsetof(samp_t, p) == 8, "sampler layout");
_Static_assert(offsetof(samp_par, lod_min) == 8 && offsetof(samp_par, border) == 24, "parameters");
_Static_assert(_Alignof(NVNsamplerBuilder) == 1 && _Alignof(NVNsampler) == 1, "opaque alignment");
_Static_assert(sizeof(NVNsamplerBuilder) == 96 && sizeof(NVNsampler) == 48 &&
               sizeof(NVNdevice) == 0x3000, "SDK storage");
