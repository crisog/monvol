//! CoreAudio output enumeration, switching, and `DCPAVAudioDriver` -> `dispextN` bus mapping.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::mem;
use std::ptr;

use crate::protocol::parse_external_bus_index;

use super::{
    CFTypeRef, CfOwned, IOIteratorNext, IOServiceGetMatchingServices, IOServiceMatching, IoOwned,
    K_IO_MAIN_PORT_DEFAULT, KERN_SUCCESS, MACH_PORT_NULL, cf_to_string, ioreg_name,
    ioreg_string_prop,
};

pub type AudioObjectId = u32;
pub type AudioDeviceId = u32;
pub type OsStatus = i32;

const K_AUDIO_OBJECT_SYSTEM_OBJECT: AudioObjectId = 1;
const K_AUDIO_OBJECT_UNKNOWN: AudioObjectId = 0;
const K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL: u32 = u32::from_be_bytes(*b"glob");
const K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT: u32 = u32::from_be_bytes(*b"outp");
const K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN: u32 = 0;

const K_AUDIO_HARDWARE_PROPERTY_DEVICES: u32 = u32::from_be_bytes(*b"dev#");
const K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE: u32 = u32::from_be_bytes(*b"dOut");
const K_AUDIO_HARDWARE_PROPERTY_DEFAULT_SYSTEM_OUTPUT_DEVICE: u32 = u32::from_be_bytes(*b"sOut");
const K_AUDIO_DEVICE_PROPERTY_STREAMS: u32 = u32::from_be_bytes(*b"stm#");
const K_AUDIO_DEVICE_PROPERTY_NAME: u32 = u32::from_be_bytes(*b"lnam");
const K_AUDIO_DEVICE_PROPERTY_UID: u32 = u32::from_be_bytes(*b"uid ");
const K_AUDIO_DEVICE_PROPERTY_VOLUME_SCALAR: u32 = u32::from_be_bytes(*b"volm");
const K_AUDIO_AGGREGATE_ACTIVE_SUBDEVICES: u32 = u32::from_be_bytes(*b"agrp");

const MAX_AUDIO_DEVICES: usize = 64;
const MAX_AUDIO_DRIVERS: usize = 32;

#[repr(C)]
#[derive(Clone, Copy)]
struct AudioObjectPropertyAddress {
    selector: u32,
    scope: u32,
    element: u32,
}

type AudioPropertyListenerProc = unsafe extern "C" fn(
    AudioObjectId,
    u32,
    *const AudioObjectPropertyAddress,
    *mut c_void,
) -> OsStatus;

unsafe extern "C" {
    fn AudioObjectHasProperty(
        object_id: AudioObjectId,
        address: *const AudioObjectPropertyAddress,
    ) -> u8;
    fn AudioObjectGetPropertyDataSize(
        object_id: AudioObjectId,
        address: *const AudioObjectPropertyAddress,
        qualifier_data_size: u32,
        qualifier_data: *const c_void,
        out_data_size: *mut u32,
    ) -> OsStatus;
    fn AudioObjectGetPropertyData(
        object_id: AudioObjectId,
        address: *const AudioObjectPropertyAddress,
        qualifier_data_size: u32,
        qualifier_data: *const c_void,
        io_data_size: *mut u32,
        out_data: *mut c_void,
    ) -> OsStatus;
    fn AudioObjectSetPropertyData(
        object_id: AudioObjectId,
        address: *const AudioObjectPropertyAddress,
        qualifier_data_size: u32,
        qualifier_data: *const c_void,
        in_data_size: u32,
        in_data: *const c_void,
    ) -> OsStatus;
    fn AudioObjectAddPropertyListener(
        object_id: AudioObjectId,
        address: *const AudioObjectPropertyAddress,
        listener: AudioPropertyListenerProc,
        client_data: *mut c_void,
    ) -> OsStatus;
}

#[derive(Clone, Debug)]
pub struct AudioOutput {
    pub id: AudioDeviceId,
    pub name: String,
    pub uid: String,
    pub is_default: bool,
    pub has_coreaudio_volume: bool,
    pub ddc_buses: Vec<u32>,
}

/// Maps CoreAudio `device UID` strings on `DCPAVAudioDriver(iop-dcpextN-nub)` to `dispextN` bus indices.
fn map_audio_uid_to_ddc_bus() -> BTreeMap<String, u32> {
    let mut map = BTreeMap::new();
    let mut iter = MACH_PORT_NULL;
    let kr = unsafe {
        IOServiceGetMatchingServices(
            K_IO_MAIN_PORT_DEFAULT,
            IOServiceMatching(c"DCPAVAudioDriver".as_ptr()),
            &mut iter,
        )
    };
    if kr != KERN_SUCCESS {
        return map;
    }
    let Some(iter) = IoOwned::from_raw(iter) else {
        return map;
    };

    for _ in 0..MAX_AUDIO_DRIVERS {
        let Some(svc) = IoOwned::from_raw(unsafe { IOIteratorNext(iter.raw()) }) else {
            break;
        };
        let Some(entry_name) = ioreg_name(svc.raw()) else {
            continue;
        };
        let Some(bus_index) = parse_external_bus_index(&entry_name) else {
            continue;
        };
        if let Some(uid) = ioreg_string_prop(svc.raw(), "device UID") {
            map.insert(uid, bus_index);
        }
    }
    map
}

fn get_string_prop(device_id: AudioDeviceId, selector: u32) -> Option<String> {
    let addr = AudioObjectPropertyAddress {
        selector,
        scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    let mut cf: CFTypeRef = ptr::null();
    let mut size = mem::size_of::<CFTypeRef>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            device_id,
            &addr,
            0,
            ptr::null(),
            &mut size,
            (&mut cf as *mut CFTypeRef).cast(),
        )
    };
    if status != 0 {
        return None;
    }
    let owned = unsafe { CfOwned::from_raw(cf) }?;
    cf_to_string(owned.as_ptr())
}

fn default_output_device_id() -> AudioDeviceId {
    let addr = AudioObjectPropertyAddress {
        selector: K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE,
        scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    let mut id: AudioDeviceId = K_AUDIO_OBJECT_UNKNOWN;
    let mut size = mem::size_of::<AudioDeviceId>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            K_AUDIO_OBJECT_SYSTEM_OBJECT,
            &addr,
            0,
            ptr::null(),
            &mut size,
            (&mut id as *mut AudioDeviceId).cast(),
        )
    };
    if status == 0 {
        id
    } else {
        K_AUDIO_OBJECT_UNKNOWN
    }
}

fn aggregate_active_subdevices(device_id: AudioDeviceId) -> Vec<AudioDeviceId> {
    let addr = AudioObjectPropertyAddress {
        selector: K_AUDIO_AGGREGATE_ACTIVE_SUBDEVICES,
        scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    if unsafe { AudioObjectHasProperty(device_id, &addr) } == 0 {
        return Vec::new();
    }
    let mut data_size = 0u32;
    if unsafe { AudioObjectGetPropertyDataSize(device_id, &addr, 0, ptr::null(), &mut data_size) }
        != 0
        || data_size == 0
    {
        return Vec::new();
    }
    let count = (data_size as usize / mem::size_of::<AudioDeviceId>()).min(MAX_AUDIO_DEVICES);
    let mut sub_ids = vec![0u32; count];
    let mut read_size = (count * mem::size_of::<AudioDeviceId>()) as u32;
    if unsafe {
        AudioObjectGetPropertyData(
            device_id,
            &addr,
            0,
            ptr::null(),
            &mut read_size,
            sub_ids.as_mut_ptr().cast(),
        )
    } != 0
    {
        return Vec::new();
    }
    let actual = (read_size as usize / mem::size_of::<AudioDeviceId>()).min(count);
    sub_ids.truncate(actual);
    sub_ids
}

/// Lists all CoreAudio output devices along with their `dispextN` bus mapping (including active
/// sub-devices inside macOS Multi-Output / Aggregate devices).
pub fn list_audio_outputs() -> Vec<AudioOutput> {
    let addr = AudioObjectPropertyAddress {
        selector: K_AUDIO_HARDWARE_PROPERTY_DEVICES,
        scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    let mut data_size = 0u32;
    if unsafe {
        AudioObjectGetPropertyDataSize(
            K_AUDIO_OBJECT_SYSTEM_OBJECT,
            &addr,
            0,
            ptr::null(),
            &mut data_size,
        )
    } != 0
    {
        return Vec::new();
    }

    let count = (data_size as usize / mem::size_of::<AudioDeviceId>()).min(MAX_AUDIO_DEVICES);
    let mut ids = [0u32; MAX_AUDIO_DEVICES];
    let mut read_size = (count * mem::size_of::<AudioDeviceId>()) as u32;
    if unsafe {
        AudioObjectGetPropertyData(
            K_AUDIO_OBJECT_SYSTEM_OBJECT,
            &addr,
            0,
            ptr::null(),
            &mut read_size,
            ids.as_mut_ptr().cast(),
        )
    } != 0
    {
        return Vec::new();
    }

    let default_id = default_output_device_id();
    let uid_to_bus = map_audio_uid_to_ddc_bus();
    let mut outputs = Vec::new();

    for &dev_id in &ids[..count] {
        let streams_addr = AudioObjectPropertyAddress {
            selector: K_AUDIO_DEVICE_PROPERTY_STREAMS,
            scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
            element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let mut streams_size = 0u32;
        if unsafe {
            AudioObjectGetPropertyDataSize(dev_id, &streams_addr, 0, ptr::null(), &mut streams_size)
        } != 0
            || streams_size == 0
        {
            continue;
        }

        let name = get_string_prop(dev_id, K_AUDIO_DEVICE_PROPERTY_NAME)
            .unwrap_or_else(|| format!("Audio Device {dev_id}"));
        let uid = get_string_prop(dev_id, K_AUDIO_DEVICE_PROPERTY_UID).unwrap_or_default();

        let vol_main = AudioObjectPropertyAddress {
            selector: K_AUDIO_DEVICE_PROPERTY_VOLUME_SCALAR,
            scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
            element: 0,
        };
        let vol_ch1 = AudioObjectPropertyAddress {
            selector: K_AUDIO_DEVICE_PROPERTY_VOLUME_SCALAR,
            scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
            element: 1,
        };
        let has_coreaudio_volume = unsafe {
            AudioObjectHasProperty(dev_id, &vol_main) != 0
                || AudioObjectHasProperty(dev_id, &vol_ch1) != 0
        };
        let mut ddc_buses = Vec::new();
        if let Some(bus) = uid_to_bus.get(&uid).copied() {
            ddc_buses.push(bus);
        } else {
            for sub_id in aggregate_active_subdevices(dev_id) {
                if let Some(sub_uid) = get_string_prop(sub_id, K_AUDIO_DEVICE_PROPERTY_UID)
                    && let Some(bus) = uid_to_bus.get(&sub_uid).copied()
                    && !ddc_buses.contains(&bus)
                {
                    ddc_buses.push(bus);
                }
            }
            ddc_buses.sort_unstable();
        }

        outputs.push(AudioOutput {
            id: dev_id,
            name,
            uid,
            is_default: dev_id == default_id,
            has_coreaudio_volume,
            ddc_buses,
        });
    }

    outputs
}

/// Switches the macOS default audio output (and system alert output) to `device_id`.
pub fn set_default_audio_output(device_id: AudioDeviceId) -> Result<(), OsStatus> {
    let size = mem::size_of::<AudioDeviceId>() as u32;
    for selector in [
        K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE,
        K_AUDIO_HARDWARE_PROPERTY_DEFAULT_SYSTEM_OUTPUT_DEVICE,
    ] {
        let addr = AudioObjectPropertyAddress {
            selector,
            scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let status = unsafe {
            AudioObjectSetPropertyData(
                K_AUDIO_OBJECT_SYSTEM_OBJECT,
                &addr,
                0,
                ptr::null(),
                size,
                (&device_id as *const AudioDeviceId).cast(),
            )
        };
        if status != 0 {
            return Err(status);
        }
    }
    Ok(())
}

struct ListenerBox {
    callback: Box<dyn Fn() + Send + Sync>,
}

unsafe extern "C" fn on_audio_property_changed(
    _object_id: AudioObjectId,
    _num_addresses: u32,
    _addresses: *const AudioObjectPropertyAddress,
    client_data: *mut c_void,
) -> OsStatus {
    if !client_data.is_null() {
        let holder = unsafe { &*(client_data as *const ListenerBox) };
        (holder.callback)();
    }
    0
}

/// Registers process-lifetime listeners for default output changes and device hot-plugs.
pub fn watch_audio_changes(callback: impl Fn() + Send + Sync + 'static) {
    // Permanent: CoreAudio listeners remain registered for the life of the background agent.
    let boxed = Box::into_raw(Box::new(ListenerBox {
        callback: Box::new(callback),
    }));
    for selector in [
        K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE,
        K_AUDIO_HARDWARE_PROPERTY_DEVICES,
    ] {
        let addr = AudioObjectPropertyAddress {
            selector,
            scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let status = unsafe {
            AudioObjectAddPropertyListener(
                K_AUDIO_OBJECT_SYSTEM_OBJECT,
                &addr,
                on_audio_property_changed,
                boxed.cast(),
            )
        };
        if status != 0 {
            eprintln!("monvol: AudioObjectAddPropertyListener failed (status={status})");
        }
    }
}
