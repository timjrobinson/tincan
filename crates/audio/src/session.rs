//! The life of the sound devices over a call, as a shell needs it and nothing more: they
//! run while we are in a voice channel and are closed when we leave; changing channel,
//! muting, or picking another device never lets sound recorded or received before the
//! change through after it; and the shell hears who is speaking when that changes.
//!
//! A shell calls [`spawn`] once and feeds the [`Handle`]: `voice` whenever the core says
//! where we are, `devices` when the settings change, `packet` for every voice packet
//! received, `stop` on the way out. [`Session`] is the same thing without the thread, and
//! the devices themselves are behind [`Backend`], so all of it runs in tests with neither
//! a sound card nor a window.

use std::{
    hash::Hash,
    sync::{mpsc, Arc, Mutex, MutexGuard},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use anyhow::Result;

use crate::Mixer;

/// Which devices to use. `None` is whatever the system has as its default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Choice {
    pub input: Option<String>,
    pub output: Option<String>,
}

/// Where we are in voice. `place` is anything that differs between two channels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Voice<P> {
    pub place: P,
    pub muted: bool,
}

/// What a session tells its shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event<K> {
    /// Who is audible right now, ourselves included, in order. Sent when it changes.
    Speaking(Vec<K>),
    /// Something the person should be told about their microphone or speakers.
    Error(String),
}

/// Asked for the next stretch of mixed sound to play: it fills the whole slice.
pub type Mix = Box<dyn FnMut(&mut [f32]) + Send>;
/// Given each Opus packet from the microphone.
pub type Packets = Box<dyn FnMut(&[u8]) + Send>;
/// Given what the person should be told. Called from any thread.
pub type Errors = Arc<dyn Fn(String) + Send + Sync>;

/// Opens the microphone and speakers. The real one is `Devices` (feature `device`).
pub trait Backend: Send + 'static {
    type Sound: Sound + Send;

    /// Starts capturing and playing. A device that is missing is not an error here: it is
    /// reported through `on_error` and the other direction carries on.
    fn open(
        &mut self,
        choice: &Choice,
        muted: bool,
        mix: Mix,
        on_packet: Packets,
        on_error: Errors,
    ) -> Result<Self::Sound>;
}

/// Open devices. Dropping it closes them.
pub trait Sound {
    /// Whether the microphone has picked up speech in the last moment.
    fn speaking(&self) -> bool;
    /// While muted nothing is encoded, and what was recorded until then is thrown away.
    fn set_muted(&self, muted: bool);
    /// Throws away what is waiting to be encoded and what is waiting to be played.
    fn flush(&self);
}

struct Gate<K> {
    mixer: Mixer<K>,
    /// Shut while we are not in a voice channel: what arrives then is not kept for later.
    open: bool,
}

/// Where received voice packets go. Cheap to clone.
pub struct Inbox<K>(Arc<Mutex<Gate<K>>>);

impl<K> Clone for Inbox<K> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<K: Eq + Hash + Copy> Inbox<K> {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(Gate {
            mixer: Mixer::default(),
            open: false,
        })))
    }

    fn gate(&self) -> MutexGuard<'_, Gate<K>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes a packet from `peer`, to be played at `gain` (1.0: as sent). Dropped while we
    /// are not in a voice channel.
    pub fn packet(&self, peer: K, seq: u32, data: &[u8], gain: f32) -> Result<()> {
        let mut gate = self.gate();
        if !gate.open {
            return Ok(());
        }
        gate.mixer.push(peer, seq, data)?;
        gate.mixer.set_gain(peer, gain);
        Ok(())
    }
}

type SendPacket = Arc<dyn Fn(&[u8]) + Send + Sync>;
type Events<K> = Arc<dyn Fn(Event<K>) + Send + Sync>;

/// See the module. Not thread-safe by itself: [`spawn`] gives it a thread.
pub struct Session<K, P, B: Backend> {
    backend: B,
    inbox: Inbox<K>,
    sound: Option<B::Sound>,
    voice: Option<Voice<P>>,
    choice: Choice,
    me: K,
    speaking: Vec<K>,
    send: SendPacket,
    events: Events<K>,
}

impl<K, P, B> Session<K, P, B>
where
    K: Eq + Hash + Ord + Copy + Send + 'static,
    P: PartialEq,
    B: Backend,
{
    /// `me` is what we are called in `Event::Speaking`; `send` gets each packet from the
    /// microphone; `events` may be called from any thread.
    pub fn new(
        backend: B,
        me: K,
        choice: Choice,
        send: impl Fn(&[u8]) + Send + Sync + 'static,
        events: impl Fn(Event<K>) + Send + Sync + 'static,
    ) -> Self {
        Self {
            backend,
            inbox: Inbox::new(),
            sound: None,
            voice: None,
            choice,
            me,
            speaking: Vec::new(),
            send: Arc::new(send),
            events: Arc::new(events),
        }
    }

    pub fn inbox(&self) -> Inbox<K> {
        self.inbox.clone()
    }

    /// Whether the devices are open.
    pub fn active(&self) -> bool {
        self.sound.is_some()
    }

    fn open(&mut self) {
        let Some(voice) = &self.voice else { return };
        let inbox = self.inbox.clone();
        let send = self.send.clone();
        let events = self.events.clone();
        let opened = self.backend.open(
            &self.choice,
            voice.muted,
            Box::new(move |out| inbox.gate().mixer.mix(out)),
            Box::new(move |packet| send(packet)),
            Arc::new(move |message| events(Event::Error(message))),
        );
        match opened {
            Ok(sound) => self.sound = Some(sound),
            Err(err) => (self.events)(Event::Error(format!("Sound could not be started: {err:#}"))),
        }
    }

    /// Where the core says we are now. Safe to call with what it already knows.
    pub fn set_voice(&mut self, voice: Option<Voice<P>>) {
        let Some(voice) = voice else {
            if self.voice.take().is_none() {
                return;
            }
            // Shut first, so that nothing arriving meanwhile waits for the next call.
            {
                let mut gate = self.inbox.gate();
                gate.open = false;
                gate.mixer.clear();
            }
            // Closing the devices waits for their threads.
            self.sound = None;
            if !self.speaking.is_empty() {
                self.speaking.clear();
                (self.events)(Event::Speaking(Vec::new()));
            }
            return;
        };
        let before = self.voice.as_ref();
        let moved = before.is_none_or(|b| b.place != voice.place);
        let muted_changed = before.is_some_and(|b| b.muted != voice.muted);
        if moved {
            // Nothing said in, or to, the channel before belongs in this one.
            {
                let mut gate = self.inbox.gate();
                gate.open = true;
                gate.mixer.clear();
            }
            if let Some(sound) = &self.sound {
                sound.flush();
            }
        }
        let muted = voice.muted;
        self.voice = Some(voice);
        match &self.sound {
            // Also the way a start that failed is tried again.
            None => self.open(),
            Some(sound) if muted_changed => sound.set_muted(muted),
            Some(_) => {}
        }
    }

    /// The devices picked in Settings. Mid-call, a change starts over on the new ones.
    pub fn set_devices(&mut self, choice: Choice) {
        if choice == self.choice {
            return;
        }
        self.choice = choice;
        // Also when the devices picked before could not be opened: these may.
        if self.sound.take().is_some() || self.voice.is_some() {
            self.open();
        }
    }

    /// Looks at who is speaking and tells the shell if that changed. Call it about ten
    /// times a second while `active`; there is nothing to do otherwise.
    pub fn tick(&mut self) {
        let Some(sound) = &self.sound else { return };
        let mut now = self.inbox.gate().mixer.speaking();
        if sound.speaking() && self.voice.as_ref().is_some_and(|v| !v.muted) {
            now.push(self.me);
        }
        now.sort_unstable();
        if now != self.speaking {
            self.speaking = now.clone();
            (self.events)(Event::Speaking(now));
        }
    }
}

enum Command<P> {
    Voice(Option<Voice<P>>),
    Devices(Choice),
    Stop,
}

/// How often who is speaking is looked at during a call.
const TICK: Duration = Duration::from_millis(100);

/// A [`Session`] on a thread of its own. Outside a call the thread sleeps until told
/// something; it does not tick.
pub struct Handle<K, P> {
    tx: mpsc::Sender<Command<P>>,
    inbox: Inbox<K>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl<K: Eq + Hash + Copy, P> Handle<K, P> {
    pub fn voice(&self, voice: Option<Voice<P>>) {
        let _ = self.tx.send(Command::Voice(voice));
    }

    pub fn devices(&self, choice: Choice) {
        let _ = self.tx.send(Command::Devices(choice));
    }

    /// A voice packet from `peer`. Decoded here, on the caller's thread.
    pub fn packet(&self, peer: K, seq: u32, data: &[u8], gain: f32) -> Result<()> {
        self.inbox.packet(peer, seq, data, gain)
    }

    /// Closes the devices and waits until they are closed. Nothing works afterwards.
    pub fn stop(&self) {
        let _ = self.tx.send(Command::Stop);
        let thread = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(thread) = thread {
            let _ = thread.join();
        }
    }
}

/// Starts a session. The arguments are those of [`Session::new`].
pub fn spawn<K, P, B>(
    backend: B,
    me: K,
    choice: Choice,
    send: impl Fn(&[u8]) + Send + Sync + 'static,
    events: impl Fn(Event<K>) + Send + Sync + 'static,
) -> std::io::Result<Handle<K, P>>
where
    K: Eq + Hash + Ord + Copy + Send + 'static,
    P: PartialEq + Send + 'static,
    B: Backend,
{
    let mut session = Session::new(backend, me, choice, send, events);
    let inbox = session.inbox();
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("tincan-voice".into())
        .spawn(move || {
            let mut next = Instant::now();
            loop {
                let command = if session.active() {
                    let now = Instant::now();
                    if now >= next {
                        session.tick();
                        next = now + TICK;
                        continue;
                    }
                    match rx.recv_timeout(next - now) {
                        Ok(command) => command,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                } else {
                    match rx.recv() {
                        Ok(command) => command,
                        Err(_) => break,
                    }
                };
                match command {
                    Command::Voice(voice) => session.set_voice(voice),
                    Command::Devices(choice) => session.set_devices(choice),
                    Command::Stop => break,
                }
            }
            session.set_voice(None);
        })?;
    Ok(Handle {
        tx,
        inbox,
        thread: Mutex::new(Some(thread)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{peak, tone, Encoder, FRAME};
    use std::sync::atomic::{AtomicBool, Ordering};

    /// What the fake devices were asked to do, in order.
    type Log = Arc<Mutex<Vec<String>>>;

    #[derive(Default)]
    struct Shared {
        log: Log,
        talking: AtomicBool,
        /// The callbacks the last opened sound was given.
        wires: Mutex<Option<(Mix, Packets, Errors)>>,
        refuse: AtomicBool,
    }

    struct Fake(Arc<Shared>);
    struct FakeSound(Arc<Shared>);

    impl Backend for Fake {
        type Sound = FakeSound;

        fn open(
            &mut self,
            choice: &Choice,
            muted: bool,
            mix: Mix,
            on_packet: Packets,
            on_error: Errors,
        ) -> Result<FakeSound> {
            if self.0.refuse.load(Ordering::Relaxed) {
                anyhow::bail!("no threads left");
            }
            let on = choice.input.as_deref().unwrap_or("default");
            self.0
                .log
                .lock()
                .unwrap()
                .push(format!("open {on} muted={muted}"));
            *self.0.wires.lock().unwrap() = Some((mix, on_packet, on_error));
            Ok(FakeSound(self.0.clone()))
        }
    }

    impl Sound for FakeSound {
        fn speaking(&self) -> bool {
            self.0.talking.load(Ordering::Relaxed)
        }
        fn set_muted(&self, muted: bool) {
            self.0.log.lock().unwrap().push(format!("muted={muted}"));
        }
        fn flush(&self) {
            self.0.log.lock().unwrap().push("flush".into());
        }
    }

    impl Drop for FakeSound {
        fn drop(&mut self) {
            self.0.log.lock().unwrap().push("close".into());
        }
    }

    struct Rig {
        shared: Arc<Shared>,
        session: Session<u8, &'static str, Fake>,
        events: Arc<Mutex<Vec<Event<u8>>>>,
        sent: Arc<Mutex<Vec<Vec<u8>>>>,
    }

    fn rig() -> Rig {
        let shared = Arc::new(Shared::default());
        let events = Arc::new(Mutex::new(Vec::new()));
        let sent = Arc::new(Mutex::new(Vec::new()));
        let (e, s) = (events.clone(), sent.clone());
        let session = Session::new(
            Fake(shared.clone()),
            9,
            Choice::default(),
            move |packet: &[u8]| s.lock().unwrap().push(packet.to_vec()),
            move |event| e.lock().unwrap().push(event),
        );
        Rig {
            shared,
            session,
            events,
            sent,
        }
    }

    impl Rig {
        fn log(&self) -> Vec<String> {
            std::mem::take(&mut *self.shared.log.lock().unwrap())
        }
        fn events(&self) -> Vec<Event<u8>> {
            std::mem::take(&mut *self.events.lock().unwrap())
        }
        /// What the speakers would play next.
        fn played(&self, samples: usize) -> f32 {
            let mut out = vec![0.0; samples];
            let mut wires = self.shared.wires.lock().unwrap();
            (wires.as_mut().unwrap().0)(&mut out);
            peak(&out)
        }
        fn hear(&self, peer: u8, frames: usize) {
            let mut enc = Encoder::new().unwrap();
            let mut seq = 0;
            let inbox = self.session.inbox();
            enc.push(&tone(FRAME * frames, 0), |p, _| {
                seq += 1;
                inbox.packet(peer, seq, p, 1.0).unwrap();
            })
            .unwrap();
        }
    }

    fn at(place: &'static str, muted: bool) -> Option<Voice<&'static str>> {
        Some(Voice { place, muted })
    }

    #[test]
    fn devices_run_only_during_a_call() {
        let mut rig = rig();
        assert!(!rig.session.active());
        rig.session.tick();
        rig.session.set_voice(None);
        assert!(rig.log().is_empty());

        rig.session.set_voice(at("den", false));
        assert!(rig.session.active());
        // Told the same again, as after the shell missed events: nothing happens.
        rig.session.set_voice(at("den", false));
        assert_eq!(rig.log(), ["open default muted=false"]);

        rig.session.set_voice(None);
        assert!(!rig.session.active());
        assert_eq!(rig.log(), ["close"]);
    }

    #[test]
    fn what_arrives_outside_a_call_is_not_played_in_the_next() {
        let mut rig = rig();
        rig.hear(1, 6);
        rig.session.set_voice(at("den", false));
        assert_eq!(rig.played(FRAME * 6), 0.0);
        // During the call it is.
        rig.hear(1, 6);
        assert!(rig.played(FRAME) > 0.3);
        // What is still waiting when we leave is gone when we come back.
        rig.session.set_voice(None);
        rig.hear(1, 6);
        rig.session.set_voice(at("den", false));
        assert_eq!(rig.played(FRAME * 6), 0.0);
    }

    #[test]
    fn changing_channel_drops_what_was_waiting_both_ways() {
        let mut rig = rig();
        rig.session.set_voice(at("den", false));
        rig.hear(1, 6);
        rig.log();
        rig.session.set_voice(at("attic", false));
        assert_eq!(rig.log(), ["flush"]);
        assert_eq!(rig.played(FRAME * 6), 0.0);
        assert!(rig.session.active());
    }

    #[test]
    fn muting_reaches_the_devices() {
        let mut rig = rig();
        rig.session.set_voice(at("den", true));
        assert_eq!(rig.log(), ["open default muted=true"]);
        rig.session.set_voice(at("den", false));
        rig.session.set_voice(at("den", false));
        rig.session.set_voice(at("den", true));
        assert_eq!(rig.log(), ["muted=false", "muted=true"]);
        // Moving and unmuting at once.
        rig.session.set_voice(at("attic", false));
        assert_eq!(rig.log(), ["flush", "muted=false"]);
    }

    #[test]
    fn another_device_mid_call_starts_over_on_it() {
        let mut rig = rig();
        let usb = Choice {
            input: Some("usb".into()),
            output: None,
        };
        // Outside a call it is only remembered.
        rig.session.set_devices(usb.clone());
        assert!(rig.log().is_empty());
        rig.session.set_voice(at("den", true));
        assert_eq!(rig.log(), ["open usb muted=true"]);
        rig.session.set_devices(usb);
        assert!(rig.log().is_empty());
        rig.session.set_devices(Choice::default());
        assert_eq!(rig.log(), ["close", "open default muted=true"]);
    }

    #[test]
    fn who_is_speaking_is_told_when_it_changes() {
        let mut rig = rig();
        rig.session.set_voice(at("den", false));
        rig.session.tick();
        assert!(rig.events().is_empty());

        rig.hear(4, 3);
        rig.shared.talking.store(true, Ordering::Relaxed);
        rig.session.tick();
        rig.session.tick();
        assert_eq!(rig.events(), [Event::Speaking(vec![4, 9])]);

        // Muted, our own microphone does not count, whatever it hears.
        rig.session.set_voice(at("den", true));
        rig.session.tick();
        assert_eq!(rig.events(), [Event::Speaking(vec![4])]);

        rig.session.set_voice(None);
        assert_eq!(rig.events(), [Event::Speaking(vec![])]);
    }

    #[test]
    fn microphone_packets_and_device_errors_come_through() {
        let mut rig = rig();
        rig.session.set_voice(at("den", false));
        {
            let mut wires = rig.shared.wires.lock().unwrap();
            let (_, on_packet, on_error) = wires.as_mut().unwrap();
            on_packet(&[1, 2, 3]);
            on_error("Microphone unavailable: no microphone found".into());
        }
        assert_eq!(*rig.sent.lock().unwrap(), [vec![1, 2, 3]]);
        assert_eq!(
            rig.events(),
            [Event::Error(
                "Microphone unavailable: no microphone found".into()
            )]
        );
    }

    #[test]
    fn picking_another_device_tries_again_after_a_start_that_failed() {
        let mut rig = rig();
        rig.shared.refuse.store(true, Ordering::Relaxed);
        rig.session.set_voice(at("den", false));
        assert!(!rig.session.active());
        rig.shared.refuse.store(false, Ordering::Relaxed);
        rig.log();
        rig.session.set_devices(Choice {
            input: Some("usb".into()),
            output: None,
        });
        assert!(rig.session.active());
        assert_eq!(rig.log(), ["open usb muted=false"]);
    }

    #[test]
    fn a_start_that_fails_is_reported_and_tried_again() {
        let mut rig = rig();
        rig.shared.refuse.store(true, Ordering::Relaxed);
        rig.session.set_voice(at("den", false));
        assert!(!rig.session.active());
        assert_eq!(
            rig.events(),
            [Event::Error(
                "Sound could not be started: no threads left".into()
            )]
        );
        rig.shared.refuse.store(false, Ordering::Relaxed);
        rig.session.set_voice(at("den", false));
        assert!(rig.session.active());
    }

    #[test]
    fn the_thread_follows_commands_and_stops() {
        let shared = Arc::new(Shared::default());
        let events = Arc::new(Mutex::new(Vec::new()));
        let e = events.clone();
        let handle: Handle<u8, &'static str> = spawn(
            Fake(shared.clone()),
            9,
            Choice::default(),
            |_: &[u8]| {},
            move |event| e.lock().unwrap().push(event),
        )
        .unwrap();
        shared.talking.store(true, Ordering::Relaxed);
        handle.voice(at("den", false));
        let deadline = Instant::now() + Duration::from_secs(5);
        while events.lock().unwrap().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(*events.lock().unwrap(), [Event::Speaking(vec![9])]);
        handle.stop();
        // Stopping left the call: the devices are closed, and stopping twice is harmless.
        assert_eq!(
            *shared.log.lock().unwrap(),
            ["open default muted=false", "close"]
        );
        handle.stop();
        handle.voice(at("den", false));
        assert!(handle.packet(1, 1, &[0xf8, 0xff, 0xfe], 1.0).is_ok());
    }
}
