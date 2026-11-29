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
use std::ffi::c_void;
use std::ptr::{self, null, null_mut};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use anyhow::{Result, bail};

use crate::ffi::*;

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

pub struct Server {
    shared: Arc<Shared>,
    surface: Option<(Owned, u32, u32)>,
    run_loop: Arc<Mutex<Option<Owned>>>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    /// The name clients know it by.
    pub fn uuid(&self) -> &str {
        &self.shared.uuid
    }

    /// A server listed under `app_name` in clients.
    pub fn start(app_name: &str) -> Result<Server> {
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
            (&cfstr(APP_NAME_KEY), &cfstr(app_name)),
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
            Ok(Ok(())) => Ok(Server { shared, surface: None, run_loop, thread: Some(thread) }),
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

impl Server {
    /// Publish a `w` by `h` BGRA picture (rows packed).
    pub fn publish(&mut self, w: u32, h: u32, src: &[u8]) {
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

impl Drop for Server {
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

