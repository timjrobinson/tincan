//! Which graphics card's encoder this computer gets, if any. Each kind there is on this
//! system is tried once, in order, the first time anything asks, and the first that
//! works is used from then on. Why each of the others was passed over is kept, for
//! `describe` and for an encoder that ends up in software to say.

use std::sync::OnceLock;

use super::Backend;

/// Set to anything, keeps the graphics card out of it: for comparing, and for a card
/// whose encoder misbehaves.
const SOFTWARE_ONLY: &str = "TINCAN_SOFTWARE_ENCODER";

// No one system has all of them.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Card {
    /// NVENC, on Linux and Windows.
    Nvidia,
    /// On Linux: Mesa's driver for AMD cards, and Intel's.
    Vaapi,
    /// On Windows: AMD's own library.
    Amf,
}

/// The kinds there are to look for on this system, best known first.
const CANDIDATES: &[Card] = &[
    #[cfg(all(feature = "card", any(target_os = "linux", windows), target_pointer_width = "64"))]
    Card::Nvidia,
    #[cfg(all(feature = "card", target_os = "linux", target_pointer_width = "64"))]
    Card::Vaapi,
    #[cfg(all(feature = "card", windows, target_pointer_width = "64"))]
    Card::Amf,
];

impl Card {
    pub fn name(self) -> &'static str {
        match self {
            Self::Nvidia => "NVIDIA",
            Self::Vaapi => "VA-API: AMD or Intel",
            Self::Amf => "AMD",
        }
    }

    /// What keeps this computer from encoding this way, if anything does. Finding out
    /// starts an encoder; for the kinds that have never run it also has that encoder
    /// prove itself (`probe`).
    fn problem(self) -> Option<String> {
        match self {
            #[cfg(all(feature = "card", any(target_os = "linux", windows), target_pointer_width = "64"))]
            Self::Nvidia => super::nvenc::problem(),
            #[cfg(all(feature = "card", target_os = "linux", target_pointer_width = "64"))]
            Self::Vaapi => super::vaapi::problem(),
            #[cfg(all(feature = "card", windows, target_pointer_width = "64"))]
            Self::Amf => super::amf::problem(),
            #[allow(unreachable_patterns)]
            _ => Some("not on this system".into()),
        }
    }

    /// An encoder of this kind for one stream.
    #[cfg_attr(not(all(feature = "card", target_pointer_width = "64")), allow(unused_variables))]
    pub fn open(self, width: usize, height: usize, fps: u32) -> anyhow::Result<Box<dyn Backend>> {
        match self {
            #[cfg(all(feature = "card", any(target_os = "linux", windows), target_pointer_width = "64"))]
            Self::Nvidia => Ok(Box::new(super::nvenc::Encoder::new(width, height, fps)?)),
            #[cfg(all(feature = "card", target_os = "linux", target_pointer_width = "64"))]
            Self::Vaapi => Ok(Box::new(super::vaapi::Encoder::new(width, height, fps)?)),
            #[cfg(all(feature = "card", windows, target_pointer_width = "64"))]
            Self::Amf => Ok(Box::new(super::amf::Encoder::new(width, height, fps)?)),
            #[allow(unreachable_patterns)]
            _ => anyhow::bail!("not on this system"),
        }
    }
}

/// Each kind tried, with what was wrong with it. Stops at the first that works: the
/// kinds after it are not in the list.
fn tried() -> &'static [(Card, Option<String>)] {
    static TRIED: OnceLock<Vec<(Card, Option<String>)>> = OnceLock::new();
    TRIED.get_or_init(|| {
        let mut tried = Vec::new();
        for &card in CANDIDATES {
            let problem = card.problem();
            let works = problem.is_none();
            tried.push((card, problem));
            if works {
                break;
            }
        }
        tried
    })
}

fn software_only() -> bool {
    std::env::var_os(SOFTWARE_ONLY).is_some()
}

/// The graphics card's encoder to use, if there is one that works.
pub(crate) fn card() -> Option<Card> {
    if software_only() {
        return None;
    }
    tried().iter().find(|(_, problem)| problem.is_none()).map(|(card, _)| *card)
}

/// Why pictures are encoded in software here, where that needs saying: nothing when
/// this system has no card's encoder to look for at all.
pub(crate) fn why_software() -> Option<String> {
    if software_only() {
        return Some("as asked".into());
    }
    let reasons: Vec<String> = tried()
        .iter()
        .filter_map(|(card, problem)| Some(format!("{}: {}", card.name(), problem.as_ref()?)))
        .collect();
    (!reasons.is_empty()).then(|| reasons.join("; "))
}

/// Whether pictures will be encoded by the graphics card on this computer. A card can
/// still refuse a particular stream: `Encoder::is_hardware` says what a stream got.
pub fn hardware() -> bool {
    card().is_some()
}

/// Which encoder this computer gets, in words, and for each graphics card's encoder
/// passed over, why.
pub fn describe() -> String {
    match (card(), why_software()) {
        (Some(card), _) => format!("the graphics card ({})", card.name()),
        (None, Some(why)) => format!("software ({why})"),
        (None, None) => "software".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Looking for a card's encoder ends in an answer either way, and a card passed over
    /// comes with its reason.
    #[test]
    fn every_card_looked_for_is_used_or_says_why_not() {
        for (card, problem) in tried() {
            match problem {
                None => println!("{}: works", card.name()),
                Some(why) => {
                    assert!(!why.is_empty());
                    println!("{}: {why}", card.name());
                }
            }
        }
        assert_eq!(hardware(), tried().iter().any(|(_, problem)| problem.is_none()) && !software_only());
        if !hardware() && !CANDIDATES.is_empty() {
            assert!(describe().starts_with("software ("), "{}", describe());
        }
    }
}
