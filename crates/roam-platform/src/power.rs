//! Sleep and wake events from IOKit (DESIGN.md §11, §20).
//!
//! `IORegisterForSystemPower` delivers messages through a run-loop source;
//! [`run`] adds it to the calling thread's run loop and runs that loop.
//! Before sleeping, macOS waits (30 s at most) until the process calls
//! `IOAllowPowerChange`; the [`SleepAck`] handed to the handler does that,
//! from whichever thread calls or drops it.
//!
//! IOKit and CoreFoundation are loaded with `dlopen` on the first call to
//! [`run`], not linked, so other `roam` commands start without them.
//!
//! The events cannot be unit tested. Check it by hand with
//! `cargo run -p roam-platform --example power`.

use roam_core::Result;
use roam_core::platform::{PowerEvent, SleepAck};
use std::ffi::{CStr, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

// <IOKit/IOMessage.h>: iokit_common_msg(x) = 0xe0000000 | x.
/// Idle sleep is proposed and may be vetoed. We never veto.
const MSG_CAN_SYSTEM_SLEEP: u32 = 0xe000_0270;
/// The system will sleep; it waits for `IOAllowPowerChange`.
const MSG_SYSTEM_WILL_SLEEP: u32 = 0xe000_0280;
/// The system is awake again.
const MSG_SYSTEM_HAS_POWERED_ON: u32 = 0xe000_0300;

/// Turn one IOKit power message into at most one [`PowerEvent`].
/// `allow` tells the OS to go on; it is called here, by the ack, or when
/// the ack is dropped. Messages that need no answer never call it.
fn dispatch(handler: &dyn Fn(PowerEvent), message: u32, allow: impl FnOnce() + Send + 'static) {
    match message {
        MSG_CAN_SYSTEM_SLEEP => allow(),
        MSG_SYSTEM_WILL_SLEEP => handler(PowerEvent::WillSleep(SleepAck::new(allow))),
        MSG_SYSTEM_HAS_POWERED_ON => handler(PowerEvent::DidWake),
        _ => {}
    }
}

#[allow(non_camel_case_types)]
type io_object_t = u32; // mach_port_t
#[allow(non_camel_case_types)]
type io_connect_t = u32; // mach_port_t
type IONotificationPortRef = *mut c_void;
type CFRunLoopRef = *mut c_void;
type CFRunLoopSourceRef = *mut c_void;
type CFStringRef = *const c_void;
type IOServiceInterestCallback = extern "C" fn(
    refcon: *mut c_void,
    service: io_object_t,
    message_type: u32,
    message_argument: *mut c_void,
);

type IOAllowPowerChangeFn = unsafe extern "C" fn(io_connect_t, isize) -> i32;

// <dlfcn.h>, from libSystem, which every binary links anyway. IOKit and
// CoreFoundation are opened at run time instead of being linked: loading
// them costs every `roam` start a few milliseconds, and only the daemon
// needs them.
const RTLD_NOW: i32 = 0x2;
const RTLD_LOCAL: i32 = 0x4;
unsafe extern "C" {
    fn dlopen(path: *const c_char, mode: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlerror() -> *const c_char;
}

const IOKIT: &CStr = c"/System/Library/Frameworks/IOKit.framework/IOKit";
const CORE_FOUNDATION: &CStr =
    c"/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation";

/// The IOKit and CoreFoundation functions this module calls, with the
/// signatures of <IOKit/pwr_mgt/IOPMLib.h>, <IOKit/IOKitLib.h> and
/// <CoreFoundation/CFRunLoop.h>.
#[derive(Clone, Copy)]
struct Api {
    register_for_system_power: unsafe extern "C" fn(
        *mut c_void,
        *mut IONotificationPortRef,
        IOServiceInterestCallback,
        *mut io_object_t,
    ) -> io_connect_t,
    deregister_for_system_power: unsafe extern "C" fn(*mut io_object_t) -> i32,
    allow_power_change: IOAllowPowerChangeFn,
    notification_port_get_run_loop_source:
        unsafe extern "C" fn(IONotificationPortRef) -> CFRunLoopSourceRef,
    notification_port_destroy: unsafe extern "C" fn(IONotificationPortRef),
    service_close: unsafe extern "C" fn(io_connect_t) -> i32,
    /// The value of `kCFRunLoopCommonModes`, an immortal constant string.
    common_modes: CFStringRef,
    run_loop_get_current: unsafe extern "C" fn() -> CFRunLoopRef,
    run_loop_add_source: unsafe extern "C" fn(CFRunLoopRef, CFRunLoopSourceRef, CFStringRef),
    run_loop_remove_source: unsafe extern "C" fn(CFRunLoopRef, CFRunLoopSourceRef, CFStringRef),
    run_loop_run: unsafe extern "C" fn(),
}

// SAFETY: plain function pointers and a pointer to an immutable constant
// that CoreFoundation never frees.
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

fn dl_error(what: &str) -> roam_core::Error {
    // SAFETY: dlerror returns null or a NUL-terminated string owned by
    // libSystem, valid until the next dl* call on this thread.
    let detail = unsafe {
        let message = dlerror();
        if message.is_null() {
            "unknown error".to_string()
        } else {
            CStr::from_ptr(message).to_string_lossy().into_owned()
        }
    };
    crate::other(format!(
        "cannot load {what} for sleep and wake events: {detail}"
    ))
}

fn open(path: &CStr) -> Result<*mut c_void> {
    // SAFETY: `path` is NUL-terminated. The handle is never closed, so
    // symbols taken from it stay valid for the life of the process.
    let handle = unsafe { dlopen(path.as_ptr(), RTLD_NOW | RTLD_LOCAL) };
    if handle.is_null() {
        return Err(dl_error(&path.to_string_lossy()));
    }
    Ok(handle)
}

fn symbol(handle: *mut c_void, name: &CStr) -> Result<*mut c_void> {
    // SAFETY: `handle` came from a successful dlopen and `name` is
    // NUL-terminated.
    let address = unsafe { dlsym(handle, name.as_ptr()) };
    if address.is_null() {
        return Err(dl_error(&name.to_string_lossy()));
    }
    Ok(address)
}

/// The function `name` in `handle`.
///
/// # Safety
/// `F` must be the `unsafe extern "C" fn` type that matches the C
/// declaration of `name`.
unsafe fn function<F: Copy>(handle: *mut c_void, name: &CStr) -> Result<F> {
    const { assert!(std::mem::size_of::<F>() == std::mem::size_of::<*mut c_void>()) };
    let address = symbol(handle, name)?;
    // SAFETY: same size (checked above); the caller vouches for the type.
    Ok(unsafe { std::mem::transmute_copy::<*mut c_void, F>(&address) })
}

impl Api {
    fn load() -> Result<Api> {
        let iokit = open(IOKIT)?;
        let cf = open(CORE_FOUNDATION)?;
        // SAFETY: each field's type matches the declaration of the named
        // function in the headers listed on `Api`, and
        // kCFRunLoopCommonModes is a `const CFStringRef` variable.
        unsafe {
            Ok(Api {
                register_for_system_power: function(iokit, c"IORegisterForSystemPower")?,
                deregister_for_system_power: function(iokit, c"IODeregisterForSystemPower")?,
                allow_power_change: function(iokit, c"IOAllowPowerChange")?,
                notification_port_get_run_loop_source: function(
                    iokit,
                    c"IONotificationPortGetRunLoopSource",
                )?,
                notification_port_destroy: function(iokit, c"IONotificationPortDestroy")?,
                service_close: function(iokit, c"IOServiceClose")?,
                common_modes: *(symbol(cf, c"kCFRunLoopCommonModes")? as *const CFStringRef),
                run_loop_get_current: function(cf, c"CFRunLoopGetCurrent")?,
                run_loop_add_source: function(cf, c"CFRunLoopAddSource")?,
                run_loop_remove_source: function(cf, c"CFRunLoopRemoveSource")?,
                run_loop_run: function(cf, c"CFRunLoopRun")?,
            })
        }
    }

    /// Loaded on first use, then shared.
    fn get() -> Result<Api> {
        static API: OnceLock<std::result::Result<Api, String>> = OnceLock::new();
        API.get_or_init(|| Api::load().map_err(|e| e.to_string()))
            .clone()
            .map_err(crate::other)
    }
}

/// What the C callback gets back through `refcon`.
struct Context {
    handler: Box<dyn Fn(PowerEvent) + Send>,
    allow_power_change: IOAllowPowerChangeFn,
    /// The root power domain connection, needed by `IOAllowPowerChange`.
    /// Set right after registration, before the run loop can call back.
    root_port: AtomicU32,
}

extern "C" fn on_power_message(
    refcon: *mut c_void,
    _service: io_object_t,
    message_type: u32,
    message_argument: *mut c_void,
) {
    // SAFETY: `refcon` is the `Context` that `run` leaked into a raw
    // pointer; `run` frees it only after deregistering this callback, and
    // the callback only runs on `run`'s thread, inside its run loop.
    let context = unsafe { &*(refcon as *const Context) };
    let root_port = context.root_port.load(Ordering::SeqCst);
    let allow_power_change = context.allow_power_change;
    // For sleep messages the argument is the notification id to hand back.
    let notification_id = message_argument as isize;
    let allow = move || {
        // SAFETY: a plain Mach call with two integers through a pointer
        // into IOKit, which is never unloaded. It is thread-safe, and on a
        // stale port or id it only returns an error.
        unsafe { allow_power_change(root_port, notification_id) };
    };
    // A panic must not unwind into IOKit. If the handler panics, the ack it
    // was given is dropped during unwinding, which still allows the sleep.
    let _ = catch_unwind(AssertUnwindSafe(|| {
        dispatch(&*context.handler, message_type, allow);
    }));
}

/// Deliver sleep and wake events to `handler` on the calling thread, which
/// blocks in its run loop. Returns only if IOKit cannot be loaded,
/// registration fails or something stops that run loop.
pub fn run(handler: Box<dyn Fn(PowerEvent) + Send>) -> Result<()> {
    let api = Api::get()?;
    let context = Box::into_raw(Box::new(Context {
        handler,
        allow_power_change: api.allow_power_change,
        root_port: AtomicU32::new(0),
    }));
    let mut port: IONotificationPortRef = std::ptr::null_mut();
    let mut notifier: io_object_t = 0;

    // SAFETY: the out-pointers are valid for the call, the callback has the
    // signature IOKit expects, and `context` stays alive until the
    // notification is deregistered below.
    let root_port = unsafe {
        (api.register_for_system_power)(context.cast(), &mut port, on_power_message, &mut notifier)
    };
    if root_port == 0 || port.is_null() {
        // SAFETY: registration failed, so nothing else holds the pointer.
        drop(unsafe { Box::from_raw(context) });
        return Err(crate::other(
            "could not register for sleep and wake events (IORegisterForSystemPower failed)",
        ));
    }
    // SAFETY: `context` is alive; the callback cannot have run yet because
    // its source is not on a run loop.
    unsafe { (*context).root_port.store(root_port, Ordering::SeqCst) };

    // SAFETY: `port` is the live notification port from the registration.
    // Its run-loop source is owned by the port (no release needed) and is
    // added to and removed from this thread's own run loop.
    unsafe {
        let run_loop = (api.run_loop_get_current)();
        let source = (api.notification_port_get_run_loop_source)(port);
        (api.run_loop_add_source)(run_loop, source, api.common_modes);
        (api.run_loop_run)();
        (api.run_loop_remove_source)(run_loop, source, api.common_modes);
    }

    // SAFETY: the standard teardown, in Apple's documented order. After
    // deregistering, the callback cannot run, so the context can be freed.
    // An ack that is still held then calls `IOAllowPowerChange` on a
    // closed port, which fails harmlessly.
    unsafe {
        (api.deregister_for_system_power)(&mut notifier);
        (api.service_close)(root_port);
        (api.notification_port_destroy)(port);
        drop(Box::from_raw(context));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Mutex};

    fn counter() -> (Arc<AtomicUsize>, impl FnOnce() + Send + 'static) {
        let count = Arc::new(AtomicUsize::new(0));
        let inner = count.clone();
        (count, move || {
            inner.fetch_add(1, Ordering::SeqCst);
        })
    }

    #[test]
    fn frameworks_load_at_run_time() {
        // Resolves every symbol without registering for anything.
        assert!(Api::get().is_ok());
        assert!(open(c"/System/Library/Frameworks/NoSuch.framework/NoSuch").is_err());
        let iokit = open(IOKIT).unwrap();
        let err = symbol(iokit, c"NoSuchSymbol").unwrap_err().to_string();
        assert!(err.contains("NoSuchSymbol"), "{err}");
    }

    #[test]
    fn can_sleep_is_allowed_at_once_without_an_event() {
        let (allowed, allow) = counter();
        dispatch(
            &|_| panic!("no event expected"),
            MSG_CAN_SYSTEM_SLEEP,
            allow,
        );
        assert_eq!(allowed.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn will_sleep_waits_for_the_ack_even_on_another_thread() {
        let (allowed, allow) = counter();
        let held = Mutex::new(None);
        let handler = |event| {
            if let PowerEvent::WillSleep(ack) = event {
                *held.lock().unwrap() = Some(ack);
            }
        };
        dispatch(&handler, MSG_SYSTEM_WILL_SLEEP, allow);
        assert_eq!(allowed.load(Ordering::SeqCst), 0);
        let ack = held.lock().unwrap().take().unwrap();
        std::thread::spawn(move || ack.allow()).join().unwrap();
        assert_eq!(allowed.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn dropping_the_ack_allows_sleep() {
        let (allowed, allow) = counter();
        dispatch(&|_event| {}, MSG_SYSTEM_WILL_SLEEP, allow);
        assert_eq!(allowed.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn wake_and_other_messages_need_no_answer() {
        let (allowed, allow) = counter();
        let woke = AtomicUsize::new(0);
        let handler = |event| {
            if matches!(event, PowerEvent::DidWake) {
                woke.fetch_add(1, Ordering::SeqCst);
            }
        };
        dispatch(&handler, MSG_SYSTEM_HAS_POWERED_ON, allow);
        assert_eq!(woke.load(Ordering::SeqCst), 1);
        assert_eq!(allowed.load(Ordering::SeqCst), 0);

        // kIOMessageSystemWillPowerOn and kIOMessageSystemWillNotSleep.
        for message in [0xe000_0320, 0xe000_0290] {
            let (allowed, allow) = counter();
            dispatch(&|_| panic!("no event expected"), message, allow);
            assert_eq!(allowed.load(Ordering::SeqCst), 0);
        }
    }
}
