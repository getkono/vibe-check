//! Waivers: from `vibe-check.toml`, and from a commit trailer on the head.
//!
//! # Time
//!
//! A config waiver's `until` is compared with the head commit's committer
//! date, never the wall clock, so re-running last month's pull request gives
//! the result it had. [`DecisionTime`] is the only shape that date takes here,
//! and it cannot be built from the current moment. A waiver is live through the
//! whole of the UTC day it names; from the next day it is expired, ignored, and
//! reported, so the check blocks again.
//!
//! # Trailers
//!
//! `Vibe-Check-Waive: <check> (<reason>)` in the head commit's message waives
//! one check for that commit only. It has no date because it expires by
//! construction: the next commit does not carry it.

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;

use crate::catalogue::CheckDef;
use crate::config::Waiver;
use crate::result::AppliedWaiver;

/// The trailer key, matched case-insensitively.
pub const TRAILER: &str = "Vibe-Check-Waive";

/// The head commit's committer date: the clock every time-dependent decision
/// reads.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DecisionTime(Timestamp);

impl DecisionTime {
    /// Wrap a committer date. There is deliberately no `now`.
    #[must_use]
    pub const fn from_committer_date(at: Timestamp) -> Self {
        Self(at)
    }

    /// The civil date in UTC, so a runner's `TZ` cannot move an expiry.
    #[must_use]
    pub fn utc_date(self) -> Date {
        self.0.to_zoned_datetime(TimeZone::UTC).date()
    }
}

/// A waiver from a commit trailer.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TrailerWaiver {
    /// Check id or instance id.
    pub check: String,
    /// Why.
    pub reason: String,
}

/// Parse `Vibe-Check-Waive:` trailers from a commit message. Returns the
/// waivers and a description of each malformed trailer, which is ignored
/// rather than guessed at.
#[must_use]
pub fn parse_trailers(message: &str) -> (Vec<TrailerWaiver>, Vec<String>) {
    let mut waivers = Vec::new();
    let mut problems = Vec::new();
    for line in message.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case(TRAILER) {
            continue;
        }
        let value = value.trim();
        let parsed = value.split_once('(').and_then(|(check, rest)| {
            let reason = rest.strip_suffix(')')?.trim();
            let check = check.trim();
            (!check.is_empty() && !reason.is_empty() && !check.contains(char::is_whitespace)).then(
                || TrailerWaiver {
                    check: check.to_owned(),
                    reason: reason.to_owned(),
                },
            )
        });
        match parsed {
            Some(waiver) => waivers.push(waiver),
            None => problems.push(format!(
                "ignored malformed trailer `{TRAILER}: {value}`; the form is \
                 `{TRAILER}: <check> (<reason>)`"
            )),
        }
    }
    (waivers, problems)
}

/// The waivers in force for one run.
#[derive(Clone, Debug, Default)]
pub struct Waivers {
    live: Vec<(String, AppliedWaiver)>,
    /// One line per waiver that is not in force and why, for the report.
    pub notices: Vec<String>,
}

impl Waivers {
    /// Evaluate config waivers against the decision time and add trailer
    /// waivers.
    ///
    /// Without a decision time no config waiver can be shown to be live, so
    /// none is: an unknown date is not a date before the deadline.
    #[must_use]
    pub fn evaluate(
        config: &[Waiver],
        trailers: &[TrailerWaiver],
        decision: Option<DecisionTime>,
    ) -> Self {
        let mut waivers = Self::default();
        for waiver in config {
            match decision {
                Some(at) if at.utc_date() <= waiver.until => waivers.live.push((
                    waiver.check.clone(),
                    AppliedWaiver {
                        source: crate::config::FILE_NAME.to_owned(),
                        reason: waiver.reason.clone(),
                        until: Some(waiver.until.to_string()),
                    },
                )),
                Some(at) => waivers.notices.push(format!(
                    "waiver for `{}` expired on {} (head commit dated {}); it no longer applies",
                    waiver.check,
                    waiver.until,
                    at.utc_date()
                )),
                None => waivers.notices.push(format!(
                    "waiver for `{}` not applied: the head commit's date is unavailable, so \
                     its expiry cannot be checked",
                    waiver.check
                )),
            }
        }
        for trailer in trailers {
            waivers.live.push((
                trailer.check.clone(),
                AppliedWaiver {
                    source: format!("{TRAILER} trailer on the head commit"),
                    reason: trailer.reason.clone(),
                    until: None,
                },
            ));
        }
        waivers
    }

    /// The first live waiver that names this check, by id or instance id.
    #[must_use]
    pub fn for_check(&self, def: &CheckDef) -> Option<&AppliedWaiver> {
        let instance = def.instance_id();
        self.live
            .iter()
            .find(|(check, _)| *check == def.check || *check == instance)
            .map(|(_, waiver)| waiver)
    }

    /// Every live waiver's target, for validation against the plan.
    pub fn targets(&self) -> impl Iterator<Item = &str> {
        self.live.iter().map(|(check, _)| check.as_str())
    }

    /// One line per live waiver, printed whether or not it changed a result:
    /// a waiver nobody sees is a gate nobody knows is open.
    #[must_use]
    pub fn live_lines(&self) -> Vec<String> {
        self.live
            .iter()
            .map(|(check, w)| {
                format!(
                    "waiver in force for `{check}` from {}{}: {}",
                    w.source,
                    w.until
                        .as_deref()
                        .map(|u| format!(" until {u}"))
                        .unwrap_or_default(),
                    w.reason
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalogue;
    use crate::config::Config;
    use jiff::civil::date;

    fn at(s: &str) -> DecisionTime {
        DecisionTime::from_committer_date(s.parse().unwrap())
    }

    fn waiver(until: Date) -> Waiver {
        Waiver {
            check: "repo.typos".into(),
            reason: "upstream".into(),
            until,
        }
    }

    fn typos() -> CheckDef {
        catalogue::build(&Config::parse("version = 1\n").unwrap())
            .into_iter()
            .find(|d| d.check == "repo.typos")
            .unwrap()
    }

    #[test]
    fn a_waiver_is_live_through_the_whole_day_it_names() {
        let w = [waiver(date(2026, 3, 4))];
        let late = Waivers::evaluate(&w, &[], Some(at("2026-03-04T23:59:59Z")));
        assert!(late.for_check(&typos()).is_some());
        let next = Waivers::evaluate(&w, &[], Some(at("2026-03-05T00:00:00Z")));
        assert!(next.for_check(&typos()).is_none());
        assert!(next.notices[0].contains("expired"), "{:?}", next.notices);
    }

    #[test]
    fn without_a_decision_time_no_config_waiver_applies() {
        let waivers = Waivers::evaluate(&[waiver(date(2999, 1, 1))], &[], None);
        assert!(waivers.for_check(&typos()).is_none());
        assert_eq!(waivers.notices.len(), 1);
    }

    #[test]
    fn the_decision_date_is_utc_whatever_the_offset() {
        // 23:30 at UTC-05:00 is already the next day in UTC.
        let decision = DecisionTime::from_committer_date("2026-03-05T04:30:00Z".parse().unwrap());
        assert_eq!(decision.utc_date(), date(2026, 3, 5));
    }

    #[test]
    fn trailers_parse_and_malformed_ones_are_reported_not_applied() {
        let (waivers, problems) = parse_trailers(
            "fix: thing\n\nbody\n\nVibe-Check-Waive: repo.typos (vendored spelling)\n\
             vibe-check-waive: rust.deny(  advisory upstream )\n\
             Vibe-Check-Waive: rust.clippy\n\
             Vibe-Check-Waive: two words (x)\n",
        );
        assert_eq!(
            waivers,
            [
                TrailerWaiver {
                    check: "repo.typos".into(),
                    reason: "vendored spelling".into()
                },
                TrailerWaiver {
                    check: "rust.deny".into(),
                    reason: "advisory upstream".into()
                }
            ]
        );
        assert_eq!(problems.len(), 2);
    }

    #[test]
    fn a_trailer_waiver_names_its_source() {
        let (trailers, _) = parse_trailers("x\n\nVibe-Check-Waive: repo.typos (why)\n");
        let waivers = Waivers::evaluate(&[], &trailers, None);
        let applied = waivers.for_check(&typos()).unwrap();
        assert!(applied.source.contains("trailer"));
        assert_eq!(applied.until, None);
    }
}
