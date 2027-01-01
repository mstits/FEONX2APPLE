// SPDX-License-Identifier: MIT
use super::*;

const EXIT: u64 = 0xe300_0000_0007_000f;
const NOP: u64 = 0x50b0_0000_0007_0000;
const PT: u128 = 7 << 12 | 7 << 87;

fn sm50(ops: &[u64]) -> Vec<u8> {
    ops.iter().flat_map(|op| op.to_le_bytes()).collect()
}

fn sm86(ops: &[u128]) -> Vec<u8> {
    ops.iter().flat_map(|op| op.to_le_bytes()).collect()
}

fn maxwell(pc: u64, word: u64) -> Op {
    let image = decode_cfg::Image {
        code: &word.to_le_bytes(),
        start: 0,
        constants: &[],
        slots: &decode_table::TABLE.slots,
        rows: &decode_table::TABLE.metadata,
    };
    let mut decoded = image.op(0).unwrap();
    decoded.pc = pc;
    Op::maxwell(&decoded)
}

#[test]
fn dispatch_preserves_predication_and_planner_identity() {
    // Independent FNV-1a traces from the pinned InstTable.GetOp (all
    // 14-bit prefixes) and AmpereTable.GetOp (all 12-bit opcodes). Each
    // record starts with the numeric name, little-endian InstProps and
    // NUL-terminated name. Ampere appends the booleans HasUniformGuard,
    // ReadsConstantBank, WritesRd(GPR), WritesRd(UR), in that order.
    fn record(bytes: &mut Vec<u8>, op: Op) {
        bytes.push(op.name);
        bytes.extend(op.props.to_le_bytes());
        bytes.extend(op.name_str().bytes());
        bytes.push(0);
    }
    fn fingerprint(bytes: &[u8]) -> u64 {
        bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &byte| {
            (h ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        })
    }

    let mut bytes = Vec::new();
    for prefix in 0..16384u64 {
        let lo = prefix << 50 | ((prefix & 15) << 16) | 0xdead;
        let op = maxwell(8, lo);
        assert_eq!(op.plan_input(), [u64::from(op.row), lo, 0]);
        assert_eq!(op.pred, (prefix & 7) as i32);
        assert_eq!(op.inverted, prefix & 8 != 0);
        assert_eq!(op.name_str() == "Invalid", op.emitter == "null");
        assert!(!op.reads_constant_bank() && !op.has_uniform_guard);
        record(&mut bytes, op);
    }
    assert_eq!(fingerprint(&bytes), 0x0438_54aa_018a_f051);
    bytes.clear();
    for code in 0..4096u64 {
        let hi = code * 0x1379;
        let lo = code | ((code & 15) << 12) | (0xdead << 48);
        let op = Op::ampere(16, amp_decode::Op((hi as u128) << 64 | lo as u128));
        assert_eq!(op.plan_input(), [u64::MAX, lo, hi]);
        assert_eq!(op.pred, (code & 7) as i32);
        assert_eq!(op.inverted, code & 8 != 0);
        assert_eq!(op.name_str() == "Invalid", op.emitter == "AUnsupported");
        record(&mut bytes, op);
        let slot = amp_table::DISPATCH.slots[code as usize];
        bytes.extend([
            u8::from(op.has_uniform_guard),
            u8::from(op.reads_constant_bank()),
            u8::from(slot & amp_table::GPR != 0),
            u8::from(slot & amp_table::UR != 0),
        ]);
    }
    assert_eq!(fingerprint(&bytes), 0x7ff9_1297_a0cc_8b73);
}

#[test]
fn relative_targets_sign_extend_and_wrap() {
    for i in 0..256u64 {
        let pc = i.wrapping_mul(0x1234_abcd_5678_fed0);
        for offset in [-(1 << 23), -(i as i64), 0, i as i64, (1 << 23) - 1] {
            let lo = 0xe240_0000_0007_000f | ((offset as u64 & 0xff_ffff) << 20);
            let op = maxwell(pc, lo);
            assert_eq!(op.target(), pc.wrapping_add_signed(offset + 8));
            assert_eq!(op.emitter, "Bra");
            assert_eq!(op.name_str(), "Bra");
        }
        for words in [-(1 << 47), -(i as i64), 0, i as i64, (1 << 47) - 1] {
            let raw = PT | 0x947 | ((words as u128 & 0xffff_ffff_ffff) << 34);
            let op = Op::ampere(pc, amp_decode::Op(raw));
            assert_eq!(op.target(), pc.wrapping_add_signed(4 * words + 16));
            assert_eq!(op.emitter, "ABra");
            assert_eq!(op.name_str(), "Bra");
        }
    }
}

#[test]
fn maxwell_uses_relative_addresses_and_preserves_both_pop_consumers() {
    for n in 0..256u64 {
        let pred = n % 7;
        let offset = n * 8;
        // SSY, @P# SYNC, SYNC, scheduling word, EXIT.
        let mut code = vec![0xaa; offset as usize];
        code.extend(sm50(&[
            EXIT,
            0xe290_0000_0180_0000,
            0xf0f8_0000_0000_0000 | pred << 16,
            0xf0f8_0000_0007_0000,
            !n,
            EXIT,
        ]));
        let decoded = decode(&code, offset, &[], 0, &[], false, None).unwrap();
        let f = &decoded.functions[0];
        assert_eq!(f.address, 0);
        assert!(f.callers.is_empty());
        assert_eq!(f.blocks.len(), 3);
        let b = &f.blocks[0];
        assert_eq!((b.address, b.end), (0, 24));
        assert_eq!(b.ops[0].pc, 8);
        assert_eq!(b.ops[0].target(), 40);
        assert_eq!(b.ops[1].pred, pred as i32);
        assert_eq!(b.ops[0].emitter, "FlowPush");
        assert!(b.falls_through);
        assert_eq!(b.successors, [24, 40]);
        for block in &f.blocks[..2] {
            assert_eq!(block.sync_targets, [(8, 0, 40)]);
        }
        let tail = &f.blocks[2];
        assert_eq!(tail.predecessors, [0, 24]);
        assert_eq!(tail.ops[0].emitter, "Exit");
        assert!(!tail.falls_through);
    }
}

#[test]
fn explicit_and_indexed_attributes_remain_distinct() {
    for i in 0..512u64 {
        let read = i % 128;
        let write = (i * 7) % 32;
        let indexed = i >> 7;
        let load = 0xefd8_0000_0007_ff00 | ((0x80 + read * 4) << 20);
        let store = 0xeff0_0000_0007_ff00 | ((0x80 + write * 16) << 20);
        let indexed_load = if indexed & 1 != 0 {
            0xefd8_0000_0007_0100
        } else {
            NOP
        };
        let indexed_store = if indexed & 2 != 0 {
            0xeff0_0000_0007_0100
        } else {
            NOP
        };
        let code = sm50(&[0, load, store, indexed_load, 0, indexed_store, EXIT]);
        let d = decode(&code, 0, &[], 1, &[], false, None).unwrap();
        assert_eq!(d.indexing, indexed as i32);
        assert_eq!(d.inputs, [read as i32]);
        assert_eq!(d.outputs, [write as i32]);
        assert_eq!(
            d.input_mask(),
            1 << (read / 4) | if indexed & 1 != 0 { 0xffff } else { 0 }
        );
        assert_eq!(
            d.output_mask(),
            1 << write | if indexed & 2 != 0 { 0xffff } else { 0 }
        );
    }
}

#[test]
fn maxwell_indirect_branch_reports_only_missing_c1_words() {
    for n in 0..256u64 {
        let count = 1 + n / 16;
        let base = (n % 16) * 4;
        let code = sm50(&[
            0,
            NOP,
            0x3820_0380_0007_0405 | ((count - 1) << 20),
            0x3848_0000_0027_0506,
            0,
            0xef94_0010_0007_0607 | (base << 20),
            0xe250_0000_0007_070f,
            EXIT,
        ]);
        let bytes = base + 4 * count;
        let constants = vec![0; bytes as usize];
        for missing in 0..=count {
            let available = bytes - missing * 4;
            let d = decode(
                &code,
                0,
                &constants[..available as usize],
                0,
                &[],
                false,
                None,
            )
            .unwrap();
            assert_eq!(d.cb1_size, bytes as i32);
            assert_eq!(d.functions[0].blocks[0].successors, [56]);
            if missing == 0 {
                assert!(d.missing.is_empty());
            } else {
                assert_eq!(d.missing, [(available as i32, missing as i32)]);
            }
        }
    }
}

#[test]
fn ampere_retry_distinguishes_called_subroutine_from_nonreturning_tail() {
    for n in 0..256u128 {
        let attr = n % 128;
        let mut ops = vec![PT | 0x944 | 32 << 32, PT | 0x526, PT | 0x94d];
        ops.push(PT | 0x321 | 255 << 24 | (0x80 + attr * 4) << 40);
        ops.extend(std::iter::repeat_n(PT | 0x918, n as usize));
        for returns in [true, false] {
            ops.push(PT | if returns { 0x950 } else { 0x94d });
            let d = decode(&sm86(&ops), 0, &[], 1, &[], true, None).unwrap();
            let entry = &d.functions[0].blocks[0];
            assert_eq!(entry.ops[0].target(), 48);
            assert!(entry.falls_through);
            assert_eq!(d.inputs, [attr as i32]);
            assert_eq!(d.indexing, 1);
            if returns {
                assert_eq!(d.functions[1].callers, [0]);
                assert_eq!(d.functions[1].address, 48);
                assert_eq!(entry.successors, [16]);
                assert_eq!(d.usage_indexing, 1);
            } else {
                assert_eq!(d.functions.len(), 1);
                assert_eq!(entry.successors, [48]);
                assert_eq!(d.usage_indexing, 0);
                assert_eq!(d.input_mask(), 1 << (attr / 4));
            }
            ops.pop();
        }
    }
}

#[test]
fn ampere_direct_control_flow_checks_rt_extent_and_alignment() {
    for n in 0..256u64 {
        let address = n * 16;
        let mut code = vec![0; address as usize];
        code.extend(sm86(&[PT | 0x950]));
        let run = |entries: &[u64]| decode(&code, 0, &[], 0, &[], true, Some(entries));
        let d = run(&[address, address]).unwrap();
        assert_eq!(d.functions.len(), 1);
        let b = &d.functions[0].blocks[0];
        assert_eq!(b.address, address);
        assert_eq!(b.end, address + 16);
        assert!(!b.falls_through);
        assert!(run(&[]).unwrap_err().to_string().contains("aligned"));
        assert!(run(&[address + n % 15 + 1]).is_err());
        assert!(
            run(&[address + 16])
                .unwrap_err()
                .to_string()
                .contains("truncated")
        );
    }
    assert!(decode(&sm50(&[0, NOP]), 0, &[], 0, &[], false, None).is_err());
    assert!(decode(&[], 0, &[], 0, &[], false, Some(&[0])).is_err());
}

#[test]
fn ampere_jump_table_preserves_discovery_order_and_register_bank() {
    // The original decoder visits two targets. It skips address zero and
    // repeated entries, and stops after reading the first unaligned target.
    for base in 0..256u128 {
        let (load, branch) = if base & 1 == 0 {
            (0xabb, 0x958)
        } else {
            (0xb82, 0x949)
        };
        let reg = (base >> 1) & 63;
        let code = sm86(&[
            PT | load | reg << 16 | 1 << 54 | base << 38,
            PT | branch | reg << 24,
            PT | 0x918,
            PT | 0x94d,
            PT | 0x94d,
        ]);
        let mut c1 = vec![0; base as usize];
        for offset in [-32_i32, 16, 16, 32, 17, 0] {
            c1.extend(offset.to_le_bytes());
        }
        let d = decode(&code, 0, &c1, 0, &[], true, None).unwrap();
        let blocks = &d.functions[0].blocks;
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].successors, [48, 64]);
        assert_eq!(blocks[1].predecessors, [0]);
        assert_eq!(blocks[2].predecessors, [0]);
        assert_eq!(d.cb1_size, base as i32 + 20);
        assert!(d.missing.is_empty());
    }
}

#[test]
fn ampere_non_rt_empty_targets_and_unaligned_input() {
    for start in 0..16 {
        let mut code = vec![0; start];
        code.extend(sm86(&[PT | 0x947, PT | 0x94d]));
        for tail in 0..=16 {
            let bytes = &code[..start + 16 + tail];
            let d = decode(bytes, start as u64, &[], 0, &[], true, None).unwrap();
            let blocks = &d.functions[0].blocks;
            assert_eq!(blocks.len(), 2);
            assert_eq!(blocks[0].successors, [16]);
            assert_eq!(blocks[1].address, 16);
            assert_eq!(blocks[1].ops.len(), usize::from(tail == 16));
            assert_eq!(blocks[1].end, if tail == 16 { 32 } else { 16 });
            assert!(!blocks[1].falls_through);
        }
    }
}
