//! macOS system bridges: CoreFoundation helpers, DDC/CI via IOAVService, CoreAudio routing, and
//! optional CGEventTap media-key interception.

pub mod audio;
pub mod ddc;
pub mod media_keys;

use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr;

pub type CFAllocatorRef = *const c_void;
pub type CFTypeRef = *const c_void;
pub type CFStringRef = *const c_void;
pub type CFDictionaryRef = *const c_void;
pub type CFMutableDictionaryRef = *mut c_void;
pub type CFNumberRef = *const c_void;

pub type IoObjectT = u32;
pub type IoServiceT = u32;
pub type IoRegistryEntryT = u32;
pub type IoIteratorT = u32;
pub type KernReturnT = i32;
pub type IoReturn = i32;

pub const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
pub const K_CF_NUMBER_SINT64_TYPE: isize = 4;
pub const K_IO_MAIN_PORT_DEFAULT: u32 = 0;
pub const KERN_SUCCESS: i32 = 0;
pub const K_IO_RETURN_SUCCESS: i32 = 0;
pub const MACH_PORT_NULL: u32 = 0;

unsafe extern "C" {
    pub fn CFRelease(cf: CFTypeRef);
    pub fn CFGetTypeID(cf: CFTypeRef) -> usize;
    pub fn CFStringGetTypeID() -> usize;
    pub fn CFDictionaryGetTypeID() -> usize;
    pub fn CFNumberGetTypeID() -> usize;
    pub fn CFStringCreateWithCString(
        alloc: CFAllocatorRef,
        c_str: *const c_char,
        encoding: u32,
    ) -> CFStringRef;
    pub fn CFStringGetCString(
        the_string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: isize,
        encoding: u32,
    ) -> u8;
    pub fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
    pub fn CFNumberGetValue(number: CFNumberRef, the_type: isize, value_ptr: *mut c_void) -> u8;

    pub fn IOServiceMatching(name: *const c_char) -> CFMutableDictionaryRef;
    pub fn IOServiceGetMatchingServices(
        main_port: u32,
        matching: CFMutableDictionaryRef,
        existing: *mut IoIteratorT,
    ) -> KernReturnT;
    pub fn IOIteratorNext(iterator: IoIteratorT) -> IoObjectT;
    pub fn IOObjectRelease(object: IoObjectT) -> KernReturnT;
    pub fn IORegistryEntryGetParentEntry(
        entry: IoRegistryEntryT,
        plane: *const c_char,
        parent: *mut IoRegistryEntryT,
    ) -> KernReturnT;
    pub fn IORegistryEntryGetName(entry: IoRegistryEntryT, name: *mut c_char) -> KernReturnT;
    pub fn IORegistryEntryCreateCFProperty(
        entry: IoRegistryEntryT,
        key: CFStringRef,
        allocator: CFAllocatorRef,
        options: u32,
    ) -> CFTypeRef;
}

/// Owned wrapper releasing a `CFTypeRef` on drop.
pub struct CfOwned(CFTypeRef);

impl CfOwned {
    pub unsafe fn from_raw(raw: CFTypeRef) -> Option<Self> {
        if raw.is_null() { None } else { Some(Self(raw)) }
    }

    pub fn as_ptr(&self) -> CFTypeRef {
        self.0
    }
}

impl Drop for CfOwned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

/// Owned wrapper releasing an IOKit `io_object_t` on drop.
pub struct IoOwned(IoObjectT);

impl IoOwned {
    pub fn from_raw(raw: IoObjectT) -> Option<Self> {
        if raw == MACH_PORT_NULL {
            None
        } else {
            Some(Self(raw))
        }
    }

    pub fn raw(&self) -> IoObjectT {
        self.0
    }
}

impl Drop for IoOwned {
    fn drop(&mut self) {
        if self.0 != MACH_PORT_NULL {
            unsafe { IOObjectRelease(self.0) };
        }
    }
}

pub fn cf_string(s: &str) -> Option<CfOwned> {
    let c = CString::new(s).ok()?;
    let raw =
        unsafe { CFStringCreateWithCString(ptr::null(), c.as_ptr(), K_CF_STRING_ENCODING_UTF8) };
    unsafe { CfOwned::from_raw(raw) }
}

pub fn cf_to_string(cf: CFTypeRef) -> Option<String> {
    if cf.is_null() {
        return None;
    }
    unsafe {
        if CFGetTypeID(cf) != CFStringGetTypeID() {
            return None;
        }
        let mut buf = [0u8; 512];
        let ok = CFStringGetCString(
            cf,
            buf.as_mut_ptr().cast::<c_char>(),
            buf.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
        );
        if ok == 0 {
            return None;
        }
        let cstr = CStr::from_ptr(buf.as_ptr().cast::<c_char>());
        Some(cstr.to_string_lossy().into_owned())
    }
}

pub fn dict_string(dict: CFDictionaryRef, key: &str) -> Option<String> {
    if dict.is_null() {
        return None;
    }
    let cf_key = cf_string(key)?;
    let val = unsafe { CFDictionaryGetValue(dict, cf_key.as_ptr()) };
    cf_to_string(val)
}

pub fn dict_i64(dict: CFDictionaryRef, key: &str) -> Option<i64> {
    if dict.is_null() {
        return None;
    }
    let cf_key = cf_string(key)?;
    let val = unsafe { CFDictionaryGetValue(dict, cf_key.as_ptr()) };
    if val.is_null() {
        return None;
    }
    unsafe {
        if CFGetTypeID(val) != CFNumberGetTypeID() {
            return None;
        }
        let mut out: i64 = 0;
        let ok = CFNumberGetValue(val, K_CF_NUMBER_SINT64_TYPE, (&mut out as *mut i64).cast());
        if ok != 0 { Some(out) } else { None }
    }
}

pub fn ioreg_string_prop(entry: IoRegistryEntryT, key: &str) -> Option<String> {
    let cf_key = cf_string(key)?;
    let prop = unsafe {
        CfOwned::from_raw(IORegistryEntryCreateCFProperty(
            entry,
            cf_key.as_ptr(),
            ptr::null(),
            0,
        ))
    }?;
    cf_to_string(prop.as_ptr())
}

pub fn ioreg_name(entry: IoRegistryEntryT) -> Option<String> {
    let mut name = [0 as c_char; 128];
    let kr = unsafe { IORegistryEntryGetName(entry, name.as_mut_ptr()) };
    if kr != KERN_SUCCESS {
        return None;
    }
    let cstr = unsafe { CStr::from_ptr(name.as_ptr()) };
    Some(cstr.to_string_lossy().into_owned())
}
