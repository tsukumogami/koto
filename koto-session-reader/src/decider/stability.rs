//! What a run does with a classifier use, given the user's setting.
//!
//! A template calls each use stable or experimental
//! ([`Stability`]); the user picks how far koto may go
//! ([`ClassifierSetting`]). [`use_policy`] is the one table that joins the
//! two, and [`answer_mode`] turns its answer into the mode one answer of a
//! question is evaluated in. The question arm, the checks and the fixture
//! runner all go through here.
//!
//! Pure: no I/O, no settings lookup, no environment.

use crate::template::decider::{DeciderAnswer, DeciderMode, Stability};

/// The user's `classifier.stability` after every source has had its say.
///
/// The order is how much it allows: `none < stable < experimental`, so a
/// limit is the smaller of two settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ClassifierSetting {
    /// No use is asked.
    None,
    /// Stable uses act. Experimental ones are not asked.
    Stable,
    /// Stable uses act, and experimental ones may be asked for the record.
    Experimental,
}

impl ClassifierSetting {
    /// Every accepted spelling, in the order messages list them.
    pub const NAMES: [&'static str; 3] = ["none", "stable", "experimental"];

    /// The setting when nothing sets one.
    pub const DEFAULT: ClassifierSetting = ClassifierSetting::Stable;

    /// Parse a setting. `None` for anything that is not exactly one of
    /// [`ClassifierSetting::NAMES`].
    pub fn parse(s: &str) -> Option<ClassifierSetting> {
        match s {
            "none" => Some(ClassifierSetting::None),
            "stable" => Some(ClassifierSetting::Stable),
            "experimental" => Some(ClassifierSetting::Experimental),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ClassifierSetting::None => "none",
            ClassifierSetting::Stable => "stable",
            ClassifierSetting::Experimental => "experimental",
        }
    }
}

/// What koto does with one use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UsePolicy {
    /// No request is made, and the run goes on as without a classifier.
    NotAsked,
    /// The answer is recorded and never changes what the run does.
    Record,
    /// The answer acts, within the floor and each answer's own `never`.
    Act,
}

/// What `setting` allows a use at `level`. A use whose author names no
/// level counts as experimental, so callers pass that for it.
pub fn use_policy(setting: ClassifierSetting, level: Stability) -> UsePolicy {
    match (setting, level) {
        (ClassifierSetting::None, _) => UsePolicy::NotAsked,
        (_, Stability::Stable) => UsePolicy::Act,
        (ClassifierSetting::Stable, Stability::Experimental) => UsePolicy::NotAsked,
        (ClassifierSetting::Experimental, Stability::Experimental) => UsePolicy::Record,
    }
}

/// The mode one answer of a question that names its level is evaluated in.
/// An answer marked `never` is recorded under every policy that asks, and
/// applied under none.
pub fn answer_mode(policy: UsePolicy, answer: &DeciderAnswer) -> DeciderMode {
    match policy {
        UsePolicy::NotAsked => DeciderMode::Off,
        _ if answer.is_never() => DeciderMode::Never,
        UsePolicy::Record => DeciderMode::Shadow,
        UsePolicy::Act => DeciderMode::Auto,
    }
}

/// The mode `answer`, one of a question at `level`, has where every level is
/// asked. The report judges a question by it, whatever the user's setting.
pub fn declared_mode(level: Stability, answer: &DeciderAnswer) -> DeciderMode {
    answer_mode(use_policy(ClassifierSetting::Experimental, level), answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table() {
        use ClassifierSetting as S;
        use UsePolicy as P;
        for (setting, stable, experimental) in [
            (S::None, P::NotAsked, P::NotAsked),
            (S::Stable, P::Act, P::NotAsked),
            (S::Experimental, P::Act, P::Record),
        ] {
            assert_eq!(use_policy(setting, Stability::Stable), stable);
            assert_eq!(use_policy(setting, Stability::Experimental), experimental);
        }
    }

    #[test]
    fn an_answer_marked_never_is_never_applied() {
        let answer = |never| DeciderAnswer {
            description: "d".to_string(),
            mode: None,
            threshold: 0.9,
            never,
        };
        for (policy, plain, never) in [
            (UsePolicy::NotAsked, DeciderMode::Off, DeciderMode::Off),
            (UsePolicy::Record, DeciderMode::Shadow, DeciderMode::Never),
            (UsePolicy::Act, DeciderMode::Auto, DeciderMode::Never),
        ] {
            assert_eq!(answer_mode(policy, &answer(false)), plain);
            assert_eq!(answer_mode(policy, &answer(true)), never);
        }
    }

    #[test]
    fn settings_parse_exactly_and_order_by_what_they_allow() {
        for name in ClassifierSetting::NAMES {
            assert_eq!(ClassifierSetting::parse(name).unwrap().as_str(), name);
        }
        for other in ["", "Stable", "auto", "off"] {
            assert_eq!(ClassifierSetting::parse(other), None, "{other}");
        }
        assert!(ClassifierSetting::None < ClassifierSetting::Stable);
        assert!(ClassifierSetting::Stable < ClassifierSetting::Experimental);
    }
}
