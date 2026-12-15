// Formatting for explicit amounts and calendar dates. Never infer a year,
// reorder ambiguous numeric dates or use the machine's current date.
use super::itn;
use regex::{Captures, Regex};
use std::sync::LazyLock;

static AMOUNT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)\b((?:(?:\d+(?:\.\d+)?|zero|one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve|thirteen|fourteen|fifteen|sixteen|seventeen|eighteen|nineteen|twenty|thirty|forty|fifty|sixty|seventy|eighty|ninety|hundred|thousand|million|billion|point|and)[ -]){1,14}(?:dollars?|euros?|rupees?|pounds?|percent)(?: and (?:[a-z]+ ){1,2}cents?)?)\b"
).unwrap()
});
static EMAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)\b([a-z][a-z0-9_-]*(?: dot [a-z0-9_-]+)*) at ([a-z0-9-]+(?: dot [a-z0-9-]+)* dot (?:com|org|net|io|co|edu|in|dev|app|ai))\b"
).unwrap()
});
static DAY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)\b(january|february|march|april|may|june|july|august|september|october|november|december) (?:the )?((?:twenty|thirty)[ -](?:first|second|third|fourth|fifth|sixth|seventh|eighth|ninth)|first|second|third|fourth|fifth|sixth|seventh|eighth|ninth|tenth|eleventh|twelfth|thirteenth|fourteenth|fifteenth|sixteenth|seventeenth|eighteenth|nineteenth|twentieth|thirtieth|\d{1,2}(?:st|nd|rd|th)?)(?:,? ((?:19|20)\d\d|(?:twenty|nineteen) (?:twenty|thirty|forty|fifty|sixty|seventy|eighty|ninety)(?:[ -](?:one|two|three|four|five|six|seven|eight|nine))?))?\b"
).unwrap()
});

pub(super) fn explicit(text: &str) -> String {
    let mail = EMAIL.replace_all(text, |c: &Captures| {
        format!(
            "{}@{}",
            c[1].to_lowercase().replace(" dot ", "."),
            c[2].to_lowercase().replace(" dot ", ".")
        )
    });
    let amounts = AMOUNT.replace_all(&mail, |c: &Captures| {
        let mut w: Vec<_> = c[1].split([' ', '-']).collect();
        let prefix = if w[0].eq_ignore_ascii_case("and") {
            w.remove(0);
            "and "
        } else {
            ""
        };
        itn::number(&w)
            .map(|n| format!("{prefix}{n}"))
            .unwrap_or_else(|| c[0].to_owned())
    });
    let dated = dates(&amounts);
    // Only parse the entire line when it consists of number words. This
    // leaves "the second one" and punctuation within ordinary prose alone.
    let body = dated.trim_end_matches(['.', ',', '!', '?']);
    if body
        .chars()
        .all(|ch| ch.is_ascii_alphabetic() || ch == ' ' || ch == '-')
    {
        let words: Vec<_> = body.split([' ', '-']).filter(|w| !w.is_empty()).collect();
        if (2..=18).contains(&words.len()) {
            let value = itn::number(&words).or_else(|| itn::unit(&words));
            if let Some(value) = value {
                return format!("{}{}", value, &dated[body.len()..]);
            }
        }
    }
    dated
}

pub(super) fn dates(text: &str) -> String {
    DAY.replace_all(text, |c: &Captures| {
        let raw = || c[0].to_owned();
        let day = itn::number(&c[2].split([' ', '-']).collect::<Vec<_>>())
            .unwrap_or_else(|| c[2].to_owned());
        let Ok(n) = day.trim_end_matches(char::is_alphabetic).parse::<u8>() else {
            return raw();
        };
        let mut month = c[1].to_ascii_lowercase();
        let mut year = None;
        if let Some(y) = c.get(3) {
            let words: Vec<_> = y.as_str().split([' ', '-']).collect();
            year = if words.len() == 1 {
                y.as_str().parse::<u32>().ok()
            } else {
                let Some(tail) = itn::number(&words[1..]) else {
                    return raw();
                };
                let century = if words[0].eq_ignore_ascii_case("twenty") {
                    20
                } else {
                    19
                };
                tail.parse::<u32>().ok().map(|v| century * 100 + v)
            };
            if year.is_none() {
                return raw();
            }
        }
        let max = match month.as_str() {
            "february" => {
                if year.is_none_or(|y| y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)) {
                    29
                } else {
                    28
                }
            }
            "april" | "june" | "september" | "november" => 30,
            _ => 31,
        };
        if n == 0 || n > max {
            return raw();
        }
        month[..1].make_ascii_uppercase();
        match year {
            Some(y) => format!("{month} {n}, {y}"),
            None => format!("{month} {n}"),
        }
    })
    .into_owned()
}

#[test]
fn calendar_and_amounts() {
    assert_eq!(
        explicit("on March twenty first twenty twenty six"),
        "on March 21, 2026"
    );
    assert_eq!(explicit("February 29, 2025"), "February 29, 2025");
    assert_eq!(explicit("Forty two."), "42.");
    assert_eq!(
        explicit("two hundred fifty milliseconds"),
        "250 milliseconds"
    );
    assert_eq!(explicit("the second one"), "the second one");
    assert_eq!(explicit("pay five hundred rupees"), "pay ₹500");
    assert_eq!(explicit("forty two dollars and fifty cents"), "$42.50");
    assert_eq!(explicit("john at example dot com"), "john@example.com");
}
