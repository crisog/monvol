//! Apple Silicon DDC/CI display enumeration and serialized single-thread I2C worker via `IOAVService`.

use std::collections::BTreeMap;
use std::ffi::{c_char, c_int, c_void};
use std::ptr;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::protocol::{
    DDC_CHIP_ADDR, DDC_HOST_ADDR, VCP_AUDIO_VOLUME, VcpReply, decode_vcp_reply, encode_get_vcp,
    encode_set_vcp, parse_external_bus_index,
};

use super::{
    CFAllocatorRef, CFDictionaryGetTypeID, CFDictionaryRef, CFGetTypeID, CFTypeRef, CfOwned,
    IOIteratorNext, IORegistryEntryCreateCFProperty, IORegistryEntryGetParentEntry,
    IOServiceGetMatchingServices, IOServiceMatching, IoOwned, IoReturn, IoServiceT,
    K_IO_MAIN_PORT_DEFAULT, K_IO_RETURN_SUCCESS, KERN_SUCCESS, MACH_PORT_NULL, cf_string, dict_i64,
    dict_string, ioreg_string_prop,
};

type IOAVServiceRef = CFTypeRef;
type IOAVServiceCreateWithServiceFn =
    unsafe extern "C" fn(CFAllocatorRef, IoServiceT) -> IOAVServiceRef;
type IOAVServiceWriteI2CFn =
    unsafe extern "C" fn(IOAVServiceRef, u32, u32, *const c_void, u32) -> IoReturn;
type IOAVServiceReadI2CFn =
    unsafe extern "C" fn(IOAVServiceRef, u32, u32, *mut c_void, u32) -> IoReturn;

const RTLD_LAZY: c_int = 0x1;
const MAX_DISPLAYS: usize = 16;
const DDC_MAX_RETRIES: usize = 3;
const DDC_READ_SETTLE: Duration = Duration::from_millis(50);
const DDC_RETRY_WAIT: Duration = Duration::from_millis(30);
const DDC_WRITE_COALESCE: Duration = Duration::from_millis(24);
const DDC_POST_WRITE_GAP: Duration = Duration::from_millis(35);
const DDC_REFRESH_DEBOUNCE: Duration = Duration::from_millis(120);

unsafe extern "C" {
    fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;

    fn CGGetOnlineDisplayList(max_displays: u32, displays: *mut u32, count: *mut u32) -> i32;
    fn CGDisplaySerialNumber(display: u32) -> u32;
    fn CGDisplayIsBuiltin(display: u32) -> i32;
}

#[derive(Clone, Copy)]
struct IoAvFns {
    create_with_service: IOAVServiceCreateWithServiceFn,
    write_i2c: IOAVServiceWriteI2CFn,
    read_i2c: IOAVServiceReadI2CFn,
}

impl IoAvFns {
    fn load() -> Option<Self> {
        let handle = unsafe {
            dlopen(
                c"/System/Library/Frameworks/IOKit.framework/IOKit".as_ptr(),
                RTLD_LAZY,
            )
        };
        if handle.is_null() {
            return None;
        }
        let create = unsafe { dlsym(handle, c"IOAVServiceCreateWithService".as_ptr()) };
        let write = unsafe { dlsym(handle, c"IOAVServiceWriteI2C".as_ptr()) };
        let read = unsafe { dlsym(handle, c"IOAVServiceReadI2C".as_ptr()) };
        if create.is_null() || write.is_null() || read.is_null() {
            return None;
        }
        Some(Self {
            create_with_service: unsafe {
                std::mem::transmute::<*mut c_void, IOAVServiceCreateWithServiceFn>(create)
            },
            write_i2c: unsafe { std::mem::transmute::<*mut c_void, IOAVServiceWriteI2CFn>(write) },
            read_i2c: unsafe { std::mem::transmute::<*mut c_void, IOAVServiceReadI2CFn>(read) },
        })
    }
}

#[derive(Clone, Debug)]
pub struct DisplayInfo {
    pub bus_index: u32,
    pub name: String,
    pub serial: String,
    pub cg_display_id: Option<u32>,
    pub initial_volume: Option<VcpReply>,
}

#[derive(Clone, Debug)]
struct FramebufferMeta {
    name: String,
    serial: String,
    numeric_serial: u32,
}

fn online_external_cg_displays() -> Vec<(u32, u32)> {
    let mut ids = [0u32; MAX_DISPLAYS];
    let mut count = 0u32;
    let err = unsafe { CGGetOnlineDisplayList(MAX_DISPLAYS as u32, ids.as_mut_ptr(), &mut count) };
    if err != 0 {
        return Vec::new();
    }
    let n = (count as usize).min(MAX_DISPLAYS);
    let mut out = Vec::with_capacity(n);
    for &id in &ids[..n] {
        if unsafe { CGDisplayIsBuiltin(id) } == 0 {
            let sn = unsafe { CGDisplaySerialNumber(id) };
            out.push((id, sn));
        }
    }
    out
}

fn discover_framebuffer_meta() -> BTreeMap<u32, FramebufferMeta> {
    let mut map = BTreeMap::new();
    let mut iter = MACH_PORT_NULL;
    let kr = unsafe {
        IOServiceGetMatchingServices(
            K_IO_MAIN_PORT_DEFAULT,
            IOServiceMatching(c"IOMobileFramebuffer".as_ptr()),
            &mut iter,
        )
    };
    if kr != KERN_SUCCESS {
        return map;
    }
    let Some(iter) = IoOwned::from_raw(iter) else {
        return map;
    };

    for _ in 0..MAX_DISPLAYS * 2 {
        let Some(svc) = IoOwned::from_raw(unsafe { IOIteratorNext(iter.raw()) }) else {
            break;
        };
        let Some(matched) = ioreg_string_prop(svc.raw(), "IONameMatched") else {
            continue;
        };
        let Some(bus_index) = parse_external_bus_index(&matched) else {
            continue;
        };
        let Some(attrs_key) = cf_string("DisplayAttributes") else {
            continue;
        };
        let Some(attrs) = (unsafe {
            CfOwned::from_raw(IORegistryEntryCreateCFProperty(
                svc.raw(),
                attrs_key.as_ptr(),
                ptr::null(),
                0,
            ))
        }) else {
            continue;
        };
        if unsafe { CFGetTypeID(attrs.as_ptr()) != CFDictionaryGetTypeID() } {
            continue;
        }
        let Some(prod_key) = cf_string("ProductAttributes") else {
            continue;
        };
        let prod_raw = unsafe {
            super::CFDictionaryGetValue(attrs.as_ptr() as CFDictionaryRef, prod_key.as_ptr())
        };
        if prod_raw.is_null() || unsafe { CFGetTypeID(prod_raw) != CFDictionaryGetTypeID() } {
            continue;
        }
        let prod = prod_raw as CFDictionaryRef;
        let name =
            dict_string(prod, "ProductName").unwrap_or_else(|| format!("External {bus_index}"));
        let serial = dict_string(prod, "AlphanumericSerialNumber").unwrap_or_default();
        let numeric_serial = dict_i64(prod, "SerialNumber").unwrap_or(0) as u32;
        map.insert(
            bus_index,
            FramebufferMeta {
                name,
                serial,
                numeric_serial,
            },
        );
    }
    map
}

fn open_av_services(fns: IoAvFns) -> BTreeMap<u32, CfOwned> {
    let mut services = BTreeMap::new();
    let mut iter = MACH_PORT_NULL;
    let kr = unsafe {
        IOServiceGetMatchingServices(
            K_IO_MAIN_PORT_DEFAULT,
            IOServiceMatching(c"DCPAVServiceProxy".as_ptr()),
            &mut iter,
        )
    };
    if kr != KERN_SUCCESS {
        return services;
    }
    let Some(iter) = IoOwned::from_raw(iter) else {
        return services;
    };

    for _ in 0..MAX_DISPLAYS * 2 {
        let Some(svc) = IoOwned::from_raw(unsafe { IOIteratorNext(iter.raw()) }) else {
            break;
        };
        if ioreg_string_prop(svc.raw(), "Location").as_deref() != Some("External") {
            continue;
        }
        let mut parent_raw = MACH_PORT_NULL;
        let bus_index = if unsafe {
            IORegistryEntryGetParentEntry(svc.raw(), c"IOService".as_ptr(), &mut parent_raw)
        } == KERN_SUCCESS
        {
            IoOwned::from_raw(parent_raw)
                .and_then(|parent| ioreg_string_prop(parent.raw(), "interface-name"))
                .and_then(|iface| parse_external_bus_index(&iface))
        } else {
            None
        };
        let Some(bus_index) = bus_index else {
            continue;
        };
        let av_raw = unsafe { (fns.create_with_service)(ptr::null(), svc.raw()) };
        if let Some(av) = unsafe { CfOwned::from_raw(av_raw) } {
            services.insert(bus_index, av);
        }
    }
    services
}

fn read_vcp(fns: IoAvFns, av: IOAVServiceRef, vcp: u8) -> Option<VcpReply> {
    let req = encode_get_vcp(vcp);
    for _ in 0..DDC_MAX_RETRIES {
        let wr = unsafe {
            (fns.write_i2c)(
                av,
                DDC_CHIP_ADDR,
                DDC_HOST_ADDR,
                req.as_ptr().cast(),
                req.len() as u32,
            )
        };
        if wr != K_IO_RETURN_SUCCESS {
            thread::sleep(DDC_RETRY_WAIT);
            continue;
        }
        thread::sleep(DDC_READ_SETTLE);
        let mut reply = [0u8; 12];
        let rd = unsafe {
            (fns.read_i2c)(
                av,
                DDC_CHIP_ADDR,
                0,
                reply.as_mut_ptr().cast(),
                reply.len() as u32,
            )
        };
        if rd != K_IO_RETURN_SUCCESS {
            thread::sleep(DDC_RETRY_WAIT);
            continue;
        }
        if let Ok(parsed) = decode_vcp_reply(&reply, vcp) {
            return Some(parsed);
        }
        thread::sleep(DDC_RETRY_WAIT);
    }
    None
}

fn write_vcp(fns: IoAvFns, av: IOAVServiceRef, vcp: u8, value: u16) -> bool {
    let req = encode_set_vcp(vcp, value);
    for _ in 0..DDC_MAX_RETRIES {
        let wr = unsafe {
            (fns.write_i2c)(
                av,
                DDC_CHIP_ADDR,
                DDC_HOST_ADDR,
                req.as_ptr().cast(),
                req.len() as u32,
            )
        };
        if wr == K_IO_RETURN_SUCCESS {
            return true;
        }
        thread::sleep(DDC_RETRY_WAIT);
    }
    false
}

fn discover_displays_with(fns: IoAvFns, services: &BTreeMap<u32, CfOwned>) -> Vec<DisplayInfo> {
    let fb_meta = discover_framebuffer_meta();
    let cg_displays = online_external_cg_displays();
    let mut out = Vec::with_capacity(services.len());
    for (&bus_index, av) in services {
        let meta = fb_meta.get(&bus_index);
        let name = meta
            .map(|m| m.name.clone())
            .unwrap_or_else(|| format!("External Display {bus_index}"));
        let serial = meta.map(|m| m.serial.clone()).unwrap_or_default();
        let cg_display_id = meta.and_then(|m| {
            if m.numeric_serial == 0 {
                return None;
            }
            cg_displays
                .iter()
                .find(|&&(_, sn)| sn == m.numeric_serial)
                .map(|&(id, _)| id)
        });
        let initial_volume = read_vcp(fns, av.as_ptr(), VCP_AUDIO_VOLUME);
        out.push(DisplayInfo {
            bus_index,
            name,
            serial,
            cg_display_id,
            initial_volume,
        });
    }
    out
}

/// Synchronous display probe used by `--probe`.
pub fn discover_displays() -> Vec<DisplayInfo> {
    let Some(fns) = IoAvFns::load() else {
        return Vec::new();
    };
    let services = open_av_services(fns);
    discover_displays_with(fns, &services)
}

#[derive(Default)]
struct WorkerQueue {
    /// Latest target raw VCP 0x62 value per bus index. Bounded by connected display count.
    writes: BTreeMap<u32, u16>,
    /// Coalesced refresh deadline (`Some(Instant)` runs once after debounce; `None` means idle).
    refresh_at: Option<Instant>,
    /// Show the HUD if requested by a refresh (e.g. startup with `show_overlay_on_keys = true`).
    refresh_show_hud: bool,
    shutdown: bool,
}

enum WorkerStep {
    WriteBatch(Vec<(u32, u16)>),
    Refresh { show_hud: bool },
    Shutdown,
}

/// Serialized single-thread DDC/CI worker handling all I2C reads and writes.
///
/// Running both coalesced volume writes and debounced display refreshes on one thread prevents
/// concurrent I2C bus contention during CoreAudio device bursts or dock reconnects.
#[derive(Clone)]
pub struct DdcWorker {
    queue: Arc<(Mutex<WorkerQueue>, Condvar)>,
}

impl DdcWorker {
    pub fn spawn(on_refresh: impl Fn(Vec<DisplayInfo>, bool) + Send + 'static) -> Self {
        let queue = Arc::new((Mutex::new(WorkerQueue::default()), Condvar::new()));
        let worker_queue = Arc::clone(&queue);
        thread::Builder::new()
            .name("monvol-ddc-worker".into())
            .spawn(move || run_worker_loop(worker_queue, on_refresh))
            .expect("failed to spawn DDC worker thread");
        Self { queue }
    }

    pub fn enqueue_volume(&self, bus_index: u32, raw_vcp_value: u16) {
        let (lock, cv) = &*self.queue;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.writes.insert(bus_index, raw_vcp_value);
        cv.notify_one();
    }

    /// Schedules a debounced hardware refresh; bursts within `DDC_REFRESH_DEBOUNCE` collapse to one.
    pub fn request_refresh(&self, immediate: bool, show_hud: bool) {
        let (lock, cv) = &*self.queue;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = if immediate {
            Instant::now()
        } else {
            Instant::now() + DDC_REFRESH_DEBOUNCE
        };
        guard.refresh_at = Some(match guard.refresh_at {
            Some(prev) if immediate => prev.min(deadline),
            _ => deadline,
        });
        guard.refresh_show_hud |= show_hud;
        cv.notify_one();
    }

    pub fn shutdown(&self) {
        let (lock, cv) = &*self.queue;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.shutdown = true;
        cv.notify_one();
    }
}

fn next_worker_step(queue: &(Mutex<WorkerQueue>, Condvar)) -> WorkerStep {
    let (lock, cv) = queue;
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if guard.shutdown {
            return WorkerStep::Shutdown;
        }
        // Always flush pending writes ahead of refreshes so read-back sees updated hardware state.
        if !guard.writes.is_empty() {
            let (g, _) = cv
                .wait_timeout(guard, DDC_WRITE_COALESCE)
                .unwrap_or_else(|e| e.into_inner());
            guard = g;
            if guard.shutdown {
                return WorkerStep::Shutdown;
            }
            let batch: Vec<(u32, u16)> = std::mem::take(&mut guard.writes).into_iter().collect();
            if !batch.is_empty() {
                return WorkerStep::WriteBatch(batch);
            }
            continue;
        }
        if let Some(deadline) = guard.refresh_at {
            let now = Instant::now();
            if now >= deadline {
                guard.refresh_at = None;
                let show_hud = std::mem::take(&mut guard.refresh_show_hud);
                return WorkerStep::Refresh { show_hud };
            }
            let (g, _) = cv
                .wait_timeout(guard, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            guard = g;
            continue;
        }
        guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
    }
}

fn run_worker_loop(
    queue: Arc<(Mutex<WorkerQueue>, Condvar)>,
    on_refresh: impl Fn(Vec<DisplayInfo>, bool),
) {
    let Some(fns) = IoAvFns::load() else {
        eprintln!("monvol: IOAVService unavailable; DDC control disabled");
        return;
    };
    let mut services = open_av_services(fns);

    loop {
        match next_worker_step(&queue) {
            WorkerStep::Shutdown => return,
            WorkerStep::WriteBatch(batch) => {
                for (bus_index, value) in batch {
                    let ok = services
                        .get(&bus_index)
                        .is_some_and(|av| write_vcp(fns, av.as_ptr(), VCP_AUDIO_VOLUME, value));
                    if !ok {
                        services = open_av_services(fns);
                        let retry_ok = services
                            .get(&bus_index)
                            .is_some_and(|av| write_vcp(fns, av.as_ptr(), VCP_AUDIO_VOLUME, value));
                        if !retry_ok {
                            eprintln!(
                                "monvol: DDC write failed on dispext{bus_index} value={value}"
                            );
                        }
                    }
                    thread::sleep(DDC_POST_WRITE_GAP);
                }
            }
            WorkerStep::Refresh { show_hud } => {
                services = open_av_services(fns);
                let displays = discover_displays_with(fns, &services);
                on_refresh(displays, show_hud);
            }
        }
    }
}
