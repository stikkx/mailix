//! iCalendar invitations: reading a meeting request and answering it.
//!
//! Mail clients put a small subset of RFC 5545 in invitations: one VEVENT with
//! SUMMARY, DTSTART/DTEND (or DURATION), LOCATION, ORGANIZER, ATTENDEE,
//! SEQUENCE and STATUS, plus the calendar's METHOD. That is all that is parsed
//! here — enough to show the card and send the iMIP reply.

use chrono::{DateTime, Duration, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};

/// A person in an invitation: the organizer or an attendee.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Who {
    pub name: String,
    pub email: String,
}

impl Who {
    fn label(&self) -> String {
        if self.name.is_empty() {
            self.email.clone()
        } else if self.email.is_empty() {
            self.name.clone()
        } else {
            format!("{} <{}>", self.name, self.email)
        }
    }
}

/// A point in time of an event, always stored in UTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Moment {
    pub at: DateTime<Utc>,
    /// A date without a time (`VALUE=DATE`): "all day".
    pub all_day: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Invite {
    pub uid: String,
    /// REQUEST, CANCEL, REPLY, …
    pub method: String,
    pub summary: String,
    pub start: Option<Moment>,
    pub end: Option<Moment>,
    pub location: String,
    pub organizer: Option<Who>,
    pub attendees: Vec<Who>,
    pub sequence: i64,
    /// The event repeats (RRULE present): only worth mentioning, not shown.
    pub recurring: bool,
    pub cancelled: bool,
}

/// How the user answered an invitation (RFC 5546 PARTSTAT).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartStat {
    Accepted,
    Tentative,
    Declined,
}

impl PartStat {
    pub fn label(self) -> &'static str {
        match self {
            PartStat::Accepted => "Accepted",
            PartStat::Tentative => "Tentative",
            PartStat::Declined => "Declined",
        }
    }

    fn ics(self) -> &'static str {
        match self {
            PartStat::Accepted => "ACCEPTED",
            PartStat::Tentative => "TENTATIVE",
            PartStat::Declined => "DECLINED",
        }
    }
}

impl Invite {
    /// Whether the buttons make sense: a request that has not been withdrawn.
    pub fn answerable(&self) -> bool {
        !self.cancelled && self.method.eq_ignore_ascii_case("REQUEST")
    }

    pub fn organizer_label(&self) -> String {
        self.organizer.as_ref().map(Who::label).unwrap_or_default()
    }

    /// "Tue 08 Dec 2026, 14:00–15:00", "Tue 08 Dec 2026, all day", or a range
    /// spanning several days.
    pub fn when_label(&self) -> String {
        let Some(start) = self.start else { return String::new() };
        let start_local = start.at.with_timezone(&Local);
        let day = |d: DateTime<Local>| d.format("%a %d %b %Y").to_string();
        if start.all_day {
            return match self.end.filter(|e| e.at.date_naive() > start.at.date_naive()) {
                Some(end) => {
                    // DTEND of an all-day event is the first day after it.
                    let last = end.at.with_timezone(&Local) - Duration::days(1);
                    format!("{} – {}, all day", day(start_local), day(last))
                }
                None => format!("{}, all day", day(start_local)),
            };
        }
        match self.end {
            Some(end) if end.at.date_naive() == start.at.date_naive() => {
                let end_local = end.at.with_timezone(&Local);
                format!(
                    "{}, {}–{}",
                    day(start_local),
                    start_local.format("%H:%M"),
                    end_local.format("%H:%M")
                )
            }
            Some(end) => format!(
                "{} {} – {} {}",
                day(start_local),
                start_local.format("%H:%M"),
                day(end.at.with_timezone(&Local)),
                end.at.with_timezone(&Local).format("%H:%M")
            ),
            None => format!("{}, {}", day(start_local), start_local.format("%H:%M")),
        }
    }
}

/// Reads the first VEVENT of a calendar. `None` when this is not a usable
/// invitation (no UID and no summary, or no start).
pub fn parse(ics: &str) -> Option<Invite> {
    let mut inv = Invite::default();
    let mut in_event = false;
    let mut duration: Option<Duration> = None;
    for line in unfold(ics) {
        let Some((name, params, value)) = split_property(&line) else { continue };
        match name.as_str() {
            "METHOD" => inv.method = value.trim().to_ascii_uppercase(),
            "BEGIN" if value.eq_ignore_ascii_case("VEVENT") => in_event = true,
            "END" if value.eq_ignore_ascii_case("VEVENT") => in_event = false,
            _ if !in_event => {}
            "UID" => inv.uid = value.trim().to_string(),
            "SUMMARY" => inv.summary = unescape(value.trim()),
            "LOCATION" => inv.location = unescape(value.trim()),
            "DTSTART" => inv.start = parse_moment(value.trim(), &params),
            "DTEND" => inv.end = parse_moment(value.trim(), &params),
            "DURATION" => duration = parse_duration(value.trim()),
            "ORGANIZER" => inv.organizer = parse_who(&params, value.trim()),
            "ATTENDEE" => {
                if let Some(who) = parse_who(&params, value.trim()) {
                    inv.attendees.push(who);
                }
            }
            "SEQUENCE" => inv.sequence = value.trim().parse().unwrap_or(0),
            "RRULE" => inv.recurring = true,
            "STATUS" => inv.cancelled = value.trim().eq_ignore_ascii_case("CANCELLED"),
            _ => {}
        }
    }
    if inv.start.is_none() || (inv.uid.is_empty() && inv.summary.is_empty()) {
        return None;
    }
    if inv.end.is_none() {
        inv.end = inv.start.zip(duration).map(|(s, d)| Moment { at: s.at + d, all_day: false });
    }
    if inv.method.is_empty() {
        inv.method = "REQUEST".into();
    }
    Some(inv)
}

/// The iMIP reply an organizer expects: a calendar with METHOD:REPLY whose
/// attendee line carries the user's answer.
pub fn reply_ics(inv: &Invite, me: &Who, partstat: PartStat) -> String {
    let stamp = Utc::now().format("%Y%m%dT%H%M%SZ");
    let mut out = String::new();
    out.push_str("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Mailix//Mailix//EN\r\nMETHOD:REPLY\r\n");
    out.push_str("BEGIN:VEVENT\r\n");
    out.push_str(&format!("UID:{}\r\n", inv.uid));
    out.push_str(&format!("SEQUENCE:{}\r\n", inv.sequence));
    out.push_str(&format!("DTSTAMP:{stamp}\r\n"));
    if let Some(o) = &inv.organizer {
        out.push_str(&format!("ORGANIZER{}:mailto:{}\r\n", cn_param(&o.name), o.email));
    }
    out.push_str(&format!(
        "ATTENDEE{};PARTSTAT={}:mailto:{}\r\n",
        cn_param(&me.name),
        partstat.ics(),
        me.email
    ));
    if !inv.summary.is_empty() {
        out.push_str(&format!("SUMMARY:{}\r\n", escape_text(&inv.summary)));
    }
    if let Some(s) = inv.start {
        let local = s.at.with_timezone(&Local);
        if s.all_day {
            out.push_str(&format!("DTSTART;VALUE=DATE:{}\r\n", local.format("%Y%m%d")));
        } else {
            out.push_str(&format!("DTSTART:{}\r\n", s.at.format("%Y%m%dT%H%M%SZ")));
        }
    }
    out.push_str("END:VEVENT\r\nEND:VCALENDAR\r\n");
    out
}

fn cn_param(name: &str) -> String {
    if name.is_empty() {
        String::new()
    } else {
        format!(";CN=\"{}\"", name.replace('"', "'"))
    }
}

// ---- parsing helpers -----------------------------------------------------

/// RFC 5545 folds long lines: a CRLF followed by a space or tab continues the
/// previous line.
fn unfold(ics: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in ics.replace("\r\n", "\n").split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        match raw.strip_prefix([' ', '\t']) {
            Some(cont) if !out.is_empty() => {
                if let Some(last) = out.last_mut() {
                    last.push_str(cont);
                }
            }
            _ => out.push(raw.to_string()),
        }
    }
    out
}

/// `DTSTART;TZID=Europe/Berlin:20261208T140000` → name, params, value.
fn split_property(line: &str) -> Option<(String, Vec<(String, String)>, &str)> {
    let mut quoted = false;
    let mut colon = None;
    for (i, c) in line.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ':' if !quoted => {
                colon = Some(i);
                break;
            }
            _ => {}
        }
    }
    let colon = colon?;
    let (head, value) = (&line[..colon], &line[colon + 1..]);
    let mut parts = head.split(';');
    let name = parts.next()?.trim().to_ascii_uppercase();
    if name.is_empty() {
        return None;
    }
    let params = parts
        .filter_map(|p| {
            let (k, v) = p.split_once('=')?;
            Some((k.trim().to_ascii_uppercase(), v.trim().trim_matches('"').to_string()))
        })
        .collect();
    Some((name, params, value))
}

fn param<'a>(params: &'a [(String, String)], key: &str) -> Option<&'a str> {
    params.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

/// `20261208T140000Z`, `20261208T140000` (with or without TZID), `20261208`.
fn parse_moment(value: &str, params: &[(String, String)]) -> Option<Moment> {
    let all_day = value.len() == 8 || param(params, "VALUE").is_some_and(|v| v.eq_ignore_ascii_case("DATE"));
    if all_day {
        let date = NaiveDate::parse_from_str(value, "%Y%m%d").ok()?;
        let at = Local.from_local_datetime(&date.and_hms_opt(0, 0, 0)?).earliest()?;
        return Some(Moment { at: at.with_timezone(&Utc), all_day: true });
    }
    if let Some(naive) = value.strip_suffix('Z').and_then(|v| NaiveDateTime::parse_from_str(v, "%Y%m%dT%H%M%S").ok()) {
        return Some(Moment { at: naive.and_utc(), all_day: false });
    }
    let naive = NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S").ok()?;
    if let Some(tzid) = param(params, "TZID")
        && let Ok(tz) = tzid.parse::<chrono_tz::Tz>()
    {
        let at = tz.from_local_datetime(&naive).earliest()?;
        return Some(Moment { at: at.with_timezone(&Utc), all_day: false });
    }
    // Floating time: the mail's own timezone is not known, so local wall time
    // is the closest reading (and what the sender's client showed them).
    let at = Local.from_local_datetime(&naive).earliest()?;
    Some(Moment { at: at.with_timezone(&Utc), all_day: false })
}

/// `PT1H30M`, `P1D`, `P2DT3H`.
fn parse_duration(value: &str) -> Option<Duration> {
    let mut total = Duration::zero();
    let mut num = String::new();
    for c in value.trim().strip_prefix('P')?.chars() {
        if c == 'T' {
            continue; // date/time designator, carries no number
        }
        if c.is_ascii_digit() {
            num.push(c);
            continue;
        }
        let n: i64 = num.parse().ok()?;
        num.clear();
        total = total
            + match c {
                'W' => Duration::weeks(n),
                'D' => Duration::days(n),
                'H' => Duration::hours(n),
                'M' => Duration::minutes(n),
                'S' => Duration::seconds(n),
                _ => return None,
            };
    }
    Some(total)
}

fn parse_who(params: &[(String, String)], value: &str) -> Option<Who> {
    let email = value
        .trim()
        .strip_prefix("mailto:")
        .or_else(|| value.trim().strip_prefix("MAILTO:"))
        .unwrap_or(value.trim())
        .to_string();
    if email.is_empty() {
        return None;
    }
    Some(Who { name: param(params, "CN").map(unescape).unwrap_or_default(), email })
}

/// TEXT values escape `\n`, `\,`, `\;` and `\\`.
fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') | Some('N') => out.push('\n'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

fn escape_text(value: &str) -> String {
    value.replace('\\', "\\\\").replace(';', "\\;").replace(',', "\\,").replace('\n', "\\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const REQUEST: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Google Inc//Google Calendar 70.9054//EN\r\n\
METHOD:REQUEST\r\nBEGIN:VEVENT\r\nDTSTART;TZID=Europe/Berlin:20261208T140000\r\n\
DTEND;TZID=Europe/Berlin:20261208T150000\r\nRRULE:FREQ=WEEKLY;COUNT=4\r\n\
DTSTAMP:20261201T090000Z\r\nORGANIZER;CN=Anna Weiß:mailto:anna@qwellco.de\r\n\
UID:abc-123@qwellco.de\r\nATTENDEE;CN=Markus;PARTSTAT=NEEDS-ACTION;ROLE=REQ-PARTICIPANT:mailto:markus@qwellco.de\r\n\
ATTENDEE;CN=Tom:mailto:tom@qwellco.de\r\nSEQUENCE:2\r\nSTATUS:CONFIRMED\r\n\
SUMMARY:Quarterly review\r\nLOCATION:Room 4\\, 2nd floor\r\nBEGIN:VALARM\r\n\
TRIGGER:-PT15M\r\nACTION:DISPLAY\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn reads_a_google_invite() {
        let inv = parse(REQUEST).expect("a request");
        assert_eq!(inv.method, "REQUEST");
        assert_eq!(inv.uid, "abc-123@qwellco.de");
        assert_eq!(inv.summary, "Quarterly review");
        assert_eq!(inv.location, "Room 4, 2nd floor", "escaped comma is unescaped");
        assert_eq!(inv.sequence, 2);
        assert!(inv.recurring);
        assert!(inv.answerable());
        assert!(!inv.cancelled);
        let organizer = inv.organizer.clone().expect("organizer");
        assert_eq!(organizer.name, "Anna Weiß");
        assert_eq!(organizer.email, "anna@qwellco.de");
        assert_eq!(inv.attendees.len(), 2);
        // 14:00 Berlin in December is 13:00 UTC - asserted in UTC so the test
        // does not depend on the zone the test machine runs in.
        let start = inv.start.expect("start");
        assert_eq!(start.at.format("%H:%M").to_string(), "13:00");
        assert!(!start.all_day);
        let s = start.at.with_timezone(&Local);
        let e = inv.end.expect("end").at.with_timezone(&Local);
        assert_eq!(
            inv.when_label(),
            format!("{}, {}–{}", s.format("%a %d %b %Y"), s.format("%H:%M"), e.format("%H:%M"))
        );
    }

    #[test]
    fn handles_all_day_events_and_folded_lines() {
        let ics = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:x\r\n\
DTSTART;VALUE=DATE:20261208\r\nDTEND;VALUE=DATE:20261210\r\n\
SUMMARY:Offsite with a very long title that the sender folded\r\n across lines\r\n\
END:VEVENT\r\nEND:VCALENDAR\r\n";
        let inv = parse(ics).expect("an event");
        let start = inv.start.expect("start");
        assert!(start.all_day);
        let first = start.at.with_timezone(&Local);
        let last = inv.end.expect("end").at.with_timezone(&Local) - Duration::days(1);
        assert_eq!(
            inv.when_label(),
            format!("{} – {}, all day", first.format("%a %d %b %Y"), last.format("%a %d %b %Y")),
            "the last day, not the day after"
        );
        assert!(inv.summary.ends_with("across lines"), "{:?}", inv.summary);
    }

    #[test]
    fn a_cancelled_invite_cannot_be_answered() {
        let ics = REQUEST.replace("STATUS:CONFIRMED", "STATUS:CANCELLED").replace("METHOD:REQUEST", "METHOD:CANCEL");
        let inv = parse(&ics).expect("a cancel");
        assert!(inv.cancelled);
        assert!(!inv.answerable());
    }

    #[test]
    fn duration_stands_in_for_a_missing_dtend() {
        let ics = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:y\r\n\
DTSTART:20261208T140000Z\r\nDURATION:PT1H30M\r\nSUMMARY:Call\r\nEND:VEVENT\r\nEND:VCALENDAR";
        let inv = parse(ics).expect("an event");
        assert_eq!(inv.end.expect("end").at, inv.start.expect("start").at + Duration::minutes(90));
    }

    #[test]
    fn replies_carry_uid_sequence_organizer_and_partstat() {
        let inv = parse(REQUEST).expect("a request");
        let me = Who { name: "Markus".into(), email: "mail@qwellco.de".into() };
        let reply = reply_ics(&inv, &me, PartStat::Accepted);
        assert!(reply.contains("METHOD:REPLY"));
        assert!(reply.contains("UID:abc-123@qwellco.de"));
        assert!(reply.contains("SEQUENCE:2"));
        assert!(reply.contains("ORGANIZER;CN=\"Anna Weiß\":mailto:anna@qwellco.de"));
        assert!(reply.contains("ATTENDEE;CN=\"Markus\";PARTSTAT=ACCEPTED:mailto:mail@qwellco.de"));
        assert!(reply.contains("SUMMARY:Quarterly review"));
        assert!(reply.ends_with("END:VCALENDAR\r\n"));
    }

    #[test]
    fn rejects_things_that_are_not_invitations() {
        assert_eq!(parse("BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n"), None);
        assert_eq!(parse("hello"), None, "plain text is not a calendar");
    }
}
