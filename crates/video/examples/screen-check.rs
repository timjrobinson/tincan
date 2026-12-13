//! Lists the screens, says what is in full screen, then shows the first screen to nobody
//! for three seconds and reports how it went: which encoder it got (and for a graphics
//! card passed over, why), frames and bit rate. Writes what it encoded to the file named
//! as the first argument, if there is one (any player opens it as raw H.264). After it:
//! the most lines (0 leaves it to the encoder), the frames a second, and how many
//! seconds instead of three.

use std::{
    io::Write,
    sync::{Arc, Mutex},
    time::Duration,
};

use tincan_video::{encode, sources, supported, Detector, Options, Stream};

fn main() {
    if !supported() {
        println!("Showing the screen is not supported on this system or session.");
        return;
    }
    let all = sources();
    for source in &all {
        let primary = if source.primary { " (primary)" } else { "" };
        println!(
            "{}: {} {}x{}{primary}",
            source.id, source.name, source.width, source.height
        );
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
    println!("This computer encodes with {}.", encode::describe());
    let mut args = std::env::args().skip(1);
    let mut file = args
        .next()
        .map(|path| std::fs::File::create(path).expect("create the file"));
    let max_height: u32 = args.next().and_then(|v| v.parse().ok()).unwrap_or(1440);
    let fps = args.next().and_then(|v| v.parse().ok()).unwrap_or(60);
    let seconds = args.next().and_then(|v| v.parse().ok()).unwrap_or(3);
    // Frames, key frames, bytes, and when the second and the last frame were taken.
    let totals = Arc::new(Mutex::new((0usize, 0usize, 0usize, 0u64, 0u64)));
    let stream = {
        let totals = totals.clone();
        Stream::start(
            Options {
                source: source.id.clone(),
                max_height: (max_height > 0).then_some(max_height),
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
    let stream = match stream {
        Ok(stream) => stream,
        Err(err) => {
            println!("Could not start: {err}");
            return;
        }
    };
    stream.set_viewers(1);
    std::thread::sleep(Duration::from_secs(seconds));
    // What the stream itself ended up encoding with, which a card can still change.
    let encoding = stream.encoding();
    drop(stream);
    if let Some(encoding) = encoding {
        println!("This stream was encoded by {encoding}.");
    }
    let (frames, keys, bytes, first, last) = *totals.lock().unwrap();
    let took = ((last - first) as f64 / 1e6).max(0.001);
    println!(
        "{} at up to {} lines, {fps} a second: {:.1} frames a second, {keys} key, {:.0} kbit/s",
        source.name,
        if max_height > 0 {
            max_height.to_string()
        } else {
            "its encoder's own choice of".into()
        },
        frames.saturating_sub(2) as f64 / took,
        bytes as f64 * 8.0 / 1000.0 / took,
    );
}
