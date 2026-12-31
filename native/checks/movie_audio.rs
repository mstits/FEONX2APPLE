//! Differential checks against the pinned movie decoder, including the
//! third-party push decoder and the real AudioToolbox packet callback.
use super::*;

unsafe extern "C" {
    fn ref_page(out: *mut u8, p: *const u8, n: i32, bos: i32, seq: u32, gran: i64) -> usize;
    fn ref_asc(p: *const u8, n: i32, rate: *mut i32) -> i32;
    fn ref_esds(p: *const u8, n: usize, asc: *mut *const u8) -> i32;
    fn ref_vorbis(blocks: i32, modes: i32, ch: i32, rate: i32) -> Ptr;
    fn vorbis_packet(
        f: Ptr,
        modes: i32,
        mode: i32,
        prev: i32,
        next: i32,
        seed: i32,
        len: *mut i32,
    ) -> *const u8;
    fn ref_aac(ch: u32, rate: u32, he: i32, with_header: i32) -> Ptr;
    fn aac_packet(f: Ptr, len: *mut i32) -> *const u8;
    fn ref_header(f: Ptr, index: i32, len: *mut i32) -> *const u8;
    fn ref_decode(f: Ptr, p: *const u8, n: i32, pcm: *mut *const u8, state: *mut i32) -> i32;
    fn ref_reset(f: Ptr, close: i32);
    fn ref_free(f: Ptr);
}

#[test]
fn ogg_packet_lacing_crc_and_sequence_wrap() {
    let mut page = Ogg::default();
    let mut expected = vec![0; PAGE_LIMIT + 282];
    let mut packet = vec![0; PAGE_LIMIT];
    for i in 0..256 {
        let n = match i {
            0 => 0,
            1 => 1,
            2 => 254,
            3 => 255,
            4 => 256,
            5 => 510,
            6 => PAGE_LIMIT - 1,
            _ => (i * 7919) % PAGE_LIMIT,
        };
        for (j, byte) in packet[..n].iter_mut().enumerate() {
            *byte = (j ^ (i * 19)) as u8;
        }
        let seq = u32::MAX - i as u32;
        let granule = (i as i64 - 120) << 38;
        page.data.clear();
        page.seq = seq;
        page.granule = granule;
        let bos = i % 3 == 0;
        let bytes = unsafe {
            ref_page(
                expected.as_mut_ptr(),
                packet.as_ptr(),
                n as i32,
                bos.into(),
                seq,
                granule,
            )
        };
        assert!(page.page(&packet[..n], bos));
        assert_eq!(page.data, expected[..bytes]);
        assert_eq!(page.seq, seq.wrapping_add(1));
    }
    assert!(!page.page(&packet, false));
}

fn check_esds(data: &[u8]) {
    let mut p = null();
    let n = unsafe { ref_esds(data.as_ptr(), data.len(), &mut p) };
    let expected = (n > 0).then(|| unsafe { slice::from_raw_parts(p, n as usize) });
    assert_eq!(esds_asc(data), expected, "{data:x?}");
}

#[test]
fn configurations_nested_descriptors_and_truncation() {
    for bits in 0..=u16::MAX {
        let [hi, lo] = bits.to_be_bytes();
        let asc = [hi, lo, 0x56, 0xe5, hi | 0x80];
        for n in 0..=asc.len() {
            let mut rate = -1;
            let sbr = unsafe { ref_asc(asc.as_ptr(), n as i32, &mut rate) };
            assert_eq!(aac_asc_sbr(&asc[..n]), (sbr != 0, rate));
        }
    }
    for n in 1..=64 {
        let asc: Vec<_> = (0..n).map(|i| n * 3 + i).collect();
        let data = cookie(&asc);
        assert_eq!(esds_asc(&data), Some(asc.as_slice()));
        check_esds(&data);
        for flags in (0..=255u8).step_by(32) {
            let mut es = vec![0, 1, flags];
            if flags & 128 != 0 {
                es.extend_from_slice(&[3, 7]);
            }
            if flags & 64 != 0 {
                es.extend_from_slice(&[3, 11, 12, 13]);
            }
            if flags & 32 != 0 {
                es.extend_from_slice(&[17, 18]);
            }
            es.extend_from_slice(&[4, n + 15]);
            es.extend_from_slice(&[0; 13]);
            es.extend_from_slice(&[5, n]);
            es.extend_from_slice(&asc);
            let mut input = vec![0, 0, 0, 0, 3, es.len() as u8];
            input.extend_from_slice(&es);
            assert_eq!(esds_asc(&input), Some(asc.as_slice()));
            for start in [0, 4] {
                for end in start..=input.len() {
                    check_esds(&input[start..end]);
                }
            }
            input[5] -= 1;
            check_esds(&input);
        }
    }
}

struct Pair {
    reference: Ptr,
    audio: Audio,
    frame: Vec<u8>,
    aac: bool,
}

impl Drop for Pair {
    fn drop(&mut self) {
        unsafe { ref_free(self.reference) };
    }
}

impl Pair {
    fn new(reference: Ptr, aac: bool) -> Self {
        let mut audio = Audio::default();
        for (i, slot) in audio.headers.iter_mut().enumerate() {
            let mut n = 0;
            let p = unsafe { ref_header(reference, i as i32, &mut n) };
            if n > 0 {
                slot.extend_from_slice(unsafe { slice::from_raw_parts(p, n as usize) });
            }
        }
        Self {
            reference,
            audio,
            frame: Vec::new(),
            aac,
        }
    }

    fn check(&mut self, packet: &[u8]) -> usize {
        let mut state = [0; 7];
        let mut p = null();
        let n = unsafe {
            ref_decode(
                self.reference,
                packet.as_ptr(),
                packet.len() as i32,
                &mut p,
                state.as_mut_ptr(),
            )
        };
        let d = &mut self.audio;
        let got = d.decode(self.aac, packet, &mut self.frame);
        assert_eq!(got, n != 0);
        assert_eq!(self.frame.len(), n as usize);
        assert_eq!(
            [
                d.ch,
                d.rate,
                d.aac_out_rate,
                d.previous as i32,
                d.hold.len() as i32,
                d.ogg.seq as i32,
                d.ogg.granule as i32
            ],
            state
        );
        if got {
            let pcm = unsafe { slice::from_raw_parts(p, n as usize) };
            // Two independent AudioToolbox converters fed the same packet
            // can round a sample one PCM16 unit apart. Vorbis is bit-exact.
            let sample = |x: &[u8]| i16::from_ne_bytes([x[0], x[1]]);
            assert_eq!(pcm.len() % 2, 0);
            for (i, (a, b)) in self
                .frame
                .chunks_exact(2)
                .zip(pcm.chunks_exact(2))
                .enumerate()
            {
                assert!(
                    sample(a).abs_diff(sample(b)) <= u16::from(self.aac),
                    "PCM[{i}] {} vs {}",
                    sample(a),
                    sample(b)
                );
            }
        }
        self.frame.len()
    }

    fn reset(&mut self, close: bool) {
        unsafe { ref_reset(self.reference, close.into()) };
        self.audio.reset(close);
        assert!(
            self.audio.hold.is_empty() && self.audio.previous == 0 && self.audio.vorbis.is_none()
        );
        if close {
            assert!(self.audio.aac.is_none() && self.audio.aac_out_rate == 0);
        }
    }
}

#[test]
fn vorbis_window_changes_interleaving_and_seek() {
    let mut packets = 0;
    for i in 0..216 {
        let channels = [1, 2, 3, 4, 6, 8][i % 6];
        let blocks = [0x66, 0x76, 0x86, 0x97, 0xa8, 0xb8][i / 6 % 6];
        let modes = [1, 2, 3, 7, 16, 64][i / 36];
        let rate = [22050, 44100, 48000][i % 3];
        let reference = unsafe { ref_vorbis(blocks, modes, channels, rate) };
        let mut pair = Pair::new(reference, false);
        let mut audible = false;
        let mode = |j: i32| (j * j * 3 + i as i32).rem_euclid(modes);
        for j in 0..12 {
            if j == 5 {
                pair.reset(false);
                pair.reset(false);
            }
            if j == 9 {
                pair.reset(true);
            }
            let mut n = 0;
            let p = unsafe {
                vorbis_packet(
                    reference,
                    modes,
                    mode(j),
                    mode(j - 1) & 1,
                    mode(j + 1) & 1,
                    i as i32 * 31 + j,
                    &mut n,
                )
            };
            let packet = unsafe { slice::from_raw_parts(p, n as usize) };
            let count = pair.check(packet);
            if matches!(j, 0 | 5 | 9) {
                assert_eq!(
                    count,
                    0,
                    "i={i} j={j} modes={modes} ch={channels} seq={} mode={}",
                    pair.audio.ogg.seq,
                    mode(j)
                );
            }
            audible |= pair.frame.iter().any(|&v| v != 0);
            packets += 1;
        }
        assert!(audible);
        if i == 0 {
            assert_eq!(pair.check(&vec![0; PAGE_LIMIT]), 0);
        }
    }
    println!("216 synthetic Vorbis streams, {packets} packets");
}

#[test]
fn aac_lc_and_he_pcm_and_reopen() {
    let mut packets = 0;
    for (ch, rate, he) in [
        (1, 32000, false),
        (1, 44100, false),
        (1, 48000, false),
        (2, 32000, false),
        (2, 44100, false),
        (2, 48000, false),
        (6, 44100, false),
        (6, 48000, false),
        (2, 44100, true),
        (2, 48000, true),
    ] {
        for header in [false, true] {
            if he && !header {
                continue;
            }
            let reference = unsafe { ref_aac(ch, rate, he.into(), header.into()) };
            let mut pair = Pair::new(reference, true);
            if !header {
                pair.audio.ch = ch as i32;
                pair.audio.rate = rate as i32;
            }
            let mut stream = Vec::new();
            for _ in 0..16 {
                let mut n = 0;
                let p = unsafe { aac_packet(reference, &mut n) };
                stream.push(unsafe { slice::from_raw_parts(p, n as usize) }.to_vec());
            }
            for phase in 0..3 {
                if phase == 1 {
                    pair.reset(false);
                    pair.reset(false);
                }
                if phase == 2 {
                    pair.reset(true);
                }
                assert_eq!(pair.check(&[]), 0);
                let mut full = 0;
                for packet in &stream {
                    let bytes = pair.check(packet);
                    full += usize::from(bytes == ch as usize * if he { 4096 } else { 2048 });
                    assert_eq!(pair.audio.aac_out_rate, rate as i32);
                    packets += 1;
                }
                assert!(full >= 14);
            }
        }
    }
    println!("AAC-LC and HE-AAC, {packets} packets");
}

#[test]
fn missing_invalid_and_oversized_headers() {
    let mut audio = Audio::default();
    let mut dst = vec![42; 1024];
    assert!(!audio.decode(false, &[0], &mut dst));
    assert!(audio.reported_open && dst.is_empty());
    for n in [1, 2, 7, 15, 29, 30, 31, PAGE_LIMIT, PAGE_LIMIT + 1] {
        audio.headers = [vec![0; n], vec![0; 8]];
        assert!(!audio.decode(false, &[0], &mut dst));
        audio.reset(true);
    }
}
