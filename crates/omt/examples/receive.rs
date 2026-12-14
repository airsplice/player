//! Receives from an OMT sender and reports how its pictures arrive:
//!
//! ```sh
//! cargo run --release -p airsplice-omt --example receive -- host:6400
//! ```
//!
//! Every two seconds it prints the pictures a second, their size, and the
//! longest wait between two of them. Run it on another machine than the
//! sender's to leave the sender its processor: every picture is decoded.

use std::net::ToSocketAddrs;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use airsplice_omt::{Received, Receiver};

#[derive(Default)]
struct Tally {
    pictures: u32,
    size: (usize, usize),
    last: Option<Instant>,
    longest: Duration,
}

fn main() {
    let Some(sender) = std::env::args().nth(1) else {
        eprintln!("usage: receive host:port");
        std::process::exit(2);
    };
    let addrs: Vec<_> = sender.to_socket_addrs().expect("the sender's address").collect();
    static TALLY: Mutex<Tally> = Mutex::new(Tally { pictures: 0, size: (0, 0), last: None, longest: Duration::ZERO });
    let _receiver = Receiver::connect(addrs, false, |received| match received {
        Received::Picture { width, height, .. } => {
            let mut tally = TALLY.lock().unwrap();
            let now = Instant::now();
            if let Some(last) = tally.last.replace(now) {
                tally.longest = tally.longest.max(now - last);
            }
            tally.pictures += 1;
            tally.size = (width, height);
        }
        Received::Connected(connected) => println!("{}", if connected { "connected" } else { "not connected" }),
        Received::Sound { .. } => {}
    });
    let every = Duration::from_secs(2);
    loop {
        std::thread::sleep(every);
        let tally = {
            let mut tally = TALLY.lock().unwrap();
            // The wait carries over, so a gap across two reports is counted.
            let last = tally.last;
            std::mem::replace(&mut *tally, Tally { last, ..Tally::default() })
        };
        println!("{:5.1} pictures/s at {}x{}, longest wait {:.0} ms", tally.pictures as f64 / every.as_secs_f64(), tally.size.0, tally.size.1, tally.longest.as_secs_f64() * 1e3);
    }
}
