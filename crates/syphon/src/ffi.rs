//! Syphon's protocol constants, and the CoreFoundation and IOSurface calls
//! it needs, declared directly.

use std::ffi::{CStr, c_char, c_void};
use std::ptr::{null, null_mut};

use objc2::runtime::AnyObject;
use objc2::{class, msg_send};


pub const ANNOUNCE_REQUEST: &str = "info.v002.Syphon.ServerAnnounceRequest";
pub const ANNOUNCE: &str = "info.v002.Syphon.ServerAnnounce";
pub const RETIRE: &str = "info.v002.Syphon.ServerRetire";
pub const UUID_KEY: &str = "SyphonServerDescriptionUUIDKey";
pub const NAME_KEY: &str = "SyphonServerDescriptionNameKey";
pub const APP_NAME_KEY: &str = "SyphonServerDescriptionAppNameKey";
pub const VERSION_KEY: &str = "SyphonServerDescriptionDictionaryVersionKey";
pub const SURFACES_KEY: &str = "SyphonServerDescriptionSurfacesKey";

/// Client to server.
pub const ADD_FOR_INFO: i32 = 0;
pub const ADD_FOR_FRAMES: i32 = 1;
pub const REMOVE_FOR_INFO: i32 = 2;
pub const REMOVE_FOR_FRAMES: i32 = 3;
/// Server to client.
pub const NEW_FRAME: i32 = 1;
pub const SURFACE_ID: i32 = 2;
pub const RETIRE_SERVER: i32 = 3;

// CoreFoundation and IOSurface, declared directly: a handful of C calls.
pub type CFRef = *const c_void;

#[repr(C)]
pub struct MessagePortContext {
    pub version: isize,
    pub info: *mut c_void,
    pub retain: Option<extern "C" fn(*const c_void) -> *const c_void>,
    pub release: Option<extern "C" fn(*const c_void)>,
    pub copy_description: Option<extern "C" fn(*const c_void) -> CFRef>,
}

pub type MessagePortCallBack = extern "C" fn(port: CFRef, msgid: i32, data: CFRef, info: *mut c_void) -> CFRef;
pub type NotificationCallBack = extern "C" fn(center: CFRef, observer: *mut c_void, name: CFRef, object: CFRef, user_info: CFRef);

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    pub static kCFTypeDictionaryKeyCallBacks: c_void;
    pub static kCFTypeDictionaryValueCallBacks: c_void;
    pub static kCFTypeArrayCallBacks: c_void;
    pub static kCFRunLoopDefaultMode: CFRef;
    pub static kCFBooleanTrue: CFRef;
    pub fn CFRetain(cf: CFRef) -> CFRef;
    pub fn CFRelease(cf: CFRef);
    pub fn CFStringCreateWithBytes(alloc: CFRef, bytes: *const u8, len: isize, encoding: u32, external: u8) -> CFRef;
    pub fn CFStringGetCString(s: CFRef, buf: *mut c_char, size: isize, encoding: u32) -> u8;
    pub fn CFNumberCreate(alloc: CFRef, kind: isize, value: *const c_void) -> CFRef;
    pub fn CFNumberGetValue(n: CFRef, kind: isize, value: *mut c_void) -> u8;
    pub fn CFDictionaryCreate(alloc: CFRef, keys: *const CFRef, values: *const CFRef, n: isize, kcb: *const c_void, vcb: *const c_void) -> CFRef;
    pub fn CFDictionaryGetValue(d: CFRef, key: CFRef) -> CFRef;
    pub fn CFArrayCreate(alloc: CFRef, values: *const CFRef, n: isize, cb: *const c_void) -> CFRef;
    pub fn CFDataCreate(alloc: CFRef, bytes: *const u8, len: isize) -> CFRef;
    pub fn CFDataGetBytePtr(d: CFRef) -> *const u8;
    pub fn CFDataGetLength(d: CFRef) -> isize;
    pub fn CFUUIDCreate(alloc: CFRef) -> CFRef;
    pub fn CFUUIDCreateString(alloc: CFRef, uuid: CFRef) -> CFRef;
    pub fn CFMessagePortCreateLocal(alloc: CFRef, name: CFRef, callout: MessagePortCallBack, ctx: *mut MessagePortContext, should_free: *mut u8) -> CFRef;
    pub fn CFMessagePortCreateRemote(alloc: CFRef, name: CFRef) -> CFRef;
    pub fn CFMessagePortSendRequest(port: CFRef, msgid: i32, data: CFRef, send_timeout: f64, rcv_timeout: f64, reply_mode: CFRef, ret: *mut CFRef) -> i32;
    pub fn CFMessagePortInvalidate(port: CFRef);
    pub fn CFMessagePortCreateRunLoopSource(alloc: CFRef, port: CFRef, order: isize) -> CFRef;
    pub fn CFRunLoopGetCurrent() -> CFRef;
    pub fn CFRunLoopAddSource(rl: CFRef, source: CFRef, mode: CFRef);
    pub fn CFRunLoopRun();
    pub fn CFRunLoopStop(rl: CFRef);
    pub fn CFRunLoopRunInMode(mode: CFRef, seconds: f64, once: u8) -> i32;
    pub fn CFNotificationCenterGetDistributedCenter() -> CFRef;
    pub fn CFNotificationCenterAddObserver(center: CFRef, observer: *const c_void, cb: NotificationCallBack, name: CFRef, object: CFRef, behavior: isize);
    pub fn CFNotificationCenterRemoveEveryObserver(center: CFRef, observer: *const c_void);
    pub fn CFNotificationCenterPostNotificationWithOptions(center: CFRef, name: CFRef, object: CFRef, user_info: CFRef, options: usize);
}

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    pub static kIOSurfaceIsGlobal: CFRef;
    pub static kIOSurfaceWidth: CFRef;
    pub static kIOSurfaceHeight: CFRef;
    pub static kIOSurfacePixelFormat: CFRef;
    pub static kIOSurfaceBytesPerElement: CFRef;
    pub fn IOSurfaceCreate(properties: CFRef) -> CFRef;
    pub fn IOSurfaceGetID(s: CFRef) -> u32;
    pub fn IOSurfaceLock(s: CFRef, options: u32, seed: *mut u32) -> i32;
    pub fn IOSurfaceUnlock(s: CFRef, options: u32, seed: *mut u32) -> i32;
    pub fn IOSurfaceGetBaseAddress(s: CFRef) -> *mut u8;
    pub fn IOSurfaceGetBytesPerRow(s: CFRef) -> usize;
    pub fn IOSurfaceLookup(id: u32) -> CFRef;
    pub fn IOSurfaceGetWidth(s: CFRef) -> usize;
    pub fn IOSurfaceGetHeight(s: CFRef) -> usize;
}

pub const UTF8: u32 = 0x0800_0100;
pub const NUMBER_SINT64: isize = 4;
pub const DELIVER_IMMEDIATELY_OPTION: usize = 1;
pub const SUSPENSION_DELIVER_IMMEDIATELY: isize = 4;
pub const PORT_IS_INVALID: i32 = -3;
pub const BGRA: u32 = 0x4247_5241;

/// A CoreFoundation object we own, released when dropped.
pub struct Owned(pub CFRef);

unsafe impl Send for Owned {}
unsafe impl Sync for Owned {}

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) }
        }
    }
}

pub fn cfstr(s: &str) -> Owned {
    Owned(unsafe { CFStringCreateWithBytes(null(), s.as_ptr(), s.len() as isize, UTF8, 0) })
}

pub fn cfnum(n: i64) -> Owned {
    Owned(unsafe { CFNumberCreate(null(), NUMBER_SINT64, &n as *const i64 as *const c_void) })
}

pub fn cfdict(pairs: &[(&Owned, &Owned)]) -> Owned {
    let raw: Vec<(CFRef, CFRef)> = pairs.iter().map(|(k, v)| (k.0, v.0)).collect();
    cfdict_raw(&raw)
}

/// A dictionary of objects it retains itself; the caller keeps its own.
pub fn cfdict_raw(pairs: &[(CFRef, CFRef)]) -> Owned {
    let keys: Vec<CFRef> = pairs.iter().map(|(k, _)| *k).collect();
    let values: Vec<CFRef> = pairs.iter().map(|(_, v)| *v).collect();
    Owned(unsafe { CFDictionaryCreate(null(), keys.as_ptr(), values.as_ptr(), pairs.len() as isize, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks) })
}

/// A CFString's text.
///
/// # Safety
/// `s` is null or a CFString.
pub unsafe fn string(s: CFRef) -> Option<String> {
    if s.is_null() {
        return None;
    }
    let mut buf = vec![0 as c_char; 1024];
    if unsafe { CFStringGetCString(s, buf.as_mut_ptr(), buf.len() as isize, UTF8) } == 0 {
        return None;
    }
    Some(unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned())
}

/// `object` (an NSString or NSNumber) archived the way Syphon sends it.
pub fn archive(object: *mut AnyObject) -> Option<Vec<u8>> {
    objc2::rc::autoreleasepool(|_| unsafe {
        let mut error: *mut AnyObject = null_mut();
        let data: *mut AnyObject = msg_send![class!(NSKeyedArchiver), archivedDataWithRootObject: object, requiringSecureCoding: true, error: &mut error];
        if data.is_null() {
            return None;
        }
        let bytes = CFDataGetBytePtr(data as CFRef);
        Some(std::slice::from_raw_parts(bytes, CFDataGetLength(data as CFRef) as usize).to_vec())
    })
}

/// An archived string's text, or an archived number's value as text.
///
/// # Safety
/// `data` is null or a CFData.
pub unsafe fn unarchive(data: CFRef) -> Option<String> {
    if data.is_null() {
        return None;
    }
    objc2::rc::autoreleasepool(|_| unsafe {
        let allowed = [class!(NSString) as *const _ as *const AnyObject, class!(NSNumber) as *const _ as *const AnyObject];
        let classes: *mut AnyObject = msg_send![class!(NSSet), setWithObjects: allowed.as_ptr(), count: allowed.len()];
        let mut error: *mut AnyObject = null_mut();
        let object: *mut AnyObject = msg_send![class!(NSKeyedUnarchiver), unarchivedObjectOfClasses: classes, fromData: data as *mut AnyObject, error: &mut error];
        if object.is_null() {
            return None;
        }
        let text: *mut AnyObject = msg_send![object, description];
        let utf8: *const c_char = msg_send![text, UTF8String];
        (!utf8.is_null()).then(|| CStr::from_ptr(utf8).to_string_lossy().into_owned())
    })
}

pub fn archive_string(s: &str) -> Option<Vec<u8>> {
    let s = cfstr(s);
    archive(s.0 as *mut AnyObject)
}

pub fn archive_number(n: u32) -> Option<Vec<u8>> {
    let n = cfnum(n as i64);
    archive(n.0 as *mut AnyObject)
}

/// Send `msgid` with `payload` to the port named `to`. False when the port
/// is gone.
pub fn send(to: &str, msgid: i32, payload: Option<&[u8]>) -> bool {
    let name = cfstr(to);
    let port = Owned(unsafe { CFMessagePortCreateRemote(null(), name.0) });
    if port.0.is_null() {
        return false;
    }
    let data = payload.map(|p| Owned(unsafe { CFDataCreate(null(), p.as_ptr(), p.len() as isize) }));
    let result = unsafe { CFMessagePortSendRequest(port.0, msgid, data.as_ref().map_or(null(), |d| d.0), 60.0, 0.0, null(), null_mut()) };
    result != PORT_IS_INVALID
}

