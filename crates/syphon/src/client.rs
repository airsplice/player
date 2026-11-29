//! The client side: the servers there are, and receiving one's frames.
//!
//! The directory listens for servers' announcements (and asks for them
//! when it starts). Distributed notifications arrive on the main thread's
//! run loop, which a GUI app runs. A client joins a server with its own
//! message port, on a thread of its own: it is told the server's surface,
//! then each new frame, which it copies out top row first.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use anyhow::{Result, bail};

use crate::ffi::*;

pub const UPDATE: &str = "info.v002.Syphon.ServerUpdate";

/// A server as it describes itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Description {
    pub uuid: String,
    pub name: String,
    pub app_name: String,
}

impl Description {
    /// How clients list it: the app, then the server's name if it has one.
    pub fn label(&self) -> String {
        match (self.app_name.is_empty(), self.name.is_empty()) {
            (_, true) => self.app_name.clone(),
            (true, false) => self.name.clone(),
            (false, false) => format!("{} - {}", self.app_name, self.name),
        }
    }
}

type Servers = Arc<Mutex<BTreeMap<String, Description>>>;

/// The servers announced, kept up to date while it lives.
pub struct Directory {
    servers: Servers,
    observer: *mut Servers,
}

unsafe impl Send for Directory {}

fn value(dict: CFRef, key: &str) -> String {
    let k = cfstr(key);
    unsafe { string(CFDictionaryGetValue(dict, k.0)) }.unwrap_or_default()
}

extern "C" fn on_notification(_: CFRef, observer: *mut c_void, name: CFRef, _: CFRef, info: CFRef) {
    if info.is_null() {
        return;
    }
    let servers = unsafe { &*(observer as *const Servers) };
    let d = Description { uuid: value(info, UUID_KEY), name: value(info, NAME_KEY), app_name: value(info, APP_NAME_KEY) };
    if d.uuid.is_empty() {
        return;
    }
    let mut list = servers.lock().unwrap();
    match unsafe { string(name) }.as_deref() {
        Some(ANNOUNCE) | Some(UPDATE) => {
            list.insert(d.uuid.clone(), d);
        }
        Some(RETIRE) => {
            list.remove(&d.uuid);
        }
        _ => {}
    }
}

impl Directory {
    pub fn start() -> Directory {
        let servers: Servers = Arc::default();
        let observer = Box::into_raw(Box::new(servers.clone()));
        unsafe {
            let center = CFNotificationCenterGetDistributedCenter();
            for n in [ANNOUNCE, UPDATE, RETIRE] {
                let n = cfstr(n);
                CFNotificationCenterAddObserver(center, observer as *const c_void, on_notification, n.0, null(), SUSPENSION_DELIVER_IMMEDIATELY);
            }
            let request = cfstr(ANNOUNCE_REQUEST);
            CFNotificationCenterPostNotificationWithOptions(center, request.0, null(), null(), DELIVER_IMMEDIATELY_OPTION);
        }
        Directory { servers, observer }
    }

    /// The servers there are, by UUID.
    pub fn servers(&self) -> Vec<Description> {
        self.servers.lock().unwrap().values().cloned().collect()
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        unsafe {
            CFNotificationCenterRemoveEveryObserver(CFNotificationCenterGetDistributedCenter(), self.observer as *const c_void);
            drop(Box::from_raw(self.observer));
        }
    }
}

/// Where a client's frames go: width, height and BGRA.
type OnFrame = Box<dyn FnMut(u32, u32, &[u8]) + Send>;

/// What a client's message port reaches.
struct State {
    surface: Option<Owned>,
    frame: Vec<u8>,
    on_frame: OnFrame,
    retired: bool,
}

extern "C" fn on_message(_: CFRef, msgid: i32, data: CFRef, info: *mut c_void) -> CFRef {
    let state = unsafe { &mut *(info as *mut State) };
    match msgid {
        SURFACE_ID => {
            let id = unsafe { unarchive(data) }.and_then(|s| s.parse::<u32>().ok());
            state.surface = id.map(|id| Owned(unsafe { IOSurfaceLookup(id) })).filter(|s| !s.0.is_null());
        }
        NEW_FRAME => {
            let Some(surface) = &state.surface else { return null() };
            unsafe {
                if IOSurfaceLock(surface.0, 1, null_mut()) != 0 {
                    return null();
                }
                let (w, h) = (IOSurfaceGetWidth(surface.0), IOSurfaceGetHeight(surface.0));
                let stride = IOSurfaceGetBytesPerRow(surface.0);
                let base = IOSurfaceGetBaseAddress(surface.0);
                let row = w * 4;
                state.frame.resize(row * h, 0);
                // The surface's first row is the bottom of the picture.
                for y in 0..h {
                    let from = std::slice::from_raw_parts(base.add((h - 1 - y) * stride), row);
                    state.frame[y * row..(y + 1) * row].copy_from_slice(from);
                }
                IOSurfaceUnlock(surface.0, 1, null_mut());
                (state.on_frame)(w as u32, h as u32, &state.frame);
            }
        }
        RETIRE_SERVER => state.retired = true,
        _ => {}
    }
    null()
}

/// Receiving one server's frames.
pub struct Client {
    server: String,
    port_name: String,
    run_loop: Arc<Mutex<Option<Owned>>>,
    thread: Option<JoinHandle<()>>,
}

impl Client {
    /// Join the server with `uuid`; each new frame (BGRA, rows packed, top
    /// first) goes to `on_frame`, from the client's thread.
    pub fn connect(uuid: &str, on_frame: impl FnMut(u32, u32, &[u8]) + Send + 'static) -> Result<Client> {
        let port_name = unsafe {
            let u = Owned(CFUUIDCreate(null()));
            let s = Owned(CFUUIDCreateString(null(), u.0));
            format!("info.v002.Syphon.{}", string(s.0).unwrap_or_default())
        };
        let run_loop = Arc::new(Mutex::new(None::<Owned>));
        let (started_tx, started_rx) = channel::<bool>();
        let (name, rl, server) = (port_name.clone(), run_loop.clone(), uuid.to_string());
        let on_frame: OnFrame = Box::new(on_frame);
        let thread = std::thread::Builder::new().name("syphon-client".into()).spawn(move || {
            let state = Box::into_raw(Box::new(State { surface: None, frame: Vec::new(), on_frame, retired: false }));
            let n = cfstr(&name);
            let mut ctx = MessagePortContext { version: 0, info: state as *mut c_void, retain: None, release: None, copy_description: None };
            let port = Owned(unsafe { CFMessagePortCreateLocal(null(), n.0, on_message, &mut ctx, null_mut()) });
            if port.0.is_null() {
                let _ = started_tx.send(false);
                drop(unsafe { Box::from_raw(state) });
                return;
            }
            unsafe {
                let source = Owned(CFMessagePortCreateRunLoopSource(null(), port.0, 0));
                let current = CFRunLoopGetCurrent();
                CFRunLoopAddSource(current, source.0, kCFRunLoopDefaultMode);
                CFRetain(current);
                *rl.lock().unwrap() = Some(Owned(current));
            }
            let joined = send(&server, ADD_FOR_INFO, archive_string(&name).as_deref()) && send(&server, ADD_FOR_FRAMES, archive_string(&name).as_deref());
            let _ = started_tx.send(joined);
            if joined {
                unsafe { CFRunLoopRun() };
            }
            unsafe { CFMessagePortInvalidate(port.0) };
            drop(port);
            drop(unsafe { Box::from_raw(state) });
        })?;
        if !started_rx.recv().unwrap_or(false) {
            let _ = thread.join();
            bail!("The Syphon server is gone");
        }
        Ok(Client { server: uuid.to_string(), port_name, run_loop, thread: Some(thread) })
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let me = archive_string(&self.port_name);
        send(&self.server, REMOVE_FOR_FRAMES, me.as_deref());
        send(&self.server, REMOVE_FOR_INFO, me.as_deref());
        if let Some(rl) = self.run_loop.lock().unwrap().as_ref() {
            unsafe { CFRunLoopStop(rl.0) };
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
