// SPDX-License-Identifier: MIT
//! Raw memory grouping and loop placement, adapted from nxnative's
//! GlobalToStorage.cs and GlobalToStorage.UnifiedGmem.cs (Ryujinx Team
//! and Contributors). All indices are local to one shader function.
use std::collections::HashMap;

const PAGE: i32 = 4096;
const MAX_OPS: i32 = 64;
const MAX_BASES: usize = 2;
const ALWAYS: i32 = -1;
const UNKNOWN: i32 = -2;

fn take<'a>(words: &mut &'a [i32], count: usize) -> Option<&'a [i32]> {
    let (head, rest) = words.split_at_checked(count)?;
    *words = rest;
    Some(head)
}
fn pop(words: &mut &[i32]) -> Option<usize> {
    usize::try_from(take(words, 1)?[0]).ok()
}

struct Tree<'a> {
    parents: &'a [i32],
    depths: Vec<usize>,
}

impl<'a> Tree<'a> {
    fn read(input: &mut &'a [i32]) -> Option<Self> {
        let n = pop(input)?;
        let parents = take(input, n)?;
        if n == 0 || parents.iter().any(|&p| p < -1 || p >= n as i32) {
            return None;
        }
        // Validate even disconnected dominator chains. A root can point
        // to itself, and absent dominators permit only same-block grouping.
        let mut depths = vec![0; n];
        let mut path = Vec::new();
        for start in 0..n {
            let mut block = start;
            while depths[block] == 0 {
                let parent = parents[block];
                if parent < 0 || parent as usize == block {
                    depths[block] = 1;
                    break;
                }
                depths[block] = usize::MAX;
                path.push(block);
                block = parent as usize;
            }
            if depths[block] == usize::MAX {
                return None;
            }
            let mut depth = depths[block];
            for v in path.drain(..).rev() {
                depth += 1;
                depths[v] = depth;
            }
        }
        Some(Self { parents, depths })
    }

    fn parent(&self, block: usize) -> Option<usize> {
        let parent = self.parents[block] as usize;
        (parent != block && parent < self.parents.len()).then_some(parent)
    }
    fn common(&self, mut a: usize, mut b: usize) -> Option<usize> {
        while a != b {
            if self.depths[a] >= self.depths[b] {
                a = self.parent(a)?;
            } else {
                b = self.parent(b)?;
            }
        }
        Some(a)
    }
    fn dominates(&self, a: usize, mut b: usize) -> bool {
        if a == b {
            return true;
        }
        if self.parents[0] < 0 {
            return false;
        }
        while self.depths[b] > self.depths[a] {
            b = self.parents[b] as usize;
        }
        a == b
    }
    fn available(&self, def: i32, block: usize) -> bool {
        def == ALWAYS || (def >= 0 && self.dominates(def as usize, block))
    }
    fn valid_def(&self, def: i32) -> bool {
        (UNKNOWN..self.parents.len() as i32).contains(&def)
    }
}

// Row layout: signed bucket, block, byte offset, byte width, definition
// blocks for the base pair and dynamic offset, and two handle definitions.
// Each contiguous bucket shares the same canonical base. A negative bucket
// denotes a bindless handle, whose extra setup is worthwhile from three loads.
type Load = [i32; 9];

fn resolve(tree: &Tree<'_>, seed: &Load, block: usize) -> Option<bool> {
    if !tree.available(seed[6], block) {
        return None;
    }
    if tree.available(seed[4], block) && tree.available(seed[5], block) {
        return Some(false);
    }
    (seed[0] < 0 && tree.available(seed[7], block) && tree.available(seed[8], block))
        .then_some(true)
}

pub(crate) fn groups(mut input: &[i32]) -> Option<Vec<i32>> {
    let tree = Tree::read(&mut input)?;
    let (rows, tail) = input.as_chunks::<9>();
    if !tail.is_empty()
        || rows.iter().any(|r| {
            r[1] as usize >= tree.parents.len()
                || !(0..=PAGE).contains(&r[2])
                || !(1..=16).contains(&r[3])
                || r[4..].iter().any(|&d| !tree.valid_def(d))
        })
    {
        return None;
    }
    let mut output = Vec::with_capacity(rows.len() * 8);
    let mut used = vec![false; rows.len()];
    let mut members = Vec::new();
    let mut start = 0;
    while start < rows.len() {
        let key = rows[start][0];
        let min_size = if key < 0 { 3 } else { 2 };
        let mut end = start + 1;
        while end < rows.len() && rows[end][0] == key {
            end += 1;
        }
        // First use only dominating anchors. Then allow speculation across
        // at least three distinct sibling blocks with available operands.
        for speculate in [false, true] {
            if end - start < min_size || (speculate && tree.parents[0] < 0) {
                break;
            }
            for i in start..end {
                if used[i] {
                    continue;
                }
                let seed = &rows[i];
                let block = seed[1] as usize;
                let mut common = block;
                let mut reconstruct = false;
                if speculate {
                    let Some(handle) = resolve(&tree, seed, common) else {
                        continue;
                    };
                    reconstruct = handle;
                }
                let mut min = seed[2];
                let mut max = min;
                let mut limit = min + seed[3];
                let mut second = None;
                let mut three = false;
                members.clear();
                members.push(i);
                for j in i + 1..end {
                    if used[j] {
                        continue;
                    }
                    let next = &rows[j];
                    let low = min.min(next[2]);
                    let high = limit.max(next[2] + next[3]);
                    if high - low > PAGE {
                        continue;
                    }
                    let other = next[1] as usize;
                    if speculate {
                        let Some(lca) = tree.common(common, other) else {
                            continue;
                        };
                        let Some(handle) = resolve(&tree, seed, lca) else {
                            continue;
                        };
                        common = lca;
                        reconstruct = handle;
                        if other != block && *second.get_or_insert(other) != other {
                            three = true;
                        }
                    } else if !tree.dominates(block, other) {
                        continue;
                    }
                    min = low;
                    max = max.max(next[2]);
                    limit = high;
                    members.push(j);
                }
                if members.len() < min_size || (speculate && (!three || common == block)) {
                    continue;
                }
                for &member in &members {
                    used[member] = true;
                    output.extend([
                        member as i32,
                        i as i32,
                        if speculate { common as i32 } else { -1 },
                        i32::from(reconstruct),
                        min,
                        max,
                        limit,
                        members.len() as i32,
                    ]);
                }
            }
        }
        start = end;
    }
    Some(output)
}

struct Loops {
    enclosing: Vec<Vec<usize>>,
    counts: Vec<i32>,
    sites: Vec<usize>,
}

impl Loops {
    fn read(tree: &Tree<'_>, input: &mut &[i32]) -> Option<Self> {
        let n = tree.parents.len();
        let mut counts = vec![0i32; n];
        let mut sites = Vec::new();
        let mut pred = Vec::with_capacity(n);
        let mut raw = Vec::with_capacity(n);
        for block in 0..n {
            raw.push(i32::try_from(pop(input)?).ok()?);
            if pop(input)? != 0 {
                sites.push(block);
            }
            let len = pop(input)?;
            let edges = take(input, len)?;
            if edges.iter().any(|&i| i as usize >= n) {
                return None;
            }
            pred.push(edges);
        }
        let mut enclosing = vec![Vec::new(); n];
        let mut stack = Vec::new();
        let mut seen = vec![usize::MAX; n];
        for header in 0..n {
            // The predecessor closure of all dominated back edges ends
            // at its header. Merge latches before counting raw operations.
            for &p in pred[header] {
                if !tree.dominates(header, p as usize) {
                    continue;
                }
                if seen[header] != header {
                    seen[header] = header;
                    enclosing[header].push(header);
                    counts[header] = raw[header];
                }
                stack.push(p as usize);
                while let Some(node) = stack.pop() {
                    if seen[node] == header {
                        continue;
                    }
                    seen[node] = header;
                    enclosing[node].push(header);
                    counts[header] = counts[header].saturating_add(raw[node]);
                    stack.extend(pred[node].iter().map(|&i| i as usize));
                }
            }
        }
        for nest in &mut enclosing {
            nest.sort_unstable_by_key(|&h| std::cmp::Reverse(tree.depths[h]));
        }
        Some(Self {
            enclosing,
            counts,
            sites,
        })
    }

    fn lift(
        &self,
        tree: &Tree<'_>,
        block: usize,
        defs: &[i32],
        gate: impl Fn(usize) -> bool,
    ) -> Option<(usize, &[usize])> {
        let nest = &self.enclosing[block];
        let mut result = None;
        for (index, &h) in nest.iter().enumerate() {
            let Some(pre) = tree.parent(h) else { break };
            if !gate(h) || defs.iter().any(|&d| !tree.available(d, pre)) {
                break;
            }
            result = Some((pre, &nest[..=index]));
        }
        result
    }
    fn header(&self, tree: &Tree<'_>) -> Option<usize> {
        let mut lcd = None;
        for &site in &self.sites {
            lcd = match lcd {
                None => Some(site),
                Some(prev) => tree.common(prev, site),
            };
        }
        let mut block = lcd?;
        // Follow the first containing header in block order, as the
        // managed dictionary does, until the header load is outside loops.
        while let Some(pre) = self.enclosing[block]
            .iter()
            .filter(|&&h| tree.parent(h).is_some())
            .min()
            .and_then(|&h| tree.parent(h))
        {
            if tree.depths[pre] >= tree.depths[block] {
                return None;
            }
            block = pre;
        }
        Some(block)
    }
}

struct Candidate {
    key: (i32, i32, usize, bool),
    weight: usize,
    loops: Vec<usize>,
    targets: Vec<usize>,
}

// Equal weights can compete for the last hoist slot. Match List.Sort's
// median-of-three partitions and small-range insertion order, including
// its depth-limited heap fallback.
fn rank(indices: &mut [usize], depth: u32, w: impl Fn(usize) -> usize + Copy) {
    let n = indices.len();
    if n == 3 {
        // The three-element special case can reverse two tied weights
        // when the last item moves to the front.
        for (i, j) in [(0, 1), (0, 2), (1, 2)] {
            if w(indices[i]) < w(indices[j]) {
                indices.swap(i, j);
            }
        }
        return;
    }
    if n <= 16 {
        for i in 1..n {
            let mut j = i;
            while j > 0 && w(indices[j]) > w(indices[j - 1]) {
                indices.swap(j, j - 1);
                j -= 1;
            }
        }
        return;
    }
    if depth == 0 {
        let down = |a: &mut [usize], mut root: usize| {
            while root * 2 + 1 < a.len() {
                let mut child = 2 * root + 1;
                if child + 1 < a.len() && w(a[child + 1]) < w(a[child]) {
                    child += 1;
                }
                if w(a[root]) <= w(a[child]) {
                    break;
                }
                a.swap(root, child);
                root = child;
            }
        };
        for i in (0..n / 2).rev() {
            down(indices, i);
        }
        for end in (1..n).rev() {
            indices.swap(0, end);
            down(&mut indices[..end], 0);
        }
        return;
    }
    let mid = (n - 1) / 2;
    for (i, j) in [(0, mid), (0, n - 1), (mid, n - 1)] {
        if w(indices[i]) < w(indices[j]) {
            indices.swap(i, j);
        }
    }
    let pivot = w(indices[mid]);
    indices.swap(mid, n - 2);
    let mut left = 0;
    let mut right = n - 2;
    loop {
        left += 1;
        while w(indices[left]) > pivot {
            left += 1;
        }
        right -= 1;
        while w(indices[right]) < pivot {
            right -= 1;
        }
        if left >= right {
            break;
        }
        indices.swap(left, right);
    }
    indices.swap(left, n - 2);
    rank(&mut indices[..left], depth - 1, w);
    rank(&mut indices[left + 1..], depth - 1, w);
}

fn ranked(count: usize, weight: impl Fn(usize) -> usize + Copy) -> Vec<usize> {
    let mut indices: Vec<_> = (0..count).collect();
    rank(
        &mut indices,
        2 * (usize::BITS - count.leading_zeros()),
        weight,
    );
    indices
}

// Graph records carry global-op count, header-use bit and predecessor
// list. Operand definitions follow, then seven words per placement option:
// target, block, member count, base pair IDs, dynamic definition, flags.
// Group rows precede the alternative address pairs of individual operations.
pub(crate) fn hoist(mut input: &[i32]) -> Option<Vec<i32>> {
    let tree = Tree::read(&mut input)?;
    let mut loops = Loops::read(&tree, &mut input)?;
    let operands = pop(&mut input)?;
    let defs = take(&mut input, operands)?;
    let targets = pop(&mut input)?;
    let (rows, tail) = input.as_chunks::<7>();
    if !tail.is_empty()
        || targets > rows.len()
        || defs.iter().any(|&d| !tree.valid_def(d))
        || rows.iter().any(|r| {
            r[0] as usize >= targets
                || r[1] as usize >= tree.parents.len()
                || r[2] < 0
                || r[3] as usize >= operands
                || r[4] as usize >= operands
                || !tree.valid_def(r[5])
        })
    {
        return None;
    }
    let mut out = vec![[-1i32; 5]; targets];
    let mut spent = vec![0; tree.parents.len()];
    // Whole addresses get first choice, in descending group size.
    let group_count = rows.iter().take_while(|r| r[2] != 0).count();
    let groups = ranked(group_count, |i| rows[i][2] as usize);
    for &idx in &groups {
        let [target, block, count, lo, hi, dyn_def, _] = rows[idx];
        if count > MAX_OPS {
            continue;
        }
        let required = [defs[lo as usize], defs[hi as usize], dyn_def];
        if let Some((pre, lifted)) =
            loops.lift(&tree, block as usize, &required, |h| spent[h] < MAX_BASES)
        {
            out[target as usize][0] = pre as i32;
            for &h in lifted {
                spent[h] += 1;
            }
        }
    }

    let mut by_key = HashMap::new();
    let mut pool: Vec<Candidate> = Vec::new();
    let mut chosen = vec![false; targets];
    let options = groups.iter().map(|&i| &rows[i]).chain(&rows[group_count..]);
    for &[target, block, count, lo, hi, _, flags] in options {
        let target = target as usize;
        let block = usize::try_from(out[target][0]).unwrap_or(block as usize);
        if count != 0 {
            loops.sites.push(block);
        }
        // A scalar operation can offer the original address or either
        // addend in preference order. Accept only its first invariant pair.
        if chosen[target] || count > MAX_OPS || flags & 1 == 0 || defs[lo as usize] == ALWAYS {
            continue;
        }
        let required = [defs[lo as usize], defs[hi as usize]];
        let Some((pre, lifted)) =
            loops.lift(&tree, block, &required, |h| loops.counts[h] <= MAX_OPS)
        else {
            continue;
        };
        chosen[target] = true;
        let key = (lo, hi, pre, flags & 2 != 0);
        let index = *by_key.entry(key).or_insert_with(|| {
            pool.push(Candidate {
                key,
                weight: 0,
                loops: lifted.to_vec(),
                targets: Vec::new(),
            });
            pool.len() - 1
        });
        let item = &mut pool[index];
        item.weight += count.max(1) as usize;
        item.targets.push(target);
    }
    for i in ranked(pool.len(), |i| pool[i].weight) {
        let item = &pool[i];
        if item.loops.iter().any(|&h| spent[h] >= MAX_BASES) {
            continue;
        }
        for &h in &item.loops {
            spent[h] += 1;
        }
        let (lo, hi, pre, _) = item.key;
        loops.sites.push(pre);
        for &target in &item.targets {
            out[target][1..].copy_from_slice(&[i as i32, pre as i32, lo, hi]);
        }
    }
    let mut words = Vec::with_capacity(1 + targets * 5);
    words.push(loops.header(&tree).map_or(-1, |h| h as i32));
    words.extend(out.into_iter().flatten());
    Some(words)
}

/// Plan all load groups (0) or loop hoists and the unified header (1) for
/// a shader. Errors return -1 and leave the output untouched.
///
/// # Safety
/// The caller pins disjoint, aligned arrays of the indicated word counts,
/// with initialized input and exclusively writable output.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_gmem_plan(
    mode: i32,
    input: *const i32,
    len: i32,
    output: *mut i32,
    capacity: i32,
) -> i32 {
    if input.is_null() || output.is_null() || len <= 0 || capacity < 0 {
        return -1;
    }
    // SAFETY: synchronous call with the pinned managed input span.
    let data = unsafe { std::slice::from_raw_parts(input, len as usize) };
    let result = match mode {
        0 => groups(data),
        1 => hoist(data),
        _ => None,
    };
    let Some(words) = result else { return -1 };
    if words.len() > capacity as usize {
        return -1;
    }
    // SAFETY: the owned result is disjoint and fits the output span.
    unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), output, words.len()) };
    words.len() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(mode: i32, input: &[i32], output: &mut [i32]) -> i32 {
        // SAFETY: The lengths describe the two disjoint slices.
        unsafe {
            feo_ryu_gmem_plan(
                mode,
                input.as_ptr(),
                input.len() as i32,
                output.as_mut_ptr(),
                output.len() as i32,
            )
        }
    }

    fn push(hash: &mut u64, values: &[i32]) {
        for &v in values {
            *hash = (*hash ^ u64::from(v as u32)).wrapping_mul(1_099_511_628_211);
        }
    }

    // Reference fingerprints from the pinned C# BuildRawCoalesceGroups
    // and ComputeUnifiedHdrBlock on the same synthetic functions.
    #[test]
    fn compare_512_anchored_and_sibling_windows() {
        let mut hash = 0;
        for test in 0..512 {
            let n = 5 + test % 23;
            let sibling = test % 2 == 0;
            let handles = test % 3 == 0;
            let mut input = vec![n, 0, 0];
            for i in 2..n {
                input.push(if sibling { 1 } else { i - 1 });
            }
            for i in 2..n {
                let mut k = (test * 37 + i * 119) % 4097;
                if i % 5 == 0 {
                    k = 0;
                }
                if i % 7 == 0 {
                    k = 4096;
                }
                let bytes = 4 << ((test + i) % 3);
                let (key, lo, hi) = if handles { (-1, i, i) } else { (1, 0, 1) };
                input.extend([key, i, k, bytes, lo, hi, ALWAYS, 0, ALWAYS]);
            }
            let mut out = [-99; 202];
            let used = run(0, &input, &mut out[1..201]);
            assert!(used >= 0 && used % 8 == 0);
            assert_eq!(out[0], -99);
            assert_eq!(out[1 + used as usize], -99);
            push(&mut hash, &[used / 8]);
            push(&mut hash, &out[1..1 + used as usize]);
        }
        assert_eq!(hash, 18_013_904_116_253_930_250);
    }

    fn loop_input(count: i32, nested: bool) -> Vec<i32> {
        // 0 -> 1 -> ... -> 6. Back edge 6 -> 2 and optional 5 -> 4.
        let mut input = vec![7, 0, 0, 1, 2, 3, 4, 5];
        for i in 0..7 {
            let site = i == 5;
            input.extend([if site { count } else { 0 }, i32::from(site)]);
            match i {
                0 => input.push(0),
                2 => input.extend([2, 1, 6]),
                4 if nested => input.extend([2, 3, 5]),
                _ => input.extend([1, i - 1]),
            }
        }
        input
    }

    #[test]
    fn compare_512_nested_loops_and_weighted_ties() {
        let mut hash = 0;
        for test in 0..512 {
            let n = 1 + test % 70;
            let bases = 1 + (test * 113) % 49;
            let mut input = loop_input(n, test % 2 == 0);
            input.push(bases + 1);
            for i in 0..bases {
                input.push(if (i + test) % 5 == 0 { 3 } else { 0 });
            }
            input.extend([ALWAYS, n]);
            for i in 0..n {
                let base = (i + test * 17) % bases;
                input.extend([i, 5, 0, base, bases, ALWAYS, 1]);
            }
            let mut out = [-99; 352];
            let len = run(1, &input, &mut out);
            assert_eq!(len, 1 + n * 5);
            assert_eq!(out[len as usize], -99);
            push(&mut hash, &out[..1]);
            for row in out[1..len as usize].as_chunks::<5>().0 {
                push(&mut hash, &row[2..4]);
            }
        }
        assert_eq!(hash, 3_435_885_027_296_651_112);
    }

    #[test]
    fn full_address_lifts_before_partial_bases() {
        let mut input = loop_input(12, true);
        // Full group available at block 1. Second group varies in both
        // loops. Its base shares the second slot with an ungrouped store.
        input.extend([4, 0, 0, 5, ALWAYS, 4]);
        input.extend([0, 5, 5, 0, 3, ALWAYS, 0]);
        input.extend([1, 5, 4, 1, 3, 5, 1]);
        input.extend([2, 5, 0, 2, 3, ALWAYS, 1]);
        input.extend([2, 5, 0, 1, 3, ALWAYS, 1]);
        input.extend([3, 5, 0, 0, 3, ALWAYS, 1]);
        let plan = hoist(&input).unwrap();
        assert_eq!(plan[0], 1);
        assert_eq!(plan[1], 1);
        assert_eq!(&plan[6..11], &[-1, 0, 1, 1, 3]);
        assert_eq!(&plan[11..16], &plan[6..11]);
        assert_eq!(&plan[16..], &[-1; 5]);
    }

    #[test]
    fn three_candidates_with_final_heavy_base_preserve_managed_tie() {
        let mut input = loop_input(8, false);
        input.extend([4, 0, 0, 0, ALWAYS, 8]);
        for (i, base) in [0, 0, 1, 1, 2, 2, 2, 2].into_iter().enumerate() {
            input.extend([i as i32, 5, 0, base, 3, ALWAYS, 1]);
        }
        let plan = hoist(&input).unwrap();
        let selected: Vec<_> = plan[1..].as_chunks::<5>().0.iter().map(|r| r[3]).collect();
        assert_eq!(selected, [-1, -1, 1, 1, 2, 2, 2, 2]);
    }

    #[test]
    fn rejected_plans_leave_output_untouched() {
        let mut output = [7; 32];
        for input in [
            &[][..],
            &[1],
            &[2, 1, 0],
            &[1, 3],
            &[1, 0, 3],
            &[1, 0, 1, 0, 4097, 4, 0, 0, -1, 0, 0],
        ] {
            assert_eq!(run(0, input, &mut output), -1);
        }
        let mut input = loop_input(1, false);
        input.extend([1, 0, 1, 0, 5, 0, 0, 0, ALWAYS, 1]);
        assert_eq!(run(1, &input, &mut output[..5]), -1);
        assert_eq!(run(2, &input, &mut output), -1);
        for len in 0..input.len() {
            assert_eq!(run(1, &input[..len], &mut output), -1);
        }
        assert_eq!(output, [7; 32]);
    }
}
