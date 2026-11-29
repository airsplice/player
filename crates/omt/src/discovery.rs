//! Finding OMT sources on the network by DNS-SD (`_omt._tcp`).

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use anyhow::Result;

use crate::SERVICE;

/// A source on the network: `HOSTNAME (Source)` and where it listens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub name: String,
    pub addrs: Vec<IpAddr>,
    pub port: u16,
}

impl Source {
    /// The addresses to try, IPv4 first.
    pub fn sockets(&self) -> Vec<SocketAddr> {
        let mut a: Vec<SocketAddr> = self.addrs.iter().map(|ip| SocketAddr::new(*ip, self.port)).collect();
        a.sort_by_key(|s| !s.is_ipv4());
        a
    }
}

/// Browses for sources while it lives.
pub struct Discovery {
    daemon: mdns_sd::ServiceDaemon,
    sources: Arc<Mutex<BTreeMap<String, Source>>>,
    thread: Option<JoinHandle<()>>,
}

/// `HOSTNAME (Source)` from a full DNS-SD name, unescaped.
fn instance(fullname: &str) -> String {
    let name = fullname.strip_suffix(&format!(".{SERVICE}")).unwrap_or(fullname);
    name.replace("\\.", ".").replace("\\032", " ")
}

impl Discovery {
    pub fn start() -> Result<Discovery> {
        let daemon = mdns_sd::ServiceDaemon::new()?;
        let events = daemon.browse(SERVICE)?;
        let sources = Arc::new(Mutex::new(BTreeMap::new()));
        let found = sources.clone();
        let thread = std::thread::Builder::new().name("omt-discovery".into()).spawn(move || {
            while let Ok(event) = events.recv() {
                match event {
                    mdns_sd::ServiceEvent::ServiceResolved(s) => {
                        let name = instance(s.get_fullname());
                        let addrs = s.get_addresses().iter().map(|a| a.to_ip_addr()).collect();
                        found.lock().unwrap().insert(name.clone(), Source { name, addrs, port: s.get_port() });
                    }
                    mdns_sd::ServiceEvent::ServiceRemoved(_, fullname) => {
                        found.lock().unwrap().remove(&instance(&fullname));
                    }
                    mdns_sd::ServiceEvent::SearchStopped(_) => return,
                    _ => {}
                }
            }
        })?;
        Ok(Discovery { daemon, sources, thread: Some(thread) })
    }

    /// The sources found so far, by name.
    pub fn sources(&self) -> Vec<Source> {
        self.sources.lock().unwrap().values().cloned().collect()
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        let _ = self.daemon.stop_browse(SERVICE);
        let _ = self.daemon.shutdown();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_taken_from_the_service_name() {
        assert_eq!(instance("MAC (AirSplice Player)._omt._tcp.local."), "MAC (AirSplice Player)");
        assert_eq!(instance("MAC (v1\\.2)._omt._tcp.local."), "MAC (v1.2)");
    }
}
