//! Syphon: the picture shared with other apps on this Mac.
//!
//! A Syphon server written against the protocol, with no Syphon framework:
//! only the system's CoreFoundation, IOSurface and Foundation. The wire
//! protocol has not changed since 2010 (Syphon's own source, BSD licensed,
//! is the reference):
//!
//! - The server is named `info.v002.Syphon.<UUID>`. It posts the
//!   distributed notification `info.v002.Syphon.ServerAnnounce` with a
//!   description of itself, and posts it again whenever anyone posts
//!   `ServerAnnounceRequest` (a client that hears nothing for 6 seconds
//!   after a request drops the server). `ServerRetire` when it stops.
//! - It listens on a CFMessagePort with that name. A client sends its own
//!   port's name with message 0 (add me for the surface) and 1 (add me for
//!   frames), 2 and 3 to leave. The server answers on the client's port
//!   with 2 (the IOSurface ID) and 1 (a new frame), and 3 when it retires.
//!   Payloads are NSKeyedArchiver archives of an NSString or NSNumber.
//! - The picture is one global IOSurface, BGRA, written for every frame
//!   and replaced only when the size changes. Clients find it with
//!   `IOSurfaceLookup`. Its first row is the bottom of the picture, the
//!   OpenGL convention the clients follow.
//!
//! Messages to clients go from a thread per client, newest of each kind
//! only: a client that is slow to take them (the send waits) holds up
//! neither the picture nor the other clients.

use std::collections::{HashMap, VecDeque};
use std::ffi::{CStr, c_char, c_void};
use std::ptr::{self, null, null_mut};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use anyhow::{Result, bail};
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};

use super::{NAME, Picture, Sink};

pub const ANNOUNCE_REQUEST: &str = "info.v002.Syphon.ServerAnnounceRequest";
pub const ANNOUNCE: &str = "info.v002.Syphon.ServerAnnounce";
pub const RETIRE: &str = "info.v002.Syphon.ServerRetire";
pub const UUID_KEY: &str = "SyphonServerDescriptionUUIDKey";
const NAME_KEY: &str = "SyphonServerDescriptionNameKey";
const APP_NAME_KEY: &str = "SyphonServerDescriptionAppNameKey";
const VERSION_KEY: &str = "SyphonServerDescriptionDictionaryVersionKey";
const SURFACES_KEY: &str = "SyphonServerDescriptionSurfacesKey";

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
    static kCFBooleanTrue: CFRef;
    fn CFRetain(cf: CFRef) -> CFRef;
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
    fn CFUUIDCreate(alloc: CFRef) -> CFRef;
    fn CFUUIDCreateString(alloc: CFRef, uuid: CFRef) -> CFRef;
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
    static kIOSurfaceIsGlobal: CFRef;
    static kIOSurfaceWidth: CFRef;
    static kIOSurfaceHeight: CFRef;
    static kIOSurfacePixelFormat: CFRef;
    static kIOSurfaceBytesPerElement: CFRef;
    fn IOSurfaceCreate(properties: CFRef) -> CFRef;
    fn IOSurfaceGetID(s: CFRef) -> u32;
    pub fn IOSurfaceLock(s: CFRef, options: u32, seed: *mut u32) -> i32;
    pub fn IOSurfaceUnlock(s: CFRef, options: u32, seed: *mut u32) -> i32;
    pub fn IOSurfaceGetBaseAddress(s: CFRef) -> *mut u8;
    pub fn IOSurfaceGetBytesPerRow(s: CFRef) -> usize;
    pub fn IOSurfaceLookup(id: u32) -> CFRef;
    pub fn IOSurfaceGetWidth(s: CFRef) -> usize;
    pub fn IOSurfaceGetHeight(s: CFRef) -> usize;
}

const UTF8: u32 = 0x0800_0100;
const NUMBER_SINT64: isize = 4;
pub const DELIVER_IMMEDIATELY_OPTION: usize = 1;
pub const SUSPENSION_DELIVER_IMMEDIATELY: isize = 4;
const PORT_IS_INVALID: i32 = -3;
const BGRA: u32 = 0x4247_5241;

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

fn archive_number(n: u32) -> Option<Vec<u8>> {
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

/// A message to a client: its ID and payload.
type Message = (i32, Option<Vec<u8>>);

/// A client's messages, newest of each kind only, sent from its own thread;
/// and whether it is closing.
struct Outbox {
    queue: Mutex<(VecDeque<Message>, bool)>,
    ready: Condvar,
}

struct Client {
    info: bool,
    frames: bool,
    outbox: Arc<Outbox>,
    thread: Option<JoinHandle<()>>,
}

impl Client {
    fn new(name: String, shared: Arc<Mutex<Clients>>) -> Client {
        let outbox = Arc::new(Outbox { queue: Mutex::new((VecDeque::new(), false)), ready: Condvar::new() });
        let ob = outbox.clone();
        let thread = std::thread::Builder::new()
            .name("syphon-client".into())
            .spawn(move || loop {
                let next = {
                    let mut q = ob.queue.lock().unwrap();
                    while q.0.is_empty() && !q.1 {
                        q = ob.ready.wait(q).unwrap();
                    }
                    match q.0.pop_front() {
                        Some(m) => m,
                        None => return,
                    }
                };
                if !send(&name, next.0, next.1.as_deref()) {
                    // Gone: forget it (its thread ends when dropped).
                    let gone = shared.lock().unwrap().map.remove(&name);
                    if let Some(mut c) = gone {
                        c.thread = None;
                    }
                    return;
                }
            })
            .expect("starting a Syphon client thread");
        Client { info: false, frames: false, outbox, thread: Some(thread) }
    }

    fn post(&self, msgid: i32, payload: Option<Vec<u8>>) {
        let mut q = self.outbox.queue.lock().unwrap();
        q.0.retain(|(id, _)| *id != msgid);
        q.0.push_back((msgid, payload));
        self.outbox.ready.notify_one();
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.outbox.queue.lock().unwrap().1 = true;
        self.outbox.ready.notify_one();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[derive(Default)]
struct Clients {
    map: HashMap<String, Client>,
    /// The surface clients are told about, once there is one.
    surface: Option<u32>,
}

/// What the run-loop thread's callbacks reach.
struct Shared {
    uuid: String,
    description: Owned,
    clients: Arc<Mutex<Clients>>,
}

pub struct Syphon {
    shared: Arc<Shared>,
    surface: Option<(Owned, u32, u32)>,
    run_loop: Arc<Mutex<Option<Owned>>>,
    thread: Option<JoinHandle<()>>,
}

impl Syphon {
    /// The name clients know it by.
    pub fn uuid(&self) -> &str {
        &self.shared.uuid
    }

    pub fn start() -> Result<Syphon> {
        let uuid = unsafe {
            let u = Owned(CFUUIDCreate(null()));
            let s = Owned(CFUUIDCreateString(null(), u.0));
            format!("info.v002.Syphon.{}", string(s.0).unwrap_or_default())
        };
        let surfaces = {
            let kind = cfdict(&[(&cfstr("SyphonSurfaceType"), &cfstr("SyphonSurfaceTypeIOSurface"))]);
            Owned(unsafe { CFArrayCreate(null(), &kind.0, 1, &kCFTypeArrayCallBacks) })
        };
        let description = cfdict(&[
            (&cfstr(VERSION_KEY), &cfnum(0)),
            (&cfstr(NAME_KEY), &cfstr("")),
            (&cfstr(UUID_KEY), &cfstr(&uuid)),
            (&cfstr(APP_NAME_KEY), &cfstr(NAME)),
            (&cfstr(SURFACES_KEY), &surfaces),
        ]);
        let shared = Arc::new(Shared { uuid, description, clients: Arc::new(Mutex::new(Clients::default())) });
        // The run loop that receives clients' messages and announce
        // requests runs on a thread of its own.
        let run_loop = Arc::new(Mutex::new(None::<Owned>));
        let (started_tx, started_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let (sh, rl) = (shared.clone(), run_loop.clone());
        let thread = std::thread::Builder::new().name("syphon".into()).spawn(move || serve(sh, rl, started_tx))?;
        match started_rx.recv() {
            Ok(Ok(())) => Ok(Syphon { shared, surface: None, run_loop, thread: Some(thread) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                bail!(e)
            }
            Err(_) => bail!("Syphon stopped"),
        }
    }
}

/// Post one of Syphon's notifications with this server's description.
fn notify(shared: &Shared, name: &str) {
    let (name, object) = (cfstr(name), cfstr(&shared.uuid));
    unsafe { CFNotificationCenterPostNotificationWithOptions(CFNotificationCenterGetDistributedCenter(), name.0, object.0, shared.description.0, DELIVER_IMMEDIATELY_OPTION) }
}

fn serve(shared: Arc<Shared>, run_loop: Arc<Mutex<Option<Owned>>>, started: std::sync::mpsc::Sender<Result<(), String>>) {
    let info = Arc::as_ptr(&shared) as *mut c_void;
    let name = cfstr(&shared.uuid);
    let mut ctx = MessagePortContext { version: 0, info, retain: None, release: None, copy_description: None };
    let port = Owned(unsafe { CFMessagePortCreateLocal(null(), name.0, on_message, &mut ctx, null_mut()) });
    if port.0.is_null() {
        let _ = started.send(Err("Could not open Syphon's message port".into()));
        return;
    }
    let center = unsafe { CFNotificationCenterGetDistributedCenter() };
    unsafe {
        let source = Owned(CFMessagePortCreateRunLoopSource(null(), port.0, 0));
        let rl = CFRunLoopGetCurrent();
        CFRunLoopAddSource(rl, source.0, kCFRunLoopDefaultMode);
        CFRetain(rl);
        *run_loop.lock().unwrap() = Some(Owned(rl));
        // Distributed notifications arrive on the main thread's run loop
        // (the app's), whichever thread asks for them.
        let request = cfstr(ANNOUNCE_REQUEST);
        CFNotificationCenterAddObserver(center, info, on_announce_request, request.0, null(), SUSPENSION_DELIVER_IMMEDIATELY);
    }
    notify(&shared, ANNOUNCE);
    let _ = started.send(Ok(()));
    unsafe { CFRunLoopRun() };
    unsafe {
        CFNotificationCenterRemoveEveryObserver(center, info);
        CFMessagePortInvalidate(port.0);
    }
}

extern "C" fn on_announce_request(_: CFRef, observer: *mut c_void, _: CFRef, _: CFRef, _: CFRef) {
    let shared = unsafe { &*(observer as *const Shared) };
    notify(shared, ANNOUNCE);
}

extern "C" fn on_message(_: CFRef, msgid: i32, data: CFRef, info: *mut c_void) -> CFRef {
    let shared = unsafe { &*(info as *const Shared) };
    let Some(client) = (unsafe { unarchive(data) }) else { return null() };
    let mut clients = shared.clients.lock().unwrap();
    let surface = clients.surface;
    match msgid {
        ADD_FOR_INFO | ADD_FOR_FRAMES => {
            let all = shared.clients.clone();
            let c = clients.map.entry(client.clone()).or_insert_with(|| Client::new(client, all));
            if msgid == ADD_FOR_INFO {
                c.info = true;
                if let Some(id) = surface {
                    c.post(SURFACE_ID, archive_number(id));
                }
            } else {
                c.frames = true;
                if surface.is_some() {
                    c.post(NEW_FRAME, None);
                }
            }
        }
        REMOVE_FOR_INFO | REMOVE_FOR_FRAMES => {
            if let Some(c) = clients.map.get_mut(&client) {
                if msgid == REMOVE_FOR_INFO {
                    c.info = false;
                } else {
                    c.frames = false;
                }
                if !c.info && !c.frames {
                    // Dropped (its thread joined) once the lock is let go.
                    let gone = clients.map.remove(&client);
                    drop(clients);
                    drop(gone);
                    return null();
                }
            }
        }
        _ => {}
    }
    null()
}

impl Sink for Syphon {
    fn picture(&mut self, picture: &Picture) {
        let (w, h) = picture.image.size();
        let src = picture.image.bgra();
        if w == 0 || h == 0 || src.len() < w as usize * h as usize * 4 {
            return;
        }
        let mut changed = false;
        if self.surface.as_ref().is_none_or(|(_, sw, sh)| (*sw, *sh) != (w, h)) {
 let (width, height, format, bytes) = (cfnum(w as i64), cfnum(h as i64), cfnum(BGRA as i64), cfnum(4));
            // The keys and `true` are the frameworks' own constants.
            let props = unsafe {
                cfdict_raw(&[
                    (kIOSurfaceIsGlobal, kCFBooleanTrue),
                    (kIOSurfaceWidth, width.0),
                    (kIOSurfaceHeight, height.0),
                    (kIOSurfacePixelFormat, format.0),
                    (kIOSurfaceBytesPerElement, bytes.0),
                ])
            };
            let s = Owned(unsafe { IOSurfaceCreate(props.0) });
            if s.0.is_null() {
                log::warn!("Syphon: could not make a {w}x{h} surface");
                return;
            }
            self.surface = Some((s, w, h));
            changed = true;
        }
        let Some((surface, _, _)) = &self.surface else { return };
        unsafe {
            if IOSurfaceLock(surface.0, 0, null_mut()) != 0 {
                return;
            }
            let base = IOSurfaceGetBaseAddress(surface.0);
            let stride = IOSurfaceGetBytesPerRow(surface.0);
            let row = w as usize * 4;
            // First row in memory is the bottom of the picture.
            for y in 0..h as usize {
                let from = &src[(h as usize - 1 - y) * row..][..row];
                ptr::copy_nonoverlapping(from.as_ptr(), base.add(y * stride), row);
            }
            IOSurfaceUnlock(surface.0, 0, null_mut());
        }
        let id = unsafe { IOSurfaceGetID(surface.0) };
        let mut clients = self.shared.clients.lock().unwrap();
        clients.surface = Some(id);
        for c in clients.map.values() {
            if changed && c.info {
                c.post(SURFACE_ID, archive_number(id));
            }
            if c.frames {
                c.post(NEW_FRAME, None);
            }
        }
    }
}

impl Drop for Syphon {
    fn drop(&mut self) {
        let clients = std::mem::take(&mut self.shared.clients.lock().unwrap().map);
        for (name, c) in &clients {
            if c.info {
                send(name, RETIRE_SERVER, None);
            }
        }
        drop(clients);
        notify(&self.shared, RETIRE);
        if let Some(rl) = self.run_loop.lock().unwrap().as_ref() {
            unsafe { CFRunLoopStop(rl.0) };
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

