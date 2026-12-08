//! What a desktop notification shows for newly arrived mail.
//!
//! Thunderbird-style: sender as the title, the subject and the first lines of
//! the message as the body. Everything here is pure so the formatting can be
//! tested without a notification daemon.

/// One unread message that arrived since the last sync.
#[derive(Debug, Clone)]
pub struct NewMail {
    pub from: String,
    pub subject: String,
    /// First non-quoted lines of the plain-text body, joined with `\n`.
    pub preview: String,
}

/// Widest line we emit, in characters. Daemons wrap further if needed.
const WIDTH: usize = 64;
/// How many preview lines a single-message notification carries. Enough for a
/// greeting plus a verification code, which is what people read a popup for.
const PREVIEW_LINES: usize = 6;
/// How many messages are listed when several arrive at once.
const LISTED: usize = 4;

/// Title and body for the notification daemon.
pub fn format(account: &str, new: &[NewMail], with_preview: bool) -> (String, String) {
    match new {
        [] => ("Mailix".to_string(), sanitize(account)),
        [one] => {
            let mut body = one.subject.clone();
            if with_preview {
                // A verification code is the whole point of most such mails,
                // and it is often below the greeting: hoist it to the top so a
                // truncated popup still shows it.
                if let Some(code) = verification_code(&one.preview) {
                    body.push_str(&format!("\n\nCode: {code}"));
                    if !one.preview.is_empty() {
                        body.push_str("\n\n");
                        body.push_str(&wrap(&one.preview, WIDTH, PREVIEW_LINES));
                    }
                } else if !one.preview.is_empty() {
                    body.push_str("\n\n");
                    body.push_str(&wrap(&one.preview, WIDTH, PREVIEW_LINES));
                }
            }
            (sanitize(&one.from), sanitize(&body))
        }
        many => {
            let mut lines: Vec<String> =
                many.iter().take(LISTED).map(|m| format!("{}: {}", m.from, m.subject)).collect();
            if many.len() > LISTED {
                lines.push(format!("… and {} more", many.len() - LISTED));
            }
            (sanitize(&format!("{} new messages · {account}", many.len())), sanitize(&lines.join("\n")))
        }
    }
}

/// The code a two-factor mail is about, if the body contains one.
///
/// Only two shapes count: a line that is nothing but the code (how such mails
/// usually present it, often in a large font), or a line that names itself
/// ("your verification code is 482913"). That keeps order numbers and phone
/// numbers out of the popup.
fn verification_code(text: &str) -> Option<String> {
    const WORDS: [&str; 7] = ["code", "pin", "otp", "passcode", "verification", "verify", "token"];
    for line in text.lines().take(40) {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let named = {
            let lower = line.to_ascii_lowercase();
            WORDS.iter().any(|w| lower.contains(w))
        };
        let words: Vec<&str> = line
            .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '"' | '\'' | '(' | ')' | '[' | ']'))
            .filter(|w| !w.is_empty())
            .collect();
        let alone = words.len() == 1;
        for word in words {
            let candidate = word.trim_matches(|c: char| !c.is_alphanumeric());
            if let Some(code) = code_shape(candidate, named, alone) {
                return Some(code);
            }
        }
        // "482 913" and "482-913": two or three digit groups on their own line.
        if !named {
            let compact: String = line.chars().filter(|c| c.is_ascii_digit() || *c == ' ' || *c == '-').collect();
            let groups: Vec<&str> = compact.split([' ', '-']).filter(|g| !g.is_empty()).collect();
            if groups.len() == 2 && groups.iter().all(|g| g.len() == 3) {
                return Some(groups.concat());
            }
        }
    }
    None
}

/// A single token that reads as a one-time code. `named` means its line says
/// what it is, `alone` that it is the only thing on the line — a bare number
/// needs at least one of those, so "Order 12345678 shipped" stays quiet.
fn code_shape(token: &str, named: bool, alone: bool) -> Option<String> {
    if !(4..=8).contains(&token.len()) {
        return None;
    }
    let digits = token.chars().filter(|c| c.is_ascii_digit()).count();
    let letters = token.chars().filter(|c| c.is_ascii_alphabetic()).count();
    if digits == token.len() {
        return (named || alone).then(|| token.to_string());
    }
    // Mixed letters and digits, e.g. "A1B2C3": always a code shape.
    (digits > 0 && letters > 0 && digits + letters == token.len()).then(|| token.to_ascii_uppercase())
}

/// Greedy word wrap. Re-flows the text so every line is filled up to `width`,
/// stops after `max_lines` and marks the cut with an ellipsis.
fn wrap(text: &str, width: usize, max_lines: usize) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut cut = false;
    for word in text.lines().flat_map(str::split_whitespace) {
        let word: String = word.chars().take(width).collect();
        if word.is_empty() {
            continue;
        }
        let fits = match lines.last() {
            Some(line) => line.chars().count() + 1 + word.chars().count() <= width,
            None => false,
        };
        if fits {
            let line = lines.last_mut().expect("checked above");
            line.push(' ');
            line.push_str(&word);
        } else if lines.len() < max_lines {
            lines.push(word);
        } else {
            cut = true;
            break;
        }
    }
    if cut {
        if let Some(last) = lines.last_mut() {
            last.push('…');
        }
    }
    lines.join("\n")
}

/// Notification bodies may be rendered with markup by the daemon (mako, dunst)
/// and the text comes from mail, so angle brackets must not survive as markup.
fn sanitize(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '<' => "&lt;".to_string(),
            '>' => "&gt;".to_string(),
            c if c.is_control() && c != '\n' && c != '\t' => " ".to_string(),
            c => c.to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mail(from: &str, subject: &str, preview: &str) -> NewMail {
        NewMail { from: from.into(), subject: subject.into(), preview: preview.into() }
    }

    #[test]
    fn single_mail_shows_subject_and_first_lines() {
        let (title, body) = format(
            "Work",
            &[mail("Anna", "Quarterly numbers", "Hi Tom,\n\nhere are the numbers\nfor Q4.")],
            true,
        );
        assert_eq!(title, "Anna");
        assert!(body.starts_with("Quarterly numbers\n\n"), "{body}");
        let lines: Vec<&str> = body.lines().collect();
        assert_eq!(lines.len(), 3, "{body}");
        assert_eq!(lines[2], "Hi Tom, here are the numbers for Q4.", "{body}");
    }

    #[test]
    fn preview_can_be_switched_off() {
        let (title, body) = format("Work", &[mail("Anna", "Quarterly numbers", "Hi Tom,")], false);
        assert_eq!(title, "Anna");
        assert_eq!(body, "Quarterly numbers");
    }

    #[test]
    fn several_mails_are_listed() {
        let new: Vec<NewMail> = (0..6).map(|i| mail("Anna", &format!("Mail {i}"), "text")).collect();
        let (title, body) = format("Work", &new, true);
        assert_eq!(title, "6 new messages · Work");
        assert_eq!(body.lines().count(), 5, "{body}");
        assert!(body.lines().last().unwrap().contains("and 2 more"), "{body}");
    }

    #[test]
    fn wrap_respects_width_and_line_budget() {
        let text = "one two three four five six seven eight nine ten";
        let wrapped = wrap(text, 12, 2);
        let lines: Vec<&str> = wrapped.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|l| l.chars().count() <= 13), "{wrapped:?}");
        assert!(wrapped.ends_with('…'), "{wrapped:?}");
    }

    #[test]
    fn wrap_keeps_short_lines_and_long_words_inside_the_box() {
        let wrapped = wrap("Hi\n\nDonaudampfschifffahrtsgesellschaft\nbye", 10, 3);
        let lines: Vec<&str> = wrapped.lines().collect();
        assert_eq!(lines[0], "Hi");
        assert_eq!(lines[1].chars().count(), 10);
        assert!(!wrapped.ends_with('…'), "nothing was cut: {wrapped:?}");
    }

    #[test]
    fn a_verification_code_is_hoisted_above_the_greeting() {
        let (_, body) = format(
            "Work",
            &[mail(
                "GitHub",
                "Your one-time code",
                "Hi Tom,\n\nYour verification code is 482913.\nIt expires in 10 minutes.",
            )],
            true,
        );
        assert!(body.starts_with("Your one-time code\n\nCode: 482913\n\n"), "{body}");
        assert!(body.contains("It expires in 10"), "the body follows the code: {body}");
        assert!(body.contains("minutes."), "{body}");
    }

    #[test]
    fn codes_are_recognised_in_the_usual_shapes() {
        assert_eq!(verification_code("Your code is 482913"), Some("482913".into()));
        assert_eq!(verification_code("482 913"), Some("482913".into()), "spaced digits");
        assert_eq!(verification_code("Passcode: A1B2C3"), Some("A1B2C3".into()), "mixed alnum");
        assert_eq!(verification_code("code: 7391"), Some("7391".into()), "short but named");
        // Not codes:
        assert_eq!(verification_code("Order 12345678 shipped today"), None, "order number");
        assert_eq!(verification_code("Call +49 171 1234567"), None, "phone number");
        assert_eq!(verification_code("Invoice 2026 due"), None, "year");
    }

    #[test]
    fn angle_brackets_never_reach_the_daemon_as_markup() {
        let (_, body) = format("Work", &[mail("A <b>", "a <b>bold</b> claim", "<i>x</i>")], true);
        assert!(!body.contains("<b>"), "{body}");
        assert!(body.contains("&lt;b&gt;bold&lt;/b&gt;"), "{body}");
    }
}
