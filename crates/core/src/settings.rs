//! This device's settings, and the limits that follow from them. Nothing here is sent to
//! anyone.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::{
    event::MAX_IMAGE_BYTES,
    ids::{from_hex, to_hex},
};

/// How many people can be ignored or have a volume, and how many chatrooms muted.
const MAX_LISTED: usize = 1024;

/// What the person has chosen. The limits that follow from it are in `Policy`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(default)]
pub struct Settings {
    /// For a metered or slow connection: fewer connections, small downloads only, and only
    /// the chatroom being looked at stays connected.
    pub data_saver: bool,
    /// The largest image fetched without being asked for, in bytes. 0: none.
    pub auto_image_bytes: u32,
    /// How much room received images may take, in megabytes. The oldest go first.
    pub image_cache_mb: u32,
    /// People (hex IDs) whose messages, images and voice this device does not take.
    pub ignored: Vec<String>,
    /// Chatrooms (hex IDs) that do not show as unread.
    pub muted_rooms: Vec<String>,
    /// How loud each person (hex ID) is in voice, in percent. Absent: 100. 0: silent.
    #[cfg_attr(test, ts(type = "Record<string, number>"))]
    pub volumes: HashMap<String, u32>,
    /// Where voice is played and which microphone is used, as the shell names its sound
    /// devices. Empty: the system's default. The core only keeps these.
    pub audio_out: String,
    pub audio_in: String,
    /// How this device shows its screen: pictures are scaled down to this many lines if
    /// the screen has more (720, 1080, 1440 or 2160; 0 leaves it to the shell, which goes
    /// by whether the graphics card can encode), this many a second (30 or 60). The core
    /// only keeps these too.
    pub stream_height: u32,
    pub stream_fps: u32,
    /// Goes up with every change, so that the interface can tell an older copy from a
    /// newer one whatever order they reach it in.
    #[cfg_attr(test, ts(type = "number"))]
    pub rev: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            data_saver: false,
            auto_image_bytes: MAX_IMAGE_BYTES as u32,
            image_cache_mb: 2048,
            ignored: Vec::new(),
            muted_rooms: Vec::new(),
            volumes: HashMap::new(),
            audio_out: String::new(),
            audio_in: String::new(),
            stream_height: 0,
            stream_fps: 60,
            rev: 0,
        }
    }
}

impl Settings {
    /// What was stored, read as far as it can be: a field that no longer parses falls back
    /// to its default and the rest are kept, rather than all of them being reset.
    pub fn from_stored(bytes: &[u8], fallback: Settings) -> Settings {
        let Ok(serde_json::Value::Object(stored)) = serde_json::from_slice(bytes) else {
            tracing::warn!("the stored settings could not be read; starting from the defaults");
            return fallback;
        };
        let mut settings = fallback;
        for (field, value) in stored {
            match settings.with(&field, value) {
                Ok(next) => settings = next,
                Err(err) => tracing::warn!("ignoring the stored setting {field}: {err}"),
            }
        }
        settings.tidy();
        settings
    }

    /// These settings with one field replaced, if the field exists and the value fits it.
    pub fn with(&self, field: &str, value: serde_json::Value) -> Result<Settings, String> {
        let mut all = serde_json::to_value(self).map_err(|err| err.to_string())?;
        let fields = all.as_object_mut().ok_or("not an object")?;
        if !fields.contains_key(field) {
            return Err(format!("unknown setting: {field}"));
        }
        fields.insert(field.to_string(), value);
        serde_json::from_value(all).map_err(|err| err.to_string())
    }

    /// Brings values from outside into range. IDs are put in the one form they are
    /// compared in everywhere else (lower-case hex), and each kept once.
    pub fn tidy(&mut self) {
        self.auto_image_bytes = self.auto_image_bytes.min(MAX_IMAGE_BYTES as u32);
        self.image_cache_mb = self.image_cache_mb.clamp(50, 1024 * 1024);
        let id = |s: &str| from_hex::<32>(s).map(|bytes| to_hex(&bytes));
        for list in [&mut self.ignored, &mut self.muted_rooms] {
            let mut seen = std::collections::HashSet::new();
            *list = list
                .iter()
                .filter_map(|s| id(s))
                .filter(|s| seen.insert(s.clone()))
                .take(MAX_LISTED)
                .collect();
        }
        self.volumes = std::mem::take(&mut self.volumes)
            .into_iter()
            .filter_map(|(k, v)| Some((id(&k)?, v.min(200))))
            .filter(|(_, v)| *v != 100)
            .take(MAX_LISTED)
            .collect();
        if ![720, 1080, 1440, 2160].contains(&self.stream_height) {
            self.stream_height = 0;
        }
        if self.stream_fps != 30 {
            self.stream_fps = 60;
        }
        for device in [&mut self.audio_out, &mut self.audio_in] {
            if device.len() > 512 {
                device.clear();
            }
        }
    }
}

/// The limits in force, worked out from the settings.
#[derive(Debug, Clone, Copy)]
pub struct Policy {
    /// Images up to this size are fetched as they are posted.
    pub auto_image_bytes: u32,
    /// ...unless they were posted longer ago than this (milliseconds).
    pub auto_image_age: u64,
    /// ...or the person posting has had this many bytes fetched for them in a day.
    pub person_daily_bytes: u64,
    pub cache_bytes: u64,
    /// Connections a room tries to have, and the most it accepts. A room with fewer devices
    /// than the first is a full mesh.
    pub peers_want: usize,
    pub peers_max: usize,
    /// How often heads are compared with every peer, in dial ticks.
    pub have_ticks: u32,
    /// Images served to one peer at a time, and the bytes it may ask of us: a burst, then a
    /// steady rate.
    pub serve_parallel: usize,
    pub serve_burst: u64,
    pub serve_rate: u64,
    /// Only the chatroom in front of the person stays connected.
    pub doze: bool,
}

impl Settings {
    pub fn policy(&self) -> Policy {
        const MB: u64 = 1024 * 1024;
        const DAY: u64 = 24 * 60 * 60 * 1000;
        let cache_bytes = self.image_cache_mb as u64 * MB;
        if self.data_saver {
            Policy {
                auto_image_bytes: self.auto_image_bytes.min(256 * 1024),
                auto_image_age: 3 * DAY,
                person_daily_bytes: 10 * MB,
                cache_bytes: cache_bytes.min(500 * MB),
                peers_want: 3,
                peers_max: 5,
                have_ticks: 60,
                serve_parallel: 1,
                serve_burst: 16 * MB,
                serve_rate: 32 * 1024,
                doze: true,
            }
        } else {
            Policy {
                auto_image_bytes: self.auto_image_bytes,
                auto_image_age: 30 * DAY,
                person_daily_bytes: 100 * MB,
                cache_bytes,
                peers_want: 12,
                peers_max: 24,
                have_ticks: 12,
                serve_parallel: 2,
                serve_burst: 64 * MB,
                serve_rate: 256 * 1024,
                doze: false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_saver_tightens_the_limits() {
        let mut settings = Settings::default();
        let roomy = settings.policy();
        settings.data_saver = true;
        let tight = settings.policy();
        assert!(tight.auto_image_bytes < roomy.auto_image_bytes);
        assert!(tight.peers_want < roomy.peers_want && tight.doze && !roomy.doze);
        settings.ignored = vec!["zz".into(), "ab".repeat(32)];
        settings.volumes.insert("ab".repeat(32), 900);
        settings.tidy();
        assert_eq!(settings.ignored.len(), 1);
        assert_eq!(settings.volumes["ab".repeat(32).as_str()], 200);
    }

    #[test]
    fn ids_are_kept_in_one_form() {
        let mut settings = Settings {
            ignored: vec![
                "AB".repeat(32),
                format!(" {} ", "ab".repeat(32)),
                "cd".repeat(32),
            ],
            ..Settings::default()
        };
        settings.volumes.insert("EF".repeat(32), 50);
        settings.tidy();
        assert_eq!(settings.ignored, ["ab".repeat(32), "cd".repeat(32)]);
        assert_eq!(settings.volumes["ef".repeat(32).as_str()], 50);
    }

    #[test]
    fn one_bad_stored_field_does_not_reset_the_rest() {
        let stored = serde_json::json!({
            "data_saver": true,
            "ignored": ["ab".repeat(32)],
            "image_cache_mb": "lots",
            "gone_in_this_version": 1,
        });
        let settings = Settings::from_stored(stored.to_string().as_bytes(), Settings::default());
        assert!(settings.data_saver);
        assert_eq!(settings.ignored, ["ab".repeat(32)]);
        assert_eq!(settings.image_cache_mb, Settings::default().image_cache_mb);
        // Nothing readable at all: what a new device would start with.
        let fallback = Settings {
            data_saver: true,
            ..Settings::default()
        };
        assert!(Settings::from_stored(b"junk", fallback).data_saver);
    }
}
