//! Connects and disconnects paired Bluetooth audio devices (headphones, speakers)
//! the way the Windows Settings "Connect" button does: a one-shot reconnect or
//! disconnect request to the device's Bluetooth audio kernel-streaming filter.
//!
//! Only audio devices expose this request; other peers (mice, keyboards) connect
//! on their own and are left to Windows Settings.

use std::collections::{HashMap, HashSet};

use windows::Win32::Media::Audio::{
    DEVICE_STATE, DEVICE_STATE_ACTIVE, DEVICE_STATEMASK_ALL, IDeviceTopology, IMMDeviceEnumerator,
    MMDeviceEnumerator, eAll,
};
use windows::Win32::Media::KernelStreaming::{
    IKsControl, KSIDENTIFIER, KSIDENTIFIER_0_0, KSPROPERTY_BTAUDIO, KSPROPERTY_ONESHOT_DISCONNECT,
    KSPROPERTY_ONESHOT_RECONNECT, KSPROPERTY_TYPE_GET, KSPROPSETID_BtAudio,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::core::HSTRING;

use crate::com::ComApartment;

/// Upper bound on audio endpoints inspected per call; a machine never has this many.
const MAX_ENDPOINTS: u32 = 128;

/// What to ask a paired Bluetooth audio device to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BluetoothAudioCommand {
    Connect,
    Disconnect,
}

impl BluetoothAudioCommand {
    const fn property(self) -> KSPROPERTY_BTAUDIO {
        match self {
            Self::Connect => KSPROPERTY_ONESHOT_RECONNECT,
            Self::Disconnect => KSPROPERTY_ONESHOT_DISCONNECT,
        }
    }
}

/// Bluetooth address embedded in a Bluetooth audio filter's device interface path
/// (`...\\?\bthenum#{service}_vid&...#<instance>&<MAC12>_c00000000#{interface}...`),
/// or `None` for any non-Bluetooth filter.
pub fn filter_bluetooth_address(filter_id: &str) -> Option<u64> {
    let mut parts = filter_id.split('#');
    let bus = parts.next()?;
    if !bus.to_ascii_lowercase().ends_with("bthenum") {
        return None;
    }
    crate::wireless_battery::bt_address_from_instance(parts.nth(1)?)
}

/// Paired Bluetooth audio devices by address, each with whether its audio is
/// connected now: one of its endpoints is active. That is the state Windows Settings
/// shows for headphones, while the device's own link can stay up after the audio
/// profiles disconnect. Only these devices can be sent a [`BluetoothAudioCommand`].
#[must_use]
pub fn bluetooth_audio_devices() -> HashMap<u64, bool> {
    let mut devices = HashMap::new();
    visit_bluetooth_audio_endpoints(|_, endpoint| {
        *devices.entry(endpoint.address).or_insert(false) |= endpoint.active;
    });
    devices
}

/// Sends `command` to every Bluetooth audio filter of the device at `address`
/// (a headset usually has one per profile). Returns `true` when at least one
/// filter accepted it; the connection itself follows a moment later.
pub fn send_bluetooth_audio_command(address: u64, command: BluetoothAudioCommand) -> bool {
    let mut property = KSIDENTIFIER::default();
    property.Anonymous.Anonymous = KSIDENTIFIER_0_0 {
        Set: KSPROPSETID_BtAudio,
        Id: command.property().0 as u32,
        Flags: KSPROPERTY_TYPE_GET,
    };
    let mut sent_to = HashSet::new();
    let mut accepted = false;
    visit_bluetooth_audio_endpoints(|enumerator, endpoint| {
        if endpoint.address != address || !sent_to.insert(endpoint.filter_id.to_lowercase()) {
            return;
        }
        let filter_id = HSTRING::from(endpoint.filter_id.as_str());
        // SAFETY: owned COM locals on the visiting thread, inside its apartment.
        let control = unsafe {
            enumerator
                .GetDevice(&filter_id)
                .and_then(|device| device.Activate::<IKsControl>(CLSCTX_ALL, None))
        };
        let mut returned = 0u32;
        // SAFETY: `property` is a fully initialized KSIDENTIFIER of the given size and
        // the one-shot Bluetooth properties take no data buffer.
        let sent = control.and_then(|control| unsafe {
            control.KsProperty(
                &raw const property,
                size_of::<KSIDENTIFIER>() as u32,
                std::ptr::null_mut(),
                0,
                &raw mut returned,
            )
        });
        match sent {
            Ok(()) => accepted = true,
            Err(error) => opentaskbar_core::log::warn(format!(
                "Bluetooth audio: {command:?} request was refused: {error}"
            )),
        }
    });
    accepted
}

/// One audio endpoint served by a Bluetooth audio filter.
struct BluetoothEndpoint {
    address: u64,
    filter_id: String,
    active: bool,
}

/// Calls `visit` for every audio endpoint, present or unplugged, that a Bluetooth
/// audio filter serves: a disconnected headset keeps its endpoints, unplugged.
fn visit_bluetooth_audio_endpoints(
    mut visit: impl FnMut(&IMMDeviceEnumerator, &BluetoothEndpoint),
) {
    let Some(_apartment) = ComApartment::mta() else {
        return;
    };
    // SAFETY: every COM interface below is an owned local released on drop, all
    // used on this thread inside the apartment held by `_apartment`.
    unsafe {
        let Ok(enumerator) =
            CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return;
        };
        let Ok(endpoints) = enumerator.EnumAudioEndpoints(eAll, DEVICE_STATE(DEVICE_STATEMASK_ALL))
        else {
            return;
        };
        let count = endpoints.GetCount().unwrap_or(0).min(MAX_ENDPOINTS);
        for index in 0..count {
            let Ok(endpoint) = endpoints.Item(index) else {
                continue;
            };
            let Ok(filter_id) = endpoint
                .Activate::<IDeviceTopology>(CLSCTX_ALL, None)
                .and_then(|topology| topology.GetConnector(0))
                .and_then(|connector| connector.GetDeviceIdConnectedTo())
            else {
                continue;
            };
            let id = filter_id.to_string().unwrap_or_default();
            CoTaskMemFree(Some(filter_id.0.cast()));
            let Some(address) = filter_bluetooth_address(&id) else {
                continue;
            };
            let active = endpoint
                .GetState()
                .is_ok_and(|state| state == DEVICE_STATE_ACTIVE);
            visit(
                &enumerator,
                &BluetoothEndpoint {
                    address,
                    filter_id: id,
                    active,
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_address_comes_from_bluetooth_audio_interface_paths_only() {
        let a2dp = r"{2}.\\?\bthenum#{0000110b-0000-1000-8000-00805f9b34fb}_vid&0001004c_pid&200e_ver&0b30#8&2b8e4a3&0&80a997c0ffee_c00000000#{6994ad04-93ef-11d0-a3cc-00a0c9223196}\a2dp";
        assert_eq!(filter_bluetooth_address(a2dp), Some(0x80A9_97C0_FFEE));
        let usb = r"{2}.\\?\usb#vid_046d&pid_0a87&mi_00#7&1a2b3c&0&0000#{6994ad04-93ef-11d0-a3cc-00a0c9223196}\global";
        assert_eq!(filter_bluetooth_address(usb), None);
        assert_eq!(filter_bluetooth_address(""), None);
    }
}
