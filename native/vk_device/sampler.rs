// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Descriptor arrays retain an NSObject even after Vulkan destroys the
//! sampler handle. Keep the argument-buffer variant lazy and count its
//! lifetime until the *last* descriptor reference is released.
use super::*;
use crate::vk_view::SamplerPlan;

#[repr(C)]
struct Sampler {
    state: Id,
    owner: Id,
}

#[repr(C)]
struct States {
    descriptor: Id,
    ordinary: Id,
    argument: Id,
}

static COUNT: Mutex<usize> = Mutex::new(0);
static OFFSET: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" {
    fn objc_allocateClassPair(parent: Id, name: Text, extra: usize) -> Id;
    fn objc_registerClassPair(class: Id);
    fn class_addMethod(class: Id, selector: Id, imp: Data, types: Text) -> bool;
    fn class_addIvar(class: Id, name: Text, size: usize, align: u8, types: Text) -> bool;
    fn class_getInstanceVariable(class: Id, name: Text) -> Id;
    fn ivar_getOffset(ivar: Id) -> isize;
    fn class_getMethodImplementation(class: Id, selector: Id) -> Data;
}

unsafe fn states(owner: Id) -> *mut States {
    unsafe { owner.byte_add(OFFSET.load(Acquire)).cast() }
}
unsafe extern "C" fn state(owner: Id, _: Id) -> Id {
    unsafe { (*states(owner)).ordinary }
}
unsafe extern "C" fn descriptor(owner: Id, _: Id) -> Id {
    unsafe { (*states(owner)).descriptor }
}
// Inspection must not materialize an argument-buffer sampler.
unsafe extern "C" fn argument_state(owner: Id, _: Id) -> Id {
    let _guard = COUNT.lock().unwrap();
    unsafe { (*states(owner)).argument }
}
unsafe extern "C-unwind" fn argument(owner: Id, _: Id) -> Id {
    unsafe {
        let mut count = COUNT.lock().unwrap();
        let s = states(owner);
        if (*s).argument.is_null() {
            let limit = SAMPLER_LIMIT.load(Acquire);
            if *count < limit {
                let td = msg!((*s).descriptor, "copy" => Id);
                msg!(td, "setSupportArgumentBuffers:" => (), true => bool);
                (*s).argument = msg!(device(), "newSamplerStateWithDescriptor:" => Id, td => Id);
                release(td);
            }
            if (*s).argument.is_null() {
                warn_once!(
                    "argument-buffer sampler creation failed or reached maxArgumentBufferSamplerCount device limit %lu",
                    limit
                );
                return null_mut();
            }
            *count += 1;
        }
        (*s).argument
    }
}
unsafe extern "C" fn dealloc(owner: Id, selector: Id) {
    unsafe {
        let s = states(owner);
        if !(*s).argument.is_null() {
            let mut count = COUNT.lock().unwrap();
            *count = count.saturating_sub(1);
        }
        release((*s).argument);
        release((*s).ordinary);
        release((*s).descriptor);
        let parent: unsafe extern "C" fn(Id, Id) =
            std::mem::transmute(class_getMethodImplementation(class(c"NSObject"), selector));
        parent(owner, selector);
    }
}
unsafe fn sampler_class() -> Id {
    static CLASS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CLASS.get_or_init(|| unsafe {
        let cls = objc_allocateClassPair(class(c"NSObject"), c"VkSamplerMetal".as_ptr(), 0);
        assert!(!cls.is_null());
        let field = c"_states".as_ptr();
        assert!(class_addIvar(
            cls,
            field,
            size_of::<States>(),
            3,
            c"{States=@@@}".as_ptr()
        ));
        for (name, imp, abi) in [
            (c"state", state as Data, c"@@:"),
            (c"descriptor", descriptor as Data, c"@@:"),
            (c"argumentState", argument_state as Data, c"@@:"),
            (c"argumentSampler", argument as Data, c"@@:"),
            (c"dealloc", dealloc as Data, c"v@:"),
        ] {
            assert!(class_addMethod(
                cls,
                sel_registerName(name.as_ptr()),
                imp,
                abi.as_ptr()
            ));
        }
        objc_registerClassPair(cls);
        let offset = ivar_getOffset(class_getInstanceVariable(cls, field));
        OFFSET.store(offset as usize, Release);
        cls as usize
    }) as Id
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_sampler_attach(s: *mut Sampler, p: &SamplerPlan) {
    unsafe {
        init();
        pool(|| {
            let sd = temporary(c"MTLSamplerDescriptor");
            msg!(sd, "setMinFilter:" => (), p.min as usize => usize);
            msg!(sd, "setMagFilter:" => (), p.mag as usize => usize);
            msg!(sd, "setMipFilter:" => (), p.mip as usize => usize);
            msg!(sd, "setSAddressMode:" => (), p.address[0] as usize => usize);
            msg!(sd, "setTAddressMode:" => (), p.address[1] as usize => usize);
            msg!(sd, "setRAddressMode:" => (), p.address[2] as usize => usize);
            msg!(sd, "setMaxAnisotropy:" => (), p.anisotropy as usize => usize);
            if p.compare != 0 {
                msg!(sd, "setCompareFunction:" => (), p.op as usize => usize);
            }
            msg!(sd, "setBorderColor:" => (), p.border as usize => usize);
            msg!(sd, "setLodMinClamp:" => (), p.min_lod => f32);
            msg!(sd, "setLodMaxClamp:" => (), p.max_lod => f32);
            msg!(sd, "setNormalizedCoordinates:" => (), p.normalized != 0 => bool);
            msg!(sd, "setLodBias:" => (), p.bias => f32);
            let owner = msg!(sampler_class(), "new" => Id);
            let fields = states(owner);
            (*s).owner = owner;
            (*fields).descriptor = msg!(sd, "copy" => Id);
            let state = msg!(device(), "newSamplerStateWithDescriptor:" => Id, sd => Id);
            (*s).state = state;
            (*fields).ordinary = retain(state);
            if state.is_null() {
                log!("[RED] cannot create the sampler");
            }
            lifetime::track(s.cast(), lifetime::Kind::Sampler);
        });
    }
}

#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn feo_vk_sampler_drop(ptr: Id) {
    unsafe {
        let s = ptr.cast::<Sampler>();
        release((*s).state);
        release((*s).owner);
        free(ptr);
    }
}

pub(super) fn reset_count() {
    *COUNT.lock().unwrap() = 0;
}
