//! Reading the screen, and noticing a game that has taken all of one.

#[cfg(target_os = "linux")]
#[path = "x11.rs"]
mod sys;
#[cfg(windows)]
#[path = "windows.rs"]
mod sys;
#[cfg(not(any(target_os = "linux", windows)))]
#[path = "none.rs"]
mod sys;

pub use sys::{sources, supported, Capturer, Detector};

/// A screen that can be shown.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    /// What to open it by. Only means something on this computer, until screens change.
    pub id: String,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

/// Something running in full screen that looks worth showing.
#[derive(Debug, Clone, PartialEq)]
pub struct Game {
    /// Its window's title.
    pub title: String,
    /// The screen it is on, as `Source::id`.
    pub source: String,
}

/// One picture of the screen: four bytes a pixel in the order blue, green, red, unused, in
/// rows `stride` bytes apart.
pub struct Frame<'a> {
    pub data: &'a [u8],
    pub width: usize,
    pub height: usize,
    pub stride: usize,
}

/// Programs people have in full screen that are not games: browsers, players, terminals,
/// editors, and us. By the name of the program, lower case.
const NOT_GAMES: &[&str] = &[
    "tincan", "firefox", "librewolf", "zen", "chrome", "google-chrome", "chromium", "brave", "brave-browser",
    "msedge", "microsoft-edge", "opera", "vivaldi", "safari", "epiphany", "vlc", "mpv", "totem", "celluloid",
    "wmplayer", "mpc-hc64", "mpc-hc", "kodi", "plex", "code", "codium", "alacritty", "kitty", "konsole", "xterm",
    "gnome-terminal", "gnome-terminal-server", "wezterm", "foot", "windowsterminal", "explorer", "discord",
    "obs", "obs64", "steam", "steamwebhelper", "applicationframehost", "searchhost", "lockapp", "powerpnt",
    "evince", "okular", "eog", "nautilus", "dolphin",
];

/// Whether a program in full screen, by its name, is one to offer to show.
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
fn worth_showing(program: &str) -> bool {
    let program = program.trim().to_lowercase();
    let program = program.strip_suffix(".exe").unwrap_or(&program);
    !NOT_GAMES.contains(&program)
}

#[cfg(test)]
mod tests {
    #[test]
    fn browsers_are_not_games() {
        assert!(!super::worth_showing("Firefox"));
        assert!(!super::worth_showing("chrome.exe"));
        assert!(!super::worth_showing("Tincan"));
        assert!(super::worth_showing("hades2.exe"));
        assert!(super::worth_showing("factorio"));
    }
}
