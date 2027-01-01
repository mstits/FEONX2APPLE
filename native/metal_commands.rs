// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Read-only lookahead over flattened NVN commands. Each caller owns its
//! cursor. Replay owns the records, linked call targets and remaining handles
//! for the duration of a scan. Nothing here retains a command after return.

use core::ptr;

// Canonical opcodes, checked against nvn_obj.h by the renderer adapter.
const END: u32 = 0;
const JUMP: u32 = 1;
const CALL: u32 = 3;
const REPORT_COUNTER: u32 = 5;
const COPY_B2B: u32 = 6;
const UPDATE_UB: u32 = 7;
const VIEWPORTS: u32 = 11;
const BIND_PROGRAM: u32 = 14;
const DRAW: u32 = 25;
const DRAW_IDX: u32 = 26;
const DISPATCH: u32 = 27;
const BARRIER: u32 = 28;
const SET_TEX_POOL: u32 = 29;
const SET_SAMP_POOL: u32 = 30;
const COPY_STRIDE: u32 = 32;
const BLEND_COLOR: u32 = 33;
const COPY_T2B: u32 = 34;
const BIND_IMG: u32 = 35;
const RESET_COUNTER: u32 = 37;
const CLEAR_BUF: u32 = 39;
const DEPTH_CLAMP: u32 = 40;
const TF_BIND: u32 = 43;
const RAST_DISCARD: u32 = 45;
const BIND_VBUF1: u32 = 50;
const ALPHA_REF: u32 = 52;
const PUSH_CONST: u32 = 53;
const MULTI_DRAW: u32 = 55;
const AS_BUILD: u32 = 60;
const AS_COPY: u32 = 61;
const RT_DISPATCH: u32 = 63;
const DEPTH_BOUNDS: u32 = 64;

#[repr(C)]
#[derive(Clone, Copy)]
struct Header {
    op: u32,
    size: u32,
}

// Fits the two integer return registers of the Apple arm64 ABI.
#[repr(C)]
struct Command {
    address: *const u8,
    header: Header,
}

impl Command {
    const NONE: Self = Self {
        address: ptr::null(),
        header: Header { op: END, size: 0 },
    };

    // Only used with the canonical payload type of this operation.
    unsafe fn payload<T: Copy>(&self) -> T {
        unsafe {
            self.address
                .add(size_of::<Header>())
                .cast::<T>()
                .read_unaligned()
        }
    }
}

#[repr(C)]
struct Cursor {
    next: *const u8,
    returns: [*const u8; 8],
    depth: i32,
    handle: i32,
    bad: i32,
    pass_multi: i32,
}

#[derive(Clone, Copy)]
struct Remaining {
    handles: *const u64,
    count: i32,
}

const _: () = {
    assert!(size_of::<Header>() == 8);
    assert!(size_of::<Command>() == 16);
    assert!(size_of::<Cursor>() == 88);
    assert!(core::mem::offset_of!(Cursor, depth) == 72);
};

impl Cursor {
    // The live replay stack may be deeper than the speculative stack.
    unsafe fn start(
        next: *const u8,
        returns: *const *const u8,
        depth: i32,
        pass_multi: bool,
    ) -> Option<Self> {
        if next.is_null() || !(0..=8).contains(&depth) {
            return None;
        }
        let mut cursor = Self {
            next,
            returns: [ptr::null(); 8],
            depth,
            handle: 0,
            bad: 0,
            pass_multi: i32::from(pass_multi),
        };
        if depth != 0 {
            unsafe {
                ptr::copy_nonoverlapping(returns, cursor.returns.as_mut_ptr(), depth as usize)
            };
        }
        Some(cursor)
    }

    // One step can cross several lists. The hop limit applies per result,
    // independently of the logical command budget used by each consumer.
    // SAFETY: the driver supplies a live flattened stream. Each reached
    // header and each link payload must remain readable until this call ends.
    #[inline(always)]
    unsafe fn advance(&mut self, rest: Remaining) -> Option<Command> {
        let mut p = self.next;
        for _ in 0..1_000_000 {
            if p.is_null() {
                self.next = p;
                return None;
            }
            let header = unsafe { p.cast::<Header>().read_unaligned() };
            let command = Command { address: p, header };
            let following = p.wrapping_add(header.size as usize);
            match header.op {
                END => {
                    if self.depth != 0 {
                        self.depth -= 1;
                        p = self.returns[self.depth as usize];
                    } else if self.handle < rest.count {
                        p = unsafe { *rest.handles.add(self.handle as usize) } as *const u8;
                        self.handle += 1;
                    } else {
                        self.next = ptr::null();
                        return None;
                    }
                }
                JUMP => p = unsafe { command.payload() },
                CALL => {
                    let depth = self.depth;
                    let Some(slot) = self.returns.get_mut(depth as usize) else {
                        break;
                    };
                    *slot = following;
                    self.depth = depth + 1;
                    p = unsafe { command.payload() };
                }
                // Speculative work cannot move past an unresolved indirect
                // multi-draw. Observers such as visibility may step over it.
                MULTI_DRAW if self.pass_multi == 0 => break,
                _ => {
                    self.next = following;
                    return Some(command);
                }
            }
        }
        self.next = p;
        self.bad = 1;
        None
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_op_next(cursor: *mut Cursor, handles: *const u64, count: i32) -> Command {
    unsafe { (*cursor).advance(Remaining { handles, count }) }.unwrap_or(Command::NONE)
}

// Count unless the next samples-passed command discards the result. The
// queue stores its own lookahead hint in the two high bits of the counter.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vis_need(
    next: *const u8,
    returns: *const *const u8,
    depth: i32,
    handles: *const u64,
    count: i32,
) -> i32 {
    let Some(mut cursor) = (unsafe { Cursor::start(next, returns, depth, true) }) else {
        return 1;
    };
    let rest = Remaining { handles, count };
    for _ in 0..20_000 {
        let Some(command) = (unsafe { cursor.advance(rest) }) else {
            break;
        };
        let op = command.header.op;
        if matches!(op, RESET_COUNTER | REPORT_COUNTER) {
            let counter = unsafe { command.payload::<u64>() } & !(3 << 62);
            if counter == 1 {
                return i32::from(op == REPORT_COUNTER);
            }
        }
    }
    1
}

// An optimistic precheck for compute hoisting. The full pass still proves
// resource dependencies, but can skip its state snapshot if this returns 0.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_dispatch_ahead(
    next: *const u8,
    returns: *const *const u8,
    depth: i32,
    handles: *const u64,
    count: i32,
    barriers: u32,
) -> i32 {
    let Some(mut cursor) = (unsafe { Cursor::start(next, returns, depth, false) }) else {
        return 0;
    };
    let rest = Remaining { handles, count };
    for _ in 0..4096 {
        let Some(command) = (unsafe { cursor.advance(rest) }) else {
            break;
        };
        match command.header.op {
            DISPATCH => return 1,
            BARRIER => {
                if unsafe { command.payload::<u32>() } & !barriers != 0 {
                    break;
                }
            }
            VIEWPORTS..=DRAW_IDX
            | SET_TEX_POOL
            | SET_SAMP_POOL
            | COPY_STRIDE
            | BLEND_COLOR
            | BIND_IMG
            | DEPTH_CLAMP
            | TF_BIND
            | RAST_DISCARD..=BIND_VBUF1
            | ALPHA_REF
            | PUSH_CONST
            | DEPTH_BOUNDS => (),
            _ => break,
        }
    }
    0
}

// Keep long runs of irrelevant commands on this side of the ABI. Return
// only a binding or a draw the renderer must inspect. Even skipped commands
// spend one unit of the caller's original budget.
const PROGRAMS: u32 = 0;
const INDIRECT: u32 = 1;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_op_select(
    cursor: *mut Cursor,
    handles: *const u64,
    count: i32,
    budget: *mut i32,
    mode: u32,
) -> Command {
    let rest = Remaining { handles, count };
    let cursor = unsafe { &mut *cursor };
    let mut remaining = unsafe { *budget };
    let mut result = Command::NONE;
    while remaining > 0 {
        let Some(command) = (unsafe { cursor.advance(rest) }) else {
            break;
        };
        remaining -= 1;
        let op = command.header.op;
        if mode == PROGRAMS {
            if op == BIND_PROGRAM {
                result = command;
                break;
            }
            continue;
        }
        // A buffer write can invalidate every later conversion.
        match op {
            DISPATCH | RT_DISPATCH | AS_BUILD | AS_COPY | COPY_B2B | UPDATE_UB | CLEAR_BUF
            | COPY_T2B => break,
            DRAW_IDX => {
                result = command;
                break;
            }
            DRAW if mode == INDIRECT => {
                result = command;
                break;
            }
            _ => (),
        }
    }
    unsafe {
        *budget = remaining;
    }
    result
}

#[cfg(feo_host_msl)]
#[path = "metal_pass.rs"]
mod pass;
