//! Lists the screens, says what is in full screen, then shows the first screen to nobody
//! for three seconds and reports how it went. Writes what it encoded to the file named as
//! the first argument, if there is one (any player opens it as raw H.264). After it: the
//! most lines, the frames a second, and how many seconds instead of three.

use std::{
    io::Write,
    sync::{Arc, Mutex},
    time::Duration,
};

use tincan_video::{codec, sources, supported, Detector, Options, Stream};

fn main() {
    if !supported() {
        println!("Showing the screen is not supported on this system or session.");
        return;
    }
    let all = sources();
    for source in &all {
        let primary = if source.primary { " (primary)" } else { "" };
        println!("{}: {} {}x{}{primary}", source.id, source.name, source.width, source.height);
    }
    match Detector::new().map(|mut detector| detector.poll()) {
        Ok(Some(game)) => println!("In full screen: {} on {}", game.title, game.source),
        Ok(None) => println!("Nothing in full screen."),
        Err(err) => println!("Cannot look for games: {err:#}"),
    }
    let Some(source) = all.iter().find(|s| s.primary).or(all.first()) else {
        println!("No screens.");
        return;
    };
    let encoder = if codec::hardware() { "the graphics card" } else { "software" };
    println!("Encoding with {encoder}.");
    let mut args = std::env::args().skip(1);
    let mut file = args.next().map(|path| std::fs::File::create(path).expect("create the file"));
    let max_height = args.next().and_then(|v| v.parse().ok()).unwrap_or(1440);
    let fps = args.next().and_then(|v| v.parse().ok()).unwrap_or(60);
    let seconds = args.next().and_then(|v| v.parse().ok()).unwrap_or(3);
    // Frames, key frames, bytes, and when the second and the last frame were taken.
    let totals = Arc::new(Mutex::new((0usize, 0usize, 0usize, 0u64, 0u64)));
    let stream = {
        let totals = totals.clone();
        Stream::start(
            Options {
                source: source.id.clone(),
                max_height,
                fps,
            },
            move |key, ts, data| {
                let mut totals = totals.lock().unwrap();
                // The encoder is made after the first picture is taken, which takes a
                // moment: the pace is counted from the second.
                if totals.0 == 1 {
                    totals.3 = ts;
                }
                totals.4 = ts;
                totals.0 += 1;
                totals.1 += key as usize;
                totals.2 += data.len();
                if let Some(file) = &mut file {
                    file.write_all(data).expect("write");
                }
            },
            |err| println!("Gave up: {err}"),
        )
    };
    stream.set_viewers(1);
    std::thread::sleep(Duration::from_secs(seconds));
    drop(stream);
    let (frames, keys, bytes, first, last) = *totals.lock().unwrap();
    let took = ((last - first) as f64 / 1e6).max(0.001);
    println!(
        "{} at up to {max_height} lines, {fps} a second: {:.1} frames a second, {keys} key, {:.0} kbit/s",
        source.name,
        frames.saturating_sub(2) as f64 / took,
        bytes as f64 * 8.0 / 1000.0 / took,
    );
}
