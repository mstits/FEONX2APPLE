// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// macOS DefaultOutput control and route tracking (hle_audio.c).
mod output_device {
    use super::*;

    type Object = *const core::ffi::c_void;
    const SYSTEM: u32 = 1;
    const GLOBAL: u32 = 0;
    const INPUT: u32 = 1;
    const OUTPUT: u32 = 2;
    const STREAM_FORMAT: u32 = 8;
    const CHANNEL_LAYOUT: u32 = 19;
    const RENDER_CALLBACK: u32 = 23;
    const CURRENT_DEVICE: u32 = 2000;
    const UNIT_LISTENERS: [u32; 2] = [CURRENT_DEVICE, STREAM_FORMAT];
    const BUFFER_SIZE: u32 = tag(b"fsiz");
    const BUFFER_RANGE: u32 = tag(b"fsz#");
    const CHANNEL_MAP: u32 = tag(b"chmp");
    const DEFAULT_DEVICE: Address = Address::global(b"dOut");
    const DEVICE_FORMAT: Address = Address::output(b"sfmt");
    const DEVICE_LAYOUT: Address = Address::output(b"srnd");
    const UNKNOWN_PROPERTY: i32 = tag(b"who?") as i32;

    const fn tag(code: &[u8; 4]) -> u32 {
        u32::from_be_bytes(*code)
    }

    #[repr(C)]
    struct Address {
        selector: u32,
        scope: u32,
        element: u32,
    }
    impl Address {
        const fn global(selector: &[u8; 4]) -> Self {
            Self {
                selector: tag(selector),
                scope: tag(b"glob"),
                element: 0,
            }
        }
        const fn output(selector: &[u8; 4]) -> Self {
            Self {
                selector: tag(selector),
                scope: tag(b"outp"),
                element: 0,
            }
        }
    }

    #[derive(Default)]
    #[repr(C)]
    struct Format {
        rate: f64,
        id: u32,
        flags: u32,
        packet_bytes: u32,
        packet_frames: u32,
        frame_bytes: u32,
        channels: u32,
        bits: u32,
        reserved: u32,
    }

    // AudioChannelLayout includes storage for the first description. For
    // MPEG_5_1_A the tag alone specifies L R C LFE Ls Rs.
    #[repr(C)]
    struct Layout {
        tag: u32,
        bitmap: u32,
        count: u32,
        description: [u32; 5],
    }
    const SURROUND: Layout = Layout {
        tag: (121 << 16) | 6,
        bitmap: 0,
        count: 0,
        description: [0; 5],
    };
    const _: () = {
        assert!(size_of::<Format>() == 40);
        assert!(size_of::<Address>() == 12);
        assert!(size_of::<Layout>() == 32);
    };

    type Listener = unsafe extern "C" fn(u32, u32, Object, Ptr) -> i32;
    type UnitListener = unsafe extern "C" fn(Ptr, Ptr, u32, u32, u32);

    unsafe extern "C" {
        fn CFStringGetCString(
            value: Object,
            out: *mut core::ffi::c_char,
            len: isize,
            encoding: u32,
        ) -> u8;
        fn CFRelease(value: Object);
        fn AudioObjectGetPropertyData(
            id: u32,
            address: *const Address,
            qsize: u32,
            qualifier: Object,
            size: *mut u32,
            data: Ptr,
        ) -> i32;
        fn AudioObjectGetPropertyDataSize(
            id: u32,
            address: *const Address,
            qsize: u32,
            qualifier: Object,
            size: *mut u32,
        ) -> i32;
        fn AudioObjectAddPropertyListener(
            id: u32,
            address: *const Address,
            listener: Listener,
            context: Ptr,
        ) -> i32;
        fn AudioObjectRemovePropertyListener(
            id: u32,
            address: *const Address,
            listener: Listener,
            context: Ptr,
        ) -> i32;
        fn AudioComponentFindNext(previous: Ptr, desc: *const u32) -> Ptr;
        fn AudioComponentInstanceNew(component: Ptr, out: *mut Ptr) -> i32;
        fn AudioComponentInstanceDispose(unit: Ptr) -> i32;
        fn AudioUnitInitialize(unit: Ptr) -> i32;
        fn AudioUnitUninitialize(unit: Ptr) -> i32;
        fn AudioUnitGetProperty(
            unit: Ptr,
            key: u32,
            scope: u32,
            bus: u32,
            value: Ptr,
            size: *mut u32,
        ) -> i32;
        fn AudioUnitSetProperty(
            unit: Ptr,
            key: u32,
            scope: u32,
            bus: u32,
            value: Object,
            size: u32,
        ) -> i32;
        fn AudioUnitAddPropertyListener(
            unit: Ptr,
            key: u32,
            listener: UnitListener,
            ctx: Ptr,
        ) -> i32;
        fn AudioUnitRemovePropertyListenerWithUserData(
            unit: Ptr,
            key: u32,
            listener: UnitListener,
            ctx: Ptr,
        ) -> i32;
        fn AudioFormatGetPropertyInfo(key: u32, size: u32, specifier: Object, len: *mut u32)
        -> i32;
        fn AudioFormatGetProperty(
            key: u32,
            size: u32,
            specifier: Object,
            len: *mut u32,
            out: Ptr,
        ) -> i32;
    }

    // Fixed-size properties. Each caller pairs the key with its SDK type.
    unsafe fn unit_get<T>(unit: Ptr, key: u32, scope: u32, value: &mut T) -> i32 {
        let mut size = size_of::<T>() as u32;
        unsafe {
            AudioUnitGetProperty(
                unit,
                key,
                scope,
                0,
                core::ptr::from_mut(value).cast(),
                &mut size,
            )
        }
    }
    unsafe fn unit_set<T>(unit: Ptr, key: u32, scope: u32, value: &T) -> i32 {
        unsafe {
            AudioUnitSetProperty(
                unit,
                key,
                scope,
                0,
                core::ptr::from_ref(value).cast(),
                size_of::<T>() as u32,
            )
        }
    }

    // Target five milliseconds at the device rate. Setting the size can
    // notify the same listener again, so never rewrite an unchanged size.
    unsafe fn configure_buffer(unit: Ptr, suffix: &CStr) {
        unsafe {
            let mut device = 0u32;
            if unit_get(unit, CURRENT_DEVICE, GLOBAL, &mut device) != 0 || device == 0 {
                return;
            }
            let mut format = Format::default();
            let status = unit_get(unit, STREAM_FORMAT, OUTPUT, &mut format);
            if status != 0 || format.rate.is_nan() || format.rate <= 0.0 {
                log!(
                    c"[RED] audio device buffer: cannot read the output sample rate (status %d)",
                    status
                );
                return;
            }
            let override_frames = getenv(c"DM_DBG_AU_FRAMES".as_ptr());
            let frames = if override_frames.is_null() {
                let mut frames = (format.rate / 200.0 + 0.5) as u32;
                let mut range = [0.0f64; 2];
                if unit_get(unit, BUFFER_RANGE, GLOBAL, &mut range) == 0 {
                    if f64::from(frames) < range[0] {
                        frames = range[0] as u32;
                    }
                    if f64::from(frames) > range[1] {
                        frames = range[1] as u32;
                    }
                }
                frames
            } else {
                atoi(override_frames) as u32
            };
            let mut actual = 0u32;
            let mut status = unit_get(unit, BUFFER_SIZE, GLOBAL, &mut actual);
            if status != 0 || actual != frames {
                status = unit_set(unit, BUFFER_SIZE, GLOBAL, &frames);
            }
            if status == 0 {
                status = unit_get(unit, BUFFER_SIZE, GLOBAL, &mut actual);
            }
            let prefix = if status == 0 { c"" } else { c"[RED] " };
            log!(
                c"%saudio device buffer: %u frames at %.0f Hz%s (requested %u, status %d)",
                prefix.as_ptr(),
                actual,
                format.rate,
                suffix.as_ptr(),
                frames,
                status
            );
        }
    }

    unsafe extern "C" fn unit_changed(_: Ptr, unit: Ptr, key: u32, scope: u32, element: u32) {
        if element == 0
            && matches!(
                (key, scope),
                (CURRENT_DEVICE, GLOBAL) | (STREAM_FORMAT, OUTPUT)
            )
        {
            unsafe { configure_buffer(unit, c", after output changed") };
            // Never replace a unit from its own property listener.
            route_queue();
        }
    }

    pub(super) unsafe fn au_dispose(unit: Ptr) {
        unsafe {
            // Teardown clears CurrentDevice, which would notify these listeners.
            for key in UNIT_LISTENERS {
                AudioUnitRemovePropertyListenerWithUserData(unit, key, unit_changed, null_mut());
            }
            AudioUnitUninitialize(unit);
            AudioComponentInstanceDispose(unit);
        }
    }

    unsafe fn object_get<T>(device: u32, address: &Address, data: &mut T) -> bool {
        let mut size = size_of::<T>() as u32;
        let status = unsafe {
            AudioObjectGetPropertyData(
                device,
                address,
                0,
                null(),
                &mut size,
                ptr::from_mut(data).cast(),
            )
        };
        status == 0 && size == size_of::<T>() as u32
    }

    // The variable-sized lists, layout header and mapping consist entirely
    // of 32-bit words. The size may shrink between a query and a read.
    fn read_words(mut size: u32, read: impl FnOnce(&mut u32, Ptr) -> i32) -> Option<Vec<u32>> {
        let n = (size as usize).div_ceil(4);
        let mut words = Vec::<u32>::new();
        words.try_reserve_exact(n).ok()?;
        let capacity = size;
        words.resize(n, 0);
        // Only expose complete words that Core Audio initialized.
        if read(&mut size, words.as_mut_ptr().cast()) != 0 || size > capacity {
            return None;
        }
        words.truncate(size as usize / 4);
        Some(words)
    }

    fn object_words(device: u32, address: &Address, minimum: u32) -> Option<Vec<u32>> {
        let mut size = 0;
        unsafe {
            if AudioObjectGetPropertyDataSize(device, address, 0, null(), &mut size) != 0
                || size < minimum
            {
                return None;
            }
            read_words(size, |len, data| {
                AudioObjectGetPropertyData(device, address, 0, null(), len, data)
            })
        }
    }

    fn device_name(device: u32) -> [c_char; 256] {
        let mut text = [0; 256];
        let mut value: Object = null();
        unsafe {
            if object_get(device, &Address::global(b"lnam"), &mut value) && !value.is_null() {
                let ok = CFStringGetCString(value, text.as_mut_ptr(), 256, 0x0800_0100);
                CFRelease(value);
                if ok == 0 {
                    text[0] = 0;
                }
                text[255] = 0;
            }
        }
        text
    }

    fn pinned_device() -> u32 {
        static TOLD: AtomicBool = AtomicBool::new(false);
        unsafe {
            let want = getenv(c"DM_AUDIO_DEVICE".as_ptr());
            if want.is_null() || *want == 0 {
                return 0;
            }
            let Some(devices) = object_words(SYSTEM, &Address::global(b"dev#"), 1) else {
                return 0;
            };
            let needle = CStr::from_ptr(want).to_bytes();
            for device in devices {
                let name = device_name(device);
                if CStr::from_ptr(name.as_ptr())
                    .to_bytes()
                    .windows(needle.len())
                    .any(|part| part == needle)
                {
                    return device;
                }
            }
            if !TOLD.swap(true, SeqCst) {
                log!(c"[RED] audio: DM_AUDIO_DEVICE=\"%s\" names no output device: the default output plays", want);
            }
            0
        }
    }

    fn out_device() -> u32 {
        let mut device = pinned_device();
        if device == 0 {
            unsafe { object_get(SYSTEM, &DEFAULT_DEVICE, &mut device) };
        }
        device
    }

    // A multi-output interface need not be configured for surround. Ask
    // Core Audio for the actual channel map, limited to active outputs.
    fn has_surround(device: u32, channels: i32) -> bool {
        if channels < 5 {
            return false;
        }
        let Some(layout) = object_words(device, &DEVICE_LAYOUT, 12) else {
            return false;
        };
        let [layout_tag, _, count, descriptions @ ..] = &layout[..] else {
            return false;
        };
        if *layout_tag == 0 && *count as usize > descriptions.len() / 5 {
            return false;
        }
        let pair = [
            ptr::from_ref(&SURROUND).cast::<c_void>(),
            layout.as_ptr().cast(),
        ];
        let bytes = mem::size_of_val(&pair) as u32;
        let specifier = pair.as_ptr().cast();
        let mut size = 0;
        unsafe {
            if AudioFormatGetPropertyInfo(CHANNEL_MAP, bytes, specifier, &mut size) != 0 || size < 4
            {
                return false;
            }
            let Some(map) = read_words(size, |len, data| {
                AudioFormatGetProperty(CHANNEL_MAP, bytes, specifier, len, data)
            }) else {
                return false;
            };
            let mut routed = 0u32;
            for channel in map.into_iter().take(channels as usize) {
                if channel < 6 {
                    routed |= 1 << channel;
                }
            }
            // Bits L R C Ls Rs are mandatory. LFE is optional for 5.0.
            routed & 0x37 == 0x37
        }
    }

    unsafe extern "C" fn device_changed(_: u32, _: u32, _: Object, _: Ptr) -> i32 {
        route_queue();
        0
    }
    fn watch_output(old: u32, device: u32) {
        for (address, name) in [
            (&DEVICE_FORMAT, c"channels"),
            (&DEVICE_LAYOUT, c"speaker layout"),
        ] {
            unsafe {
                if old != 0 {
                    AudioObjectRemovePropertyListener(old, address, device_changed, null_mut());
                }
                if device != 0 {
                    let status =
                        AudioObjectAddPropertyListener(device, address, device_changed, null_mut());
                    if status != 0
                        && !(address.selector == DEVICE_LAYOUT.selector
                            && status == UNKNOWN_PROPERTY)
                    {
                        log!(
                            c"[RED] audio: cannot listen for output %s (status %d)",
                            name.as_ptr(),
                            status
                        );
                    }
                }
            }
        }
    }

    static ROUTE: AtomicI32 = AtomicI32::new(0);
    // Keep the current listener's identity across in-process restarts, just
    // like the Core Audio registration itself. A check consumes a pending
    // device move even when an intervening open refreshed the channel count.
    struct RouteState {
        listening: bool,
        device: u32,
        moved: bool,
    }
    #[unsafe(link_section = "__DATA,__dm_keep")]
    static ROUTE_STATE: std::sync::Mutex<RouteState> = std::sync::Mutex::new(RouteState {
        listening: false,
        device: 0,
        moved: false,
    });

    fn output_channels(moved: Option<&mut i32>) -> i32 {
        let mut state = ROUTE_STATE.lock().unwrap_or_else(|p| p.into_inner());
        unsafe {
            if !state.listening {
                let status = AudioObjectAddPropertyListener(
                    SYSTEM,
                    &DEFAULT_DEVICE,
                    device_changed,
                    null_mut(),
                );
                if status != 0 {
                    log!(
                        c"[RED] audio: cannot listen for the default output device (status %d)",
                        status
                    );
                }
                state.listening = true;
            }
            let device = out_device();
            let changed = device != state.device && state.device != 0;
            if device != state.device {
                watch_output(state.device, device);
                state.device = device;
                state.moved |= changed;
            }
            let mut format = Format::default();
            let mut name = [0; 256];
            let mut count = 0;
            if device != 0 {
                name = device_name(device);
                if object_get(device, &DEVICE_FORMAT, &mut format) {
                    count = format.channels as i32;
                }
            }
            let channels = if has_surround(device, count) { 6 } else { 2 };
            if let Some(moved) = moved {
                *moved = i32::from(mem::take(&mut state.moved));
            }
            let old = ROUTE.swap(channels, SeqCst);
            if old != channels || changed {
                let layout = if channels == 6 {
                    c"six (5.1)"
                } else if count >= 5 {
                    c"stereo (no 5.1 speaker layout: Audio MIDI Setup, Configure Speakers)"
                } else {
                    c"stereo"
                };
                log!(
                    c"audio output route: \"%s\" has %d channels, the host plays %s",
                    name.as_ptr(),
                    count,
                    layout.as_ptr()
                );
                // Publication precedes the asynchronous scheduler signal.
                if old != 0 {
                    dispatch_async_f(route_queue_get(), null_mut(), route_notify);
                }
            }
            channels
        }
    }

    #[unsafe(no_mangle)]
    pub(super) extern "C" fn dm_audio_output_channels() -> i32 {
        output_channels(None)
    }
    #[unsafe(no_mangle)]
    extern "C" fn dm_audio_route() -> i32 {
        match ROUTE.load(SeqCst) {
            0 => dm_audio_output_channels(),
            n => n,
        }
    }

    #[repr(C)]
    struct Callback {
        render: unsafe extern "C" fn(Ptr, *mut u32, ConstPtr, u32, u32, Ptr) -> i32,
        context: Ptr,
    }

    // Called for a new output or, under AOS_LOCK, after its prior unit was
    // disposed. The callback may read dev_ch as soon as this unit starts.
    pub(super) unsafe fn au_create(a: *mut Aout, route: i32) -> i32 {
        unsafe {
            let desc = [tag(b"auou"), tag(b"def "), tag(b"appl"), 0, 0];
            let component = AudioComponentFindNext(null_mut(), desc.as_ptr());
            let mut unit = null_mut();
            (*a).au = null_mut();
            if component.is_null()
                || AudioComponentInstanceNew(component, &mut unit) != 0
                || unit.is_null()
            {
                return -1;
            }
            (*a).au = unit;
            (*a).dev_ch = unit_channels(a, route);
            let channels = (*a).dev_ch as u32;
            let format = Format {
                rate: f64::from(if (*a).rate == 0 { RATE } else { (*a).rate }),
                id: tag(b"lpcm"),
                flags: (1 << 2) | (1 << 3), // signed integer, packed
                packet_bytes: channels * 2,
                packet_frames: 1,
                frame_bytes: channels * 2,
                channels,
                bits: 16,
                reserved: 0,
            };
            let callback = Callback {
                render: au_render,
                context: a.cast(),
            };
            let pinned = pinned_device();
            if pinned != 0 {
                let status = unit_set(unit, CURRENT_DEVICE, GLOBAL, &pinned);
                if status != 0 {
                    log!(c"[RED] audio: cannot use the DM_AUDIO_DEVICE output (status %d): the default output plays", status);
                }
            }
            for key in UNIT_LISTENERS {
                let status = AudioUnitAddPropertyListener(unit, key, unit_changed, null_mut());
                if status != 0 {
                    log!(
                        c"[RED] audio: cannot listen for output property %u (status %d)",
                        key,
                        status
                    );
                }
            }
            configure_buffer(unit, c"");
            let mut status = unit_set(unit, STREAM_FORMAT, INPUT, &format);
            if status == 0 && channels == 6 {
                let result = unit_set(unit, CHANNEL_LAYOUT, INPUT, &SURROUND);
                if result != 0 {
                    log!(c"audio #%d: no 5.1 channel layout on the AudioUnit (status %d): its default mapping stands", (*a).id, result);
                }
            }
            if status == 0 {
                status = unit_set(unit, RENDER_CALLBACK, INPUT, &callback);
            }
            if status == 0 {
                status = AudioUnitInitialize(unit);
            }
            if status != 0 {
                au_dispose(unit);
                (*a).au = null_mut();
            }
            status
        }
    }

    unsafe extern "C" fn create_on_host(context: Ptr) -> Ptr {
        unsafe { au_create(context.cast(), dm_audio_output_channels()) as isize as Ptr }
    }

    // Allocate Core Audio's setup stack on a host thread, then release
    // the guest core while joining it. Match dm_host_thread_join's nested
    // Darwin TLV counter without triggering a guest scheduling handoff.
    pub(super) unsafe fn au_open(a: *mut Aout) {
        let mut thread = null_mut();
        let mut result = null_mut();
        unsafe {
            if pthread_create(&mut thread, null(), create_on_host, a.cast()) != 0 {
                die!(c"AudioUnit setup: cannot start its thread");
            }
            let counter: *const AtomicI32;
            core::arch::asm!(
                "adrp x0, _dm_host_work@TLVPPAGE",
                "ldr x0, [x0, _dm_host_work@TLVPPAGEOFF]",
                "ldr x9, [x0]", "blr x9",
                lateout("x0") counter, lateout("x9") _, lateout("x16") _,
                lateout("x17") _, lateout("x30") _,
            );
            (*counter).fetch_add(1, SeqCst);
            let failed = pthread_join(thread, &mut result) != 0;
            (*counter).fetch_sub(1, SeqCst);
            if failed {
                die!(c"AudioUnit setup: cannot start its thread");
            }
            if !result.is_null() {
                die!(
                    c"AudioUnit setup failed (status %d)",
                    result as isize as i32
                );
            }
        }
    }

    unsafe fn reopen(a: *mut Aout, route: i32) {
        unsafe {
            au_halt(a);
            if !PAUSED && (*a).backend == BK_NONE && (*a).state.load(SeqCst) == STATE_STARTED {
                null_start(a);
            }
            // A start or stop in the HAL owns the old unit until it returns.
            if matches!((*a).start_phase, AU_CANCELED | AU_STOPPING) {
                (*a).reset_pending = true;
            } else {
                au_replace(a, route);
                if (*a).backend == BK_NULL {
                    au_request_start(a);
                }
            }
        }
    }

    unsafe fn remake(a: *mut Aout, route: i32, reason: &CStr) {
        unsafe {
            if au_create(a, route) == 0 {
                (*a).unit_lost = false;
                log!(
                    c"audio #%d: the output has an AudioUnit again after %s (%d channels)",
                    (*a).id,
                    reason.as_ptr(),
                    (*a).dev_ch
                );
                if (*a).backend == BK_NULL {
                    au_request_start(a);
                }
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn dm_audio_reset() {
        unsafe {
            let _guard = lock(&raw mut AOS_LOCK);
            let route = dm_audio_output_channels();
            for a in AOS {
                if a.is_null() {
                    continue;
                }
                if !(*a).au.is_null() {
                    reopen(a, route);
                } else if (*a).unit_lost && !(*a).reset_pending {
                    remake(a, route, c"the media services reset");
                }
            }
            log!(c"audio outputs set up again after the media services reset");
        }
    }

    // Callers hold AOS_LOCK across the route read and all replacements.
    pub(super) unsafe fn route_sync(route: i32, moved: i32) {
        const SETTLE_NS: u64 = 250_000_000;
        unsafe {
            if SUSPENDED || PAUSED {
                return;
            }
            let settle_until = if moved != 0 {
                now_ns().wrapping_add(SETTLE_NS)
            } else {
                0
            };
            for a in AOS {
                if a.is_null() || (*a).reset_pending {
                    continue;
                }
                if (*a).au.is_null() {
                    if (*a).unit_lost {
                        remake(a, route, c"the route change");
                    }
                    continue;
                }
                let want = unit_channels(a, route);
                if want == (*a).dev_ch {
                    if moved != 0 && (*a).state.load(SeqCst) == STATE_STARTED {
                        (*a).route_until = settle_until;
                    }
                    continue;
                }
                let suffix = if want == 2 && ((*a).sink_pcm || (*a).ch == 6) {
                    c", stereo fold by the host"
                } else {
                    c""
                };
                log!(c"audio #%d: the output route takes %d channels now: the AudioUnit is replaced (%d → %d channels%s)", (*a).id, route, (*a).dev_ch, want, suffix.as_ptr());
                reopen(a, route);
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn dm_audio_route_changed() {
        unsafe {
            let _guard = lock(&raw mut AOS_LOCK);
            // On macOS only the device listener determines whether the
            // output moved, including when called directly by the frontend.
            let mut moved = 0;
            let route = output_channels(Some(&mut moved));
            route_sync(route, moved);
        }
    }

    unsafe extern "C" {
        fn dispatch_queue_create(label: Text, attr: Ptr) -> Ptr;
        fn dm_audio_device_changed();
    }
    #[unsafe(link_section = "__DATA,__dm_keep")]
    static QUEUE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    static QUEUED: AtomicBool = AtomicBool::new(false);
    fn route_queue_get() -> Ptr {
        *QUEUE.get_or_init(|| unsafe {
            dispatch_queue_create(c"dm.audio.route".as_ptr(), null_mut()) as usize
        }) as Ptr
    }
    unsafe extern "C" fn route_notify(_: Ptr) {
        if !AUDIO_STOPPING.load(Acquire) {
            unsafe { dm_audio_device_changed() };
        }
    }
    unsafe extern "C" fn route_check(_: Ptr) {
        // Clear before the read so a change during the check schedules
        // one more pass. Earlier notifications collapse into this check.
        QUEUED.store(false, Release);
        if !AUDIO_STOPPING.load(Acquire) {
            unsafe { dm_audio_route_changed() };
        }
    }
    pub(super) fn route_queue() {
        if !AUDIO_STOPPING.load(Acquire) && !QUEUED.swap(true, AcqRel) {
            unsafe { dispatch_async_f(route_queue_get(), null_mut(), route_check) };
        }
    }
    pub(super) fn route_drain() {
        unsafe extern "C" fn noop(_: Ptr) {}
        unsafe { dispatch_sync_f(route_queue_get(), null_mut(), noop) };
        QUEUED.store(false, Release);
    }
}
use output_device::{
    au_create, au_dispose, au_open, dm_audio_output_channels, route_drain, route_queue, route_sync,
};
