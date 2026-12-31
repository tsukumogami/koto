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

    /// The setting as [`ClassifierSetting::parse`] reads it.
    pub fn as_str(&self) -> &'static str {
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

/// What `setting` allows a use at `level`. A use whose author names no level
/// counts as experimental, so an older `auto` or `veto` in a template never
/// acts by itself.
pub fn use_policy(setting: ClassifierSetting, level: Option<Stability>) -> UsePolicy {
    match (setting, level.unwrap_or(Stability::Experimental)) {
        (ClassifierSetting::None, _) => UsePolicy::NotAsked,
        (_, Stability::Stable) => UsePolicy::Act,
        (ClassifierSetting::Stable, Stability::Experimental) => UsePolicy::NotAsked,
        (ClassifierSetting::Experimental, Stability::Experimental) => UsePolicy::Record,
    }
}

/// The mode one answer of a question is evaluated in. An answer marked
/// `never` is recorded under every policy that asks, and applied under none.
/// One a question without a level declares `off` stays `off`: no run asks a
/// question whose answers are all `off`, and beside other answers an `off`
/// one never counts.
pub fn answer_mode(policy: UsePolicy, answer: &DeciderAnswer) -> DeciderMode {
    match policy {
        UsePolicy::NotAsked => DeciderMode::Off,
        _ if answer.mode == Some(DeciderMode::Off) => DeciderMode::Off,
        _ if answer.is_never() => DeciderMode::Never,
        UsePolicy::Record => DeciderMode::Shadow,
        UsePolicy::Act => DeciderMode::Auto,
    }
}

/// The mode `answer`, one of a question at `level`, has where every level is
/// asked. The report judges a question by it, whatever the user's setting.
pub fn declared_mode(level: Option<Stability>, answer: &DeciderAnswer) -> DeciderMode {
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
            assert_eq!(use_policy(setting, Some(Stability::Stable)), stable);
            assert_eq!(
                use_policy(setting, Some(Stability::Experimental)),
                experimental
            );
            assert_eq!(use_policy(setting, None), experimental, "no level");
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
    fn an_answer_with_an_older_mode_never_goes_beyond_its_policy() {
        use DeciderMode as M;
        for (older, record, act) in [
            (M::Off, M::Off, M::Off),
            (M::Shadow, M::Shadow, M::Auto),
            (M::Auto, M::Shadow, M::Auto),
            (M::Never, M::Never, M::Never),
        ] {
            let answer = DeciderAnswer {
                description: "d".to_string(),
                mode: Some(older),
                threshold: 0.9,
                never: false,
            };
            assert_eq!(answer_mode(UsePolicy::NotAsked, &answer), M::Off);
            assert_eq!(answer_mode(UsePolicy::Record, &answer), record);
            assert_eq!(answer_mode(UsePolicy::Act, &answer), act);
            assert_eq!(declared_mode(None, &answer), record);
        }
    }

    #[test]
    fn settings_parse_exactly_and_order_by_what_they_allow() {
        let parsed = ClassifierSetting::NAMES.map(|name| ClassifierSetting::parse(name).unwrap());
        assert_eq!(
            parsed,
            [
                ClassifierSetting::None,
                ClassifierSetting::Stable,
                ClassifierSetting::Experimental
            ]
        );
        assert_eq!(parsed.map(|s| s.as_str()), ClassifierSetting::NAMES);
        for other in ["", "Stable", "auto", "off"] {
            assert_eq!(ClassifierSetting::parse(other), None, "{other}");
        }
        assert!(ClassifierSetting::None < ClassifierSetting::Stable);
        assert!(ClassifierSetting::Stable < ClassifierSetting::Experimental);
    }
}
