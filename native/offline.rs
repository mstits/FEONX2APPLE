// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Guest service entry points for reports, disconnected peripherals, and the
//! socket ABI overloads. Socket operations stay on the host transport so they
//! share descriptor state, per-thread errno and the selected network policy.
use crate::force::{Entry, service};
use core::ffi::{c_char, c_void};
use core::ptr::{null, null_mut};

type Ptr = *mut c_void;
type Arg = *const c_void;
type Text = *const c_char;
const OK: u32 = 0;
const FAIL: u32 = 0x2a2;

unsafe extern "C" {
    fn hle_bind_system_event(event: Ptr, autoclear: i32);
    fn dm_applet_enter(name: Text);
    fn dm_applet_leave();
    fn dm_log(format: Text, ...);
    fn dm_sk_errno() -> i32;
    fn dm_sk_socket(family: i32, kind: i32, protocol: i32) -> i32;
    fn dm_sk_shutdown(fd: i32, how: i32) -> i32;
    fn dm_sk_bind(fd: i32, address: Arg, size: u32) -> i32;
    fn dm_sk_poll(fds: Ptr, count: u64, timeout: i32) -> i32;
    fn dm_sk_select(
        n: i32,
        read: *mut u64,
        write: *mut u64,
        except: *mut u64,
        timeout: *const i64,
    ) -> i32;
    fn dm_sk_sendto(fd: i32, data: Arg, size: usize, flags: i32, addr: Arg, len: u32) -> isize;
    fn dm_sk_recvfrom(
        fd: i32,
        data: Ptr,
        size: usize,
        flags: i32,
        addr: Ptr,
        len: *mut u32,
    ) -> isize;
    fn dm_sk_connect(fd: i32, address: Arg, size: u32) -> i32;
    fn dm_sk_accept(fd: i32, address: Ptr, size: *mut u32) -> i32;
    fn dm_sk_name(fd: i32, address: Ptr, size: *mut u32, peer: i32) -> i32;
    fn dm_sk_getopt(fd: i32, level: i32, option: i32, value: Ptr, size: *mut u32) -> i32;
    fn dm_sk_setopt(fd: i32, level: i32, option: i32, value: Arg, size: u32) -> i32;
    fn dm_sk_fcntl(fd: i32, command: i32, value: i32) -> i32;
    fn dm_sk_listen(fd: i32, backlog: i32) -> i32;
    fn dm_net_enabled() -> i32;
    fn dm_net_getaddrinfo(
        host: Text,
        service: Text,
        hints: Arg,
        result: *mut Ptr,
        layout: i32,
    ) -> i32;
    fn dm_net_freeaddrinfo(result: Ptr);
    fn dm_net_gai_strerror(code: i32) -> Text;
    fn dm_nifm_set_local_mode(on: i32);
    fn dm_nifm_submit_wait();
    fn dm_nifm_config(
        ip: *mut u32,
        mask: *mut u32,
        gateway: *mut u32,
        dns0: *mut u32,
        dns1: *mut u32,
    ) -> u32;
    fn dm_nifm_primary(ip: *mut u32) -> u32;
}

// Guest outputs are caller-owned. Optional outputs may be null. Do not
// construct references to guest memory or assume host alignment.
unsafe fn put<T: Copy>(out: *mut T, value: T) {
    if !out.is_null() {
        unsafe { out.write_unaligned(value) };
    }
}

extern "C" fn noop() {}
extern "C" fn success() -> u32 {
    OK
}
extern "C" fn unavailable() -> u32 {
    FAIL
}
extern "C" fn save_user(_: Ptr, _: Arg) -> u32 {
    OK
}
extern "C" fn save(_: Ptr) -> u32 {
    OK
}
extern "C" fn add_session(_: Ptr, _: Text) -> u32 {
    OK
}
extern "C" fn add_connection(_: Ptr, _: Text, _: Text, _: Text) -> u32 {
    OK
}
unsafe extern "C" fn transmission_status(out: *mut u32) -> u32 {
    unsafe { put(out, 0) };
    OK
}

// The non-trivial C++ AsyncContext result is passed indirectly in x8 even
// though it contains just one pointer. A null pointer means already complete.
// No stack frame or call may disturb x8 before returning the default context.
#[unsafe(naked)]
unsafe extern "C" fn report_send() {
    core::arch::naked_asm!("str xzr, [x8]", "ret");
}

unsafe extern "C" fn quiet_event(event: Ptr) -> u32 {
    unsafe { hle_bind_system_event(event, 0) };
    OK
}
extern "C" fn scan_params(_: Ptr, _: i32) -> u32 {
    FAIL
}
extern "C" fn no_device(_: Arg) -> u32 {
    FAIL
}
extern "C" fn no_devices(_: Ptr, _: i32) -> i32 {
    0
}
extern "C" fn disconnect(_: u32) -> u32 {
    FAIL
}
extern "C" fn notification(_: Arg) -> u32 {
    OK
}

extern "C" fn socket_init(_: Ptr, _: u64, _: u64, _: i32) -> u32 {
    OK
}
unsafe extern "C" fn socket_name(fd: i32, address: Ptr, size: *mut u32) -> i32 {
    unsafe { dm_sk_name(fd, address, size, 0) }
}
unsafe extern "C" fn recv(fd: i32, data: Ptr, size: usize, flags: i32) -> isize {
    unsafe { dm_sk_recvfrom(fd, data, size, flags, null_mut(), null_mut()) }
}
unsafe extern "C" fn send(fd: i32, data: Arg, size: usize, flags: i32) -> isize {
    unsafe { dm_sk_sendto(fd, data, size, flags, null(), 0) }
}

// The SDK 4 overload has a fixed layout. The C alias uses the layout the
// host selected for the guest's other imports (net_socket.h).
const AI_SDK4: i32 = 1;
const AI_C: i32 = 2;
const EAI_FAIL: i32 = 4;

unsafe fn resolve(host: Text, service: Text, hints: Arg, result: *mut Ptr, layout: i32) -> i32 {
    if unsafe { dm_net_enabled() } != 0 {
        unsafe { dm_net_getaddrinfo(host, service, hints, result, layout) }
    } else {
        unsafe { put(result, null_mut()) };
        EAI_FAIL
    }
}
unsafe extern "C" fn sdk_lookup(host: Text, service: Text, hints: Arg, result: *mut Ptr) -> i32 {
    unsafe { resolve(host, service, hints, result, AI_SDK4) }
}
unsafe extern "C" fn c_lookup(host: Text, service: Text, hints: Arg, result: *mut Ptr) -> i32 {
    unsafe { resolve(host, service, hints, result, AI_C) }
}
unsafe extern "C" fn c_lookup_options(
    host: Text,
    service: Text,
    hints: Arg,
    result: *mut Ptr,
    _: Arg,
    _: usize,
) -> i32 {
    unsafe { c_lookup(host, service, hints, result) }
}
unsafe extern "C" fn free_addresses(addresses: Ptr) {
    if unsafe { dm_net_enabled() } != 0 {
        unsafe { dm_net_freeaddrinfo(addresses) };
    }
}
unsafe extern "C" fn resolver_error(code: i32) -> Text {
    if unsafe { dm_net_enabled() } != 0 {
        unsafe { dm_net_gai_strerror(code) }
    } else {
        c"network unavailable".as_ptr()
    }
}

unsafe extern "C" fn camera_handle(npad: *const u32) -> u32 {
    if npad.is_null() {
        return 0;
    }
    unsafe { npad.read_unaligned() & 0xff }
}
extern "C" fn camera_noop(_: Arg) {}
extern "C" fn camera_status(_: Arg) -> i32 {
    2
} // IrCameraStatus::Unconnected
extern "C" fn run_processor(_: Arg, _: Arg) -> u32 {
    FAIL
}
extern "C" fn run_transfer(_: Arg, _: Arg, _: Ptr, _: usize) -> u32 {
    FAIL
}
unsafe extern "C" fn states(_: Ptr, count: *mut i32, _: i32, _: Arg) -> u32 {
    unsafe { put(count, 0) };
    FAIL
}
unsafe extern "C" fn hand_states(_: Ptr, count: *mut i32, _: i32, _: i64, _: Arg) -> u32 {
    unsafe { put(count, 0) };
    FAIL
}
extern "C" fn transfer_state(_: Ptr, _: Ptr, _: usize, _: Arg) -> u32 {
    FAIL
}
unsafe extern "C" fn import_crl(_: Ptr, id: *mut u64, _: Text, _: u32) -> u32 {
    unsafe { put(id, 0) };
    FAIL
}
unsafe extern "C" fn certificates(out: *mut Ptr, _: *mut u8, _: u32, _: Ptr, _: u32) -> u32 {
    unsafe { put(out, null_mut()) };
    FAIL
}
unsafe extern "C" fn local_mode(on: u32) {
    unsafe { dm_nifm_set_local_mode(i32::from(on as u8 != 0)) };
}
unsafe extern "C" fn ip_counts(_: Ptr, n4: *mut i32, _: Ptr, n6: *mut i32, _: i32, _: i32) -> u32 {
    unsafe {
        put(n4, 0);
        put(n6, 0);
    }
    FAIL
}
unsafe extern "C" fn environment(out: *mut c_char) {
    unsafe { put(out.cast::<[u8; 8]>(), *b"lp1\0\0\0\0\0") };
}
extern "C" fn environment_type() -> i32 {
    1
}

extern "C" fn set_allocator(_: Ptr, _: Ptr) {}
unsafe extern "C" fn friend_list(count: *mut i32, _: Ptr, _: Arg, _: i32, _: i32, _: Arg) -> u32 {
    unsafe { put(count, 0) };
    OK
}
unsafe extern "C" fn id_list(count: *mut i32, _: Ptr, _: i32, _: i32, _: Arg) -> u32 {
    unsafe { put(count, 0) };
    OK
}
unsafe extern "C" fn friend_availability(out: *mut u8, _: Arg) -> u32 {
    unsafe { put(out, 0) };
    OK
}
extern "C" fn friend_request(_: Ptr, _: Arg) -> u32 {
    FAIL
}
unsafe extern "C" fn async_done(_: Ptr, done: *mut u8) -> u32 {
    unsafe { put(done, 1) };
    OK
}
unsafe extern "C" fn play_history(_: Arg, _: Arg, _: Arg, _: Arg) -> u32 {
    if unsafe { dm_net_enabled() } != 0 {
        OK
    } else {
        FAIL
    }
}

extern "C" fn filter_init(_: Ptr, _: Ptr, _: u64, _: u32) -> u32 {
    OK
}
unsafe extern "C" fn check_words(_: Ptr, out: *mut u32, _: u32, _: *mut Arg, n: u64) -> u32 {
    if !out.is_null() {
        let Some(len) = (n as usize).checked_mul(size_of::<u32>()) else {
            return FAIL;
        };
        if len > isize::MAX as usize {
            return FAIL;
        }
        // One zero mask for each input word, with no reads of the words.
        unsafe { out.cast::<u8>().write_bytes(0, len) };
    }
    OK
}
unsafe extern "C" fn check_text(out: *mut u8, _: Text) -> u32 {
    unsafe { put(out, 0) };
    OK
}
extern "C" fn mask_text(_: *mut c_char) -> u32 {
    OK
}

unsafe extern "C" fn show_code(code: u64) {
    unsafe {
        dm_applet_enter(c"error".as_ptr());
        dm_log(
            c"[dm] game asks to show a network service error: %04u-%04u".as_ptr(),
            code as u32,
            (code >> 32) as u32,
        );
        dm_applet_leave();
    }
}
unsafe extern "C" fn show_result(result: u32) {
    unsafe {
        dm_applet_enter(c"error".as_ptr());
        dm_log(
            c"[dm] err::ShowNetworkServiceError Result=%#x (module %u, description %u)".as_ptr(),
            result,
            result & 0x1ff,
            (result >> 9) & 0x1fff,
        );
        dm_applet_leave();
    }
}

unsafe extern "C" fn user_stats(out: *mut u64, _: Arg, ids: *const u64, n: i32) -> u32 {
    if !out.is_null() && !ids.is_null() && n > 0 {
        // This overload writes an ID, a play time and a launch count for
        // every requested ID. There is no persistent play log.
        let records = out.cast::<[u64; 3]>();
        for i in 0..n as usize {
            unsafe {
                let id = ids.add(i).read_unaligned();
                records.add(i).write_unaligned([id, 0, 0]);
            }
        }
    }
    OK
}
extern "C" fn all_stats(_: Ptr, _: *const u64, _: i32) -> i32 {
    0
}
unsafe extern "C" fn lobby(_: Ptr, _: Arg) -> u32 {
    unsafe { dm_log(c"[dm] web::ShowLobbyPage (cut)".as_ptr()) };
    FAIL
}
unsafe extern "C" fn web(_: Ptr, _: Arg) -> u32 {
    unsafe { dm_log(c"[dm] web::ShowWebPage (cut)".as_ptr()) };
    FAIL
}

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_offline_services: [Entry; 98] = [
    // Telemetry reports
    service!(c"_ZN2nn5prepo10PlayReport4SaveERKNS_7account3UidE", c"telemetry report save (user); nothing is sent, reports success", save_user(Ptr, Arg) -> u32),
    service!(c"_ZN2nn5prepo10PlayReport4SaveEv", c"telemetry report save; nothing is sent, reports success", save(Ptr) -> u32),
    Entry::new(c"_ZN2nn5prepo10PlayReport4SendERKNS_7account3UidE", report_send as *const c_void, c"telemetry report send; nothing is sent, a default context completes at once with success"),
    service!(c"_ZN2nn5prepo10InitializeEv", c"telemetry init: the original connects to the prepo service (through sm), the host has no service process; no-op (Engage calls it explicitly)", success() -> u32),
    service!(c"_ZN2nn5prepo12AddSessionIdEPNS0_10PlayReportEPKc", c"telemetry session ID: no service connection, nothing added, reports success", add_session(Ptr, Text) -> u32),
    service!(c"_ZN2nn5prepo27AddInternetConnectionStatusEPNS0_10PlayReportEPKcS4_S4_", c"telemetry internet connection status: no service connection, nothing added, reports success", add_connection(Ptr, Text, Text, Text) -> u32),
    service!(c"_ZN2nn5prepo28RequestImmediateTransmissionEv", c"telemetry immediate upload; nothing is sent, reports success", success() -> u32),
    service!(c"_ZN2nn5prepo21GetTransmissionStatusEPNS0_18TransmissionStatusE", c"telemetry upload status: idle (nothing is queued)", transmission_status(*mut u32) -> u32),
    // Bluetooth
    service!(c"_ZN2nn9bluetooth13InitializeBleEv", c"BLE init (cut): no service connection", noop()),
    service!(c"_ZN2nn9bluetooth19AcquireBleScanEventEPNS_2os15SystemEventTypeE", c"BLE scan event: bound, never fires", quiet_event(Ptr) -> u32),
    service!(c"_ZN2nn9bluetooth37AcquireBleConnectionStateChangedEventEPNS_2os15SystemEventTypeE", c"BLE connection event: bound, never fires", quiet_event(Ptr) -> u32),
    service!(c"_ZN2nn9bluetooth31AcquireBleServiceDiscoveryEventEPNS_2os15SystemEventTypeE", c"BLE discovery event: bound, never fires", quiet_event(Ptr) -> u32),
    service!(c"_ZN2nn9bluetooth24AcquireBleMtuConfigEventEPNS_2os15SystemEventTypeE", c"BLE MTU event: bound, never fires", quiet_event(Ptr) -> u32),
    service!(c"_ZN2nn9bluetooth28AcquireBleGattOperationEventEPNS_2os15SystemEventTypeE", c"BLE GATT event: bound, never fires", quiet_event(Ptr) -> u32),
    service!(c"_ZN2nn9bluetooth19GetBleScanParameterEPNS0_17GattAttributeUuidEi", c"BLE scan parameter (cut)", scan_params(Ptr, i32) -> u32),
    service!(c"_ZN2nn9bluetooth23StartBleScanSmartDeviceERKNS0_17GattAttributeUuidE", c"BLE scan (cut)", no_device(Arg) -> u32),
    service!(c"_ZN2nn9bluetooth22StopBleScanSmartDeviceEv", c"BLE scan stop (cut)", success() -> u32),
    service!(c"_ZN2nn9bluetooth16GetBleScanResultEPNS0_13BleScanResultEi", c"BLE scan results (cut): 0 found", no_devices(Ptr, i32) -> i32),
    service!(c"_ZN2nn9bluetooth24GetBleConnectionInfoListEPNS0_17BleConnectionInfoEi", c"BLE connections (cut): 0", no_devices(Ptr, i32) -> i32),
    service!(c"_ZN2nn9bluetooth19ConnectToGattServerERKNS0_7AddressE", c"BLE connect (cut)", no_device(Arg) -> u32),
    service!(c"_ZN2nn9bluetooth24DisconnectFromGattServerEj", c"BLE disconnect (cut): no connection", disconnect(u32) -> u32),
    service!(c"_ZN2nn9bluetooth33RegisterGattOperationNotificationERKNS0_17GattAttributeUuidE", c"BLE GATT notification path (cut): registered, nothing ever arrives", notification(Arg) -> u32),
    service!(c"_ZN2nn9bluetooth35UnregisterGattOperationNotificationERKNS0_17GattAttributeUuidE", c"BLE GATT notification path (cut)", notification(Arg) -> u32),
    // BSD socket aliases
    service!(c"_ZN2nn6socket10InitializeEPvmmi", c"connects to the bsd socket service; offline, creates no session (cut)", socket_init(Ptr, u64, u64, i32) -> u32),
    service!(c"_ZN2nn6socket8FinalizeEv", c"pairs with Initialize (cut)", success() -> u32),
    service!(c"_ZN2nn6socket12GetLastErrnoEv", c"local UDP (offline BSD service)", dm_sk_errno() -> i32),
    service!(c"_ZN2nn6socket6SocketEiii", c"local UDP (offline BSD service)", dm_sk_socket(i32, i32, i32) -> i32),
    service!(c"_ZN2nn6socket8ShutdownEii", c"local UDP (offline BSD service)", dm_sk_shutdown(i32, i32) -> i32),
    service!(c"_ZN2nn6socket4BindEiPK8sockaddrj", c"local UDP (offline BSD service)", dm_sk_bind(i32, Arg, u32) -> i32),
    service!(c"_ZN2nn6socket4PollEP6pollfdmi", c"waits on process-local UDP and event descriptors", dm_sk_poll(Ptr, u64, i32) -> i32),
    service!(c"_ZN2nn6socket6SelectEiP6fd_setS2_S2_P7timeval", c"Poll over process-local UDP and event descriptor sets", dm_sk_select(i32, *mut u64, *mut u64, *mut u64, *const i64) -> i32),
    service!(c"_ZN2nn6socket6SendToEiPKvmiPK8sockaddrj", c"local UDP (offline BSD service)", dm_sk_sendto(i32, Arg, usize, i32, Arg, u32) -> isize),
    service!(c"_ZN2nn6socket6SendToEiPKvmNS0_7MsgFlagEPKNS0_8SockAddrEj", c"local UDP (offline BSD service)", dm_sk_sendto(i32, Arg, usize, i32, Arg, u32) -> isize),
    service!(c"_ZN2nn6socket8RecvFromEiPvmiP8sockaddrPj", c"local UDP (offline BSD service)", dm_sk_recvfrom(i32, Ptr, usize, i32, Ptr, *mut u32) -> isize),
    service!(c"_ZN2nn6socket11GetAddrInfoEPKcS2_PK8addrinfoPPS3_", c"name resolution: offline EAI_FAIL; network mode literals / DNS in online mode (SDK 4 layout)", sdk_lookup(Text, Text, Arg, *mut Ptr) -> i32),
    service!(c"_ZN2nn6socket12FreeAddrInfoEP8addrinfo", c"pairs with GetAddrInfo", free_addresses(Ptr)),
    service!(c"_ZN2nn6socket11GAIStrErrorENS0_7AiErrnoE", c"resolver error text", resolver_error(i32) -> Text),
    service!(c"_ZN2nn6socket7ConnectEiPK8sockaddrj", c"local UDP (offline BSD service)", dm_sk_connect(i32, Arg, u32) -> i32),
    service!(c"_ZN2nn6socket6AcceptEiP8sockaddrPj", c"local TCP (offline BSD service); network mode: the host's TCP accept", dm_sk_accept(i32, Ptr, *mut u32) -> i32),
    service!(c"_ZN2nn6socket11GetSockNameEiP8sockaddrPj", c"local UDP (offline BSD service)", socket_name(i32, Ptr, *mut u32) -> i32),
    service!(c"_ZN2nn6socket10GetSockOptEiiiPvPj", c"local UDP (offline BSD service)", dm_sk_getopt(i32, i32, i32, Ptr, *mut u32) -> i32),
    service!(c"_ZN2nn6socket10SetSockOptEiiiPKvj", c"local UDP (offline BSD service)", dm_sk_setopt(i32, i32, i32, Arg, u32) -> i32),
    service!(c"_ZN2nn6socket5FcntlEiiz", c"local UDP (offline BSD service)", dm_sk_fcntl(i32, i32, i32) -> i32),
    service!(c"_ZN2nn6socket4RecvEiPvmi", c"local UDP (offline BSD service)", recv(i32, Ptr, usize, i32) -> isize),
    service!(c"_ZN2nn6socket4SendEiPKvmi", c"local UDP (offline BSD service)", send(i32, Arg, usize, i32) -> isize),
    // IR camera
    service!(c"_ZN2nn8irsensor17GetIrCameraHandleERKj", c"IR camera handle of a controller (player number in the low byte)", camera_handle(*const u32) -> u32),
    service!(c"_ZN2nn8irsensor10InitializeERKNS0_14IrCameraHandleE", c"IR camera (cut): nothing to initialize", camera_noop(Arg)),
    service!(c"_ZN2nn8irsensor8FinalizeERKNS0_14IrCameraHandleE", c"IR camera (cut)", camera_noop(Arg)),
    service!(c"_ZN2nn8irsensor17GetIrCameraStatusERKNS0_14IrCameraHandleE", c"IR camera (cut): unconnected", camera_status(Arg) -> i32),
    service!(c"_ZN2nn8irsensor18StopImageProcessorERKNS0_14IrCameraHandleE", c"IR camera (cut)", camera_noop(Arg)),
    service!(c"_ZN2nn8irsensor18RunMomentProcessorERKNS0_14IrCameraHandleERKNS0_21MomentProcessorConfigE", c"IR camera (cut)", run_processor(Arg, Arg) -> u32),
    service!(c"_ZN2nn8irsensor22RunClusteringProcessorERKNS0_14IrCameraHandleERKNS0_25ClusteringProcessorConfigE", c"IR camera (cut)", run_processor(Arg, Arg) -> u32),
    service!(c"_ZN2nn8irsensor15RunHandAnalysisERKNS0_14IrCameraHandleERKNS0_18HandAnalysisConfigE", c"IR camera (cut)", run_processor(Arg, Arg) -> u32),
    service!(c"_ZN2nn8irsensor25RunImageTransferProcessorERKNS0_14IrCameraHandleERKNS0_28ImageTransferProcessorConfigEPvm", c"IR camera (cut)", run_transfer(Arg, Arg, Ptr, usize) -> u32),
    service!(c"_ZN2nn8irsensor25RunImageTransferProcessorERKNS0_14IrCameraHandleERKNS0_30ImageTransferProcessorExConfigEPvm", c"IR camera (cut)", run_transfer(Arg, Arg, Ptr, usize) -> u32),
    service!(c"_ZN2nn8irsensor24GetMomentProcessorStatesEPNS0_20MomentProcessorStateEPiiRKNS0_14IrCameraHandleE", c"IR camera (cut): 0 states", states(Ptr, *mut i32, i32, Arg) -> u32),
    service!(c"_ZN2nn8irsensor28GetClusteringProcessorStatesEPNS0_24ClusteringProcessorStateEPiiRKNS0_14IrCameraHandleE", c"IR camera (cut): 0 states", states(Ptr, *mut i32, i32, Arg) -> u32),
    service!(c"_ZN2nn8irsensor25GetHandAnalysisImageStateEPNS0_22HandAnalysisImageStateEPiilRKNS0_14IrCameraHandleE", c"IR camera (cut): 0 states", hand_states(Ptr, *mut i32, i32, i64, Arg) -> u32),
    service!(c"_ZN2nn8irsensor30GetHandAnalysisSilhouetteStateEPNS0_27HandAnalysisSilhouetteStateEPiilRKNS0_14IrCameraHandleE", c"IR camera (cut): 0 states", hand_states(Ptr, *mut i32, i32, i64, Arg) -> u32),
    service!(c"_ZN2nn8irsensor30GetImageTransferProcessorStateEPNS0_27ImageTransferProcessorStateEPvmRKNS0_14IrCameraHandleE", c"IR camera (cut)", transfer_state(Ptr, Ptr, usize, Arg) -> u32),
    // Unsupported certificate operations
    service!(c"_ZN2nn3ssl7Context9ImportCrlEPmPKcj", c"SSL (cut)", import_crl(Ptr, *mut u64, Text, u32) -> u32),
    service!(c"_ZN2nn3ssl14BuiltInManager22GetBuiltInCertificatesEPPNS0_26BuiltInCertificateInfoBaseEPhjPNS0_15CaCertificateIdEj", c"SSL (cut)", certificates(*mut Ptr, *mut u8, u32, Ptr, u32) -> u32),
    // Network configuration and environment
    service!(c"_ZN2nn4nifm19SetLocalNetworkModeEb", c"offline: ignored; network mode: marks local network mode active", local_mode(u32)),
    service!(c"_ZN2nn4nifm27SubmitNetworkRequestAndWaitEv", c"offline: not submitted, returns at once; network mode: the request settles before returning", dm_nifm_submit_wait()),
    service!(c"_ZN2nn4nifm22GetCurrentIpConfigInfoEP7in_addrS2_S2_S2_S2_", c"offline: no IP configuration; network mode: the host interface's address and mask", dm_nifm_config(*mut u32, *mut u32, *mut u32, *mut u32, *mut u32) -> u32),
    service!(c"_ZN2nn4nifm22GetCurrentIpConfigInfoEPNS_6socket6InAddrES3_S3_S3_S3_", c"offline: no IP configuration; network mode: the host interface's address and mask (SDK 10 overload)", dm_nifm_config(*mut u32, *mut u32, *mut u32, *mut u32, *mut u32) -> u32),
    service!(c"_ZN2nn4nifm26GetCurrentPrimaryIpAddressEP7in_addr", c"offline: no IP; network mode: the host interface's IPv4 address (SDK 4 / SDK 10 overload)", dm_nifm_primary(*mut u32) -> u32),
    service!(c"_ZN2nn4nifm18GetCurrentIpConfigEPNS0_10Ipv4ConfigEPiPNS0_10Ipv6ConfigES3_ii", c"offline: no IP configuration (SDK 21 overload)", ip_counts(Ptr, *mut i32, Ptr, *mut i32, i32, i32) -> u32),
    service!(c"_ZN2nn3nsd24GetEnvironmentIdentifierEPNS0_21EnvironmentIdentifierE", c"server environment name: retail lp1", environment(*mut c_char)),
    service!(c"_ZN2nn3nsd35GetApplicationServerEnvironmentTypeEv", c"server environment type: retail lp1 (1), as GetEnvironmentIdentifier; nsd is not served", environment_type() -> i32),
    // Friends
    service!(c"_ZN2nn7friends12SetAllocatorEPFPvmEPFvS1_mE", c"friends library allocator; no session is created, ignored", set_allocator(Ptr, Ptr)),
    service!(c"_ZN2nn7friends13GetFriendListEPiPNS0_6FriendERKNS_7account3UidEiiRKNS0_12FriendFilterE", c"friend list is empty", friend_list(*mut i32, Ptr, Arg, i32, i32, Arg) -> u32),
    service!(c"_ZN2nn7friends13GetFriendListEPiPNS_7account23NetworkServiceAccountIdEiiRKNS0_12FriendFilterE", c"friend ID list is empty", id_list(*mut i32, Ptr, i32, i32, Arg) -> u32),
    service!(c"_ZN2nn7friends13GetFriendListEPiPNS_7account23NetworkServiceAccountIdERKNS2_3UidEiiRKNS0_12FriendFilterE", c"friend ID list is empty", friend_list(*mut i32, Ptr, Arg, i32, i32, Arg) -> u32),
    service!(c"_ZN2nn7friends27CheckFriendListAvailabilityEPbRKNS_7account3UidE", c"friend list unavailable (cut)", friend_availability(*mut u8, Arg) -> u32),
    service!(c"_ZN2nn7friends25EnsureFriendListAvailableEPNS0_12AsyncContextERKNS_7account3UidE", c"friend list (cut): the request fails at once", friend_request(Ptr, Arg) -> u32),
    service!(c"_ZN2nn7friends12AsyncContext7HasDoneEPb", c"async context: always done", async_done(Ptr, *mut u8) -> u32),
    service!(c"_ZN2nn7friends14AddPlayHistoryERKNS_7account3UidERKNS0_26PlayHistoryRegistrationKeyERKNS0_15InAppScreenNameESA_", c"play history is not kept; accepted in network mode, else not registered (cut)", play_history(Arg, Arg, Arg, Arg) -> u32),
    // Text filters
    service!(c"_ZN2nn3ngc15ProfanityFilter10InitializeEPvmb", c"profanity filter init; the host has no word list", filter_init(Ptr, Ptr, u64, u32) -> u32),
    service!(c"_ZN2nn3ngc15ProfanityFilter19CheckProfanityWordsEPjjPPKDsm", c"profanity check: no profanity in anything", check_words(Ptr, *mut u32, u32, *mut Arg, u64) -> u32),
    service!(c"_ZN2nn3ngc47CheckProfanityWordsInTextForPlatformRegionChinaEPbPKc", c"China-region profanity check (ngct:u): no profanity", check_text(*mut u8, Text) -> u32),
    service!(c"_ZN2nn3ngc46MaskProfanityWordsInTextForPlatformRegionChinaEPc", c"China-region profanity masking (ngct:u): nothing is masked", mask_text(*mut c_char) -> u32),
    // Network error applet
    service!(c"_ZN2nn3err23ShowNetworkServiceErrorENS0_9ErrorCodeE", c"network service error applet; the host only logs it", show_code(u64)),
    service!(c"_ZN2nn3err23ShowNetworkServiceErrorENS_6ResultE", c"network service error applet (Result); the host only logs it", show_result(u32)),
    // Play history
    service!(c"_ZN2nn3pdm30QueryApplicationPlayStatisticsEPNS0_25ApplicationPlayStatisticsERKNS_7account3UidEPKNS_13ApplicationIdEi", c"play statistics of other games: never played (the host keeps no play log)", user_stats(*mut u64, Arg, *const u64, i32) -> u32),
    service!(c"_ZN2nn3pdm30QueryApplicationPlayStatisticsEPNS0_25ApplicationPlayStatisticsEPKNS_13ApplicationIdEi", c"play statistics: empty system play log", all_stats(Ptr, *const u64, i32) -> i32),
    // Web applets
    service!(c"_ZN2nn3web13ShowLobbyPageEPNS0_20LobbyPageReturnValueERKNS0_16ShowLobbyPageArgE", c"online lobby web applet (cut)", lobby(Ptr, Arg) -> u32),
    service!(c"_ZN2nn3web11ShowWebPageEPNS0_18WebPageReturnValueERKNS0_14ShowWebPageArgE", c"web page applet (cut)", web(Ptr, Arg) -> u32),
    // C socket aliases
    service!(c"nnsocketAccept", c"local TCP (offline BSD service); network mode: the host's TCP accept", dm_sk_accept(i32, Ptr, *mut u32) -> i32),
    service!(c"nnsocketListen", c"local TCP (offline BSD service); network mode: the host's TCP listen", dm_sk_listen(i32, i32) -> i32),
    service!(c"nnsocketShutdown", c"local UDP (offline BSD service)", dm_sk_shutdown(i32, i32) -> i32),
    service!(c"nnsocketGetAddrInfoWithOptions", c"name resolution with resolver options: offline EAI_FAIL; network mode literals / DNS in online mode (options ignored)", c_lookup_options(Text, Text, Arg, *mut Ptr, Arg, usize) -> i32),
    service!(c"nnsocketGetAddrInfo", c"name resolution: offline EAI_FAIL; network mode literals / DNS in online mode", c_lookup(Text, Text, Arg, *mut Ptr) -> i32),
    service!(c"nnsocketFreeAddrInfo", c"pairs with GetAddrInfo", free_addresses(Ptr)),
    service!(c"nnsocketGAIStrError", c"resolver error text", resolver_error(i32) -> Text),
    // Data delivery
    service!(c"_ZN2nn4bcat10InitializeEv", c"data delivery init (connects to the bcat service); the host has none, no-op", noop()),
    service!(c"_ZN2nn4bcat25MountDeliveryCacheStorageEv", c"mount delivery cache: no delivery data, fails", unavailable() -> u32),
    service!(c"_ZN2nn4bcat27UnmountDeliveryCacheStorageEv", c"unmount delivery cache", noop()),
];
