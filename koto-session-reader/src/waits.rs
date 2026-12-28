//! Declared waits: what a session is waiting on, read from its own log
//! (DESIGN-declared-waits.md, Decision 1).
//!
//! A wait is recorded as a `wait_recorded` event on the waiting session's
//! log. Ends koto or the engine knows about are `wait_ended` events with a
//! reason. An end caused by the session going back to work is never
//! written: the read derives it, reason `activity`, at the first
//! activity-class event after the record ([`is_activity`]). Deriving it
//! means no write path in koto has to remember to end a wait, and the end
//! can't disagree with the log.
//!
//! Which open needs are blocking is derived the same way, from every wait
//! the run recorded rather than the last one: a need a wait named stays
//! blocking after that wait ends ([`Marks`]).
//!
//! Everything here is a pure function of the events it is given, so the
//! read gives the same answer in koto, in a dashboard and in any other
//! reader of the store.
//!
//! A reader that can't get an answer (no such session, a log it can't
//! parse) must say so rather than print an answer-shaped document; a
//! [`WaitRead`] is only ever built from a log that was read whole.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::engine::persistence::entered_state;
use crate::engine::types::{Event, EventPayload, WAIT_ENDED, WAIT_RECORDED};

/// The version of the read's JSON shape, printed as `v`.
pub const READ_VERSION: u32 = 1;

/// The context namespace koto keeps for its own bookkeeping. A write under
/// it is not the session working, so it ends no wait.
const KOTO_CONTEXT_PREFIX: &str = "koto/";

/// What one item of a wait waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WaitItemKind {
    /// A pull request's or commit's checks.
    Checks,
    /// Other koto sessions reaching their end.
    Session,
    /// Typed needs this session raised being answered.
    Need,
    /// An event outside koto, named in one line.
    Event,
    /// A point in time.
    Time,
    /// A harness task finishing.
    Task,
    /// The owner's next instruction; alone in its wait.
    NextInstruction,
}

/// What is armed to wake the session when an item is met.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum WaitSignal {
    /// A harness background task, by its id.
    Task { id: String },
    /// A scheduled wake-up.
    Schedule,
    /// A named watcher.
    Watcher { name: String },
}

/// One item of a wait: its kind, the fields naming its target (`ref` and
/// `checks` for a `checks` item, and so on), and the signal armed for it.
///
/// The target fields are kept as given, so an item reads back exactly as it
/// was declared.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WaitItem {
    pub kind: WaitItemKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<WaitSignal>,
    #[serde(flatten)]
    pub target: serde_json::Map<String, serde_json::Value>,
}

/// Where a wait came from: declared by the agent with `koto wait set`, or
/// recorded by the engine for a template state carrying a `wait:` marker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WaitSource {
    Declared,
    State(String),
}

/// What is known to end the wait when the session goes back to work.
///
/// A reader trusts `armed` and each need's `blocking` only on a `seen` or a
/// `host` wait ([`ActivityHook::trusted`]), and treats an `unseen` wait as
/// "can't tell".
///
/// A reader must be on a release that knows `host` to trust a host wait.
/// An older one can't parse the `wait_recorded` event at all and lands it
/// in `Unknown`, so it sees no wait in effect and reads the session as
/// `none-declared`, not armed, rather than as "can't tell".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ActivityHook {
    /// The harness's tool-call hook was seen running for the session that
    /// recorded the wait, so the hook ends it when the session works.
    Seen,
    /// Nothing is known to end the wait when the session works.
    Unseen,
    /// The host program the record names in `ended_by` promised to end the
    /// wait before it sends the session back to work. It can't see a person
    /// typing into the session directly, so such a wait can read armed while
    /// the session works, until the program's next pass clears it.
    Host,
}

impl ActivityHook {
    /// Whether a reader can trust `armed` and `blocking` on a wait carrying
    /// this value: `seen` and `host` yes, `unseen` no.
    pub fn trusted(self) -> bool {
        matches!(self, ActivityHook::Seen | ActivityHook::Host)
    }
}

/// Why a wait ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WaitEndReason {
    /// A new wait was recorded while this one was in effect.
    Replaced,
    /// `koto wait clear`.
    Cleared,
    /// The session left the marked state the wait came from.
    Transition,
    /// The session reached a terminal state.
    SessionEnded,
    /// The session went back to work.
    Activity,
}

/// Whether `event` is the session working: an event a session appends to
/// its own log when it does something, which ends any wait in effect.
///
/// An allowlist, so it fails closed: a new event type ends no wait until it
/// is added here. Not activity: events others write into this log (a
/// child's completion, request-leg and audit events), reads and directive
/// deliveries (what a `koto next` that only looks writes), the wait events
/// themselves, and context writes under koto's own `koto/` namespace.
pub fn is_activity(event: &Event) -> bool {
    match &event.payload {
        EventPayload::EvidenceSubmitted { .. }
        | EventPayload::Transitioned { .. }
        | EventPayload::DirectedTransition { .. } => true,
        EventPayload::ContextAdded { key, .. } => !key.starts_with(KOTO_CONTEXT_PREFIX),
        _ => false,
    }
}

/// How a wait ended, as the read reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitEnd {
    /// The timestamp of the event that ended it: the `wait_ended` event, or
    /// the activity-class event the end was derived from.
    pub at: String,
    pub reason: WaitEndReason,
}

/// The most recent wait a session recorded, and its end if it has one.
#[derive(Debug, Clone, PartialEq)]
pub struct CurrentWait<'e> {
    /// The `wait_recorded` event's sequence number.
    pub seq: u64,
    /// The `wait_recorded` event's timestamp.
    pub recorded_at: &'e str,
    pub record: &'e crate::engine::types::WaitRecorded,
    /// `None` while the wait is in effect.
    pub ended: Option<WaitEnd>,
}

impl CurrentWait<'_> {
    /// Whether the wait is still in effect.
    pub fn in_effect(&self) -> bool {
        self.ended.is_none()
    }
}

/// The most recent wait in `events`, with its end: the first `wait_ended`
/// naming it or the first activity-class event after its record, whichever
/// comes first in the log. `None` when the session never recorded one.
pub fn current_wait(events: &[Event]) -> Option<CurrentWait<'_>> {
    let (index, event, record) = events.iter().enumerate().rev().find_map(|(i, e)| {
        if let EventPayload::WaitRecorded(r) = &e.payload {
            Some((i, e, r))
        } else {
            None
        }
    })?;
    let ended = events[index + 1..].iter().find_map(|e| match &e.payload {
        EventPayload::WaitEnded(end) if end.wait_id == record.wait_id => Some(WaitEnd {
            at: e.timestamp.clone(),
            reason: end.reason,
        }),
        _ if is_activity(e) => Some(WaitEnd {
            at: e.timestamp.clone(),
            reason: WaitEndReason::Activity,
        }),
        _ => None,
    });
    Some(CurrentWait {
        seq: event.seq,
        recorded_at: &event.timestamp,
        record,
        ended,
    })
}

/// Whether an item is met (PRD R5). `session`, `need` and `time` items read
/// `true` or `false` from koto's records and clock; every other kind, and
/// any item koto can't settle from what it can read, reads `unknown`, which
/// counts as unmet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Met {
    Yes,
    No,
    Unknown,
}

impl Serialize for Met {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Met::Yes => s.serialize_bool(true),
            Met::No => s.serialize_bool(false),
            Met::Unknown => s.serialize_str("unknown"),
        }
    }
}

/// Why the read says the session is armed or not (PRD R9). Armed reasons
/// come first, in the order that breaks a tie between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ArmedReason {
    Koto,
    Task,
    Schedule,
    Watcher,
    Owner,
    NoneDeclared,
    NoSignal,
    AllMet,
}

impl ArmedReason {
    /// Whether this reason means something is armed to wake the session.
    pub fn armed(self) -> bool {
        matches!(
            self,
            ArmedReason::Koto
                | ArmedReason::Task
                | ArmedReason::Schedule
                | ArmedReason::Watcher
                | ArmedReason::Owner
        )
    }
}

/// Why an item reads `met` as it does, when the value alone would mislead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum MetNote {
    /// A `session` item reads met because a session it names is gone from
    /// the store: koto cleans up only sessions that ended, so a session the
    /// wait named and the store no longer holds has ended.
    Gone,
}

/// One item as the read shows it: the item as declared, plus `met`, and a
/// `note` when one applies.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReadItem {
    #[serde(flatten)]
    pub item: WaitItem,
    pub met: Met,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<MetNote>,
}

/// An open typed need the read session raised, as the store reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenNeed {
    pub identity: String,
    pub need_kind: String,
}

/// One open typed need as the read shows it (PRD R12).
///
/// `blocking` is computed, never stored (PRD R10, R11): an open need blocks
/// from the wait that names it in a `need` item until the session takes
/// that back ([`Marks`]). The wait's end doesn't, `activity` included, so a
/// blocking need can stand beside a wait that is over: `blocking` says the
/// question still holds work up, `armed` whether the session is stopped now.
/// On a wait whose `activity_hook` is `unseen`, a reader treats `blocking`
/// as "can't tell" (R32), as it does `armed`. On a `seen` or `host` wait it
/// trusts `blocking` ([`ActivityHook::trusted`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReadNeed {
    pub identity: String,
    pub need_kind: String,
    pub blocking: bool,
    /// `[need <identity>]`, the string a dialog carries to say which need
    /// it asks about.
    pub dialog_tag: String,
}

/// The tag a dialog carries for need `identity`.
pub fn dialog_tag(identity: &str) -> String {
    format!("[need {identity}]")
}

/// The wait as the read shows it. It stays in the read after it ends, with
/// `ended_at` and `ended_reason` set, so a reader can tell a wait that is
/// over from one never declared.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReadWait {
    pub id: String,
    pub source: WaitSource,
    pub recorded_at: String,
    /// The harness session the wait was recorded in, `null` when koto
    /// didn't know it.
    pub harness_session: Option<String>,
    pub activity_hook: ActivityHook,
    /// The host program that promised to end the wait, set only on a
    /// `host` wait; left out of the read otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_by: Option<String>,
    pub items: Vec<ReadItem>,
    pub ended_at: Option<String>,
    pub ended_reason: Option<WaitEndReason>,
}

/// The read of one session's wait, printed by `koto wait show --format v1`.
///
/// `armed` and `reason` are at the top level so they sit in the same place
/// whether a wait exists or not. `wait` is `null` only when the session
/// never recorded one.
///
/// A reader treats a wait whose `activity_hook` is `unseen` as "can't tell"
/// for `armed`, never as a trusted armed stop. A `seen` or `host` wait's
/// `armed` is trusted ([`ActivityHook::trusted`]); a `host` wait names the
/// program it trusted in `ended_by`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WaitRead {
    pub v: u32,
    pub session: String,
    pub armed: bool,
    pub reason: ArmedReason,
    pub wait: Option<ReadWait>,
    /// Every open typed need the session raised, each marked blocking or
    /// not; empty when it raised none.
    pub needs: Vec<ReadNeed>,
    /// Set only when the caller gave dialog text ([`dialog_need`]): the
    /// identity of the blocking need whose tag the text carries, or `null`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dialog_need: Option<Option<String>>,
}

/// The need a dialog's `text` is about: the first of `needs` that is
/// blocking and whose [`dialog_tag`] appears in the text. A non-blocking
/// need's tag, or a tag of a need not in `needs` (another session's), binds
/// nothing. The text is only searched for the tags.
pub fn dialog_need(needs: &[ReadNeed], text: &str) -> Option<String> {
    needs
        .iter()
        .find(|n| n.blocking && text.contains(&n.dialog_tag))
        .map(|n| n.identity.clone())
}

/// The armed reason of a wait in effect whose items read `met` as given,
/// by PRD R9's table: the first armed reason in table order that an unmet
/// item gives, else `all-met` when every item is met, else `no-signal`.
pub fn armed_reason(items: &[ReadItem]) -> ArmedReason {
    let mut best: Option<ArmedReason> = None;
    let mut consider = |r: ArmedReason| {
        if best.is_none_or(|b| r < b) {
            best = Some(r);
        }
    };
    for read in items {
        let item = &read.item;
        if item.kind == WaitItemKind::NextInstruction {
            consider(ArmedReason::Owner);
        }
        if read.met == Met::Yes {
            continue;
        }
        match item.kind {
            // A session or need whose standing can't be read arms nothing:
            // koto can't be counted on to see it end or be answered.
            WaitItemKind::Session | WaitItemKind::Need if read.met == Met::No => {
                consider(ArmedReason::Koto)
            }
            WaitItemKind::Task => consider(ArmedReason::Task),
            _ => {}
        }
        match &item.signal {
            Some(WaitSignal::Task { .. }) => consider(ArmedReason::Task),
            Some(WaitSignal::Schedule) => consider(ArmedReason::Schedule),
            Some(WaitSignal::Watcher { .. }) => consider(ArmedReason::Watcher),
            None => {}
        }
    }
    match best {
        Some(reason) => reason,
        None if items.iter().all(|i| i.met == Met::Yes) => ArmedReason::AllMet,
        None => ArmedReason::NoSignal,
    }
}

/// Where a session a wait names stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionStanding {
    /// It reached a terminal state.
    Terminal,
    /// It is in the store and hasn't ended.
    Live,
    /// The store was read and no longer holds it. A wait only names a
    /// session that existed when it was recorded, and koto removes only
    /// sessions that ended, so a gone session has ended.
    Gone,
    /// The caller can't tell: the store couldn't be read, or it can't tell
    /// gone from unreadable.
    Unknown,
}

/// What the read asks the caller about the sessions and needs a wait names
/// and the needs the session raised. The caller implements it over its
/// store, so this crate stays read-only and the read stays a pure function
/// of the log, these answers and the time it is given.
pub trait Lookups {
    /// Where session `name` stands.
    fn session_standing(&self, name: &str) -> SessionStanding;
    /// Whether need `identity` is still open; `None` when the caller can't
    /// resolve it.
    fn need_open(&self, identity: &str) -> Option<bool>;
    /// The open typed needs the read session raised; `None` when the caller
    /// can't resolve them, which makes the read refuse ([`NeedsUnresolved`]).
    fn open_needs(&self) -> Option<Vec<OpenNeed>>;
    /// The logs of the earlier members of the read session's run, oldest
    /// first, `None` for one that can't be read. [`Lookups::open_needs`]
    /// lists needs those members raised, and their logs say which are marked
    /// blocking ([`Marks`]). A caller whose `open_needs` lists none of them
    /// has none to give, which is the default.
    fn earlier_logs(&self) -> &[Option<Vec<Event>>] {
        &[]
    }
}

/// Lookups that can't tell anything about a session or need a wait names:
/// every `session` and `need` item reads `unknown`. It reports no open
/// needs, so it suits only a read with no session behind it.
pub struct NoLookups;

impl Lookups for NoLookups {
    fn session_standing(&self, _name: &str) -> SessionStanding {
        SessionStanding::Unknown
    }
    fn need_open(&self, _identity: &str) -> Option<bool> {
        None
    }
    fn open_needs(&self) -> Option<Vec<OpenNeed>> {
        Some(Vec::new())
    }
}

/// The read couldn't list the session's open needs, or couldn't tell whether
/// one of them is blocking ([`Marks::blocking`]), so it gives no answer
/// rather than an empty `needs` or a guessed mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NeedsUnresolved;

/// Parse an RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SS[.frac](Z|+HH:MM|-HH:MM)`)
/// to milliseconds since the Unix epoch. `None` for anything else, a date
/// that doesn't exist included.
pub fn parse_rfc3339(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let num = |from: usize, len: usize| -> Option<i64> {
        let digits = b.get(from..from + len)?;
        if !digits.iter().all(u8::is_ascii_digit) {
            return None;
        }
        Some(
            digits
                .iter()
                .fold(0i64, |n, d| n * 10 + i64::from(d - b'0')),
        )
    };
    let at = |i: usize, c: u8| b.get(i) == Some(&c);
    if !(at(4, b'-')
        && at(7, b'-')
        && (at(10, b'T') || at(10, b't'))
        && at(13, b':')
        && at(16, b':'))
    {
        return None;
    }
    let (year, month, day) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    let (hour, minute, second) = (num(11, 2)?, num(14, 2)?, num(17, 2)?);
    let mut i = 19;
    let mut millis = 0i64;
    if at(i, b'.') {
        i += 1;
        let start = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == start {
            return None;
        }
        let frac = &s[start..i.min(start + 3)];
        millis = frac.parse::<i64>().ok()? * 10i64.pow(3 - frac.len() as u32);
    }
    let offset_minutes = match b.get(i) {
        Some(b'Z' | b'z') if i + 1 == b.len() => 0,
        Some(sign @ (b'+' | b'-')) if i + 6 == b.len() && at(i + 3, b':') => {
            let (h, m) = (num(i + 1, 2)?, num(i + 4, 2)?);
            if h > 23 || m > 59 {
                return None;
            }
            if *sign == b'+' {
                h * 60 + m
            } else {
                -(h * 60 + m)
            }
        }
        _ => return None,
    };
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if day < 1 || day > days_in_month || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    // Days from the civil date (Howard Hinnant's days_from_civil).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + hour * 3_600 + minute * 60 + second - offset_minutes * 60;
    Some(secs * 1_000 + millis)
}

/// `true` when every answer is `true`, `false` when any is `false`, and
/// `unknown` when none is `false` but one can't be told or there are none.
fn all_of(answers: impl Iterator<Item = Option<bool>>) -> Met {
    let mut met = Met::Yes;
    let mut any = false;
    for answer in answers {
        any = true;
        match answer {
            Some(true) => {}
            Some(false) => return Met::No,
            None => met = Met::Unknown,
        }
    }
    if any {
        met
    } else {
        Met::Unknown
    }
}

/// The strings of the array field `field` of `item`'s target; a value that
/// isn't a string reads as one that can't be told.
fn names<'i>(item: &'i WaitItem, field: &str) -> Vec<Option<&'i str>> {
    match item.target.get(field) {
        Some(serde_json::Value::Array(values)) => values.iter().map(|v| v.as_str()).collect(),
        _ => Vec::new(),
    }
}

/// Whether `item` is met, by R5: a `session` item when every session it
/// names is terminal or gone, a `need` item when every need it names is no
/// longer open, a `time` item when its `at` has passed `now_ms`. Every
/// other kind reads `unknown`.
pub fn item_met(item: &WaitItem, lookups: &dyn Lookups, now_ms: i64) -> Met {
    item_read(item, lookups, now_ms).0
}

/// [`item_met`], with the note the read shows beside it: `gone` when a
/// `session` item is met and a session it names is gone.
pub fn item_read(item: &WaitItem, lookups: &dyn Lookups, now_ms: i64) -> (Met, Option<MetNote>) {
    match item.kind {
        WaitItemKind::Session => session_item_read(item, lookups),
        WaitItemKind::Need => (
            all_of(
                names(item, "needs")
                    .into_iter()
                    .map(|n| n.and_then(|n| lookups.need_open(n)).map(|open| !open)),
            ),
            None,
        ),
        WaitItemKind::Time => match item
            .target
            .get("at")
            .and_then(|v| v.as_str())
            .and_then(parse_rfc3339)
        {
            Some(at) if at <= now_ms => (Met::Yes, None),
            Some(_) => (Met::No, None),
            None => (Met::Unknown, None),
        },
        _ => (Met::Unknown, None),
    }
}

/// A `session` item's `met` and note: met when every named session is
/// terminal or gone, noted `gone` when one of them is gone.
fn session_item_read(item: &WaitItem, lookups: &dyn Lookups) -> (Met, Option<MetNote>) {
    let standings: Vec<SessionStanding> = names(item, "sessions")
        .into_iter()
        .map(|n| n.map_or(SessionStanding::Unknown, |n| lookups.session_standing(n)))
        .collect();
    let met = all_of(standings.iter().map(|s| match s {
        SessionStanding::Terminal | SessionStanding::Gone => Some(true),
        SessionStanding::Live => Some(false),
        SessionStanding::Unknown => None,
    }));
    let gone = met == Met::Yes && standings.contains(&SessionStanding::Gone);
    (met, gone.then_some(MetNote::Gone))
}

/// The identities the `need` items among `items` name.
pub fn named_needs(items: &[WaitItem]) -> Vec<&str> {
    items
        .iter()
        .filter(|it| it.kind == WaitItemKind::Need)
        .flat_map(|it| names(it, "needs"))
        .flatten()
        .collect()
}

/// The needs one source of waits named, as far as the log tells.
#[derive(Debug, Clone, Default)]
struct Naming {
    /// Each need named, and whether that surely still holds: `false` once
    /// something this build can't read may have taken it back.
    needs: BTreeMap<String, bool>,
    /// It may name needs beyond the ones listed.
    incomplete: bool,
}

impl Naming {
    /// Add what `items` name; `None` stands for items that can't be read.
    fn add(&mut self, items: Option<&[WaitItem]>) {
        match items {
            Some(items) => self.needs.extend(
                named_needs(items)
                    .into_iter()
                    .map(|n| (n.to_string(), true)),
            ),
            None => self.incomplete = true,
        }
    }

    fn of(items: Option<&[WaitItem]>) -> Self {
        let mut naming = Naming::default();
        naming.add(items);
        naming
    }

    /// What is named so far may have been taken back.
    fn doubt(&mut self) {
        self.needs.values_mut().for_each(|sure| *sure = false);
    }

    /// Whether nothing is named here, and that is known.
    fn is_empty(&self) -> bool {
        self.needs.is_empty() && !self.incomplete
    }

    /// Whether `identity` is named here; `None` when that can't be told.
    fn names(&self, identity: &str) -> Option<bool> {
        match self.needs.get(identity) {
            Some(sure) => sure.then_some(true),
            None => (!self.incomplete).then_some(false),
        }
    }
}

/// Which needs a run's logs mark as blocking, replayed from its wait events
/// and state changes ([`Marks::replay`]).
///
/// A need a wait names is marked until the session itself takes that back,
/// not until the wait ends: a wait ends at the next call anyone makes in the
/// session, and the question is still open then. What takes a mark back:
///
/// - the session's own declared wait that doesn't name the need;
/// - `koto wait clear` on the wait recorded last, when that is the session's
///   own, except for a need a host program's wait named. A clear naming an
///   older wait was written while another command recorded a newer one, and
///   says nothing about what that one named;
/// - leaving the state whose marker named it, for that naming only. This is
///   read from the state change, not from `wait_ended{transition}`: evidence
///   ends the state's wait before the change does, and then no such end is
///   written. A state's transition to itself is no leaving.
///
/// While the session stays in a state, the state's wait recorded again only
/// adds to what its marker named there: the marker may come to name another
/// need, and the first is still open. After a clear or an own declared wait
/// the next such wait starts anew.
///
/// Every other end (`activity`, `replaced`, `transition`, `session-ended`)
/// leaves the marks alone, and so does everything a host program does: it
/// clears its wait only to send the session back to work, which answers no
/// question. A wait is the session's own when its `activity_hook` is `seen`
/// or `unseen` ([`own_wait`]). A `wait_ended` names nobody, so a clear counts
/// as the act of whoever recorded the wait it ends.
///
/// A wait event this build can't parse, as a later koto may write, is read
/// field by field. Where the part that would settle a mark can't be read, or
/// a whole log can't, [`Marks::blocking`] is `None` until the session's next
/// own declared wait.
#[derive(Debug, Clone, Default)]
pub struct Marks {
    /// Named by the session's own last declared wait.
    declared: Naming,
    /// Named by a host program's waits since then.
    host: Naming,
    /// The marked state whose wait was recorded last, and what it named,
    /// while the session is still in that state.
    state: Option<(String, Naming)>,
    /// The id of the last wait recorded, when its record gives one.
    last: Option<String>,
    /// Whether that wait is known to be the session's own, declared or from
    /// a state.
    last_own: bool,
}

/// Whether a wait carrying `hook` is the session's own rather than a host
/// program's. A record without the field, or with a value this build doesn't
/// know, isn't known to be the session's, so it takes no mark back. A host
/// program that records its wait without naming itself reads `unseen`, as a
/// session with no anchor does, and counts as the session.
fn own_wait(hook: Option<ActivityHook>) -> bool {
    matches!(hook, Some(ActivityHook::Seen | ActivityHook::Unseen))
}

impl Marks {
    /// The marks after the logs of a run's members, oldest first; `None`
    /// stands for a log that can't be read. A state's marker counts only in
    /// the log it was recorded in, since the next member starts anew.
    pub fn replay<'e>(logs: impl IntoIterator<Item = Option<&'e [Event]>>) -> Self {
        let mut marks = Marks::default();
        for log in logs {
            marks.state = None;
            match log {
                Some(events) => events.iter().for_each(|e| marks.apply(e)),
                None => {
                    marks.declared.doubt();
                    marks.host.doubt();
                    marks.host.add(None);
                    marks.last = None;
                    marks.last_own = false;
                }
            }
        }
        marks
    }

    fn apply(&mut self, event: &Event) {
        match &event.payload {
            EventPayload::WaitRecorded(r) => self.recorded(
                Some(&r.wait_id),
                Some(&r.source),
                Some(r.activity_hook),
                Some(&r.items),
            ),
            EventPayload::WaitEnded(end) if end.reason == WaitEndReason::Cleared => {
                match self.ends_own_last(Some(&end.wait_id)) {
                    Some(true) => {
                        self.declared = Naming::default();
                        self.state = None;
                    }
                    Some(false) => {}
                    None => self.doubt_own(),
                }
            }
            EventPayload::Unknown {
                type_name,
                raw_payload,
            } if type_name == WAIT_RECORDED => {
                let source = field::<WaitSource>(raw_payload, "source");
                let items = field::<Vec<WaitItem>>(raw_payload, "items");
                self.recorded(
                    raw_payload.get("wait_id").and_then(|v| v.as_str()),
                    source.as_ref(),
                    field(raw_payload, "activity_hook"),
                    items.as_deref(),
                );
            }
            EventPayload::Unknown {
                type_name,
                raw_payload,
            } if type_name == WAIT_ENDED => {
                // It may be a clear, so it may take back what one would.
                let id = raw_payload.get("wait_id").and_then(|v| v.as_str());
                if self.ends_own_last(id) != Some(false) {
                    self.doubt_own();
                }
            }
            payload => {
                if let Some(to) = entered_state(payload) {
                    if self.state.as_ref().is_some_and(|(state, _)| state != to) {
                        self.state = None;
                    }
                }
            }
        }
    }

    /// Whether an end naming wait `id` ends the wait recorded last, and that
    /// one is the session's own. `None` when it is, but its id or `id` can't
    /// be read.
    fn ends_own_last(&self, id: Option<&str>) -> Option<bool> {
        if !self.last_own {
            return Some(false);
        }
        Some(self.last.as_deref()? == id?)
    }

    /// What the session's own waits named may have been taken back.
    fn doubt_own(&mut self) {
        self.declared.doubt();
        if let Some((_, naming)) = &mut self.state {
            naming.doubt();
        }
    }

    /// A recorded wait, each part `None` when it can't be read.
    fn recorded(
        &mut self,
        id: Option<&str>,
        source: Option<&WaitSource>,
        hook: Option<ActivityHook>,
        items: Option<&[WaitItem]>,
    ) {
        let own = own_wait(hook);
        self.last = id.map(str::to_string);
        self.last_own = own;
        match source {
            Some(WaitSource::State(state)) => match &mut self.state {
                // A tick that stays records the wait again, and by then the
                // marker may name something else.
                Some((marked, naming)) if marked == state => naming.add(items),
                _ => self.state = Some((state.clone(), Naming::of(items))),
            },
            Some(WaitSource::Declared) if own => {
                self.declared = Naming::of(items);
                self.host = Naming::default();
                self.state = None;
            }
            _ => {
                if own {
                    // From a source this build doesn't know: it may take
                    // back what was named before, as a declared wait does.
                    self.doubt_own();
                    self.host.doubt();
                }
                self.host.add(items);
            }
        }
    }

    /// Whether need `identity` is marked; `None` when an event or a log that
    /// can't be read decides it.
    pub fn blocking(&self, identity: &str) -> Option<bool> {
        let state = self.state.as_ref().map(|(_, naming)| naming);
        let mut told = Some(false);
        for naming in [&self.declared, &self.host].into_iter().chain(state) {
            match naming.names(identity) {
                Some(true) => return Some(true),
                Some(false) => {}
                None => told = None,
            }
        }
        told
    }

    /// The id of the last recorded wait when a clear of it takes a mark
    /// back: it is the session's own, and a wait of the session's own named
    /// a need. For `koto wait clear` once that wait is over.
    pub fn clearable(&self) -> Option<&str> {
        let named =
            !self.declared.is_empty() || self.state.as_ref().is_some_and(|(_, n)| !n.is_empty());
        self.last.as_deref().filter(|_| named && self.last_own)
    }
}

/// Field `name` of a wait event's raw payload, `None` when it is missing or
/// holds what this build doesn't know.
fn field<T: serde::de::DeserializeOwned>(raw: &serde_json::Value, name: &str) -> Option<T> {
    raw.get(name)
        .and_then(|v| serde_json::from_value(v.clone()).ok())
}

/// `open`, each marked blocking or not by `marks`. Refuses when a mark can't
/// be told: `false` would be a guess.
pub fn mark_needs(marks: &Marks, open: Vec<OpenNeed>) -> Result<Vec<ReadNeed>, NeedsUnresolved> {
    open.into_iter()
        .map(|n| {
            Ok(ReadNeed {
                blocking: marks.blocking(&n.identity).ok_or(NeedsUnresolved)?,
                dialog_tag: dialog_tag(&n.identity),
                identity: n.identity,
                need_kind: n.need_kind,
            })
        })
        .collect()
}

/// The marks of the run `events` is the newest log of, the earlier members'
/// logs from `lookups`.
pub fn run_marks(events: &[Event], lookups: &dyn Lookups) -> Marks {
    let earlier = lookups.earlier_logs().iter().map(|log| log.as_deref());
    Marks::replay(earlier.chain(std::iter::once(Some(events))))
}

/// `now` as milliseconds since the Unix epoch; a time before it reads as
/// the epoch.
fn millis_since_epoch(now: std::time::SystemTime) -> i64 {
    now.duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// The `activity_hook` and `ended_by` the read reports for `record`. A
/// `host` wait counts only with a program named to end it, so one recorded
/// with no `ended_by` (koto never writes one) reads `unseen`. `ended_by` is
/// reported only on a `host` wait.
fn attested(record: &crate::engine::types::WaitRecorded) -> (ActivityHook, Option<String>) {
    match (record.activity_hook, &record.ended_by) {
        (ActivityHook::Host, Some(by)) if !by.is_empty() => (ActivityHook::Host, Some(by.clone())),
        (ActivityHook::Host, _) => (ActivityHook::Unseen, None),
        (hook, _) => (hook, None),
    }
}

/// Read `session`'s wait from its whole log, asking `lookups` about the
/// sessions and needs its items name and the needs the session raised, and
/// comparing `time` items to `now`. `dialog_need` is left unset.
pub fn read(
    session: &str,
    events: &[Event],
    lookups: &dyn Lookups,
    now: std::time::SystemTime,
) -> Result<WaitRead, NeedsUnresolved> {
    let open = lookups.open_needs().ok_or(NeedsUnresolved)?;
    let current = current_wait(events);
    let needs = mark_needs(&run_marks(events, lookups), open)?;
    let Some(current) = current else {
        return Ok(WaitRead {
            v: READ_VERSION,
            session: session.to_string(),
            armed: false,
            reason: ArmedReason::NoneDeclared,
            wait: None,
            needs,
            dialog_need: None,
        });
    };
    let now_ms = millis_since_epoch(now);
    let items: Vec<ReadItem> = current
        .record
        .items
        .iter()
        .map(|item| {
            let (met, note) = item_read(item, lookups, now_ms);
            ReadItem {
                item: item.clone(),
                met,
                note,
            }
        })
        .collect();
    let reason = if current.in_effect() {
        armed_reason(&items)
    } else {
        ArmedReason::NoneDeclared
    };
    let (ended_at, ended_reason) = match &current.ended {
        Some(end) => (Some(end.at.clone()), Some(end.reason)),
        None => (None, None),
    };
    let (activity_hook, ended_by) = attested(current.record);
    Ok(WaitRead {
        v: READ_VERSION,
        session: session.to_string(),
        armed: reason.armed(),
        reason,
        needs,
        dialog_need: None,
        wait: Some(ReadWait {
            id: current.record.wait_id.clone(),
            source: current.record.source.clone(),
            recorded_at: current.recorded_at.to_string(),
            harness_session: current.record.harness_session.clone(),
            activity_hook,
            ended_by,
            items,
            ended_at,
            ended_reason,
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::types::{WaitEnded, WaitRecorded};

    fn event(seq: u64, payload: EventPayload) -> Event {
        Event {
            seq,
            timestamp: format!("2026-12-17T20:40:{seq:02}Z"),
            event_type: payload.type_name().to_string(),
            payload,
            idempotency_hash: None,
        }
    }

    fn checks_item() -> WaitItem {
        serde_json::from_value(serde_json::json!({
            "kind": "checks", "ref": "0123abc", "checks": ["build"],
            "signal": {"kind": "task", "id": "b7"}
        }))
        .unwrap()
    }

    fn recorded(id: &str, items: Vec<WaitItem>) -> EventPayload {
        EventPayload::WaitRecorded(WaitRecorded {
            wait_id: id.to_string(),
            source: WaitSource::Declared,
            items,
            harness_session: None,
            activity_hook: ActivityHook::Unseen,
            ended_by: None,
        })
    }

    fn ended(id: &str, reason: WaitEndReason) -> EventPayload {
        EventPayload::WaitEnded(WaitEnded {
            wait_id: id.to_string(),
            reason,
        })
    }

    /// A payload parsed from its log form, so a test names only the
    /// fields it cares about.
    fn parsed(ty: &str, payload: serde_json::Value) -> EventPayload {
        let line = serde_json::json!({"seq": 1, "timestamp": "t", "type": ty, "payload": payload});
        serde_json::from_value::<Event>(line).unwrap().payload
    }

    fn evidence() -> EventPayload {
        parsed(
            "evidence_submitted",
            serde_json::json!({"state": "work", "fields": {"verdict": "again"}}),
        )
    }

    fn context(key: &str) -> EventPayload {
        EventPayload::ContextAdded {
            key: key.into(),
            hash: "h".into(),
            size: 1,
            writer: None,
        }
    }

    #[test]
    fn a_log_with_no_wait_reads_none_declared() {
        let r = read(
            "wf",
            &[event(1, evidence())],
            &NoLookups,
            std::time::SystemTime::now(),
        )
        .unwrap();
        assert!(!r.armed);
        assert_eq!(r.reason, ArmedReason::NoneDeclared);
        assert!(r.wait.is_none());
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["v"], 1);
        assert_eq!(json["reason"], "none-declared");
        assert!(json["wait"].is_null());
    }

    #[test]
    fn a_wait_with_a_task_signal_reads_armed_by_task() {
        let events = vec![
            event(1, evidence()),
            event(2, recorded("w-1", vec![checks_item()])),
        ];
        let r = read("wf", &events, &NoLookups, std::time::SystemTime::now()).unwrap();
        assert!(r.armed);
        assert_eq!(r.reason, ArmedReason::Task);
        let json = serde_json::to_value(&r).unwrap();
        let wait = &json["wait"];
        assert_eq!(wait["id"], "w-1");
        assert_eq!(wait["source"], "declared");
        assert_eq!(wait["recorded_at"], "2026-12-17T20:40:02Z");
        assert!(wait["ended_at"].is_null());
        assert!(wait["ended_reason"].is_null());
        let item = &wait["items"][0];
        assert_eq!(item["kind"], "checks");
        assert_eq!(item["ref"], "0123abc");
        assert_eq!(item["checks"], serde_json::json!(["build"]));
        assert_eq!(item["met"], "unknown");
        assert_eq!(
            item["signal"],
            serde_json::json!({"kind": "task", "id": "b7"})
        );
    }

    #[test]
    fn the_first_activity_after_the_record_ends_it_at_that_events_time() {
        let events = vec![
            event(1, recorded("w-1", vec![checks_item()])),
            event(2, context("koto/links/x")),
            event(3, evidence()),
            event(4, ended("w-1", WaitEndReason::Cleared)),
        ];
        let r = read("wf", &events, &NoLookups, std::time::SystemTime::now()).unwrap();
        assert!(!r.armed);
        assert_eq!(r.reason, ArmedReason::NoneDeclared);
        let wait = r.wait.unwrap();
        assert_eq!(wait.ended_reason, Some(WaitEndReason::Activity));
        assert_eq!(wait.ended_at.as_deref(), Some("2026-12-17T20:40:03Z"));
        assert_eq!(wait.id, "w-1");
    }

    #[test]
    fn an_explicit_end_before_any_activity_is_the_end() {
        let events = vec![
            event(1, recorded("w-1", vec![checks_item()])),
            event(2, ended("w-1", WaitEndReason::Cleared)),
            event(3, evidence()),
        ];
        let wait = read("wf", &events, &NoLookups, std::time::SystemTime::now())
            .unwrap()
            .wait
            .unwrap();
        assert_eq!(wait.ended_reason, Some(WaitEndReason::Cleared));
        assert_eq!(wait.ended_at.as_deref(), Some("2026-12-17T20:40:02Z"));
    }

    #[test]
    fn the_latest_record_is_the_wait_and_an_end_for_another_id_is_not_its_end() {
        let events = vec![
            event(1, recorded("w-1", vec![checks_item()])),
            event(2, ended("w-1", WaitEndReason::Replaced)),
            event(3, recorded("w-2", vec![checks_item()])),
            event(4, ended("w-1", WaitEndReason::Cleared)),
        ];
        let r = read("wf", &events, &NoLookups, std::time::SystemTime::now()).unwrap();
        assert!(r.armed);
        let wait = r.wait.unwrap();
        assert_eq!(wait.id, "w-2");
        assert_eq!(wait.ended_reason, None);
    }

    #[test]
    fn activity_is_an_allowlist() {
        assert!(is_activity(&event(1, evidence())));
        assert!(is_activity(&event(1, context("plan.md"))));
        assert!(!is_activity(&event(1, context("koto/wait/pointer"))));
        assert!(!is_activity(&event(1, recorded("w", vec![]))));
        assert!(!is_activity(&event(1, ended("w", WaitEndReason::Cleared))));
        assert!(!is_activity(&event(
            1,
            EventPayload::InstructionsDelivered {
                state: "work".into(),
                details_included: None,
            }
        )));
        assert!(!is_activity(&event(
            1,
            parsed(
                "context_read",
                serde_json::json!({"key": "plan.md", "reader": "x", "state": "work", "present": true}),
            )
        )));
    }

    fn item(kind: &str, signal: Option<serde_json::Value>, met: Met) -> ReadItem {
        let mut v = serde_json::json!({"kind": kind});
        if let Some(s) = signal {
            v["signal"] = s;
        }
        ReadItem {
            item: serde_json::from_value(v).unwrap(),
            met,
            note: None,
        }
    }

    #[test]
    fn armed_reasons_follow_the_table_order() {
        use ArmedReason::*;
        let task = Some(serde_json::json!({"kind": "task", "id": "t"}));
        let sched = Some(serde_json::json!({"kind": "schedule"}));
        let watch = Some(serde_json::json!({"kind": "watcher", "name": "n"}));
        assert_eq!(
            armed_reason(&[item("checks", None, Met::Unknown)]),
            NoSignal
        );
        assert_eq!(armed_reason(&[item("checks", None, Met::Yes)]), AllMet);
        assert_eq!(
            armed_reason(&[item("checks", task.clone(), Met::Yes)]),
            AllMet
        );
        assert_eq!(
            armed_reason(&[item("checks", watch.clone(), Met::No)]),
            Watcher
        );
        assert_eq!(
            armed_reason(&[
                item("checks", watch, Met::No),
                item("event", sched.clone(), Met::Unknown)
            ]),
            Schedule
        );
        assert_eq!(
            armed_reason(&[
                item("event", sched, Met::Unknown),
                item("checks", task, Met::Unknown)
            ]),
            Task
        );
        assert_eq!(armed_reason(&[item("task", None, Met::Unknown)]), Task);
        assert_eq!(
            armed_reason(&[
                item("task", None, Met::Unknown),
                item("session", None, Met::No)
            ]),
            Koto
        );
        // A session whose standing can't be read doesn't arm koto.
        assert_eq!(
            armed_reason(&[
                item("task", None, Met::Unknown),
                item("session", None, Met::Unknown)
            ]),
            Task
        );
        assert_eq!(armed_reason(&[item("need", None, Met::No)]), Koto);
        // Nor does a need whose standing can't be read.
        assert_eq!(armed_reason(&[item("need", None, Met::Unknown)]), NoSignal);
        assert_eq!(
            armed_reason(&[
                item("need", None, Met::Unknown),
                item(
                    "checks",
                    Some(serde_json::json!({"kind": "task", "id": "t2"})),
                    Met::Unknown
                )
            ]),
            Task
        );
        assert_eq!(
            armed_reason(&[item("next-instruction", None, Met::Unknown)]),
            Owner
        );
        assert!(Owner.armed() && Koto.armed() && !NoSignal.armed() && !AllMet.armed());
    }

    #[test]
    fn wait_events_round_trip_through_the_log_line() {
        let lines = [
            r#"{"seq":5,"timestamp":"2026-12-17T20:40:00Z","type":"wait_recorded","payload":{"wait_id":"w-1","source":"declared","items":[{"kind":"checks","ref":"0123abc","checks":["build"],"signal":{"kind":"task","id":"b7"}}],"activity_hook":"unseen"}}"#,
            r#"{"seq":6,"timestamp":"2026-12-17T20:40:01Z","type":"wait_ended","payload":{"wait_id":"w-1","reason":"session-ended"}}"#,
        ];
        let first: Event = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(first.event_type, WAIT_RECORDED);
        assert_eq!(first.payload.type_name(), WAIT_RECORDED);
        let EventPayload::WaitRecorded(r) = &first.payload else {
            panic!("not a wait record: {:?}", first.payload);
        };
        assert_eq!(r.wait_id, "w-1");
        assert_eq!(r.items, vec![checks_item()]);
        assert_eq!(r.harness_session, None);
        let second: Event = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(second.payload.type_name(), WAIT_ENDED);
        assert_eq!(second.payload, ended("w-1", WaitEndReason::SessionEnded));
        for line in lines {
            let event: Event = serde_json::from_str(line).unwrap();
            let back = serde_json::to_value(&event).unwrap();
            let orig: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(back, orig);
        }
        let state = event(
            1,
            EventPayload::WaitRecorded(WaitRecorded {
                wait_id: "w-2".into(),
                source: WaitSource::State("await".into()),
                items: vec![],
                harness_session: Some("h1".into()),
                activity_hook: ActivityHook::Seen,
                ended_by: None,
            }),
        );
        let line = serde_json::to_string(&state).unwrap();
        let back: Event = serde_json::from_str(&line).unwrap();
        assert_eq!(back.payload, state.payload);
    }

    /// The previous release has no wait variants: its dispatch on the event
    /// type sends `wait_recorded` and `wait_ended` to its catch-all arm,
    /// which keeps any JSON payload as `Unknown`. This build sends a wait
    /// line whose payload it can't parse to the same place, which is the
    /// path exercised here; either way the lines after it still parse.
    #[test]
    fn a_wait_line_a_reader_cant_parse_lands_in_unknown_and_the_log_reads_on() {
        let log = [
            r#"{"seq":5,"timestamp":"2026-12-17T20:40:00Z","type":"wait_recorded","payload":{"wait_id":"w-1","source":"from-the-future","items":[]}}"#,
            r#"{"seq":6,"timestamp":"2026-12-17T20:40:01Z","type":"wait_ended","payload":{"wait_id":"w-1","reason":"a-reason-from-the-future"}}"#,
            r#"{"seq":7,"timestamp":"2026-12-17T20:40:02Z","type":"evidence_submitted","payload":{"state":"work","fields":{"verdict":"again"}}}"#,
        ];
        let events: Vec<Event> = log
            .iter()
            .map(|l| serde_json::from_str(l).expect("every line parses"))
            .collect();
        for (e, ty) in events.iter().zip([WAIT_RECORDED, WAIT_ENDED]) {
            match &e.payload {
                EventPayload::Unknown { type_name, .. } => assert_eq!(type_name, ty),
                other => panic!("expected Unknown, got {other:?}"),
            }
            // The original type string is kept, so the line writes back as read.
            assert_eq!(e.event_type, ty);
        }
        assert!(matches!(
            events[2].payload,
            EventPayload::EvidenceSubmitted { .. }
        ));
        // A log whose only wait lines can't be read reads as none declared.
        assert_eq!(
            read("wf", &events, &NoLookups, std::time::SystemTime::now())
                .unwrap()
                .reason,
            ArmedReason::NoneDeclared
        );
    }
    /// Lookups answering from fixed lists: sessions in `terminal` are
    /// terminal, in `live` are not, in `gone` are gone; needs in `open` are
    /// open, in `closed` are not; anything else can't be told. The session
    /// raised the open need, an `ask`.
    struct Fixed {
        terminal: &'static [&'static str],
        live: &'static [&'static str],
        gone: &'static [&'static str],
        open: &'static [&'static str],
        closed: &'static [&'static str],
    }

    impl Lookups for Fixed {
        fn session_standing(&self, name: &str) -> SessionStanding {
            if self.terminal.contains(&name) {
                SessionStanding::Terminal
            } else if self.live.contains(&name) {
                SessionStanding::Live
            } else if self.gone.contains(&name) {
                SessionStanding::Gone
            } else {
                SessionStanding::Unknown
            }
        }
        fn open_needs(&self) -> Option<Vec<OpenNeed>> {
            Some(
                self.open
                    .iter()
                    .map(|i| OpenNeed {
                        identity: i.to_string(),
                        need_kind: "ask".into(),
                    })
                    .collect(),
            )
        }
        fn need_open(&self, identity: &str) -> Option<bool> {
            if self.open.contains(&identity) {
                Some(true)
            } else if self.closed.contains(&identity) {
                Some(false)
            } else {
                None
            }
        }
    }

    const FIXED: Fixed = Fixed {
        terminal: &["done-a", "done-b"],
        live: &["live"],
        gone: &["cleaned"],
        open: &["s1/000000000001"],
        closed: &["s1/000000000002"],
    };

    fn wait_item(v: serde_json::Value) -> WaitItem {
        serde_json::from_value(v).unwrap()
    }

    /// 2026-12-17T20:40:00Z in milliseconds.
    const NOW_MS: i64 = 1_797_540_000_000;

    fn met(v: serde_json::Value) -> Met {
        item_met(&wait_item(v), &FIXED, NOW_MS)
    }

    #[test]
    fn waits_session_items_are_met_when_every_named_session_is_terminal() {
        use serde_json::json;
        let s = |names: serde_json::Value| met(json!({"kind": "session", "sessions": names}));
        assert_eq!(s(json!(["done-a", "done-b"])), Met::Yes);
        assert_eq!(s(json!(["done-a", "live"])), Met::No);
        assert_eq!(s(json!(["done-a", "unreadable"])), Met::Unknown);
        assert_eq!(s(json!(["unreadable", "live"])), Met::No);
    }

    #[test]
    fn waits_a_session_gone_from_the_store_reads_met_with_note_gone() {
        use serde_json::json;
        let r = read_items(json!([{"kind": "session", "sessions": ["done-a", "cleaned"]}]));
        let item = &r.wait.as_ref().unwrap().items[0];
        assert_eq!((item.met, item.note), (Met::Yes, Some(MetNote::Gone)));
        assert_eq!((r.armed, r.reason), (false, ArmedReason::AllMet));
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["wait"]["items"][0]["note"], "gone");
        // A live session beside it still holds the item unmet, with no note.
        let r = read_items(json!([{"kind": "session", "sessions": ["cleaned", "live"]}]));
        let item = &r.wait.as_ref().unwrap().items[0];
        assert_eq!((item.met, item.note), (Met::No, None));
        // A terminal session's met item carries no note.
        let r = read_items(json!([{"kind": "session", "sessions": ["done-a"]}]));
        let json = serde_json::to_value(&r).unwrap();
        assert!(json["wait"]["items"][0].get("note").is_none());
    }

    #[test]
    fn waits_a_session_whose_standing_cant_be_read_doesnt_arm_koto() {
        use serde_json::json;
        let r = read_items(json!([{"kind": "session", "sessions": ["unreadable"]}]));
        assert_eq!(r.wait.as_ref().unwrap().items[0].met, Met::Unknown);
        assert_eq!((r.armed, r.reason), (false, ArmedReason::NoSignal));
        let r = read_items(json!([
            {"kind": "session", "sessions": ["unreadable"], "signal": {"kind": "schedule"}}
        ]));
        assert_eq!((r.armed, r.reason), (true, ArmedReason::Schedule));
    }

    fn need_item(ids: &[&str]) -> WaitItem {
        wait_item(serde_json::json!({"kind": "need", "needs": ids}))
    }

    fn blocking_of(events: &[Event]) -> Vec<(String, bool)> {
        read("wf", events, &FIXED, std::time::SystemTime::now())
            .unwrap()
            .needs
            .into_iter()
            .map(|n| (n.identity, n.blocking))
            .collect()
    }

    const OPEN: &str = "s1/000000000001";

    #[test]
    fn waits_needs_list_every_open_need_with_its_tag() {
        let r = read("wf", &[], &FIXED, std::time::SystemTime::now()).unwrap();
        assert_eq!(
            r.needs,
            vec![ReadNeed {
                identity: OPEN.into(),
                need_kind: "ask".into(),
                blocking: false,
                dialog_tag: format!("[need {OPEN}]"),
            }]
        );
        let json = serde_json::to_value(&r).unwrap();
        assert!(json.get("dialog_need").is_none(), "{json}");
    }

    #[test]
    fn waits_a_need_blocks_from_the_wait_that_names_it_until_the_session_takes_it_back() {
        let named = event(1, recorded("w-1", vec![need_item(&[OPEN])]));
        assert_eq!(
            blocking_of(std::slice::from_ref(&named)),
            vec![(OPEN.into(), true)]
        );
        // A wait naming another need leaves it non-blocking.
        let other = event(1, recorded("w-1", vec![need_item(&["s1/000000000002"])]));
        assert_eq!(blocking_of(&[other]), vec![(OPEN.into(), false)]);
        // Replaced by a wait that no longer names it.
        let replaced = [
            named.clone(),
            event(2, ended("w-1", WaitEndReason::Replaced)),
            event(3, recorded("w-2", vec![checks_item()])),
        ];
        assert_eq!(blocking_of(&replaced), vec![(OPEN.into(), false)]);
        // Cleared, while the wait is in effect and after it ended.
        let cleared = [
            named.clone(),
            event(2, ended("w-1", WaitEndReason::Cleared)),
        ];
        assert_eq!(blocking_of(&cleared), vec![(OPEN.into(), false)]);
        let cleared_late = [
            named.clone(),
            event(2, ended("w-1", WaitEndReason::Activity)),
            event(3, ended("w-1", WaitEndReason::Cleared)),
        ];
        assert_eq!(blocking_of(&cleared_late), vec![(OPEN.into(), false)]);
        // Every other end leaves it: the question is still open.
        for end in [
            evidence(),
            ended("w-1", WaitEndReason::Activity),
            ended("w-1", WaitEndReason::SessionEnded),
            ended("w-1", WaitEndReason::Replaced),
        ] {
            let over = [named.clone(), event(2, end)];
            assert_eq!(blocking_of(&over), vec![(OPEN.into(), true)], "{over:?}");
        }
        // A new wait naming it after a clear blocks again.
        let again = [
            named,
            event(2, ended("w-1", WaitEndReason::Cleared)),
            event(3, recorded("w-2", vec![need_item(&[OPEN])])),
        ];
        assert_eq!(blocking_of(&again), vec![(OPEN.into(), true)]);
    }

    /// `recorded`, from the marker of `state` or by a host program.
    fn recorded_as(
        id: &str,
        source: WaitSource,
        activity_hook: ActivityHook,
        items: Vec<WaitItem>,
    ) -> EventPayload {
        EventPayload::WaitRecorded(WaitRecorded {
            wait_id: id.to_string(),
            source,
            items,
            harness_session: None,
            activity_hook,
            ended_by: (activity_hook == ActivityHook::Host).then(|| "runner".to_string()),
        })
    }

    fn marker(id: &str, state: &str, items: Vec<WaitItem>) -> EventPayload {
        let source = WaitSource::State(state.to_string());
        recorded_as(id, source, ActivityHook::Seen, items)
    }

    fn by_host(id: &str, items: Vec<WaitItem>) -> EventPayload {
        recorded_as(id, WaitSource::Declared, ActivityHook::Host, items)
    }

    fn moved(from: &str, to: &str) -> EventPayload {
        parsed(
            "transitioned",
            serde_json::json!({"from": from, "to": to, "condition_type": "gate"}),
        )
    }

    /// The mark of [`OPEN`] after `payloads`, `None` when it can't be told.
    fn mark_after(payloads: &[EventPayload]) -> Option<bool> {
        let events: Vec<Event> = payloads
            .iter()
            .enumerate()
            .map(|(i, p)| event(i as u64 + 1, p.clone()))
            .collect();
        let mark = run_marks(&events, &FIXED).blocking(OPEN);
        let read = read("wf", &events, &FIXED, std::time::SystemTime::now());
        assert_eq!(read.map(|r| r.needs[0].blocking).ok(), mark);
        mark
    }

    #[test]
    fn waits_a_states_wait_neither_takes_a_declared_mark_back_nor_outlives_its_state() {
        let named = || vec![need_item(&[OPEN])];
        // Declared, then a tick into a marked state that waits on else.
        let declared = recorded("w-1", named());
        let elsewhere = marker("w-2", "await", vec![checks_item()]);
        let log = [declared.clone(), moved("work", "await"), elsewhere];
        assert_eq!(mark_after(&log), Some(true));
        // The marker's own naming lasts through evidence and a self-loop,
        // and goes with the state.
        let mut log = vec![
            moved("work", "ask"),
            marker("w-1", "ask", named()),
            evidence(),
            moved("ask", "ask"),
        ];
        assert_eq!(mark_after(&log), Some(true));
        log.push(moved("ask", "work"));
        assert_eq!(mark_after(&log), Some(false));
        // Named by both: leaving ends the marker's naming alone.
        let both = [
            declared,
            moved("work", "ask"),
            marker("w-2", "ask", named()),
            moved("ask", "work"),
        ];
        assert_eq!(mark_after(&both), Some(true));
    }

    #[test]
    fn waits_a_marker_only_adds_to_what_it_named_while_the_state_stays() {
        let named = || marker("w-1", "ask", vec![need_item(&[OPEN])]);
        let elsewhere = || marker("w-2", "ask", vec![checks_item()]);
        // The marker's wait recorded again without the question, also
        // through a self-loop.
        let log = [named(), elsewhere()];
        assert_eq!(mark_after(&log), Some(true));
        let log = [named(), moved("ask", "ask"), elsewhere()];
        assert_eq!(mark_after(&log), Some(true));
        // As a later koto may record it.
        let unread = parsed(
            WAIT_RECORDED,
            serde_json::json!({
                "wait_id": "w-2", "source": {"state": "ask"},
                "activity_hook": "from-the-future", "items": [],
            }),
        );
        assert!(matches!(unread, EventPayload::Unknown { .. }));
        assert_eq!(mark_after(&[named(), unread]), Some(true));
        // What takes the naming back: another state, also when the session
        // comes back to this one; a clear; the session's own wait.
        for back in [
            vec![moved("ask", "work"), moved("work", "ask")],
            vec![ended("w-1", WaitEndReason::Cleared)],
            vec![recorded("w-3", vec![checks_item()])],
        ] {
            let mut log = vec![named()];
            log.extend(back);
            log.push(elsewhere());
            assert_eq!(mark_after(&log), Some(false), "{log:?}");
        }
    }

    #[test]
    fn waits_a_clear_counts_only_for_the_wait_recorded_last() {
        let named = |id: &str| recorded(id, vec![need_item(&[OPEN])]);
        let clear = |id: &str| ended(id, WaitEndReason::Cleared);
        // Another command recorded w-2 between the clear's look at the log
        // and its write.
        let first = recorded("w-1", vec![checks_item()]);
        let mut log = vec![first, named("w-2"), clear("w-1")];
        assert_eq!(mark_after(&log), Some(true));
        log.push(clear("w-2"));
        assert_eq!(mark_after(&log), Some(false));
        // The same for a state's wait, and for an end that may be a clear.
        let marked = marker("w-2", "ask", vec![need_item(&[OPEN])]);
        let log = [recorded("w-1", vec![checks_item()]), marked, clear("w-1")];
        assert_eq!(mark_after(&log), Some(true));
        let new_end = |id: &str| {
            parsed(
                WAIT_ENDED,
                serde_json::json!({"wait_id": id, "reason": "from-the-future"}),
            )
        };
        let first = recorded("w-1", vec![checks_item()]);
        let log = [first.clone(), named("w-2"), new_end("w-1")];
        assert_eq!(mark_after(&log), Some(true));
        let log = [first.clone(), named("w-2"), new_end("w-2")];
        assert_eq!(mark_after(&log), None);

        // The last record gives no id koto can read, so whether a clear is
        // one of that wait can't be told.
        let no_id = |hook: &str| {
            parsed(
                WAIT_RECORDED,
                serde_json::json!({
                    "source": "declared", "activity_hook": hook,
                    "items": [{"kind": "need", "needs": [OPEN]}],
                }),
            )
        };
        let mut log = vec![first.clone(), no_id("seen"), clear("w-1")];
        assert_eq!(mark_after(&log), None);
        log.push(recorded("w-3", vec![checks_item()]));
        assert_eq!(mark_after(&log), Some(false));
        // A host program's wait isn't cleared for its marks at all.
        let log = [first, no_id("host"), clear("w-1")];
        assert_eq!(mark_after(&log), Some(true));
    }

    #[test]
    fn waits_nothing_a_host_program_does_takes_a_mark_back() {
        let named = || vec![need_item(&[OPEN])];
        let cleared = |id| ended(id, WaitEndReason::Cleared);
        for first in [recorded("w-1", named()), by_host("w-1", named())] {
            let mut log = vec![first];
            for next in [
                by_host("w-2", vec![checks_item()]),
                cleared("w-2"),
                cleared("w-2"),
            ] {
                log.push(next);
                assert_eq!(mark_after(&log), Some(true), "{log:?}");
            }
            // The session's own wait without the question does.
            log.push(recorded("w-3", vec![checks_item()]));
            assert_eq!(mark_after(&log), Some(false), "{log:?}");
        }
        // A clear of the session's own wait leaves what a host's wait named.
        let log = [
            by_host("w-1", named()),
            marker("w-2", "work", vec![checks_item()]),
            cleared("w-2"),
        ];
        assert_eq!(mark_after(&log), Some(true));
    }

    #[test]
    fn waits_a_record_not_known_to_be_the_sessions_takes_no_mark_back() {
        let record = |hook: Option<&str>, items: serde_json::Value| {
            let mut payload = serde_json::json!({
                "wait_id": "w-2", "source": "declared", "items": items,
            });
            if let Some(hook) = hook {
                payload["activity_hook"] = hook.into();
            }
            let e = parsed(WAIT_RECORDED, payload);
            assert!(matches!(e, EventPayload::Unknown { .. }), "{e:?}");
            e
        };
        let named = recorded("w-1", vec![need_item(&[OPEN])]);
        let task = serde_json::json!([{"kind": "task", "task": "b7"}]);
        for hook in [None, Some("from-the-future")] {
            let other = record(hook, task.clone());
            let mut log = vec![named.clone(), other.clone()];
            assert_eq!(mark_after(&log), Some(true));
            log.push(ended("w-2", WaitEndReason::Cleared));
            assert_eq!(mark_after(&log), Some(true));
            // Naming nothing, it marks nothing.
            assert_eq!(mark_after(&[other]), Some(false));
            // Naming the question, it marks it.
            let naming = record(hook, serde_json::json!([{"kind": "need", "needs": [OPEN]}]));
            assert_eq!(mark_after(&[naming]), Some(true));
        }
    }

    #[test]
    fn waits_a_mark_an_unread_event_decides_is_refused_until_the_session_declares_again() {
        let named = recorded("w-1", vec![need_item(&[OPEN])]);
        let new_kind = parsed(
            WAIT_RECORDED,
            serde_json::json!({
                "wait_id": "w-2", "source": "declared", "activity_hook": "seen",
                "items": [{"kind": "from-the-future"}],
            }),
        );
        let new_source = parsed(
            WAIT_RECORDED,
            serde_json::json!({
                "wait_id": "w-2", "source": "from-the-future", "activity_hook": "seen",
                "items": [],
            }),
        );
        let new_end = parsed(
            WAIT_ENDED,
            serde_json::json!({"wait_id": "w-1", "reason": "from-the-future"}),
        );
        for unread in [new_kind, new_source, new_end] {
            let mut log = vec![named.clone(), unread];
            assert_eq!(mark_after(&log), None, "{log:?}");
            log.push(recorded("w-3", vec![checks_item()]));
            assert_eq!(mark_after(&log), Some(false), "{log:?}");
        }
        // An unread end decides nothing about a question no wait named.
        let unnamed = recorded("w-1", vec![checks_item()]);
        let end = parsed(
            WAIT_ENDED,
            serde_json::json!({"wait_id": "w-1", "reason": "from-the-future"}),
        );
        assert_eq!(mark_after(&[unnamed, end]), Some(false));
    }

    #[test]
    fn waits_the_marks_of_a_run_come_from_all_its_logs() {
        let naming = [event(1, recorded("w-1", vec![need_item(&[OPEN])]))];
        let marked = [
            event(1, moved("work", "ask")),
            event(2, marker("w-1", "ask", vec![need_item(&[OPEN])])),
        ];
        let empty: &[Event] = &[];
        let other = [event(1, recorded("w-2", vec![checks_item()]))];
        fn mark(logs: &[Option<&[Event]>]) -> Option<bool> {
            Marks::replay(logs.iter().copied()).blocking(OPEN)
        }
        assert_eq!(mark(&[Some(&naming), Some(empty)]), Some(true));
        assert_eq!(mark(&[Some(&naming), Some(&other)]), Some(false));
        // The next member isn't in the state that was marked.
        assert_eq!(mark(&[Some(&marked), Some(empty)]), Some(false));
        // A log that can't be read, until a later one settles it.
        assert_eq!(mark(&[None, Some(empty)]), None);
        assert_eq!(mark(&[Some(&naming), None, Some(empty)]), None);
        assert_eq!(mark(&[None, Some(&naming)]), Some(true));
        assert_eq!(mark(&[None, Some(&other)]), Some(false));
    }

    #[test]
    fn waits_only_the_sessions_own_last_wait_is_cleared_for_its_marks() {
        let clearable = |payloads: Vec<EventPayload>| {
            let events: Vec<Event> = payloads
                .into_iter()
                .enumerate()
                .map(|(i, p)| event(i as u64 + 1, p))
                .collect();
            let marks = Marks::replay([Some(events.as_slice())]);
            marks.clearable().map(str::to_string)
        };
        let named = || vec![need_item(&[OPEN])];
        let own = recorded("w-1", named());
        assert_eq!(clearable(vec![own.clone()]).as_deref(), Some("w-1"));
        let cleared = ended("w-1", WaitEndReason::Cleared);
        assert_eq!(clearable(vec![own.clone(), cleared]), None);
        assert_eq!(clearable(vec![recorded("w-1", vec![checks_item()])]), None);
        assert_eq!(clearable(vec![by_host("w-1", named())]), None);
        let host = by_host("w-2", vec![checks_item()]);
        assert_eq!(clearable(vec![own, host]), None);
    }

    #[test]
    fn waits_dialog_need_binds_only_a_blocking_needs_tag() {
        let need = |blocking| ReadNeed {
            identity: OPEN.into(),
            need_kind: "ask".into(),
            blocking,
            dialog_tag: dialog_tag(OPEN),
        };
        let text = format!("please answer [need {OPEN}] soon");
        assert_eq!(dialog_need(&[need(true)], &text), Some(OPEN.to_string()));
        assert_eq!(dialog_need(&[need(false)], &text), None);
        assert_eq!(dialog_need(&[need(true)], "no tag here"), None);
        assert_eq!(dialog_need(&[need(true)], "[need s9/000000000009]"), None);
    }

    struct Unresolvable;

    impl Lookups for Unresolvable {
        fn session_standing(&self, _name: &str) -> SessionStanding {
            SessionStanding::Unknown
        }
        fn need_open(&self, _identity: &str) -> Option<bool> {
            None
        }
        fn open_needs(&self) -> Option<Vec<OpenNeed>> {
            None
        }
    }

    #[test]
    fn waits_a_read_that_cant_list_the_needs_gives_no_answer() {
        assert_eq!(
            read("wf", &[], &Unresolvable, std::time::SystemTime::now()),
            Err(NeedsUnresolved)
        );
    }

    #[test]
    fn waits_need_items_are_met_when_every_named_need_is_closed() {
        use serde_json::json;
        let n = |ids: serde_json::Value| met(json!({"kind": "need", "needs": ids}));
        assert_eq!(n(json!(["s1/000000000002"])), Met::Yes);
        assert_eq!(n(json!(["s1/000000000001"])), Met::No);
        assert_eq!(
            n(json!(["s1/000000000002", "s9/000000000009"])),
            Met::Unknown
        );
    }

    #[test]
    fn waits_time_items_are_met_once_their_time_passes() {
        use serde_json::json;
        let t = |at: &str| met(json!({"kind": "time", "at": at}));
        assert_eq!(t("2000-01-01T00:00:00Z"), Met::Yes);
        assert_eq!(t("2026-12-17T20:40:00Z"), Met::Yes);
        assert_eq!(t("2026-12-17T20:40:00.001Z"), Met::No);
        assert_eq!(t("2026-12-17T21:40:00+01:00"), Met::Yes);
        assert_eq!(t("2999-01-01T00:00:00Z"), Met::No);
        assert_eq!(t("tomorrow"), Met::Unknown);
    }

    #[test]
    fn waits_other_kinds_read_unknown() {
        use serde_json::json;
        for v in [
            json!({"kind": "checks", "ref": "abc", "checks": ["build"]}),
            json!({"kind": "event", "event": "the release ships"}),
            json!({"kind": "task", "task": "b7"}),
            json!({"kind": "next-instruction"}),
        ] {
            assert_eq!(met(v.clone()), Met::Unknown, "{v}");
        }
    }

    #[test]
    fn waits_rfc3339_parses_the_forms_it_should_and_nothing_else() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339("1970-01-01T00:00:01.5Z"), Some(1_500));
        assert_eq!(parse_rfc3339("1970-01-01T01:00:00+01:00"), Some(0));
        assert_eq!(parse_rfc3339("1969-12-31T23:59:59Z"), Some(-1_000));
        assert_eq!(parse_rfc3339("2026-12-17T20:40:00Z"), Some(NOW_MS));
        assert!(parse_rfc3339("2024-02-29T00:00:00Z").is_some());
        for bad in [
            "2023-02-29T00:00:00Z",
            "2026-13-01T00:00:00Z",
            "2026-12-17 20:40:00Z",
            "2026-12-17T20:40:00",
            "2026-12-17T24:00:00Z",
            "2026-12-17T20:40:00.Z",
            "2026-12-17T20:40:00+0100",
            "2026-12-17T20:40:00Zjunk",
            "tomorrow",
            "",
        ] {
            assert_eq!(parse_rfc3339(bad), None, "{bad}");
        }
    }

    /// The read of a log holding one wait of `items`, at [`NOW_MS`].
    fn read_items(items: serde_json::Value) -> WaitRead {
        let items: Vec<WaitItem> = serde_json::from_value(items).unwrap();
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_millis(NOW_MS as u64);
        read("wf", &[event(1, recorded("w-1", items))], &FIXED, now).unwrap()
    }

    fn reason_of(items: serde_json::Value) -> (bool, ArmedReason) {
        let r = read_items(items);
        (r.armed, r.reason)
    }

    #[test]
    fn waits_reason_none_declared() {
        let r = read("wf", &[], &FIXED, std::time::SystemTime::now()).unwrap();
        assert_eq!((r.armed, r.reason), (false, ArmedReason::NoneDeclared));
    }

    #[test]
    fn waits_reason_no_signal() {
        let items = serde_json::json!([{"kind": "event", "event": "the release ships"}]);
        assert_eq!(reason_of(items), (false, ArmedReason::NoSignal));
    }

    #[test]
    fn waits_reason_all_met() {
        let items = serde_json::json!([
            {"kind": "time", "at": "2000-01-01T00:00:00Z", "signal": {"kind": "schedule"}},
            {"kind": "session", "sessions": ["done-a"]},
            {"kind": "need", "needs": ["s1/000000000002"]}
        ]);
        let r = read_items(items);
        assert_eq!((r.armed, r.reason), (false, ArmedReason::AllMet));
        let json = serde_json::to_value(&r).unwrap();
        for item in json["wait"]["items"].as_array().unwrap() {
            assert_eq!(item["met"], true, "{item}");
        }
    }

    #[test]
    fn waits_reason_koto_for_an_unmet_session_or_need() {
        let session = serde_json::json!([{"kind": "session", "sessions": ["live"]}]);
        assert_eq!(reason_of(session), (true, ArmedReason::Koto));
        let need = serde_json::json!([{"kind": "need", "needs": ["s1/000000000001"]}]);
        assert_eq!(reason_of(need), (true, ArmedReason::Koto));
    }

    #[test]
    fn waits_reason_task() {
        let items = serde_json::json!([{"kind": "task", "task": "b7"}]);
        assert_eq!(reason_of(items), (true, ArmedReason::Task));
        let signalled = serde_json::json!([
            {"kind": "event", "event": "e", "signal": {"kind": "task", "id": "b7"}}
        ]);
        assert_eq!(reason_of(signalled), (true, ArmedReason::Task));
    }

    #[test]
    fn waits_reason_schedule() {
        let items = serde_json::json!([
            {"kind": "time", "at": "2999-01-01T00:00:00Z", "signal": {"kind": "schedule"}}
        ]);
        assert_eq!(reason_of(items), (true, ArmedReason::Schedule));
    }

    #[test]
    fn waits_reason_watcher() {
        let items = serde_json::json!([
            {"kind": "event", "event": "e", "signal": {"kind": "watcher", "name": "w"}}
        ]);
        assert_eq!(reason_of(items), (true, ArmedReason::Watcher));
    }

    #[test]
    fn waits_reason_owner() {
        let items = serde_json::json!([{"kind": "next-instruction"}]);
        assert_eq!(reason_of(items), (true, ArmedReason::Owner));
    }

    #[test]
    fn waits_a_met_item_arms_nothing_and_the_first_armed_row_wins() {
        // The schedule's item is met, so only the watcher arms.
        let items = serde_json::json!([
            {"kind": "time", "at": "2000-01-01T00:00:00Z", "signal": {"kind": "schedule"}},
            {"kind": "event", "event": "e", "signal": {"kind": "watcher", "name": "w"}}
        ]);
        assert_eq!(reason_of(items), (true, ArmedReason::Watcher));
        // An unmet session outranks a task signal.
        let items = serde_json::json!([
            {"kind": "event", "event": "e", "signal": {"kind": "task", "id": "t"}},
            {"kind": "session", "sessions": ["live"]}
        ]);
        assert_eq!(reason_of(items), (true, ArmedReason::Koto));
        // A met session no longer arms koto.
        let items = serde_json::json!([
            {"kind": "session", "sessions": ["done-a"]},
            {"kind": "event", "event": "e", "signal": {"kind": "task", "id": "t"}}
        ]);
        assert_eq!(reason_of(items), (true, ArmedReason::Task));
    }

    // Host-attested waits (koto#1028) ------------------------------------

    /// A wait naming the open need, parsed from its log form with `extra`
    /// fields set on the payload.
    fn need_wait_line(extra: serde_json::Value) -> Event {
        let mut payload = serde_json::json!({
            "wait_id": "w-1", "source": "declared",
            "items": [{"kind": "need", "needs": [OPEN]}],
        });
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let line = serde_json::json!({
            "seq": 1, "timestamp": "2026-12-17T20:40:01Z",
            "type": "wait_recorded", "payload": payload,
        });
        serde_json::from_value(line).unwrap()
    }

    fn read_one(e: Event) -> serde_json::Value {
        let r = read("wf", &[e], &FIXED, std::time::SystemTime::now()).unwrap();
        serde_json::to_value(r).unwrap()
    }

    #[test]
    fn waits_only_seen_and_host_are_trusted() {
        assert!(ActivityHook::Seen.trusted());
        assert!(ActivityHook::Host.trusted());
        assert!(!ActivityHook::Unseen.trusted());
    }

    #[test]
    fn waits_a_host_wait_reads_host_armed_blocking_and_names_its_program() {
        let e = need_wait_line(serde_json::json!({"activity_hook": "host", "ended_by": "niwa"}));
        assert!(matches!(&e.payload, EventPayload::WaitRecorded(r)
            if r.activity_hook == ActivityHook::Host && r.ended_by.as_deref() == Some("niwa")));
        let r = read_one(e);
        assert_eq!(r["wait"]["activity_hook"], "host", "{r}");
        assert_eq!(r["wait"]["ended_by"], "niwa", "{r}");
        assert_eq!(r["armed"], true, "{r}");
        assert_eq!(r["reason"], "koto", "{r}");
        assert_eq!(r["needs"][0]["blocking"], true, "{r}");
    }

    #[test]
    fn waits_a_host_wait_still_ends_at_the_sessions_next_activity() {
        let host = need_wait_line(serde_json::json!({"activity_hook": "host", "ended_by": "niwa"}));
        let r = read(
            "wf",
            &[host, event(2, evidence())],
            &FIXED,
            std::time::SystemTime::now(),
        )
        .unwrap();
        assert_eq!((r.armed, r.reason), (false, ArmedReason::NoneDeclared));
        let wait = r.wait.unwrap();
        assert_eq!(wait.ended_reason, Some(WaitEndReason::Activity));
        assert_eq!(wait.activity_hook, ActivityHook::Host);
        // The wait is over; the question it named is still open.
        assert!(r.needs[0].blocking);
    }

    #[test]
    fn waits_a_host_wait_naming_no_program_reads_unseen() {
        for extra in [
            serde_json::json!({"activity_hook": "host"}),
            serde_json::json!({"activity_hook": "host", "ended_by": ""}),
        ] {
            let r = read_one(need_wait_line(extra));
            assert_eq!(r["wait"]["activity_hook"], "unseen", "{r}");
            assert!(r["wait"].get("ended_by").is_none(), "{r}");
        }
    }

    #[test]
    fn waits_ended_by_on_a_wait_that_is_not_host_is_not_reported() {
        let r = read_one(need_wait_line(
            serde_json::json!({"activity_hook": "seen", "ended_by": "niwa"}),
        ));
        assert_eq!(r["wait"]["activity_hook"], "seen", "{r}");
        assert!(r["wait"].get("ended_by").is_none(), "{r}");
    }

    /// A log written before host waits (no `ended_by` anywhere) reads
    /// exactly as it did: `unseen` is still "can't tell", the marks are
    /// computed as before, and the read gains no key.
    #[test]
    fn waits_a_log_from_before_host_waits_reads_as_before() {
        let r = read_one(need_wait_line(
            serde_json::json!({"activity_hook": "unseen"}),
        ));
        let wait = r["wait"].as_object().unwrap();
        let keys: std::collections::BTreeSet<&str> = wait.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            std::collections::BTreeSet::from([
                "id",
                "source",
                "recorded_at",
                "harness_session",
                "activity_hook",
                "items",
                "ended_at",
                "ended_reason"
            ]),
            "{r}"
        );
        assert_eq!(r["wait"]["activity_hook"], "unseen");
        assert_eq!(r["armed"], true, "{r}");
        assert_eq!(r["needs"][0]["blocking"], true, "{r}");
        let hook: ActivityHook =
            serde_json::from_value(r["wait"]["activity_hook"].clone()).unwrap();
        assert!(!hook.trusted(), "unseen still means can't tell");
        // The record itself round-trips without gaining `ended_by`.
        let e = need_wait_line(serde_json::json!({"activity_hook": "unseen"}));
        let back = serde_json::to_value(&e).unwrap();
        assert!(back["payload"].get("ended_by").is_none(), "{back}");
    }
}
