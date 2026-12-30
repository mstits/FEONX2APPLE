//! Resolve every offline service through the linked Mach-O tables. Synthetic
//! backends record forwarded arguments without opening a single socket.
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    ffi::{CStr, c_char, c_void},
};

type Text = *const c_char;
type Ptr = *mut c_void;

#[repr(C)]
struct Entry {
    name: Text,
    handler: *const c_void,
    reason: Text,
    alias: Text,
}

unsafe extern "C" {
    static __dso_handle: u8;
    fn getsectiondata(
        header: *const u8,
        segment: Text,
        section: Text,
        len: *mut usize,
    ) -> *const Entry;
}

fn table(section: &CStr) -> BTreeMap<&'static str, &'static Entry> {
    let mut size = 0;
    let mut table = BTreeMap::new();
    // SAFETY: Each test section contains immutable hle_force_ent records.
    unsafe {
        let ptr = getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            section.as_ptr(),
            &mut size,
        );
        assert!(!ptr.is_null() && ptr.is_aligned());
        assert_eq!(size, 98 * size_of::<Entry>());
        for entry in std::slice::from_raw_parts(ptr, 98) {
            assert!(!entry.handler.is_null() && entry.alias.is_null());
            assert!(!entry.name.is_null() && !entry.reason.is_null());
            let name = CStr::from_ptr(entry.name).to_str().unwrap();
            assert!(table.insert(name, entry).is_none(), "{name}");
        }
    }
    table
}

type Calls = Vec<(&'static str, Vec<usize>)>;
thread_local! {
    static GUEST: Cell<usize> = const { Cell::new(0) };
    static ENABLED: Cell<i32> = const { Cell::new(0) };
    static CALLS: RefCell<Calls> = const { RefCell::new(Vec::new()) };
}

fn sp() -> usize {
    let addr;
    unsafe { core::arch::asm!("mov {}, sp", out(reg) addr, options(nostack, nomem)) };
    addr
}

#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(addr: usize) -> i32 {
    i32::from(addr.abs_diff(GUEST.get()) < 65536)
}

fn record(name: &'static str, args: Vec<usize>) {
    assert_eq!(
        dm_guest_as_contains(sp()),
        0,
        "{name} stayed on the guest stack"
    );
    CALLS.with_borrow_mut(|calls| calls.push((name, args)));
}

macro_rules! mock {
    ($name:ident ($($arg:ident : $ty:ty),*) -> $result:ty, $answer:expr) => {
        #[unsafe(no_mangle)]
        extern "C" fn $name($($arg: $ty),*) -> $result {
            record(stringify!($name), vec![$($arg as usize),*]);
            $answer
        }
    };
}
mock!(hle_bind_system_event(e: Ptr, auto: i32) -> (), ());
mock!(dm_applet_leave() -> (), ());
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_applet_enter(name: Text) {
    assert_eq!(unsafe { CStr::from_ptr(name) }, c"error");
    record("enter", vec![]);
}

mock!(dm_sk_socket(a: i32,b: i32,c: i32) -> i32, -71);
mock!(dm_sk_shutdown(fd: i32,how: i32) -> i32, -72);
mock!(dm_sk_bind(fd: i32,a: Ptr,n: u32) -> i32, -73);
mock!(dm_sk_connect(fd: i32,a: Ptr,n: u32) -> i32, -74);
mock!(dm_sk_poll(p: Ptr,n: u64,t: i32) -> i32, -75);
mock!(dm_sk_select(n: i32,r: Ptr,w: Ptr,e: Ptr,t: Ptr) -> i32, -76);
mock!(dm_sk_sendto(fd: i32,p: Ptr,n: u64,f: i32,a: Ptr,len: u32) -> i64, 0x8_7654_3210);
mock!(dm_sk_recvfrom(fd: i32,p: Ptr,n: u64,f: i32,a: Ptr,len: Ptr) -> i64, -0x1_2345_6789);
mock!(dm_sk_accept(fd: i32,a: Ptr,n: Ptr) -> i32, -77);
mock!(dm_sk_listen(fd: i32,n: i32) -> i32, -78);
mock!(dm_sk_fcntl(fd: i32,c: i32,v: i32) -> i32, -79);
mock!(dm_sk_name(fd: i32,a: Ptr,n: Ptr,peer: i32) -> i32, -80);
mock!(dm_sk_getopt(fd: i32,l: i32,o: i32,v: Ptr,n: Ptr) -> i32, -81);
mock!(dm_sk_setopt(fd: i32,l: i32,o: i32,v: Ptr,n: u32) -> i32, -82);
mock!(dm_sk_errno() -> i32, 99);
mock!(dm_net_enabled() -> i32, ENABLED.get());
mock!(dm_net_getaddrinfo(h: Text,s: Text,hint: Ptr,res: Ptr,layout: i32) -> i32, -83);
mock!(dm_net_freeaddrinfo(p: Ptr) -> (), ());
mock!(dm_net_gai_strerror(e: i32) -> Text, c"mock resolver".as_ptr());
mock!(dm_nifm_set_local_mode(on: i32) -> (), ());
mock!(dm_nifm_submit_wait() -> (), ());
mock!(dm_nifm_config(a: Ptr,b: Ptr,c: Ptr,d: Ptr,e: Ptr) -> u32, 0xf00d_9001);
mock!(dm_nifm_primary(ip: Ptr) -> u32, 0xf00d_9002);

// Use the pinned prototypes to supply a separate aligned buffer for each
// pointer and distinct register values for the other scalar arguments.
struct Signature {
    name: &'static str,
    result: &'static str,
    function: &'static str,
    params: Vec<&'static str>,
}
fn signatures() -> Vec<Signature> {
    let src = include_str!("../../engine/dm/host/hle_offline.c");
    let mut signatures = Vec::new();
    for decl in src.split("\nHLE_FORCE(\"").skip(1) {
        let mut fields = decl.splitn(4, '"');
        let name = fields.next().unwrap();
        let args = fields.nth(2).unwrap().strip_prefix(',').unwrap();
        let mut args = args.split_once(')').unwrap().0.split(',').map(str::trim);
        let result = args.next().unwrap();
        let function = args.next().unwrap();
        let params = args.filter(|s| *s != "void").collect::<Vec<_>>();
        assert!(params.len() <= 6);
        signatures.push(Signature {
            name,
            result,
            function,
            params,
        });
    }
    // This SDK call is the exception to HLE_FORCE. Its caller passes the
    // location of an eight-byte result through x8, outside the argument list.
    signatures.push(Signature {
        name: "_ZN2nn5prepo10PlayReport4SendERKNS_7account3UidE",
        result: "void",
        function: "h_prepo_Send",
        params: vec!["void *self", "const void *uid"],
    });
    signatures
}

const STRIDE: usize = 32;
type Arena = [u64; 7 * STRIDE];
fn arguments(sig: &Signature, data: &mut Arena, i: usize) -> [usize; 7] {
    let mut args = [0; 7];
    for (j, p) in sig.params.iter().enumerate() {
        let value = (i + j * 257).wrapping_mul(0xf3ad_b66e_1d35_83d1);
        args[j] = if p.contains('*') {
            data.as_mut_ptr().wrapping_add(STRIDE * j + 2).addr()
        } else {
            value
        };
    }
    args[6] = data.as_mut_ptr().wrapping_add(STRIDE * 6 + 2).addr();
    match sig.function {
        "h_ngc_Check16" => args[4] = i % 57,
        "h_pdm_QueryStats" => args[3] = (i % 11).wrapping_sub(1),
        "h_nifm_LocalMode" => args[0] = [0, 1, 0x100, 0x101, usize::MAX][i % 5],
        _ => (),
    }
    if i.is_multiple_of(7) {
        match sig.function {
            "h_prepo_TxStatus" | "h_ssl_Certs" | "h_fr_List2" | "h_fr_IdList" | "h_fr_IdList2"
            | "h_ngc_CheckCn" => args[0] = 0,
            "h_irs_Moment" | "h_irs_Cluster" | "h_irs_HandImage" | "h_irs_HandSil"
            | "h_ssl_ImpCrl" | "h_ngc_Check16" => args[1] = 0,
            "h_sk_Gai2" | "h_c_sk_Gai" | "h_c_sk_GaiOpt" => args[3] = 0,
            "h_nifm_IpCfg21" => args[1 + 2 * (i % 2)] = 0,
            "h_pdm_QueryStats" => args[2 * (i % 2)] = 0,
            _ => (),
        }
    }
    args
}

fn invoke(entry: &Entry, result: &str, args: [usize; 7]) -> (usize, Calls) {
    let value: usize;
    // SAFETY: All pinned service signatures use at most six scalar registers
    // plus x8. The caller keeps the buffers alive, counts stay in bounds and
    // the clobber list is that of a normal arm64 C call.
    unsafe {
        core::arch::asm!(
            "blr x9",
            in("x9") entry.handler,
            inlateout("x0") args[0] => value,
            in("x1") args[1], in("x2") args[2], in("x3") args[3],
            in("x4") args[4], in("x5") args[5], in("x8") args[6],
            clobber_abi("C")
        );
    }
    let answer = match result {
        "void" => 0,
        "Result" | "int" | "uint32_t" => value as u32 as usize,
        "long" => value,
        "const char *" => {
            let expected = if ENABLED.get() == 0 {
                c"network unavailable"
            } else {
                c"mock resolver"
            };
            assert_eq!(unsafe { CStr::from_ptr(value as Text) }, expected);
            0
        }
        _ => panic!("Unknown return type {result}"),
    };
    (answer, CALLS.take())
}

fn main() {
    let mut reference = table(c"swref");
    let mut rust = table(c"swforce");
    for sig in signatures() {
        let name = sig.name;
        let c = reference
            .remove(name)
            .unwrap_or_else(|| panic!("missing C {name}"));
        let r = rust
            .remove(name)
            .unwrap_or_else(|| panic!("missing Rust {name}"));
        assert_eq!(
            unsafe { CStr::from_ptr(c.reason) },
            unsafe { CStr::from_ptr(r.reason) },
            "{name}"
        );
        for i in 0usize..256 {
            ENABLED.set((i % 2) as i32);
            let input: Arena = std::array::from_fn(|j| {
                (1 + i * 317 + j).wrapping_mul(0x7a9a_9fad_cfd4_3fc1) as u64
            });
            for guarded in [false, true] {
                GUEST.set(if guarded { sp() } else { 0 });
                let mut data = input;
                let args = arguments(&sig, &mut data, i);
                let expected = invoke(c, sig.result, args);
                let output = data;
                data = input;
                let got = invoke(r, sig.result, args);
                assert_eq!(expected, got, "{name} trial {i} guarded={guarded}");
                assert_eq!(output, data, "{name} trial {i} guarded={guarded}");
                if sig.function == "h_prepo_Send" {
                    let mut correct = input;
                    correct[6 * STRIDE + 2] = 0;
                    assert_eq!(data, correct);
                }
            }
        }
    }
    assert!(reference.is_empty() && rust.is_empty());
    println!("98 offline registrations matched over 256 ordinary and 256 guarded calls each");
}
