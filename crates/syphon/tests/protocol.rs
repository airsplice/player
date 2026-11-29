//! A Syphon client, written against the protocol, checking the Syphon
//! server: it is announced, and announced again when asked; a
//! client that joins gets the surface and then each frame; the surface is
//! global, BGRA, with the bottom row first; a new size is a new surface;
//! and stopping tells clients.
//!
//! Its own `main` (no test harness): distributed notifications arrive only
//! on the main thread's run loop, which this pumps while it waits.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    macos::run();
    println!("syphon: ok");
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use std::sync::{Arc, Mutex};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::{Duration, Instant};

    use airsplice_syphon::ffi::*;
    use airsplice_syphon::{Client, Directory, Server};

    #[derive(Debug, PartialEq)]
    enum Heard {
        Announce(String),
        Retire(String),
        Message(i32, Option<String>),
    }

    extern "C" fn heard_notification(_: CFRef, observer: *mut c_void, name: CFRef, _: CFRef, info: CFRef) {
        let tx = unsafe { &*(observer as *const Sender<Heard>) };
        let key = cfstr(UUID_KEY);
        let uuid = unsafe { string(CFDictionaryGetValue(info, key.0)) }.unwrap_or_default();
        match unsafe { string(name) }.as_deref() {
            Some(ANNOUNCE) => drop(tx.send(Heard::Announce(uuid))),
            Some(RETIRE) => drop(tx.send(Heard::Retire(uuid))),
            _ => {}
        }
    }

    extern "C" fn heard_message(_: CFRef, msgid: i32, data: CFRef, info: *mut c_void) -> CFRef {
        let tx = unsafe { &*(info as *const Sender<Heard>) };
        let _ = tx.send(Heard::Message(msgid, unsafe { unarchive(data) }));
        null()
    }

    /// Pump the main run loop until `want` is heard.
    fn until(rx: &Receiver<Heard>, what: &str, want: impl Fn(&Heard) -> bool) -> Heard {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            while let Ok(h) = rx.try_recv() {
                if want(&h) {
                    return h;
                }
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.02, 0) };
        }
    }

    /// Red over blue, top half and bottom half.
    fn red_over_blue(w: u32, h: u32) -> Vec<u8> {
        (0..h).flat_map(|y| (0..w).flat_map(move |_| if y < h / 2 { [0, 0, 255, 255] } else { [255, 0, 0, 255] })).collect()
    }

    pub fn run() {
        let (tx, rx) = channel();
        let tx: &'static Sender<Heard> = Box::leak(Box::new(tx));
        let info = tx as *const Sender<Heard> as *mut c_void;
        let name = "info.v002.Syphon.airsplice-test-client";
        unsafe {
            let center = CFNotificationCenterGetDistributedCenter();
            for n in [ANNOUNCE, RETIRE] {
                let n = cfstr(n);
                CFNotificationCenterAddObserver(center, info, heard_notification, n.0, null(), SUSPENSION_DELIVER_IMMEDIATELY);
            }
            let port_name = cfstr(name);
            let mut ctx = MessagePortContext { version: 0, info, retain: None, release: None, copy_description: None };
            let port = CFMessagePortCreateLocal(null(), port_name.0, heard_message, &mut ctx, null_mut());
            assert!(!port.is_null());
            let source = CFMessagePortCreateRunLoopSource(null(), port, 0);
            CFRunLoopAddSource(CFRunLoopGetCurrent(), source, kCFRunLoopDefaultMode);
        }

        let mut server = Server::start("Test").expect("server");
        let uuid = server.uuid().to_string();
        until(&rx, "the announce", |h| *h == Heard::Announce(uuid.clone()));
        // Announced again whenever anyone asks: clients that hear nothing
        // for 6 seconds after asking drop the server.
        let request = cfstr(ANNOUNCE_REQUEST);
        unsafe { CFNotificationCenterPostNotificationWithOptions(CFNotificationCenterGetDistributedCenter(), request.0, null(), null(), DELIVER_IMMEDIATELY_OPTION) };
        until(&rx, "the announce again", |h| *h == Heard::Announce(uuid.clone()));

        // Join as clients do, then a frame.
        assert!(send(&uuid, ADD_FOR_INFO, archive_string(name).as_deref()));
        assert!(send(&uuid, ADD_FOR_FRAMES, archive_string(name).as_deref()));
        server.publish(8, 4, &red_over_blue(8, 4));
        let Heard::Message(_, Some(id)) = until(&rx, "the surface", |h| matches!(h, Heard::Message(SURFACE_ID, _))) else { unreachable!() };
        until(&rx, "a new frame", |h| *h == Heard::Message(NEW_FRAME, None));
        let surface = Owned(unsafe { IOSurfaceLookup(id.parse().unwrap()) });
        assert!(!surface.0.is_null(), "global, so other processes find it");
        unsafe {
            assert_eq!((IOSurfaceGetWidth(surface.0), IOSurfaceGetHeight(surface.0)), (8, 4));
            IOSurfaceLock(surface.0, 1, null_mut());
            let base = IOSurfaceGetBaseAddress(surface.0);
            let stride = IOSurfaceGetBytesPerRow(surface.0);
            let first = std::slice::from_raw_parts(base, 4).to_vec();
            let last = std::slice::from_raw_parts(base.add(3 * stride), 4).to_vec();
            IOSurfaceUnlock(surface.0, 1, null_mut());
            assert_eq!(first, [255, 0, 0, 255], "the first row is the bottom: blue");
            assert_eq!(last, [0, 0, 255, 255], "the last row is the top: red");
        }
        // The same size reuses the surface; another size makes a new one,
        // announced before its frame.
        server.publish(8, 4, &red_over_blue(8, 4));
        until(&rx, "another frame", |h| *h == Heard::Message(NEW_FRAME, None));
        server.publish(16, 8, &red_over_blue(16, 8));
        let Heard::Message(_, Some(id2)) = until(&rx, "the new surface", |h| matches!(h, Heard::Message(SURFACE_ID, _))) else { unreachable!() };
        assert_ne!(id, id2);

        // The directory lists it, and a client gets its frames the right
        // way up.
        let directory = Directory::start();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !directory.servers().iter().any(|d| d.uuid == uuid && d.label() == "Test") {
            assert!(Instant::now() < deadline, "the directory never listed the server");
            unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.02, 0) };
        }
        let got = Arc::new(Mutex::new(None::<(u32, u32, Vec<u8>)>));
        let g = got.clone();
        let client = Client::connect(&uuid, move |w, h, bgra| *g.lock().unwrap() = Some((w, h, bgra.to_vec()))).expect("client");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            server.publish(16, 8, &red_over_blue(16, 8));
            if let Some((w, h, bgra)) = got.lock().unwrap().clone() {
                assert_eq!((w, h), (16, 8));
                assert_eq!(&bgra[..4], &[0, 0, 255, 255], "top row red");
                assert_eq!(&bgra[bgra.len() - 4..], &[255, 0, 0, 255], "bottom row blue");
                break;
            }
            assert!(Instant::now() < deadline, "the client got no frame");
            unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.02, 0) };
        }
        drop(client);

        // Stopping tells clients.
        drop(server);
        until(&rx, "retire to the client", |h| *h == Heard::Message(RETIRE_SERVER, None));
        until(&rx, "the retire notification", |h| *h == Heard::Retire(uuid.clone()));
        let deadline = Instant::now() + Duration::from_secs(5);
        while directory.servers().iter().any(|d| d.uuid == uuid) {
            assert!(Instant::now() < deadline, "the directory kept a retired server");
            unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.02, 0) };
        }
    }
}
