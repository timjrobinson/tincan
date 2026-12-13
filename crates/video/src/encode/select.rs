//! Which graphics card's encoder this computer gets, if any. Each kind there is on this
//! system is tried, in order, the first time anything asks, and the first that works is
//! used from then on. Why each of the others was passed over is kept, for `describe` and
//! for an encoder that ends up in software to say.
//!
//! What was found stands until the program is started again, but for one case: a kind
//! that failed for a reason that may pass (`Problem::passing`: the card busy, out of
//! memory, all its encoders taken by other programs) is tried once more when something
//! asks and `AGAIN` has gone by. Asking is what a stream does as it starts, so a card
//! that was busy at the first stream is found again at a later one.

use std::{
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant},
};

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
    #[cfg(all(
        feature = "card",
        any(target_os = "linux", windows),
        target_pointer_width = "64"
    ))]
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
    /// prove itself (`probe`), and what those find is never looked into again.
    fn problem(self) -> Option<Problem> {
        match self {
            #[cfg(all(
                feature = "card",
                any(target_os = "linux", windows),
                target_pointer_width = "64"
            ))]
            Self::Nvidia => super::nvenc::problem(),
            #[cfg(all(feature = "card", target_os = "linux", target_pointer_width = "64"))]
            Self::Vaapi => super::vaapi::problem().map(Problem::lasting),
            #[cfg(all(feature = "card", windows, target_pointer_width = "64"))]
            Self::Amf => super::amf::problem().map(Problem::lasting),
            #[allow(unreachable_patterns)]
            _ => Some(Problem::lasting("not on this system")),
        }
    }

    /// An encoder of this kind for one stream.
    #[cfg_attr(
        not(all(feature = "card", target_pointer_width = "64")),
        allow(unused_variables)
    )]
    pub fn open(self, width: usize, height: usize, fps: u32) -> anyhow::Result<Box<dyn Backend>> {
        match self {
            #[cfg(all(
                feature = "card",
                any(target_os = "linux", windows),
                target_pointer_width = "64"
            ))]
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

/// How long a kind that failed for a reason that may pass is left before it is tried
/// again: trying costs what starting an encoder costs, and is in the way of a stream
/// that is starting.
const AGAIN: Duration = Duration::from_secs(60);

/// An error that may not be there the next time: an encoder puts one of these under
/// what it reports where the card was busy or full rather than missing or unfit.
#[cfg_attr(not(feature = "card"), allow(dead_code))]
#[derive(Debug)]
pub(crate) struct Passing(pub String);

impl std::fmt::Display for Passing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Passing {}

/// What keeps a kind of encoder from being used.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Problem {
    pub why: String,
    /// It may be gone later: worth another try. Otherwise the answer stands for as long
    /// as the program runs.
    pub passing: bool,
}

// No one system has every kind, and so every way of making these.
#[allow(dead_code)]
impl Problem {
    pub fn lasting(why: impl Into<String>) -> Self {
        Self {
            why: why.into(),
            passing: false,
        }
    }

    /// Passing only where the error holds a `Passing`.
    pub fn of(err: &anyhow::Error) -> Self {
        Self {
            why: format!("{err:#}"),
            passing: err.chain().any(|cause| cause.is::<Passing>()),
        }
    }
}

/// One kind as it was last tried.
struct Tried {
    card: Card,
    problem: Option<Problem>,
    at: Instant,
}

/// What has been found out so far: the kinds tried, in the order of `CANDIDATES`,
/// stopping at the first that works (the kinds after it are not tried).
struct Search {
    tried: Vec<Tried>,
}

impl Search {
    /// Tries what there is to try at `now`: every kind not tried yet, and every kind
    /// whose problem may have passed and was last tried `AGAIN` ago or more, up to the
    /// first that works. A kind that works, or whose problem lasts, is never tried again.
    fn look(
        &mut self,
        candidates: &[Card],
        now: Instant,
        try_out: &mut dyn FnMut(Card) -> Option<Problem>,
    ) {
        for (index, &card) in candidates.iter().enumerate() {
            match self.tried.get_mut(index) {
                None => {
                    let problem = try_out(card);
                    self.tried.push(Tried {
                        card,
                        problem,
                        at: now,
                    });
                }
                Some(tried) => {
                    let due = now.saturating_duration_since(tried.at) >= AGAIN;
                    if due
                        && tried
                            .problem
                            .as_ref()
                            .is_some_and(|problem| problem.passing)
                    {
                        tried.problem = try_out(card);
                        tried.at = now;
                    }
                }
            }
            if self.tried[index].problem.is_none() {
                break;
            }
        }
    }

    /// The first kind that works.
    fn card(&self) -> Option<Card> {
        self.tried
            .iter()
            .find(|tried| tried.problem.is_none())
            .map(|tried| tried.card)
    }

    /// What is wrong with each kind that is passed over: those before the one that
    /// works, or all of them.
    fn why_not(&self) -> Option<String> {
        let reasons: Vec<String> = self
            .tried
            .iter()
            .map_while(|tried| {
                Some(format!(
                    "{}: {}",
                    tried.card.name(),
                    tried.problem.as_ref()?.why
                ))
            })
            .collect();
        (!reasons.is_empty()).then(|| reasons.join("; "))
    }
}

/// What is known of this computer's encoders, brought up to date first. Whoever asks
/// while a kind is being tried waits for the answer.
fn search() -> MutexGuard<'static, Search> {
    static SEARCH: Mutex<Search> = Mutex::new(Search { tried: Vec::new() });
    // Nothing is left half done by a panic in here: an entry is written whole or not.
    let mut search = SEARCH.lock().unwrap_or_else(|e| e.into_inner());
    search.look(CANDIDATES, Instant::now(), &mut Card::problem);
    search
}

fn software_only() -> bool {
    std::env::var_os(SOFTWARE_ONLY).is_some()
}

/// The graphics card's encoder to use, if there is one that works.
pub(crate) fn card() -> Option<Card> {
    if software_only() {
        return None;
    }
    search().card()
}

/// Why pictures are encoded in software here, where that needs saying: nothing when
/// this system has no card's encoder to look for at all.
pub(crate) fn why_software() -> Option<String> {
    if software_only() {
        return Some("as asked".into());
    }
    search().why_not()
}

/// Whether pictures will be encoded by the graphics card on this computer. A card can
/// still refuse a particular stream: `Encoder::is_hardware` says what a stream got. And
/// a card that was busy when it was tried is tried again a minute or more later, so the
/// answer can turn from no to yes while the program runs (never back).
pub fn hardware() -> bool {
    card().is_some()
}

/// Which encoder this computer gets, in words, and for each graphics card's encoder
/// passed over, why.
pub fn describe() -> String {
    if software_only() {
        return "software (as asked)".into();
    }
    let search = search();
    match (search.card(), search.why_not()) {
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
        let search = search();
        for tried in &search.tried {
            match &tried.problem {
                None => println!("{}: works", tried.card.name()),
                Some(problem) => {
                    assert!(!problem.why.is_empty());
                    println!(
                        "{}: {} (passing: {})",
                        tried.card.name(),
                        problem.why,
                        problem.passing
                    );
                }
            }
        }
        let works = search.card().is_some();
        let why = search.why_not();
        drop(search);
        if software_only() {
            return;
        }
        // (A card that was busy can have been found since: never the other way round.)
        assert!(hardware() || !works);
        if !hardware() && !CANDIDATES.is_empty() {
            assert!(why.is_some());
            assert!(describe().starts_with("software ("), "{}", describe());
        }
    }

    const BOTH: &[Card] = &[Card::Nvidia, Card::Vaapi];

    fn busy() -> Option<Problem> {
        Some(Problem {
            why: "no encoder free".into(),
            passing: true,
        })
    }

    /// Looks at `after` seconds with stand-ins for the cards, and says which were tried.
    fn look(
        search: &mut Search,
        start: Instant,
        after: u64,
        mut answer: impl FnMut(Card) -> Option<Problem>,
    ) -> Vec<Card> {
        let mut asked = Vec::new();
        search.look(BOTH, start + Duration::from_secs(after), &mut |card| {
            asked.push(card);
            answer(card)
        });
        asked
    }

    /// A card that was busy is tried again, but not before a minute is up, and once it
    /// works it is the one used and nothing is tried any more. What was wrong with it
    /// is said in the meantime.
    #[test]
    fn a_card_that_was_busy_is_tried_again_later() {
        let start = Instant::now();
        let mut search = Search { tried: Vec::new() };
        let none = |card| match card {
            Card::Nvidia => busy(),
            _ => Some(Problem::lasting("no such card")),
        };
        assert_eq!(
            look(&mut search, start, 0, none),
            [Card::Nvidia, Card::Vaapi]
        );
        assert_eq!(search.card(), None);
        assert_eq!(
            search.why_not().unwrap(),
            "NVIDIA: no encoder free; VA-API: AMD or Intel: no such card"
        );
        // Asked again at once and a little later: nothing is tried.
        assert_eq!(look(&mut search, start, 0, none), []);
        assert_eq!(look(&mut search, start, 59, none), []);
        // A minute on, only the one that may have changed, and it is still busy.
        assert_eq!(look(&mut search, start, 60, none), [Card::Nvidia]);
        assert_eq!(search.card(), None);
        // The minute counts from that last try.
        assert_eq!(look(&mut search, start, 119, none), []);
        assert_eq!(look(&mut search, start, 120, |_| None), [Card::Nvidia]);
        assert_eq!(search.card(), Some(Card::Nvidia));
        assert_eq!(search.why_not(), None);
        // It works: that stands.
        assert_eq!(
            look(&mut search, start, 100_000, |_| panic!("tried again")),
            []
        );
        assert_eq!(search.card(), Some(Card::Nvidia));
    }

    /// A failure that cannot change is found out once, however long the program runs.
    #[test]
    fn a_card_that_is_not_there_is_not_looked_for_again() {
        let start = Instant::now();
        let mut search = Search { tried: Vec::new() };
        let gone = |_| Some(Problem::lasting("no such card"));
        assert_eq!(look(&mut search, start, 0, gone), BOTH);
        assert_eq!(
            look(&mut search, start, 100_000, |_| panic!("tried again")),
            []
        );
        assert_eq!(search.card(), None);
        assert!(search
            .why_not()
            .unwrap()
            .starts_with("NVIDIA: no such card; "));
    }

    /// While the first kind is busy the next one is used, without being tried twice;
    /// the first takes over when it is found to work. A kind after one that works is
    /// not tried at all.
    #[test]
    fn the_next_card_stands_in_for_one_that_is_busy() {
        let start = Instant::now();
        let mut search = Search { tried: Vec::new() };
        let second = |card| if card == Card::Nvidia { busy() } else { None };
        assert_eq!(look(&mut search, start, 0, second), BOTH);
        assert_eq!(search.card(), Some(Card::Vaapi));
        assert_eq!(search.why_not().unwrap(), "NVIDIA: no encoder free");
        assert_eq!(look(&mut search, start, 61, second), [Card::Nvidia]);
        assert_eq!(search.card(), Some(Card::Vaapi));
        assert_eq!(look(&mut search, start, 122, |_| None), [Card::Nvidia]);
        assert_eq!(search.card(), Some(Card::Nvidia));

        let mut search = Search { tried: Vec::new() };
        assert_eq!(look(&mut search, start, 0, |_| None), [Card::Nvidia]);
        assert_eq!(look(&mut search, start, 61, |_| None), []);
    }

    /// An error is one that may pass only if something in it says so.
    #[test]
    fn only_an_error_marked_as_passing_is_tried_again() {
        let plain = anyhow::anyhow!("no NVIDIA encoder on this computer");
        assert_eq!(
            Problem::of(&plain),
            Problem::lasting("no NVIDIA encoder on this computer")
        );
        let marked =
            anyhow::Error::new(Passing("out of memory".into())).context("the card would not start");
        let problem = Problem::of(&marked);
        assert!(problem.passing);
        assert_eq!(problem.why, "the card would not start: out of memory");
    }
}
