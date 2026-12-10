//! Opens the default microphone and speakers for three seconds and reports what came in.
//! Nothing is played back or sent anywhere.
//!
//!     cargo run -p tincan-audio --features device --example mic-check

use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use tincan_audio::{devices, Choice, Engine, Mixer};

/// `mic-check [output id] [input id]`: the IDs are the ones it lists.
fn main() {
    let list = devices();
    for (what, found) in [("output", &list.outputs), ("input", &list.inputs)] {
        for d in found {
            println!("{what}: {}  [{}]", d.name, d.id);
        }
    }
    let mut args = std::env::args().skip(1);
    let choice = Choice {
        output: args.next(),
        input: args.next(),
    };
    let packets = Arc::new(AtomicUsize::new(0));
    let bytes = Arc::new(AtomicUsize::new(0));
    let mixer: Arc<Mutex<Mixer<u8>>> = Arc::default();
    let (p, b) = (packets.clone(), bytes.clone());
    let engine = Engine::start(
        mixer,
        choice,
        move |packet| {
            p.fetch_add(1, Ordering::Relaxed);
            b.fetch_add(packet.len(), Ordering::Relaxed);
        },
        |err| eprintln!("{err}"),
    );
    let mut spoke = false;
    for _ in 0..30 {
        std::thread::sleep(Duration::from_millis(100));
        spoke |= engine.speaking();
    }
    drop(engine);
    println!(
        "{} packets, {} bytes in 3 s; speech detected: {spoke}",
        packets.load(Ordering::Relaxed),
        bytes.load(Ordering::Relaxed)
    );
}
