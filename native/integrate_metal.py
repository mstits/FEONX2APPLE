"""Bridge the pinned Metal encoders to the shared Rust upload planner."""
ABI = """
typedef struct {
    size_t src_off, src_available, dst_off, dst_available, pitch, image;
    uint32_t level, first, count;
    int32_t sparse;
} feo_gpu_request;
_Static_assert(sizeof(feo_gpu_request)==64 && sizeof(deswz_params_t)==80, "Metal ABI");
extern int feo_metal_plan(const nvn_texdesc *, const feo_gpu_request *, deswz_params_t *);
"""

def apply(tree):
    path = tree / 'dm/gfx/tex/nvn_deswizzle_gpu.m'
    text = path.read_text().replace('} deswz_params_t;', '} deswz_params_t;\n'+ABI)
    for suffix, end, request, guard in [
        ('encode(', '    [enc setComputePipelineState:', 'src_off, src.length, dst_off, dst.length, dst_pitch, 0, level, layer, 1, 0', ''),
        ('encode_layers_m4(', '    memcpy(', 'src_off, src.length-src_buf_off, dst_off, dst.length, dst_pitch, dst_img_stride, level, first_layer, layer_count, sparse',
         '    if (src_buf_off > src.length || !params.contents) return -1;\n'),
    ]:
        start = text.index('    uint32_t row_bytes,', text.index('int nvn_deswz_gpu_'+suffix))
        after = text.index(end,start)
        text = text[:start] + guard + '''
    const feo_gpu_request req = {''' + request + '''};
    deswz_params_t p;
    if (feo_metal_plan(d, &req, &p)) return -1;
    NSUInteger row_bytes=p.row_bytes, rows=p.rows, slices=p.slices;
''' + text[after:]
    text = text.replace('params_off + sizeof(deswz_params_t) > params.length',
                        'params_off > params.length || sizeof(deswz_params_t) > params.length-params_off')
    text = text.replace('params_off + 64 > params.length', 'params_off > params.length || 64 > params.length-params_off || !params.contents')
    path.write_text(text)
