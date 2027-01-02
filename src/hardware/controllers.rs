//! Read the current HID service registry on each refresh. No device is opened.
use objc2::{rc::Retained, runtime::AnyObject};
use objc2_foundation::{NSMutableDictionary, NSNumber, NSString, ns_string};
use std::ffi::{c_char, c_void};

type Matching = NSMutableDictionary<NSString, AnyObject>;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOServiceMatching(class: *const c_char) -> *mut Matching;
    fn IOServiceGetMatchingServices(port: u32, matching: *mut Matching, iter: *mut u32) -> i32;
    fn IOIteratorNext(iter: u32) -> u32;
    fn IOIteratorIsValid(iter: u32) -> u32;
    fn IOObjectRelease(object: u32) -> i32;
    fn IORegistryEntryCreateCFProperty(
        entry: u32,
        key: *const NSString,
        allocator: *const c_void,
        options: u32,
    ) -> *mut AnyObject;
}

struct Service(u32);

impl Drop for Service {
    fn drop(&mut self) {
        // Each nonzero iterator and matching service comes with one reference.
        unsafe { IOObjectRelease(self.0) };
    }
}

impl Service {
    fn number(&self, key: &NSString) -> Option<i64> {
        // IOKit returns a retained property list object, toll-free bridged to
        // Foundation. Both CFNumber and CFBoolean bridge to NSNumber.
        let value = unsafe {
            Retained::from_raw(IORegistryEntryCreateCFProperty(
                self.0,
                key,
                std::ptr::null(),
                0,
            ))?
        };
        Some(value.downcast_ref::<NSNumber>()?.as_i64())
    }
}

#[derive(Clone, Copy)]
enum Filter {
    Gamepad,
    Joystick,
    SteamController,
}

impl Filter {
    fn scan(self, devices: &mut Devices) -> Option<()> {
        // IOServiceMatching returns a retained CFMutableDictionary. Use the
        // HID usage pair so a secondary collection on a composite pad matches.
        let query = unsafe { Retained::from_raw(IOServiceMatching(c"IOHIDDevice".as_ptr()))? };
        match self {
            Self::Gamepad | Self::Joystick => {
                let usage = if matches!(self, Self::Gamepad) { 5 } else { 4 };
                query.insert(ns_string!("DeviceUsagePage"), &NSNumber::new_i32(1));
                query.insert(ns_string!("DeviceUsage"), &NSNumber::new_i32(usage));
            }
            Self::SteamController => {
                // The Bluetooth Steam Controller can advertise mouse and
                // keyboard collections without advertising a gamepad.
                query.insert(ns_string!("VendorID"), &NSNumber::new_i32(0x28de));
                query.insert(ns_string!("ProductID"), &NSNumber::new_i32(0x1303));
            }
        }
        let mut iter = 0;
        // IOKit consumes the matching dictionary even on failure.
        if unsafe { IOServiceGetMatchingServices(0, Retained::into_raw(query), &mut iter) } != 0 {
            return None;
        }
        if iter == 0 {
            return Some(());
        }
        let iter = Service(iter);
        loop {
            let entry = unsafe { IOIteratorNext(iter.0) };
            if entry == 0 {
                return (unsafe { IOIteratorIsValid(iter.0) } != 0).then_some(());
            }
            let service = Service(entry);
            let synthetic = service.number(ns_string!("GCSyntheticDevice")) == Some(1);
            let model = service
                .number(ns_string!("VendorID"))
                .zip(service.number(ns_string!("ProductID")));
            let virtual_device = service.number(ns_string!("HIDVirtualDevice")) == Some(1);
            devices.observe(self, model, virtual_device, synthetic);
        }
    }
}

// Report presence, not a physical count. A controller may expose multiple
// collections and a virtual gamepad alongside its own HID interfaces.
#[derive(Default)]
struct Devices {
    xbox: bool,
    virtual_xbox: bool,
    gamepad: bool,
    joystick: bool,
    steam: bool,
}

impl Devices {
    fn observe(
        &mut self,
        filter: Filter,
        model: Option<(i64, i64)>,
        virtual_device: bool,
        synthetic: bool,
    ) {
        if synthetic {
            return;
        }
        match filter {
            Filter::SteamController => self.steam |= !virtual_device,
            _ if model == Some((0x045e, 0x028e)) => {
                if virtual_device {
                    self.virtual_xbox = true;
                } else {
                    self.xbox = true;
                }
            }
            Filter::Gamepad => self.gamepad = true,
            Filter::Joystick => self.joystick = true,
        }
    }

    fn label(&self) -> &'static str {
        if self.xbox {
            "Xbox-compatible gamepad detected"
        } else if self.gamepad {
            "Gamepad detected"
        } else if self.joystick {
            "Joystick detected"
        } else if self.virtual_xbox && self.steam {
            "Virtual Xbox-compatible gamepad detected. Launch via Steam."
        } else if self.virtual_xbox {
            "Virtual Xbox-compatible gamepad detected"
        } else if self.steam {
            "Steam Controller detected. Start the game in Steam."
        } else {
            "No gamepad or joystick detected"
        }
    }
}

pub(super) fn status() -> &'static str {
    let mut devices = Devices::default();
    for filter in [Filter::Gamepad, Filter::Joystick, Filter::SteamController] {
        if filter.scan(&mut devices).is_none() {
            return "Detection unavailable";
        }
    }
    devices.label()
}

#[cfg(test)]
mod tests {
    use super::{Devices, Filter::*};

    const XBOX: Option<(i64, i64)> = Some((0x045e, 0x028e));
    const VALVE: Option<(i64, i64)> = Some((0x28de, 0x1303));

    #[test]
    fn steam_hint_requires_the_controller_and_no_other_pad() {
        let mut devices = Devices::default();
        assert_eq!(devices.label(), "No gamepad or joystick detected");
        devices.observe(Gamepad, XBOX, true, false);
        devices.observe(SteamController, VALVE, true, false);
        assert_eq!(devices.label(), "Virtual Xbox-compatible gamepad detected");
        devices.observe(SteamController, VALVE, false, false);
        devices.observe(Gamepad, XBOX, false, true);
        assert_eq!(
            devices.label(),
            "Virtual Xbox-compatible gamepad detected. Launch via Steam."
        );
        devices.observe(Gamepad, XBOX, false, false);
        assert_eq!(devices.label(), "Xbox-compatible gamepad detected");
    }

    #[test]
    fn mixed_collections_and_repeats() {
        // Exercise all 343 ordered triples, including duplicate interfaces.
        let samples = [
            (Gamepad, XBOX, false, false),
            (Gamepad, None, false, false),
            (Joystick, Some((0x045e, 0x1234)), false, false),
            (Gamepad, XBOX, true, false),
            (SteamController, VALVE, false, false),
            (Gamepad, XBOX, false, true),
            (Gamepad, Some((0x1234, 0x028e)), true, false),
        ];
        for a in 0..samples.len() {
            for b in 0..samples.len() {
                for c in 0..samples.len() {
                    let order = [a, b, c];
                    let mut devices = Devices::default();
                    for i in order {
                        let (filter, model, virtual_device, synthetic) = samples[i];
                        devices.observe(filter, model, virtual_device, synthetic);
                    }
                    let expected = if order.contains(&0) {
                        "Xbox-compatible gamepad detected"
                    } else if order.contains(&1) || order.contains(&6) {
                        "Gamepad detected"
                    } else if order.contains(&2) {
                        "Joystick detected"
                    } else if order.contains(&3) && order.contains(&4) {
                        "Virtual Xbox-compatible gamepad detected. Launch via Steam."
                    } else if order.contains(&3) {
                        "Virtual Xbox-compatible gamepad detected"
                    } else if order.contains(&4) {
                        "Steam Controller detected. Start the game in Steam."
                    } else {
                        "No gamepad or joystick detected"
                    };
                    assert_eq!(devices.label(), expected, "{order:?}");
                }
            }
        }
    }
}
