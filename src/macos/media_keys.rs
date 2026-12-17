//! macOS hardware volume-key interception (`F10`/`F11`/`F12`) via `CGEventTap`.
//!
//! Only consumes media-key events when `should_intercept` is `true` (active audio output is a
//! DDC/CI external monitor lacking CoreAudio volume). Otherwise events pass through untouched.

use std::ffi::{c_char, c_void};
use std::mem;
use std::process::Command;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use super::{CFAllocatorRef, CFDictionaryRef, CFRelease, CFStringRef, CfOwned};

type CGEventTapProxy = *mut c_void;
type CGEventRef = *mut c_void;
type CFMachPortRef = *mut c_void;
type CFRunLoopRef = *mut c_void;
type CFRunLoopSourceRef = *mut c_void;

const K_CG_SESSION_EVENT_TAP: u32 = 1;
const K_CG_HEAD_INSERT_EVENT_TAP: u32 = 0;
const K_CG_EVENT_TAP_OPTION_DEFAULT: u32 = 0;

const NX_SYSDEFINED: u32 = 14;
const NX_SYSDEFINED_MASK: u64 = 1u64 << NX_SYSDEFINED;
const NX_SUBTYPE_AUX_CONTROL_BUTTONS: i16 = 8;
const NX_KEYTYPE_SOUND_UP: i32 = 0;
const NX_KEYTYPE_SOUND_DOWN: i32 = 1;
const NX_KEYTYPE_MUTE: i32 = 7;

const K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
const K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;

const ACCESSIBILITY_POLL_INTERVAL: Duration = Duration::from_secs(2);
const MAX_TAP_CREATE_RETRIES: u32 = 5;

type CGEventTapCallBack =
    unsafe extern "C" fn(CGEventTapProxy, u32, CGEventRef, *mut c_void) -> CGEventRef;

unsafe extern "C" {
    static kCFRunLoopCommonModes: CFStringRef;
    static kCFBooleanTrue: *const c_void;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    static kAXTrustedCheckOptionPrompt: CFStringRef;

    fn CFDictionaryCreate(
        allocator: CFAllocatorRef,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFDictionaryRef;

    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> u8;

    fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: u64,
        callback: CGEventTapCallBack,
        user_info: *mut c_void,
    ) -> CFMachPortRef;
    fn CGEventTapEnable(tap: CFMachPortRef, enable: u8);

    fn CFMachPortCreateRunLoopSource(
        allocator: CFAllocatorRef,
        port: CFMachPortRef,
        order: isize,
    ) -> CFRunLoopSourceRef;
    fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
    fn CFRunLoopRun();

    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
    fn objc_getClass(name: *const c_char) -> *mut c_void;
    fn sel_registerName(name: *const c_char) -> *mut c_void;
    fn objc_msgSend();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKeyEvent {
    VolumeUp,
    VolumeDown,
    Mute,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKeyStatus {
    Active,
    NeedsAccessibility,
}

pub fn is_accessibility_trusted() -> bool {
    unsafe { AXIsProcessTrusted() != 0 }
}

/// Triggers macOS's native Accessibility prompt and registers the app bundle in Privacy & Security.
pub fn request_accessibility_prompt() -> bool {
    unsafe {
        let key: *const c_void = kAXTrustedCheckOptionPrompt;
        let val: *const c_void = kCFBooleanTrue;
        let dict_raw = CFDictionaryCreate(
            ptr::null(),
            &key,
            &val,
            1,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        );
        let Some(dict) = CfOwned::from_raw(dict_raw) else {
            return is_accessibility_trusted();
        };
        AXIsProcessTrustedWithOptions(dict.as_ptr()) != 0
    }
}

pub fn open_accessibility_settings() {
    let _ = request_accessibility_prompt();
    let _ = Command::new("open")
        .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
        .spawn();
}

struct TapContext {
    tap: CFMachPortRef,
    should_intercept: Arc<AtomicBool>,
    on_event: Arc<dyn Fn(MediaKeyEvent) + Send + Sync>,
    ns_event_cls: *mut c_void,
    sel_event_with_cg: *mut c_void,
    sel_subtype: *mut c_void,
    sel_data1: *mut c_void,
}

fn decode_media_key(ctx: &TapContext, event: CGEventRef) -> Option<(MediaKeyEvent, bool)> {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let make_ns: unsafe extern "C" fn(*mut c_void, *mut c_void, CGEventRef) -> *mut c_void =
            mem::transmute(objc_msgSend as *const ());
        let get_subtype: unsafe extern "C" fn(*mut c_void, *mut c_void) -> i16 =
            mem::transmute(objc_msgSend as *const ());
        let get_data1: unsafe extern "C" fn(*mut c_void, *mut c_void) -> isize =
            mem::transmute(objc_msgSend as *const ());

        let ns_event = make_ns(ctx.ns_event_cls, ctx.sel_event_with_cg, event);
        let result = if ns_event.is_null() {
            None
        } else {
            let subtype = get_subtype(ns_event, ctx.sel_subtype);
            if subtype != NX_SUBTYPE_AUX_CONTROL_BUTTONS {
                None
            } else {
                let data1 = get_data1(ns_event, ctx.sel_data1);
                let key_code = ((data1 & 0xFFFF_0000) >> 16) as i32;
                let key_flags = data1 & 0x0000_FFFF;
                let key_state = (key_flags & 0xFF00) >> 8;
                let key_down = key_state == 0x0A;
                let key_repeat = (key_flags & 0x1) != 0;
                match key_code {
                    NX_KEYTYPE_SOUND_UP => Some((MediaKeyEvent::VolumeUp, key_down)),
                    NX_KEYTYPE_SOUND_DOWN => Some((MediaKeyEvent::VolumeDown, key_down)),
                    NX_KEYTYPE_MUTE => Some((MediaKeyEvent::Mute, key_down && !key_repeat)),
                    _ => None,
                }
            }
        };
        objc_autoreleasePoolPop(pool);
        result
    }
}

unsafe extern "C" fn event_tap_callback(
    _proxy: CGEventTapProxy,
    event_type: u32,
    event: CGEventRef,
    user_info: *mut c_void,
) -> CGEventRef {
    if user_info.is_null() {
        return event;
    }
    let ctx = unsafe { &*(user_info as *const TapContext) };

    if event_type == K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT
        || event_type == K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT
    {
        if !ctx.tap.is_null() {
            unsafe { CGEventTapEnable(ctx.tap, 1) };
        }
        return event;
    }

    if event_type != NX_SYSDEFINED {
        return event;
    }

    if !ctx.should_intercept.load(Ordering::Acquire) {
        return event;
    }

    let Some((key, trigger)) = decode_media_key(ctx, event) else {
        return event;
    };

    if trigger {
        (ctx.on_event)(key);
    }
    // Swallow both key-down and key-up for intercepted volume keys so macOS never shows its
    // disabled-volume HUD over our Liquid Glass overlay.
    ptr::null_mut()
}

/// Starts a background thread that installs a `CGEventTap` for hardware volume keys.
///
/// If Accessibility permission has not been granted yet, waits quietly and attaches as soon as
/// permission is enabled in System Settings, reporting status changes via `on_status`.
pub fn spawn_media_key_tap(
    should_intercept: Arc<AtomicBool>,
    on_event: impl Fn(MediaKeyEvent) + Send + Sync + 'static,
    on_status: impl Fn(MediaKeyStatus) + Send + Sync + 'static,
) {
    let on_event: Arc<dyn Fn(MediaKeyEvent) + Send + Sync> = Arc::new(on_event);
    thread::Builder::new()
        .name("monvol-media-keys".into())
        .spawn(move || {
            let mut reported_needs_perm = false;
            let mut create_failures = 0u32;

            loop {
                if !is_accessibility_trusted() {
                    if !reported_needs_perm {
                        on_status(MediaKeyStatus::NeedsAccessibility);
                        reported_needs_perm = true;
                    }
                    thread::sleep(ACCESSIBILITY_POLL_INTERVAL);
                    continue;
                }

                let ctx = Box::into_raw(Box::new(TapContext {
                    tap: ptr::null_mut(),
                    should_intercept: Arc::clone(&should_intercept),
                    on_event: Arc::clone(&on_event),
                    ns_event_cls: unsafe { objc_getClass(c"NSEvent".as_ptr()) },
                    sel_event_with_cg: unsafe { sel_registerName(c"eventWithCGEvent:".as_ptr()) },
                    sel_subtype: unsafe { sel_registerName(c"subtype".as_ptr()) },
                    sel_data1: unsafe { sel_registerName(c"data1".as_ptr()) },
                }));

                let tap = unsafe {
                    CGEventTapCreate(
                        K_CG_SESSION_EVENT_TAP,
                        K_CG_HEAD_INSERT_EVENT_TAP,
                        K_CG_EVENT_TAP_OPTION_DEFAULT,
                        NX_SYSDEFINED_MASK,
                        event_tap_callback,
                        ctx.cast(),
                    )
                };

                if tap.is_null() {
                    drop(unsafe { Box::from_raw(ctx) });
                    create_failures += 1;
                    if !reported_needs_perm {
                        on_status(MediaKeyStatus::NeedsAccessibility);
                        reported_needs_perm = true;
                    }
                    if create_failures >= MAX_TAP_CREATE_RETRIES {
                        eprintln!("monvol: CGEventTapCreate failed after {create_failures} attempts; media-key interception disabled");
                        return;
                    }
                    thread::sleep(ACCESSIBILITY_POLL_INTERVAL);
                    continue;
                }

                unsafe { (*ctx).tap = tap };
                let source = unsafe { CFMachPortCreateRunLoopSource(ptr::null(), tap, 0) };
                if source.is_null() {
                    unsafe { CFRelease(tap.cast()) };
                    drop(unsafe { Box::from_raw(ctx) });
                    eprintln!("monvol: CFMachPortCreateRunLoopSource failed");
                    return;
                }

                unsafe {
                    let rl = CFRunLoopGetCurrent();
                    CFRunLoopAddSource(rl, source, kCFRunLoopCommonModes);
                    CGEventTapEnable(tap, 1);
                }
                on_status(MediaKeyStatus::Active);
                unsafe { CFRunLoopRun() };
                return;
            }
        })
        .expect("failed to spawn media-key tap thread");
}
