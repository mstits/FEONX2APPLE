//! Output descriptor queues, virtual streams and mock device playback.
use super::*;

pub(super) fn output_buffers(api: &Audio, i: i32) {
    let mut guest = [0u32; 16];
    let g = guest.as_mut_ptr().cast();
    let mut param = [1u32, 1, 77];
    let mut name = [0; 256];
    // SAFETY: Guest handles and descriptors outlive close. Playback is paused,
    // so the queue cannot consume the shared slot while we inspect it.
    unsafe {
        api.h_au_InitParam(param.as_mut_ptr().cast());
        assert_eq!(param, [0, 0, 77]);
        assert_eq!(api.h_au_List(name.as_mut_ptr(), 2), 1);
        let name = name.as_ptr();
        assert_eq!(CStr::from_ptr(name), c"DeviceOut");
        assert_eq!(api.h_au_List(null_mut(), 0), 0);
        param[0] = 32000;
        assert_eq!(api.h_au_OpenDef0(g, param.as_ptr().cast()), 0x699);
        assert_eq!(guest[0], 0);
        param[0] = if i % 2 != 0 { 0 } else { 48000 };
        param[1] = [0, 1, 2, 6][(i / 4 % 4) as usize];
        let p = param.as_ptr().cast();
        let ch = if param[1] == 0 { 2 } else { param[1] };
        dm_audio_io_buffer_hint(if i % 3 == 1 { 768 } else { 0 });
        let result = match i % 4 {
            0 => api.h_au_Open(g, event(), name, p),
            1 => api.h_au_Open4(g, name, p),
            2 => api.h_au_OpenDef(g, event(), p),
            _ => api.h_au_OpenDef0(g, p),
        };
        assert_eq!(result, 0);
        assert_eq!(CStr::from_ptr(api.h_au_Name(g)), CStr::from_ptr(name));
        assert_eq!((api.h_au_State(g), guest[1]), (1, ch));
        assert_eq!(api.h_au_GetVol(g), 1.);
        let v = if i % 17 != 0 {
            (i - 22) as f32 / 71.
        } else {
            f32::NAN
        };
        api.h_au_SetVol(g, v);
        assert_eq!(api.h_au_GetVol(g), v.max(0.));
        g_is_arm32 = i32::from(i % 7 == 0);
        let size = (1 + i * 37 % 151) as usize * ch as usize * 2;
        let n = if i % 3 != 0 { 64 } else { 1 + i as usize % 64 };
        let before = SIGNALS.load(SeqCst);
        let mut buffers = [Buffer::pcm(descriptor(SLOT).cast(), size); 65];
        let b = buffers.as_mut_ptr();
        for j in 0..=n {
            if j == 1 {
                api.h_au_Stop(g);
                assert!(!api.h_au_Flush(g) && api.h_au_Released(g).is_null());
                assert_eq!(api.h_au_Start(g), 0);
                assert_eq!(api.h_au_Start(g), 0);
                assert_eq!(api.h_au_State(g), 0);
            }
            if j < n {
                assert_ne!(api.h_au_Append(g, b.add(j)), 0);
                assert!(api.h_au_Contains(g, b.add(j)));
            }
        }
        if n == 64 {
            assert_eq!(api.h_au_Append(g, b.add(n)), 0);
        }
        print!("output {i} {} {:x}", api.h_au_BufCount(g), digest(&guest));
        if i % 2 != 0 {
            assert!(api.h_au_Flush(g) && !api.h_au_Flush(g));
        }
        api.h_au_Stop(g);
        assert_eq!((api.h_au_Played(g), api.h_au_BufCount(g)), (0, 0));
        for _ in 0..n {
            let r = api.h_au_Released(g);
            assert!((b..b.add(n)).contains(&r));
            assert!(!api.h_au_Contains(g, r));
            print!(" {}", (r.addr() - b.addr()) / size_of::<Buffer>());
        }
        assert!(api.h_au_Released(g).is_null());
        api.h_au_Close(g);
        if i % 2 == 0 {
            assert!(SIGNALS.load(SeqCst) > before);
        }
        assert_eq!((api.h_au_State(g), api.h_au_Append(g, b)), (1, 0));
        assert!(objmap_get(g).is_null());
        println!(" {:x}", digest(&guest));
        g_is_arm32 = 0;
        dm_audio_io_buffer_hint(0);
    }
}

pub(super) fn output_stream(api: &Audio, i: i32) {
    let mut guest = [0u32; 16];
    let mut second = [0u32; 16];
    let g = guest.as_mut_ptr().cast();
    let other = second.as_mut_ptr().cast();
    let mut names = [0x5a; 9 * 256];
    let mut name = [0; 256];
    let mut props = Props::new();
    let rates = [
        8000, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 0,
    ];
    let cap = 64 + i * 79 % 810;
    let fmt = [
        if i / 4 % 2 != 0 { 5 } else { 2 },
        [1, 2, 6][(i % 3) as usize],
        rates[(i / 3 % 10) as usize],
    ];
    let f = fmt.as_ptr();
    // SAFETY: Each handle has independent storage through close. The samples
    // array fits the maximum channel count, frame count and sample width.
    unsafe {
        api.h_os_DefaultDev(name.as_mut_ptr());
        assert_eq!(api.h_os_List(names.as_mut_ptr(), 9), 1);
        assert_eq!(&names[..256], &name);
        let name = name.as_ptr();
        assert_eq!(api.h_os_List(null_mut(), 1), 0);
        assert_eq!(CStr::from_ptr(name), c"AudioVirtualOutput");
        assert_eq!(api.h_os_Props(&mut props, c"missing".as_ptr()), FAIL);
        assert_eq!(api.h_os_Props(&mut props, name), 0);
        assert_eq!(
            api.h_os_FmtSupported(name, f),
            if fmt[2] != 0 { 0 } else { FAIL }
        );
        assert_eq!(
            api.h_os_OpenPoll(g, null_mut(), 0, name, [2, 1, 12345].as_ptr(), cap),
            FAIL
        );
        assert_eq!(api.h_os_OpenPoll(g, null_mut(), 0, name, f, 0), FAIL);
        let result = match i % 4 {
            0 => api.h_os_Open(g, event(), null_mut(), 0, name, f, cap, 7, i as u32),
            1 => api.h_os_OpenNoFlags(g, event(), null_mut(), 0, name, f, cap, 11),
            2 => api.h_os_OpenNoEv(g, null_mut(), 0, name, f, cap, i as u32),
            _ => api.h_os_OpenPoll(g, null_mut(), 0, name, f, cap),
        };
        assert_eq!(result, 0);
        assert_eq!((api.h_os_State(g), api.h_os_Free(g)), (1, cap));
        assert_eq!(
            *api.h_os_Format(g),
            Format {
                format: fmt[0],
                channels: fmt[1],
                rate: if fmt[2] == 0 { 48000 } else { fmt[2] }
            }
        );
        assert_eq!(api.h_os_OpenPoll(other, null_mut(), 0, name, f, cap), 0);
        assert_eq!(api.h_os_StartN([other, g].as_ptr(), 2), 0);
        assert_eq!(api.h_os_Start(g), 0);
        assert_eq!((api.h_os_State(other), api.h_os_State(g)), (2, 2));
        api.h_os_Close(other);
        let samples: [f32; 900 * 6] = std::array::from_fn(|j| ((j % 37) as i32 - 18) as f32 / 9.);
        let data = samples.as_ptr().cast();
        api.h_os_Gain(g, (i - 7) as f32 / 96., 100000);
        assert_eq!(api.h_os_Write(g, null(), 1), 0);
        assert_eq!(api.h_os_Write(g, data, -1), 0);
        let block = if i % 3 != 0 { cap / (1 + i % 20) } else { 1 };
        let mut count = 0;
        while api.h_os_Write(g, data, block) != 0 {
            count += block;
            assert!(count <= cap);
        }
        assert_eq!(api.h_os_Filled(g), count);
        assert_eq!(api.h_os_Stats(g, i % 2 != 0), Stats::default());
        println!(
            "stream {i} {count} {} {:x} {:x}",
            api.h_os_Free(g),
            digest(&names),
            digest(&props)
        );
        api.h_os_Purge(g);
        assert_eq!((api.h_os_Filled(g), api.h_os_Free(g)), (0, cap));
        api.h_os_Stop(g);
        assert_eq!(api.h_os_Write(g, data, cap), cap);
        assert_eq!(api.h_os_Free(g), 0);
        api.h_os_Close(g);
        api.h_os_Close(g);
        assert_eq!(
            (
                api.h_os_State(g),
                api.h_os_Free(g),
                api.h_os_Write(g, data, 1)
            ),
            (0, 0, 0)
        );
        assert_eq!(
            *api.h_os_Format(g),
            Format {
                format: 2,
                channels: 2,
                rate: 48000
            }
        );
    }
}

pub(super) fn active_output(api: &Audio, mode: i32, renders: &mut dyn Write) {
    let sink = mode < 2;
    let host = mode < 3;
    let stream = mode >= 5;
    let channels = match mode {
        0 | 1 => 8,
        4 | 6 => 2,
        _ => 6,
    };
    hal::SURROUND.store(matches!(mode, 1 | 5), SeqCst);
    let mut guest = [0u32; 16];
    let param = [48000u32, channels as u32];
    let fmt = [
        if mode == 5 { 5 } else { 2 },
        channels,
        if mode == 5 { 32000 } else { 48000 },
    ];
    let mut key = guest.as_mut_ptr().cast();
    let before = JOINS.load(SeqCst);
    // SAFETY: The mock callback is driven synchronously after handoff.
    // Every submitted block is released or copied before its storage expires.
    unsafe {
        assert_eq!(dm_audio_output_channels(), hal::channels());
        if host {
            key = if sink {
                dm_pcmout_open_sink()
            } else {
                dm_pcmout_open(channels)
            };
            dm_pcmout_start(key);
            dm_pcmout_wake(key);
            dm_pcmout_wait(key, 1);
        } else if stream {
            assert_eq!(
                api.h_os_OpenPoll(key, null_mut(), 0, null(), fmt.as_ptr(), 4096),
                0
            );
            assert_eq!(api.h_os_Start(key), 0);
        } else {
            assert_eq!(api.h_au_OpenDef0(key, param.as_ptr().cast()), 0);
            assert_eq!(api.h_au_Start(key), 0);
        }
        hal::handoff(before);
        let current = hal::current_format().unwrap();
        assert_eq!(current.channels, hal::channels() as u32);
        assert_eq!(current.rate, f64::from(fmt[2]));
        let mut played = 0u64;
        let mut nonzero = 0;
        for i in 0..ROUNDS as u32 {
            let frames = 1 + i * 193 % 961;
            let count = frames as usize * channels as usize;
            let mut samples = [0i16; 1024 * 8];
            let mut floats = [0f32; 1024 * 6];
            for (j, s) in samples[..count].iter_mut().enumerate() {
                *s = (i * 951 + j as u32 * 8191) as i16;
                if stream {
                    floats[j] = f32::from(*s) / 18432.;
                }
            }
            let size = count * 2;
            let mut b = Buffer::pcm(samples.as_mut_ptr(), size);
            if !stream && !host && i.is_multiple_of(3) {
                g_is_arm32 = 1;
                ptr::copy_nonoverlapping(samples.as_ptr().cast(), g_guest32_base.add(8), size);
                b.data = descriptor(8);
            }
            let bp = &raw mut b;
            dm_audio_mute_set(i32::from(i.is_multiple_of(19)));
            let gain = [0., 0.125, 1., 1.75, 4., 0.96][i as usize % 6];
            if host {
                assert_ne!(dm_pcmout_append(key, bp), 0);
            } else if stream {
                api.h_os_Gain(key, gain, 1);
                let data = if fmt[0] == 5 {
                    floats.as_ptr().cast()
                } else {
                    samples.as_ptr().cast()
                };
                assert_eq!(api.h_os_Write(key, data, frames as i32), frames as i32);
            } else {
                api.h_au_SetVol(key, gain);
                assert_ne!(api.h_au_Append(key, bp), 0);
            }
            let mut released = 0;
            let mut folded = 0u32;
            let mut left = frames;
            while left != 0 {
                let n = (1 + (i * 31 + left * 7) % 320).min(left);
                let hash = hal::render(n, Some(renders));
                if dm_audio_muted() != 0 {
                    assert_eq!(hash, 0);
                }
                folded = folded.wrapping_mul(33).wrapping_add(hash);
                nonzero += i32::from(hash != 0);
                left -= n;
                played += u64::from(n);
                if !host && !stream {
                    assert_eq!(api.h_au_Played(key), played);
                    assert_eq!(api.h_au_BufCount(key), u32::from(left != 0));
                    if !api.h_au_Released(key).is_null() {
                        assert_eq!(released, 0);
                        released = n + left;
                        samples[..count].fill(0);
                        if g_is_arm32 != 0 {
                            g_guest32_base.add(8).write_bytes(0, size);
                        }
                    }
                }
            }
            if host {
                dm_pcmout_wait(key, 1);
                assert_eq!(dm_pcmout_released(key), bp);
            } else if stream {
                assert_eq!(api.h_os_Free(key), 4096);
            } else {
                assert_ne!(released, 0);
                assert!(!api.h_au_Contains(key, bp));
            }
            println!("render {mode} {i} {released} {folded:x}");
            g_is_arm32 = 0;
        }
        assert!(nonzero > 150);
        dm_audio_mute_set(0);
        if mode == 4 {
            staged_tail(api, key, renders);
        }
        if host {
            dm_pcmout_close(key);
        } else if stream {
            api.h_os_Close(key);
        } else {
            api.h_au_Close(key);
        }
        hal::wait_for_disposal();
    }
}

// An unexpected large callback promotes pending PCM, holds four times,
// drains and eventually returns to staged-tail playback.
unsafe fn staged_tail(api: &Audio, key: Ptr, renders: &mut dyn Write) {
    let mut pcm = [0x5555i16; 480];
    let mut buf = Buffer::pcm(pcm.as_mut_ptr(), size_of_val(&pcm));
    let b = &raw mut buf;
    // SAFETY: The caller provides an active stereo device. We retain this
    // descriptor for the entire sequence and overwrite PCM only on release.
    unsafe {
        assert_ne!(api.h_au_Append(key, b), 0);
        for _ in 0..4 {
            assert_eq!(hal::render(1024, Some(renders)), 0);
        }
        assert_eq!(api.h_au_Released(key), b);
        buf.data.write_bytes(0, size_of_val(&pcm));
        assert_ne!(hal::render(1024, Some(renders)), 0);
        assert_ne!(api.h_au_Append(key, b), 0);
        assert_eq!(api.h_au_Released(key), b);
        for _ in 0..2100 {
            assert_eq!(hal::render(240, None), 0);
        }
        assert_ne!(api.h_au_Append(key, b), 0);
        assert!(api.h_au_Released(key).is_null());
        assert!(api.h_au_Flush(key));
        assert_eq!(api.h_au_Released(key), b);
    }
}

pub(super) fn devices(api: &Audio) {
    let mut guest = [0u32; 16];
    let g = guest.as_mut_ptr().cast();
    let param = [48000u32, 6];
    // SAFETY: All simulated device changes run against the single live unit.
    // The fallback thread releases its descriptor before this function exits.
    unsafe {
        assert_eq!(api.h_au_OpenDef0(g, param.as_ptr().cast()), 0);
        hal::change_device();
        for i in 0..ROUNDS {
            hal::SURROUND.store(i % 3 != 0, SeqCst);
            dm_audio_suspend(1);
            dm_audio_route_changed();
            dm_audio_suspend(0);
            assert_eq!(dm_audio_route(), hal::channels());
            assert_eq!(
                hal::current_format().unwrap().channels,
                dm_audio_route() as u32
            );
            dm_audio_pause(1);
            hal::FAIL_UNIT.store(i % 7 == 0, SeqCst);
            dm_audio_reset();
            assert_eq!(hal::current_format().is_some(), i % 7 != 0);
            hal::FAIL_UNIT.store(false, SeqCst);
            dm_audio_pause(0);
            assert_eq!(
                hal::current_format().unwrap().channels,
                dm_audio_route() as u32
            );
            hal::change_format();
        }
        hal::FAIL_PLAY.store(true, SeqCst);
        assert_eq!(api.h_au_Start(g), 0);
        let mut samples = [0i16; 240];
        samples[0] = 1;
        let mut b = Buffer::pcm(samples.as_mut_ptr(), size_of_val(&samples));
        let bp = &raw mut b;
        assert_ne!(api.h_au_Append(g, bp), 0);
        wait_until(|| api.h_au_BufCount(g) == 0);
        assert_eq!(api.h_au_Released(g), bp);
        api.h_au_Close(g);
        hal::wait_for_disposal();
        hal::FAIL_PLAY.store(false, SeqCst);
        dm_audio_stop_all();
        assert!(hal::balanced());
        assert!(MOVES.load(SeqCst) > 0);
        assert_eq!(dm_audio_muted(), 1);
    }
}

// Reset while guest, renderer and stream descriptors are pending. The
// renderer retains its key and can close it after the registry is cleared.
pub(super) fn reset_queues(api: &Audio, i: i32) {
    let mut guest = [0u32; 16];
    let mut stream_guest = [0u32; 16];
    let g = guest.as_mut_ptr().cast();
    let stream = stream_guest.as_mut_ptr().cast();
    let param = [0u32, if i % 4 != 0 { 2 } else { 6 }];
    let fmt = [2, 2, 48000];
    let mut samples = [0i16; 1008];
    samples[0] = 1;
    let mut b = Buffer::pcm(samples.as_mut_ptr(), size_of_val(&samples));
    let mut other = b;
    // SAFETY: Teardown finishes before any pending descriptor goes out of
    // scope. Both descriptors reference the same immutable PCM data.
    unsafe {
        dm_audio_pause(1);
        dm_audio_io_buffer_hint(if i % 4 != 0 { 0 } else { 1024 });
        assert_eq!(api.h_au_OpenDef(g, event(), param.as_ptr().cast()), 0);
        assert_eq!(api.h_au_Start(g), 0);
        assert_ne!(api.h_au_Append(g, &raw mut b), 0);
        assert_eq!(
            api.h_os_OpenPoll(stream, null_mut(), 0, null(), fmt.as_ptr(), 512),
            0
        );
        assert_eq!(api.h_os_Start(stream), 0);
        assert_eq!(
            api.h_os_Write(stream, samples.as_ptr().cast(), 1 + i),
            1 + i
        );
        let key = dm_pcmout_open(2);
        dm_pcmout_start(key);
        assert_ne!(dm_pcmout_append(key, &raw mut other), 0);
        dm_audio_stop_all();
        assert_eq!((api.h_au_State(g), api.h_os_State(stream)), (1, 0));
        assert!(objmap_get(key).is_null());
        assert!(dm_pcmout_released(key).is_null());
        assert_eq!(dm_pcmout_append(key, &raw mut other), 0);
        dm_pcmout_close(key);
    }
}
