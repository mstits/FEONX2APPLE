// SPDX-License-Identifier: MIT

use super::*;
use crate::ir::{Function, Inst, Texture};

fn reflect(resources: &Resources) -> Value {
    let mut result = json!({});
    resources.reflect(&mut result);
    result
}

fn function(ops: Vec<Inst>) -> Function {
    Function {
        ops,
        ..Default::default()
    }
}

fn sample(binding: i32, ty: i32, flags: i32) -> Inst {
    Inst {
        op: op::TEXTURE_SAMPLE,
        tex: Some(Texture {
            set: 0,
            binding,
            ty,
            flags,
            ..Default::default()
        }),
        src: vec![V::Const(40), V::Const(50), V::Const(60)],
        ..Default::default()
    }
}

#[test]
fn direct_reads_and_dynamic_bounds_are_accounted_after_optimization() {
    for i in 0..512 {
        let stages = ["cp", "vp", "tcp", "tep", "gp", "fp"];
        let slot = 3 + i % 14;
        let stage = i % 6;
        let mut ctx = Context {
            resources: Resources::new(stage, false, false),
            ..Default::default()
        };
        let dead = ctx.resources.constant(17);
        let binding = ctx.resources.constant(slot);
        let word = (i * 149) % 16384;
        assert_eq!(ctx.resources.constant(17), dead);
        assert_eq!(ctx.resources.constant_slot(binding), Some(slot));
        ctx.functions.push(function(vec![
            Inst::new(op::COPY, [V::Local(1)], [V::Cbuf(slot, word)]),
            Inst {
                storage: storage::CONSTANT_BUFFER,
                ..Inst::new(
                    op::LOAD,
                    [V::Local(2)],
                    [V::Const(binding), V::Const(0), V::Const(0), V::Const(0)],
                )
            },
            Inst {
                storage: storage::CONSTANT_BUFFER,
                ..Inst::new(
                    op::LOAD,
                    [V::Local(3)],
                    [V::Const(binding), V::Const(0), V::Local(1), V::Const(i % 4)],
                )
            },
            Inst::new(op::COPY, [V::Local(4)], [V::Cbuf(0, i)]),
        ]));
        finalize(&mut ctx).unwrap();
        let r = &ctx.resources;
        assert_eq!(r.constant_binding(slot), Some(2));
        assert_eq!(
            r.constants[2].name,
            format!("{}_c{slot}", stages[stage as usize])
        );
        assert_eq!(r.constants[2].bounded, slot - 3);
        assert_eq!(r.constants[2].fields[0].length, 4096);
        assert_eq!(r.constants[3].fields[0].length, 4);
        assert_eq!(
            reflect(r)["cbufs"],
            json!([
                {"binding":4,"slot":0,"fixed":0},
                {"binding":2,"slot":slot,"fixed":4*(word+1)},
                {"binding":3,"slot":25,"fixed":0}
            ])
        );
    }
}

#[test]
fn storage_binding_identity_usage_and_compute_descriptor_addresses() {
    for i in 0..256 {
        let slot = i % 16;
        let word = 132 + 4 * slot;
        let mut r = Resources::default();
        let query = r.texture_query(Some(i));
        assert_eq!(r.texture_query(Some(i)), query);
        let addr = r.storage(0, word, false).unwrap();
        assert_eq!(r.storage_descriptor(addr), Some((0, word)));
        assert_eq!(r.compute_uniform(addr), Some(slot));
        assert_eq!(r.constant_binding(27), Some(3));
        assert_eq!(r.constants[1].fields[0].length, 48);
        let ptr = r.storage(255, i, true).unwrap();
        assert_eq!(r.storage(0, word, true), Some(addr));
        r.coherent(addr);
        let unaligned = r.storage(0, word + 1, false).unwrap();
        assert_eq!(r.compute_uniform(unaligned), None);
        assert_eq!(r.compute_uniform(ptr), None);
        assert_eq!(r.compute_uniform(query), None);
        assert!(r.storage_buffers[1].sparse && r.storage_buffers[1].coherent);
        assert_eq!(r.storage_buffers[2].bounded, -1);
        assert_eq!(r.storage_buffers[3].bounded, 2);
        assert_eq!(
            reflect(&r)["sbufs"],
            json!([
                {"binding":2,"slot":0,"cb_slot":0,"cb_offset":word,"flags":3},
                {"binding":4,"slot":1,"cb_slot":255,"cb_offset":i,"flags":1},
                {"binding":5,"slot":2,"cb_slot":0,"cb_offset":word+1,"flags":2}
            ])
        );
        for offset in 3..32 {
            assert!(r.storage(3, i * 32 + offset, false).is_some());
        }
        assert_eq!(r.storage(4, i, false), None);
        assert_eq!(r.storage(0, word, true), Some(addr));
        assert_eq!(r.texture_query(None), 35);
    }
}

#[test]
fn texture_merge_keeps_latest_declaration_and_first_accurate_descriptor() {
    for i in 0..512 {
        let mut r = Resources::new(5, false, false);
        let slot = 2 | ((3 + i % 13) << 16);
        let texel = 90 + 2 * (i % 128);
        let handle = texel | ((346 + 2 * ((i * 31) % 128)) << 14) | (1 << 28);
        let ty = [259, 4, 5][i as usize % 3];
        let binding = r.texture(op::TEXTURE_QUERY_SIZE, 3, 0, 0, slot, handle, 1, false);
        assert!(!r.textures[0].accurate);
        assert_eq!(r.texture_types(2, texel, false), Vec::<i32>::new());
        assert_eq!(
            r.texture(op::TEXTURE_SAMPLE, ty, 0, 0, slot, handle, 1, false),
            binding
        );
        assert_eq!(
            r.texture(op::TEXTURE_QUERY_SIZE, 3, 0, 0, slot, handle, 1, false),
            binding
        );
        assert_eq!(r.texture_types(2, texel, false), vec![ty]);
        assert!(r.textures[0].accurate);
        assert_eq!(r.textures[0].declared_type, 3);
        assert_eq!(r.textures[0].name, format!("fp_t_cb{slot}_{handle:X}"));
        assert_eq!(
            reflect(&r)["textures"],
            json!([{
                "binding":1,"type":ty,"format":"Unknown","cbuf_slot":slot,
                "handle":handle,"array":1,"separate":false,"flags":3
            }])
        );
    }
}

#[test]
fn descriptor_arrays_use_contiguous_bindings_and_require_all_c2_proofs() {
    for i in 0..256 {
        let mut r = Resources::default();
        let len = i + 2;
        let ty = 3 | ((i % 8) << 8);
        let array = r.texture(op::TEXTURE_SAMPLE, ty, 0, 0, 0, 0x40000000, len, true);
        assert_eq!(
            r.texture(op::TEXTURE_SAMPLE, ty, 0, 0, 0, 0x40000000, len, true),
            array
        );
        assert!(r.is_array(array, false));
        r.note_dynamic(array, true);
        r.note_dynamic(array, i % 2 == 0);
        r.note_dynamic(array, true);
        let plain = r.texture(op::TEXTURE_SAMPLE, ty, 0, 0, -1, i, 1, false);
        assert_eq!(plain, 1 + len);
        assert!(!r.is_array(plain, false));
        let different = r.texture(op::TEXTURE_SAMPLE, ty ^ 256, 0, 0, 0, 0x40000000, len, true);
        assert_eq!(different, 2 + len);
        let rows = reflect(&r);
        assert_eq!(rows["textures"][0]["binding"], plain);
        assert_eq!(rows["textures"][1]["binding"], array);
        assert_eq!(
            rows["textures"][1]["c2_slots"].as_bool(),
            (i % 2 == 0).then_some(true)
        );
        assert_eq!(rows["textures"][2]["binding"], different);
        let suffix = [
            "2d", "2da", "2dms", "2dmsa", "2ds", "2das", "2dmss", "2dmsas",
        ][i as usize % 8];
        assert_eq!(r.textures[0].name, format!("cp_t{suffix}_cb0_40000000"));
    }
}

#[test]
fn buffer_bias_aliases_and_wrapped_texture_widths_share_a_bounded_table() {
    for i in 0..256 {
        let mut r = Resources::default();
        let array = i + 2;
        let tex = r.texture(op::TEXTURE_SAMPLE, 3, 0, 8, 2, i, array, false);
        r.note_bias(false, 0, tex, true);
        let img = r.texture(op::IMAGE_LOAD, 2, 11, 0, -1, 72, 1, false);
        assert_eq!(r.texture(op::IMAGE_STORE, 2, 11, 0, -1, 72, 1, false), img);
        r.note_bias(true, 0, img, false);
        let alias = r.texture(op::IMAGE_ATOMIC, 2, 12, 0, -1, 72, 1, false);
        r.note_bias(true, 0, alias, false);
        let available = 2 * array <= 512;
        let image_start = if available { 2 * array } else { 0 };
        let bias = if image_start < 512 { image_start } else { -1 };
        assert_eq!(r.images[0].bias, bias);
        assert_eq!(r.images[1].bias, bias);
        assert_eq!(r.images[0].name, "cp_i_tcb_48_r32ui");
        assert_eq!(r.images[0].flags, 7);
        assert_eq!(r.textures[0].row_width, if available { array } else { -1 });
        let words = image_start + i32::from(image_start < 512);
        assert_eq!(r.constants[1].fields[0].length, (words + 3) / 4);
        let rows = reflect(&r);
        assert_eq!(
            rows["images"][0]["tbx"].as_i64(),
            (bias >= 0).then_some(i64::from(bias))
        );
        assert_eq!(
            rows["textures"][0]["row_bias"].as_bool(),
            available.then_some(true)
        );
    }
}

#[test]
fn array_promotion_updates_calls_across_functions_and_preserves_lod() {
    for i in 0..256 {
        let mut ctx = Context::default();
        let ty = if i % 2 == 0 { 1 } else { 3 };
        let binding = ctx
            .resources
            .texture(op::TEXTURE_SAMPLE, ty, 0, 0, 2, i, 1, false);
        ctx.resources
            .texture(op::TEXTURE_SAMPLE, ty | 256, 0, 0, 2, i, 1, false);
        let mut query = sample(binding, ty, 0);
        query.op = op::TEXTURE_QUERY_SIZE;
        let scalar = sample(binding, ty, (i & 2) << 2);
        let array = sample(binding, ty | 256, 0);
        let mut promoted = scalar.src.clone();
        promoted.insert(if ty == 1 { 1 } else { 2 }, V::Const(0));
        ctx.functions = vec![
            function(vec![scalar, query.clone()]),
            function(vec![array.clone()]),
        ];
        finalize(&mut ctx).unwrap();
        let ops = &ctx.functions[0].ops;
        assert_eq!(ops[0].src, promoted);
        assert_eq!(ops[1].src, query.src);
        assert_eq!(ops[1].tex.as_ref().unwrap().ty, ty | 256);
        assert_eq!(ctx.functions[1].ops[0], array);
        assert_eq!(ctx.resources.textures[0].declared_type, ty | 256);
        assert_eq!(ctx.resources.textures[0].ty, ty | 256);
    }
}

#[test]
fn geometry_reservations_separate_auxiliary_sets_from_guest_resources() {
    for i in 0..256_i32 {
        let mut r = Resources::new(4, false, true);
        r.vertex_resources(4, 0, false);
        let ids = r.alloc_vertex(4, 1 + i % 6, 5 + i % 140);
        assert_eq!(ids[0], 0);
        assert_eq!(&ids[3..], &[1, 2, 3, 4]);
        assert_eq!(r.locals[0].words, 5 + i % 140);
        assert_eq!(r.locals[1].words, 1 + i % 6);
        assert_eq!(r.constants[1].name, "vb_info");
        assert_eq!(r.storage_buffers[2].name, "geometry_ib_output");
        assert_eq!(r.textures[0].name, "trb_data");
        assert_eq!(r.textures[0].set, 2);
        assert_eq!(r.constant(3), 40);
        assert_eq!(
            reflect(&r),
            json!({"textures":[],"images":[],"sbufs":[],"cbufs":[]})
        );

        let mut plan = [0; 14 + 288];
        plan[1] = 1;
        plan[2] = 2;
        plan[6] = i & 7;
        plan[7] = i;
        plan[8] = i.wrapping_mul(0x1a5b_037d);
        resource_plan::reservations(&mut plan).unwrap();
        let mut entries = [[0; 5]; 288];
        let mut reverse = [0; 288];
        let count =
            io_entries(&plan[14..], plan[12], plan[13], &mut entries, &mut reverse).unwrap();
        assert_eq!(count, 143 + plan[13] as usize); // one padding word in fixed input
        for &[kind, var, loc, component, word] in &entries[..count] {
            let index = ledger::io_index(kind, var, loc, component).unwrap();
            assert_eq!(i32::from(reverse[index]), word + 1);
        }
        assert!(
            io_entries(
                &plan[14..],
                plan[12],
                plan[13],
                &mut entries[..count],
                &mut reverse
            )
            .is_none()
        );
    }
}

#[test]
fn ray_and_shared_memory_groups_remain_disjoint_and_lazy() {
    for i in 0..256 {
        let mut r = Resources::new(0, true, false);
        assert_eq!(r.memory(0, 1 + 4 * i), 0);
        assert_eq!(r.ray(32 + 4 * i), [1, 2, 3]);
        assert_eq!(r.memory(0, 128), 0);
        assert_eq!(r.memory(1, 1 + 4 * i), 0);
        assert_eq!(r.memory(2, i + 1), 1);
        assert_eq!(r.memory(3, i + 2), 2);
        assert_eq!(r.shared[0].words, i + 1);
        assert_eq!(r.shared[1].words, 256 * (i + 1));
        assert_eq!(r.locals[0].words, i + 1);
        assert_eq!(r.locals[1].words, 336);
        let cache = r.cache(5, i % 2 == 0);
        assert_eq!(r.cache(5, true), cache);
        assert_eq!(cache[5], if i % 2 == 0 { 9 } else { -1 });
        let ttu = r.memory(9, 0);
        assert_eq!(r.locals[ttu as usize].words, 48);
        assert!(r.locals[ttu as usize].zero);
        assert_eq!(r.constant(3), 5);
        r.note_read(5, None);
        assert_eq!(r.acceleration(i % 32), 6);
        assert_eq!(r.acceleration(i % 32), 6);
        assert_eq!(r.storage(0, i, true), Some(7));
        let result = reflect(&r);
        assert_eq!(result["cbufs"], json!([{"binding":5,"slot":3,"fixed":0}]));
        assert_eq!(
            result["sbufs"],
            json!([{"binding":7,"slot":0,"cb_slot":0,"cb_offset":i,"flags":1}])
        );
    }
}

#[test]
fn invalid_guest_banks_and_descriptor_ranges_fail_before_codegen() {
    for i in 0..256 {
        let mut ctx = Context::default();
        let slot = if i % 2 == 0 { 28 + i } else { -i };
        assert_eq!(ctx.resources.constant(slot), -1);
        assert!(finalize(&mut ctx).is_err());
        let mut ctx = Context::default();
        ctx.resources
            .texture(op::TEXTURE_SAMPLE, 3, 0, 0, 0, 0, i32::MAX - i, false);
        ctx.resources
            .texture(op::TEXTURE_SAMPLE, 3, 0, 0, 0, 1, i + 1, false);
        assert!(finalize(&mut ctx).is_err());
    }
}
