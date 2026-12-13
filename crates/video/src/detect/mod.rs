//! Noticing a game that has taken all of a screen. There is no list of games: it is the
//! window in front, if it is in full screen, is not ours and is not something dull.
//!
//! What "in front" and "in full screen" mean is the system's (`x11`, `windows`); what is
//! done with the answer (`Watch`) is the same everywhere and tried with a stand-in.

#[cfg(not(any(target_os = "linux", windows)))]
mod none;
#[cfg(windows)]
mod windows;
#[cfg(target_os = "linux")]
mod x11;

#[cfg(not(any(target_os = "linux", windows)))]
use none as sys;
#[cfg(windows)]
use windows as sys;
#[cfg(target_os = "linux")]
use x11 as sys;

use crate::error::Result;

/// Something running in full screen that looks worth showing.
#[derive(Debug, Clone, PartialEq)]
pub struct Game {
    /// Its window's title.
    pub title: String,
    /// The screen it is on, as `Source::id`.
    pub source: String,
}

/// Programs people have in full screen that are not games: browsers, players, terminals,
/// editors, and us. By the name of the program, lower case.
const NOT_GAMES: &[&str] = &[
    "tincan",
    "firefox",
    "librewolf",
    "zen",
    "chrome",
    "google-chrome",
    "chromium",
    "brave",
    "brave-browser",
    "msedge",
    "microsoft-edge",
    "opera",
    "vivaldi",
    "safari",
    "epiphany",
    "vlc",
    "mpv",
    "totem",
    "celluloid",
    "wmplayer",
    "mpc-hc64",
    "mpc-hc",
    "kodi",
    "plex",
    "code",
    "codium",
    "alacritty",
    "kitty",
    "konsole",
    "xterm",
    "gnome-terminal",
    "gnome-terminal-server",
    "wezterm",
    "foot",
    "windowsterminal",
    "explorer",
    "discord",
    "obs",
    "obs64",
    "steam",
    "steamwebhelper",
    "applicationframehost",
    "searchhost",
    "lockapp",
    "powerpnt",
    "evince",
    "okular",
    "eog",
    "nautilus",
    "dolphin",
];

/// Whether a program in full screen, by its name, is one to offer to show.
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
fn worth_showing(program: &str) -> bool {
    let program = program.trim().to_lowercase();
    let program = program.strip_suffix(".exe").unwrap_or(&program);
    !NOT_GAMES.contains(&program)
}

/// What the system can say about its windows.
pub(crate) trait Front {
    type Window: Copy;

    /// The window in front, if it fills a screen and is worth showing.
    fn in_front(&mut self) -> Option<(Self::Window, Game)>;

    /// Whether a window noticed earlier is still there.
    fn exists(&mut self, window: Self::Window) -> bool;
}

/// Once a game has been seen in front it goes on being offered while its window exists,
/// since to press the button the person has to leave it.
pub(crate) struct Watch<F: Front> {
    front: F,
    seen: Option<(F::Window, Game)>,
}

impl<F: Front> Watch<F> {
    pub fn new(front: F) -> Self {
        Self { front, seen: None }
    }

    pub fn poll(&mut self) -> Option<Game> {
        if let Some(found) = self.front.in_front() {
            self.seen = Some(found);
        } else if let Some((window, _)) = &self.seen {
            if !self.front.exists(*window) {
                self.seen = None;
            }
        }
        self.seen.as_ref().map(|(_, game)| game.clone())
    }
}

/// Watches for a game in full screen.
pub struct Detector(Watch<sys::Front>);

impl Detector {
    pub fn new() -> Result<Self> {
        Ok(Self(Watch::new(sys::Front::new()?)))
    }

    /// What there is to offer right now, if anything.
    pub fn poll(&mut self) -> Option<Game> {
        self.0.poll()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browsers_are_not_games() {
        assert!(!worth_showing("Firefox"));
        assert!(!worth_showing("chrome.exe"));
        assert!(!worth_showing("Tincan"));
        assert!(worth_showing("hades2.exe"));
        assert!(worth_showing("factorio"));
    }

    /// What is in front, and which windows there still are, as the test says.
    #[derive(Default)]
    struct Told {
        front: Option<(u32, Game)>,
        open: Vec<u32>,
    }

    impl Front for &mut Told {
        type Window = u32;

        fn in_front(&mut self) -> Option<(u32, Game)> {
            self.front.clone()
        }

        fn exists(&mut self, window: u32) -> bool {
            self.open.contains(&window)
        }
    }

    #[test]
    fn a_game_goes_on_being_offered_until_its_window_closes() {
        let game = |title: &str| Game {
            title: title.into(),
            source: "x11:DP-1".into(),
        };
        let mut told = Told::default();
        let mut watch = Watch::new(&mut told);
        // Nothing in front: nothing offered.
        assert_eq!(watch.poll(), None);
        watch.front.front = Some((7, game("Hades")));
        watch.front.open = vec![7];
        assert_eq!(watch.poll(), Some(game("Hades")));
        // The person leaves it to press the button: still offered.
        watch.front.front = None;
        assert_eq!(watch.poll(), Some(game("Hades")));
        // Another game comes to the front: that one, now.
        watch.front.front = Some((9, game("Factorio")));
        watch.front.open = vec![7, 9];
        assert_eq!(watch.poll(), Some(game("Factorio")));
        // It closes while something dull is in front: nothing.
        watch.front.front = None;
        watch.front.open = vec![7];
        assert_eq!(watch.poll(), None);
        assert_eq!(watch.poll(), None);
    }
}
