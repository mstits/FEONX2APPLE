//! Differential test of the local wireless registrations. The reference and
//! candidate each get a fresh, identical script of fake transport events.
use std::{
    ffi::{CStr, c_char, c_void},
    ptr::{self, null, null_mut},
    thread,
    time::Duration,
};

#[path = "ldn_mock.rs"]
mod mock;
use mock::{Action, PEER, event, local, settled, sim, step};

type Ptr = *mut c_void;
type Arg = *const c_void;
const ROUNDS: usize = 256;
const SERVICES: usize = 29;
const STATION: i32 = 4;
const CONNECTED: i32 = 5;
const OFF: i32 = 0;
const LAN: i32 = 1;
const ONLINE: i32 = 2;

#[repr(C)]
struct Entry {
    name: *const c_char,
    handler: Arg,
    reason: *const c_char,
    alias: *const c_char,
}

unsafe extern "C" {
    static reference: [*const Entry; SERVICES];
    fn ref_dm_ldn_teardown();
    fn dm_ldn_teardown();
}

fn arg<T>(value: &T) -> Arg {
    ptr::from_ref(value).cast()
}

#[repr(C, align(8))]
struct Output<const N: usize>([u8; N]);
impl<const N: usize> Output<N> {
    fn out(&mut self) -> Ptr {
        self.0.as_mut_ptr().cast()
    }
}

// Integer-only guest records with explicit reserved bytes. The pin checks
// its C layouts separately. The same node and room records feed its encoder.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Intent {
    id: u64,
    reserved: u16,
    scene: u16,
    pad: u32,
}

#[repr(C)]
#[derive(Default)]
struct Config {
    intent: Intent,
    channel: i16,
    max: i8,
    reserved: u8,
    version: u16,
    pad: [u8; 10],
}

#[repr(C)]
struct Parameter {
    data: [u8; 16],
    session: [u64; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Node {
    ip: u32,
    mac: [u8; 6],
    id: u8,
    connected: u8,
    user: [u8; 33],
    reserved: u8,
    version: i16,
    pad: [u8; 16],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Info {
    intent: Intent,
    session: [u64; 2],
    bssid: [u8; 6],
    ssid: [u8; 34],
    channel: i16,
    level: i8,
    kind: u8,
    reserved: u32,
    parameter: [u8; 16],
    policy: [u8; 6],
    max: u8,
    count: u8,
    nodes: [Node; 8],
    reserved2: u16,
    adv_len: u16,
    adv: [u8; 384],
    pad: [u8; 148],
}

impl Default for Info {
    fn default() -> Self {
        // SAFETY: every field is an integer or array of integer records.
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
struct Filter {
    intent: Intent,
    session: [u64; 2],
    kind: u32,
    bssid: [u8; 6],
    ssid: [u8; 34],
    reserved: [u8; 16],
    flag: u32,
}

const _: () = {
    assert!(size_of::<Entry>() == size_of::<crate::force::Entry>());
    assert!(size_of::<Intent>() == 16 && size_of::<Config>() == 32);
    assert!(size_of::<Parameter>() == 32 && size_of::<Filter>() == 96);
    assert!(size_of::<Node>() == 64 && size_of::<Info>() == 1152);
    assert!(std::mem::offset_of!(Info, nodes) == 104);
    assert!(std::mem::offset_of!(Info, adv) == 620);
};

struct Room {
    config: Config,
    settings: [u16; 34],
    parameter: Parameter,
    user: [u8; 48],
    station: Node,
    target: Info,
    filter: Filter,
}

impl Room {
    fn new(round: i32) -> Self {
        let config = Config {
            intent: Intent {
                id: if round & 8 != 0 { u64::MAX } else { 0x2000 },
                scene: round as u16,
                ..Intent::default()
            },
            channel: (round % 12) as i16,
            max: (round % 12 - 2) as i8,
            version: round as u16 + 45000,
            ..Config::default()
        };
        let mut settings = [0; 34];
        settings[0] = (round % 4) as u16;
        let parameter = Parameter {
            data: [round as u8; 16],
            session: [0xaabbccdd + round as u64, 0x3377],
        };
        let mut user = [0; 48];
        for (i, byte) in user[..33].iter_mut().enumerate() {
            *byte = (i + round as usize) as u8;
        }
        let station = Node {
            ip: PEER + 99,
            mac: if round & 2 != 0 { [0x12; 6] } else { [0; 6] },
            id: 0,
            connected: 1,
            user: [round as u8; 33],
            reserved: 0,
            version: round as i16 - 321,
            pad: [0; 16],
        };
        let mut target = Info {
            intent: config.intent,
            session: parameter.session,
            kind: 2,
            ssid: [0x53; 34],
            channel: 7,
            parameter: parameter.data,
            max: 13,
            count: 9,
            adv_len: 400,
            ..Info::default()
        };
        target.ssid[0] = (round % 35) as u8;
        for (i, node) in target.nodes.iter_mut().enumerate() {
            *node = Node {
                id: i as u8,
                ip: match i {
                    0 => PEER,
                    1 => local(round),
                    _ => PEER + i as u32 / 2,
                },
                connected: u8::from(i < 3 || (round >> i) & 1 != 0),
                ..station
            };
        }
        if round % 3 != 0 {
            for (i, byte) in target.adv.iter_mut().enumerate() {
                *byte = ((i + round as usize) % 139) as u8;
            }
        }
        let mut filter = Filter {
            intent: target.intent,
            session: target.session,
            kind: 2,
            bssid: [1, 0, 0, 0, 0, 0],
            ssid: target.ssid,
            reserved: [0; 16],
            flag: (round % 64) as u32,
        };
        filter.intent.scene += u16::from(round & 64 != 0);
        filter.session[1] += u64::from(round & 128 != 0);
        Self {
            config,
            settings,
            parameter,
            user,
            station,
            target,
            filter,
        }
    }
}

struct Run {
    handlers: [Arg; SERVICES],
    seen: [usize; SERVICES],
    trace: Vec<u8>,
    teardown: unsafe extern "C" fn(),
}

// Check the pin's registration order before calling any raw symbol. Each
// method uses exactly the guest signature of its big-stack entry.
macro_rules! services {
    ($($symbol:ident $method:ident($($arg:ident: $ty:ty),*) $(-> $result:ty)?;)*) => {
        enum Service { $($symbol,)* }
        const SYMBOLS: [&str; SERVICES] = [$(concat!("h_ldn_", stringify!($symbol)),)*];
        impl Run {
            $(fn $method(&mut self, $($arg: $ty),*) $(-> $result)? {
                let i = Service::$symbol as usize;
                self.seen[i] += 1;
                // SAFETY: tables and the pinned service order are checked in run().
                let f: unsafe extern "C" fn($($ty),*) $(-> $result)? =
                    unsafe { std::mem::transmute(self.handlers[i]) };
                unsafe { f($($arg),*) }
            })*
        }
    }
}

services! {
    Init init() -> u32;
    SetProtocol protocol(value: u32) -> u32;
    Fini fini();
    State state() -> i32;
    Attach attach(event: Ptr);
    OpenSta open_station() -> u32;
    CloseSta close_station() -> u32;
    OpenAp open_ap() -> u32;
    CloseAp close_ap() -> u32;
    Disc disconnect() -> u32;
    Destroy destroy() -> u32;
    Scan scan(out: Ptr, count: *mut i32, max: i32, filter: Arg, channel: i32) -> u32;
    ScanP scan_private(out: Ptr, count: *mut i32, max: i32, filter: Arg, channel: i32) -> u32;
    Create create(config: Arg, settings: Arg, user: Arg) -> u32;
    CreateP create_private(config: Arg, settings: Arg, parameter: Arg, user: Arg, n: i32, list: Arg) -> u32;
    Connect connect(room: Arg, settings: Arg, user: Arg, version: i32, option: i32) -> u32;
    ConnectP connect_private(config: Arg, settings: Arg, parameter: Arg, user: Arg, version: i32, option: i32) -> u32;
    NetInfo info(out: Ptr) -> u32;
    NetInfoUpd updates(out: Ptr, changes: Ptr, count: i32) -> u32;
    Ip ip(ip: *mut u32, mask: *mut u32) -> u32;
    SecPrm parameter(out: Ptr) -> u32;
    Adv advertise(data: Arg, len: u64) -> u32;
    DiscReason reason() -> i32;
    Filter filter(mac: u64) -> u32;
    ClearFilter clear_filter() -> u32;
    Policy policy(value: i32) -> u32;
    Reject reject(ip: u32) -> u32;
    NetCfg config(out: Ptr) -> u32;
    WirelessControllerRestriction restriction(value: i32) -> u32;
}

macro_rules! test {
    ($run:ident.$method:ident($($arg:expr),* $(,)?)) => {{
        let result = $run.$method($($arg),*);
        $run.record(result as u64);
    }}
}

impl Run {
    fn new(teardown: unsafe extern "C" fn()) -> Self {
        Self {
            handlers: [null(); SERVICES],
            seen: [0; SERVICES],
            trace: Vec::with_capacity(65536),
            teardown,
        }
    }

    fn bytes(&mut self, data: &[u8]) {
        assert!(self.trace.len() + data.len() <= 65536);
        self.trace.extend_from_slice(data);
    }

    fn record(&mut self, value: u64) {
        self.bytes(&value.to_ne_bytes());
    }

    fn snapshot(&mut self, round: i32) {
        let mut info = Output([0xab; size_of::<Info>()]);
        let mut cfg = Output([0xab; size_of::<Config>()]);
        let mut parameter = Output([0xab; size_of::<Parameter>()]);
        let mut updates = Output([0xab; 10 * 8]);
        let mut roster = [0xabab_abab_u32; 9];
        test!(self.state());
        test!(self.reason());
        test!(self.info(info.out()));
        self.bytes(&info.0);
        test!(self.updates(info.out(), updates.out(), round % 12 - 1));
        self.bytes(&updates.0);
        test!(self.updates(info.out(), updates.out(), 10));
        self.bytes(&updates.0);
        test!(self.parameter(parameter.out()));
        self.bytes(&parameter.0);
        test!(self.config(cfg.out()));
        self.bytes(&cfg.0);
        let peers = sim().peers.unwrap();
        // SAFETY: the registered callback writes at most nine IPv4 addresses.
        self.record(unsafe { peers(roster.as_mut_ptr(), round as usize % 10) } as u64);
        for ip in roster {
            self.bytes(&ip.to_ne_bytes());
        }
        self.record(sim().signals);
    }

    fn scan_cases(&mut self, round: i32, room: &Room) {
        let mut result = Output([0xcd; 4 * size_of::<Info>()]);
        let mut count = -1;
        let (mut ip, mut mask) = (1, 1);
        sim().mode = if round & 1 != 0 { ONLINE } else { OFF };
        self.attach(event());
        test!(self.init());
        test!(self.ip(&mut ip, &mut mask));
        self.record(ip as u64);
        self.record(mask as u64);
        test!(self.scan(null_mut(), &mut count, 0, null(), 0));
        self.record(count as u64);
        test!(self.create(null(), null(), null()));
        test!(self.connect(null(), null(), null(), 1, 0));
        test!(self.advertise(null(), 1));
        test!(self.open_station());
        test!(self.open_ap());
        test!(self.state());
        assert!(sim().peers.is_none());

        sim().mode = LAN;
        self.attach(event());
        test!(self.state());
        test!(self.protocol(round as u32 % 7));
        test!(self.init());
        test!(self.init());
        assert!(sim().peers.is_some());
        test!(self.ip(&mut ip, &mut mask));
        self.record(ip as u64);
        self.record(mask as u64);
        test!(self.protocol(round as u32 % 7));
        test!(self.restriction(round % 4 - 1));
        test!(self.policy(round % 6 - 1));
        test!(self.clear_filter());
        let prefix = (round as u64) << 40;
        for i in 0..10 {
            test!(self.filter(prefix | i));
        }
        test!(self.filter(prefix | 0xff00_0000_0000_0000));
        test!(self.clear_filter());
        test!(self.create(null(), arg(&room.settings), arg(&room.user)));
        test!(self.scan(result.out(), null_mut(), 1, null(), 0));
        test!(self.info(null_mut()));
        test!(self.config(null_mut()));
        test!(self.parameter(null_mut()));
        test!(self.advertise(null(), 1));
        test!(self.advertise(arg(&room.user), 385));
        test!(self.close_ap());
        test!(self.disconnect());
        test!(self.destroy());
        sim().no_ip = true;
        test!(self.ip(&mut ip, &mut mask));
        self.record(ip as u64);
        self.record(mask as u64);
        test!(self.scan(result.out(), &mut count, 4, null(), 0));
        sim().no_ip = false;
        sim().datagrams = 24;
        test!(self.scan(
            result.out(),
            &mut count,
            1 + round % 4,
            arg(&room.filter),
            0
        ));
        self.record(count as u64);
        self.bytes(&result.0);
        sim().datagrams = 24;
        test!(self.scan_private(result.out(), &mut count, 4, arg(&room.filter), 0));
        self.record(count as u64);
        self.bytes(&result.0);
    }

    fn host(&mut self, round: i32, room: &Room) {
        let (cfg, settings, user) = (arg(&room.config), arg(&room.settings), arg(&room.user));
        let adv = arg(&room.target.adv);
        test!(self.open_ap());
        test!(self.open_station());
        test!(self.protocol(3));
        test!(self.advertise(adv, (round * 127 % 385) as u64));
        test!(self.policy(round % 4));
        if round & 8 != 0 {
            test!(self.filter(0x1212_1212_1212));
        }
        for fail in 1..=7 {
            sim().fail = fail;
            test!(self.create(cfg, settings, user));
            assert_eq!(sim().live, 0);
        }
        sim().fail = 0;
        if round & 1 != 0 {
            test!(self.create(cfg, settings, user));
        } else {
            test!(self.create_private(cfg, settings, arg(&room.parameter), user, 0, null()));
        }
        settled();
        self.snapshot(round);
        step(Action::Listener);
        settled();
        sim().station_stream(&room.station);
        step(if round % 17 != 0 {
            Action::Stream
        } else {
            Action::Timeout
        });
        settled();
        self.snapshot(round);
        test!(self.advertise(adv, 384));
        settled();
        test!(self.policy((round >> 2) % 4));
        settled();
        test!(self.reject(if round & 4 != 0 { PEER } else { PEER + 1 }));
        settled();
        self.snapshot(round);
        if round % 3 != 0 {
            test!(self.destroy());
        }
        test!(self.close_ap());
        assert_eq!(sim().live, 0);
        sim().wake = false;
    }

    fn join(&mut self, round: i32, room: &mut Room) {
        let (cfg, settings, user) = (arg(&room.config), arg(&room.settings), arg(&room.user));
        let parameter = arg(&room.parameter);
        let target = arg(&room.target);
        test!(self.open_station());
        test!(self.connect_private(null(), settings, parameter, user, 0, 0));
        for fail in 8..=10 {
            sim().fail = fail;
            sim().sending = false;
            test!(self.connect(target, settings, user, round, 0));
            assert_eq!(sim().live, 0);
            sim().pending = false;
        }
        sim().fail = 0;
        sim().sending = false;
        sim().sync_stream(&room.target);
        if round % 17 == 0 {
            sim().stream[0] ^= 1;
            test!(self.connect(target, settings, user, round, 0));
            assert_eq!(sim().live, 0);
            sim().wake = false;
            sim().sync_stream(&room.target);
        }
        if round & 2 != 0 {
            sim().datagrams = 24;
            test!(self.connect_private(cfg, settings, parameter, user, round + 32, 0));
        } else {
            test!(self.connect(target, settings, user, round + 32, 0));
        }
        assert_eq!(self.state(), CONNECTED);
        settled();
        self.snapshot(round);
        room.target.nodes[1].connected = 0;
        room.target.nodes[3].connected = 1;
        sim().sync_stream(&room.target);
        step(Action::Stream);
        settled();
        self.snapshot(round);
        if round & 1 != 0 {
            step(Action::Eof);
            for _ in 0..10000 {
                if self.state() != CONNECTED {
                    break;
                }
                thread::sleep(Duration::from_micros(50));
            }
            assert_eq!(self.state(), STATION);
        }
        if round % 5 != 0 {
            test!(self.disconnect());
        }
        if round % 3 != 0 {
            test!(self.close_station());
        }
    }

    fn scenario(&mut self, round: i32) -> &[u8] {
        self.trace.clear();
        let mut room = Room::new(round);
        mock::start(round, room.target);
        self.scan_cases(round, &room);
        self.host(round, &room);
        self.join(round, &mut room);
        if round & 4 != 0 {
            self.fini();
        } else {
            // SAFETY: matched to the same implementation as these handlers.
            unsafe { (self.teardown)() };
        }
        mock::assert_stopped();
        self.snapshot(round);
        let s = sim();
        self.record(s.bound);
        self.record(s.signals);
        self.record(s.random_calls);
        self.record(s.wire.len() as u64);
        self.bytes(&s.wire);
        &self.trace
    }
}

pub(super) fn run() {
    assert!(include_str!(env!("LDN_SERVICES")).lines().eq(SYMBOLS));
    let mut pin = Run::new(ref_dm_ldn_teardown);
    let mut rust = Run::new(dm_ldn_teardown);
    let candidate = crate::ldn::feo_ldn_services.as_ptr().cast::<Entry>();
    for (i, symbol) in SYMBOLS.iter().enumerate() {
        // SAFETY: both arrays have SERVICES immutable repr(C) registrations,
        // with static, nul-terminated names and reasons.
        unsafe {
            let c = &*reference[i];
            let r = &*candidate.add(i);
            for entry in [c, r] {
                assert!(
                    !entry.handler.is_null() && entry.alias.is_null(),
                    "{symbol}"
                );
                assert!(!entry.name.is_null() && !entry.reason.is_null(), "{symbol}");
            }
            assert_eq!(CStr::from_ptr(r.name), CStr::from_ptr(c.name), "{symbol}");
            assert_eq!(
                CStr::from_ptr(r.reason),
                CStr::from_ptr(c.reason),
                "{symbol}"
            );
            pin.handlers[i] = c.handler;
            rust.handlers[i] = r.handler;
        }
    }
    for round in 0..ROUNDS {
        if round == ROUNDS / 2 {
            let control = std::env::var_os("SYNTHETIC_CONTROL").unwrap();
            // SAFETY: both implementations have joined their workers.
            unsafe { std::env::set_var("DM_CONTROL_NACP", control) };
        }
        let expected = pin.scenario(round as i32);
        let actual = rust.scenario(round as i32);
        if expected != actual {
            let offset = expected
                .iter()
                .zip(actual)
                .take_while(|(a, b)| a == b)
                .count();
            panic!(
                "round {round} at {offset}: reference {:?}/{}, Rust {:?}/{}",
                expected.get(offset),
                expected.len(),
                actual.get(offset),
                actual.len()
            );
        }
    }
    for (i, symbol) in SYMBOLS.iter().enumerate() {
        assert!(
            pin.seen[i] >= ROUNDS / 2 && rust.seen[i] >= ROUNDS / 2,
            "{symbol}"
        );
    }
    println!(
        "LDN matched all {SERVICES} registrations across {ROUNDS} mock sessions, including LAN scans, nodes, streams, events and teardown"
    );
}
