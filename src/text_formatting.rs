//! Conservative local formatting of already-recognized text. No model, network,
//! dictionary or history. Explicit labels and narrowly scoped numeric-only
//! utterances are acted on.
#[path = "text_formatting_grammar.rs"]
mod grammar;
use grammar::*;
use regex::{Captures, Regex};
use std::sync::OnceLock;

fn alt(items: impl Iterator<Item = impl AsRef<str>>) -> String {
    let mut values: Vec<String> = items.map(|x| regex::escape(x.as_ref())).collect();
    values.sort_by_key(|v| std::cmp::Reverse(v.len()));
    format!("(?:{})", values.join("|"))
}
fn number_alt() -> String {
    alt(VALUES
        .iter()
        .filter(|(s, _)| !matches!(*s, "пяти" | "шести" | "семи"))
        .map(|(s, _)| *s))
}
fn lookup(table: &[(&str, u32)], x: &str) -> Option<u32> {
    table.iter().find(|(s, _)| *s == x).map(|(_, v)| *v)
}
fn ascii_digits(x: &str) -> bool {
    !x.is_empty() && x.bytes().all(|c| c.is_ascii_digit())
}
fn level(x: u32) -> u8 {
    if x >= 100 {
        3
    } else if x >= 10 {
        2
    } else {
        1
    }
}
fn cardinal(s: &str) -> Option<u32> {
    let lower = s.to_lowercase();
    let n: Vec<u32> = lower
        .split_whitespace()
        .map(|w| lookup(VALUES, w))
        .collect::<Option<_>>()?;
    if n.len() == 1 {
        return n.first().copied();
    }
    if n.is_empty()
        || n.contains(&0)
        || n.windows(2)
            .any(|x| level(x[0]) <= level(x[1]) || (10..20).contains(&x[0]))
    {
        return None;
    }
    Some(n.iter().sum())
}
fn literal(s: &str) -> Option<String> {
    if ascii_digits(s) {
        Some(s.to_owned())
    } else {
        cardinal(s).map(|n| n.to_string())
    }
}
fn sentence_end(s: &str) -> bool {
    s.trim_start()
        .chars()
        .next()
        .is_none_or(|c| ".;!?".contains(c))
}
fn starts_label(s: &str) -> bool {
    static LABEL: OnceLock<Regex> = OnceLock::new();
    LABEL
        .get_or_init(|| Regex::new(r"(?i)^(?:фонд|опись|дело|лист|оборот)\b").unwrap())
        .is_match(s.trim_start())
}
fn digit_after_punctuation(s: &str, punctuation: &str) -> bool {
    let trimmed = s.trim_start();
    let mut chars = trimmed.chars();
    chars.next().is_some_and(|c| punctuation.contains(c))
        && chars
            .as_str()
            .trim_start()
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit())
}
fn number_list(s: &str) -> bool {
    static LIST: OnceLock<Regex> = OnceLock::new();
    LIST.get_or_init(|| Regex::new(&format!(r"(?i)^\s*,\s*(?:[0-9]|{}\b)", number_alt())).unwrap())
        .is_match(s)
}
fn field_end(s: &str) -> bool {
    sentence_end(s) || s.trim_start().starts_with(',') || starts_label(s)
}
fn replace(s: &str, re: &Regex, f: impl Fn(&Captures<'_>) -> Option<String>) -> String {
    let mut result = String::with_capacity(s.len());
    let mut pos = 0;
    for c in re.captures_iter(s) {
        let m = c.get(0).unwrap();
        if let Some(new) = f(&c) {
            result.push_str(&s[pos..m.start()]);
            result.push_str(&new);
            pos = m.end();
        }
    }
    result.push_str(&s[pos..]);
    result
}
fn fractional(s: &str) -> String {
    static R: OnceLock<Regex> = OnceLock::new();
    let r=R.get_or_init(|| {let n=number_alt();let card=format!("{n}(?:[ \\t]+{n})*"); Regex::new(&format!(r"(?i)\b(?P<label>(?:(?:фонд|опись|дело|лист|том)\s+(?:номер\s+|№\s*)|номер\s*:\s*))(?P<left>{card}|[0-9]+)\s+дробь\s+(?P<right>{card}|[0-9]+)")).unwrap()});
    replace(s, r, |c| {
        if !sentence_end(&s[c.get(0)?.end()..])
            || digit_after_punctuation(&s[c.get(0)?.end()..], ".,")
        {
            return None;
        };
        Some(format!(
            "{}{}/{}",
            &c["label"],
            literal(&c["left"])?,
            literal(&c["right"])?
        ))
    })
}
fn index(s: &str) -> String {
    static R: OnceLock<Regex> = OnceLock::new();
    let r=R.get_or_init(||{let atom=format!("(?:[0-9]+|{})",alt(DIGITS.iter().map(|(s,_)|*s)));Regex::new(&format!(r"(?i)(?P<prefix>\b(?:по\s+цифрам|цифра\s+за\s+цифрой)\s*:\s*)(?P<value>{atom}(?:[ ,]+{atom})+)")).unwrap()});
    replace(s, r, |c| {
        if !sentence_end(&s[c.get(0)?.end()..])
            || digit_after_punctuation(&s[c.get(0)?.end()..], ".,")
        {
            return None;
        }
        let lower = c["value"].to_lowercase();
        let mut out = String::new();
        for v in lower.split([' ', ',']).filter(|v| !v.is_empty()) {
            if ascii_digits(v) {
                if v.len() != 1 {
                    return None;
                };
                out.push_str(v)
            } else {
                out.push_str(&lookup(DIGITS, v)?.to_string())
            }
        }
        Some(format!("{}{out}", &c["prefix"]))
    })
}
/// A whole utterance containing an archive identifier. GigaAM often emits
/// chunks of already recognised digits instead of the spoken digit words.
/// Do not parse arbitrary numeric substrings embedded in ordinary prose.
fn grouped_identifier(s: &str) -> Option<String> {
    static R: OnceLock<Regex> = OnceLock::new();
    let r = R.get_or_init(|| {
        let h = r"[ \t\u{00a0}\u{202f}]";
        // A comma without following whitespace may be a decimal separator.
        let group = format!(r"[0-9]+(?:(?:{h}+|{h}*,{h}+)[0-9]+)*");
        let label = format!(
            r"(?:(?:фонд|опись|дело|лист|том|короб){h}+(?:номер|№)|архивный{h}+номер|номер|индекс|по{h}+цифрам|цифра{h}+за{h}+цифрой)"
        );
        Regex::new(&format!(
            r"(?i)^(?P<prefix>{h}*(?P<label>{label})?(?:{h}*[:№])?{h}*)(?P<left>{group})(?:(?P<slash>{h}*/{h}*)(?P<right>{group}))?(?P<suffix>[.!?;]?{h}*)$"
        ))
        .unwrap()
    });
    let c = r.captures(s)?;
    let left = &c["left"];
    let right = c.name("right").map(|m| m.as_str());
    let chunks = |part: &str| {
        part.split(|c: char| c == ',' || c.is_whitespace())
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let left_chunks = chunks(left);
    let right_chunks = right.map(chunks).unwrap_or_default();
    if left_chunks.len() == 1 && right_chunks.len() <= 1 {
        return None;
    }
    let all = left_chunks.iter().chain(&right_chunks).collect::<Vec<_>>();
    let label = c.name("label").is_some() || c["prefix"].contains('№');
    if !label {
        // A bare phrase has no identifier label. Avoid short enumerations,
        // decimal amounts and conventional thousands-grouped numbers. The
        // opt-in mode accepts a clear digit-by-digit sequence, or short chunks
        // separated by spaces; comma-separated multi-digit chunks require
        // a leading zero or a slash.
        let single_digits = all.len() >= 4 && all.iter().all(|v| v.len() == 1);
        let short_chunks = all.len() >= 3
            && all.iter().all(|v| v.len() <= 2)
            && (!s.contains(',') || all[0].starts_with('0') || right.is_some());
        if !single_digits && !short_chunks {
            return None;
        }
    } else if all.len() == 2 && s.contains(',') && all.iter().any(|v| v.len() > 1) {
        // "Номер: 12, 34" or "По цифрам: 12, 34" can be a numbered list.
        return None;
    }
    let joined_left = left_chunks.concat();
    let joined_right = right_chunks.concat();
    let mut result = format!("{}{joined_left}", &c["prefix"]);
    if let Some(slash) = c.name("slash") {
        result.push_str(slash.as_str());
        result.push_str(&joined_right);
    }
    result.push_str(&c["suffix"]);
    Some(result)
}

fn fields(s: &str) -> String {
    static R: OnceLock<Regex> = OnceLock::new();
    let r = R.get_or_init(|| {
        let n = number_alt();
        Regex::new(&format!(
            r"(?i)(?P<prefix>\b(?:(?:фонд|опись|дело|лист|том)\s+(?:номер\s+|№\s*)|номер\s*:\s*))(?P<value>{n}(?:\s+{n})*)"
        ))
        .unwrap()
    });
    replace(s, r, |c| {
        if !field_end(&s[c.get(0)?.end()..])
            || number_list(&s[c.get(0)?.end()..])
            || digit_after_punctuation(&s[c.get(0)?.end()..], ".")
        {
            return None;
        };
        Some(format!("{}{}", &c["prefix"], cardinal(&c["value"])?))
    })
}
fn year(s: &str) -> Option<u32> {
    let s = s.to_lowercase();
    if ascii_digits(&s) {
        return (s.len() == 4).then(|| s.parse().ok()).flatten();
    }
    if s == "двухтысячного" {
        return Some(2000);
    }
    let mut w: Vec<_> = s.split_whitespace().collect();
    let base = if w.first() == Some(&"тысяча") {
        w.remove(0);
        1000
    } else if w.starts_with(&["две", "тысячи"]) {
        w.drain(..2);
        2000
    } else {
        return None;
    };
    let end = lookup(YEAR_ORD, w.pop()?)?;
    let mut nums: Vec<_> = w
        .into_iter()
        .map(|v| lookup(VALUES, v))
        .collect::<Option<_>>()?;
    nums.push(end);
    if nums.contains(&0)
        || nums
            .windows(2)
            .any(|x| level(x[0]) <= level(x[1]) || (10..20).contains(&x[0]))
    {
        return None;
    };
    Some(base + nums.iter().sum::<u32>())
}
fn date_valid(d: u32, m: u32, y: u32) -> bool {
    let leap = y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400));
    let max = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => 0,
    };
    (1000..=2999).contains(&y) && d > 0 && d <= max
}
fn dates(s: &str) -> String {
    static D: OnceLock<Regex> = OnceLock::new();
    static E: OnceLock<Regex> = OnceLock::new();
    let d=D.get_or_init(||{let day=alt(DAY.iter().map(|(x,_)|*x));let mon=alt(MONTHS.iter().map(|(x,_)|*x));let num=alt(VALUES.iter().chain(YEAR_ORD.iter()).map(|(x,_)|*x));Regex::new(&format!(r"(?i)(?P<day>[0-9]{{1,2}}|{day})\s+(?P<month>{mon})\s+(?P<year>[0-9]{{4}}|двухтысячного|(?:тысяча|две\s+тысячи)(?:\s+{num}){{1,3}})\s+года")).unwrap()});
    let explicit = E.get_or_init(|| {
        Regex::new(r"(?i)\b(?:дата(?:\s+документа|\s+создания|\s+составления)?|датирован)\s*(?::|[—–])\s*$")
            .unwrap()
    });
    replace(s, d, |c| {
        let m = c.get(0)?;
        let prefix = &s[..m.start()];
        let tail = &s[m.end()..];
        if prefix
            .chars()
            .last()
            .is_some_and(|x| x.is_alphanumeric() || "_./–—-".contains(x))
            || tail
                .chars()
                .next()
                .is_some_and(|x| x.is_alphanumeric() || x == '_')
        {
            return None;
        }
        if !explicit.is_match(prefix) || !sentence_end(tail) || digit_after_punctuation(tail, ".,")
        {
            return None;
        }
        let day = c["day"].to_lowercase();
        let dd = if ascii_digits(&day) {
            day.parse().ok()?
        } else {
            lookup(DAY, &day)?
        };
        let mm = lookup(MONTHS, &c["month"].to_lowercase())?;
        let yy = year(&c["year"])?;
        if !date_valid(dd, mm, yy) {
            return None;
        };
        Some(format!("{dd:02}.{mm:02}.{yy:04}"))
    })
}

/// Format explicitly announced numbers, numeric-only identifiers and complete
/// dates. Ordinary prose stays unchanged; never add, drop or reorder digits.
pub(crate) fn format_dictated_text(text: &str) -> String {
    // Avoid scanning unexpectedly large inputs; keep the original text.
    if text.len() > 64 * 1024 || text.contains(['\n', '\r', '«', '»', '"', '`', '“', '”']) {
        return text.to_owned();
    }
    // ASCII digit chunks must be considered before the explicit-marker fast
    // path: the recogniser may produce only digits, commas and spaces.
    if let Some(identifier) = text
        .bytes()
        .any(|b| b.is_ascii_digit())
        .then(|| grouped_identifier(text))
        .flatten()
    {
        return identifier;
    }
    // The overwhelmingly common ordinary dictation takes the fast path, avoiding
    // initialization of the numeric grammar and all regex work.
    if !text.contains([':', '№']) {
        let lower = text.to_lowercase();
        if !(lower.contains("номер") || text.contains(['—', '–']) && lower.contains("дата"))
        {
            return text.to_owned();
        }
    }
    let text = fractional(text);
    let text = dates(&text);
    let text = index(&text);
    fields(&text)
}

#[cfg(test)]
mod tests {
    use super::format_dictated_text;

    fn check(input: &str, expected: &str) {
        let actual = format_dictated_text(input);
        assert_eq!(actual, expected, "{input}");
        assert_eq!(format_dictated_text(&actual), actual, "must be idempotent");
    }

    #[test]
    fn explicit_digits_keep_repetitions_and_leading_zeros() {
        for (a, b) in [
            (
                "Индекс по цифрам: 0, 0, 5, 5, 5, 5, 2, 0.",
                "Индекс по цифрам: 00555520.",
            ),
            (
                "По цифрам: ноль ноль пять пять два ноль.",
                "По цифрам: 005520.",
            ),
            ("Цифра за цифрой: 0 0 7 0.", "Цифра за цифрой: 0070."),
            ("По цифрам: 12, 34.", "По цифрам: 12, 34."),
            ("По цифрам: 00555520.", "По цифрам: 00555520."),
            ("По цифрам: 0, 1.2", "По цифрам: 0, 1.2"),
            (
                "По цифрам: 0, 5, неизвестно.",
                "По цифрам: 0, 5, неизвестно.",
            ),
        ] {
            check(a, b);
        }
    }

    #[test]
    fn grouped_archive_identifiers_from_real_recognition() {
        for (a, b) in [
            ("04 42 13/5.", "044213/5."),
            ("Номер 04 42 1 3 05.", "Номер 04421305."),
            ("0, 3, 1, 6, 7, 1.", "031671."),
            ("Дело номер: 03 1 6 7 1.", "Дело номер: 031671."),
            ("Номер: 00 55 55 20.", "Номер: 00555520."),
            ("Опись № 00 12/0 3.", "Опись № 0012/03."),
            ("По цифрам: 04 42 13/5.", "По цифрам: 044213/5."),
            ("1 2 3 4.", "1234."),
            ("12 34 56.", "123456."),
            ("0, 0, 5, 5, 5, 5, 2, 0.", "00555520."),
            ("Номер: 03\u{00a0}1\u{202f}6 7 1.", "Номер: 031671."),
            ("  04 42 13 / 5.  ", "  044213 / 5.  "),
            ("044213/5.", "044213/5."),
            ("Номер: 00123.", "Номер: 00123."),
        ] {
            check(a, b);
        }
    }

    #[test]
    fn grouped_identifiers_do_not_change_ambiguous_or_non_identifier_text() {
        for s in [
            "1,23.",
            "1, 2.",
            "1, 2, 3.",
            "12, 34.",
            "По цифрам: 12, 34.",
            "Номер: 12, 34.",
            "1 234 567.",
            "12, 34, 56.",
            "04 42 13/5/2.",
            "0, 3, 1, 6, 7, 1.5",
            "0, 3, 1, 6, 7, 1, неизвестно.",
            "В архиве дело номер: 03 1 6 7 1.",
            "Сумма 1 234 567 рублей.",
            "Дата: 04.12.2026.",
            "12:34.",
            "Номер: 1,23.",
            "Номер: 1, 23 рубля.",
            "Номер: 03 1 6 7 1, опись 2.",
            "0, 3, 1, 6, 7, 1\n",
        ] {
            check(s, s);
        }
    }

    #[test]
    fn explicit_number_and_fraction_markers() {
        for (a, b) in [
            ("Номер: сто двадцать три.", "Номер: 123."),
            ("Номер: семь дробь два.", "Номер: 7/2."),
            ("Дело № 007 дробь ноль.", "Дело № 007/0."),
            (
                "Фонд номер двадцать три, опись № два.",
                "Фонд номер 23, опись № 2.",
            ),
            ("Номер: семь дробь два.5", "Номер: семь дробь два.5"),
            ("Номер: пять, шесть.", "Номер: пять, шесть."),
            ("Номер: пять пять.", "Номер: пять пять."),
            (
                "Номер: сто двадцать пятнадцать.",
                "Номер: сто двадцать пятнадцать.",
            ),
            ("Номер: 007/03.", "Номер: 007/03."),
            (
                "Дело номер семь дробь два, три.",
                "Дело номер семь дробь два, три.",
            ),
        ] {
            check(a, b);
        }
    }

    #[test]
    fn explicit_valid_dates_only() {
        for (a, b) in [
            (
                "Дата документа — 15 мая 2013 года.",
                "Дата документа — 15.05.2013.",
            ),
            ("Дата: 29 февраля 2024 года.", "Дата: 29.02.2024."),
            (
                "Дата документа: 1 января 2001 года.",
                "Дата документа: 01.01.2001.",
            ),
            (
                "Дата: двадцать третье декабря две тысячи двадцать шестого года.",
                "Дата: 23.12.2026.",
            ),
            (
                "Дата: первое января двухтысячного года.",
                "Дата: 01.01.2000.",
            ),
            ("Дата: 29 февраля 2025 года.", "Дата: 29 февраля 2025 года."),
            ("Дата: 31 февраля 2026 года.", "Дата: 31 февраля 2026 года."),
            ("Дата: 23 декабря.", "Дата: 23 декабря."),
            (
                "Дата: 10–12 декабря 2026 года.",
                "Дата: 10–12 декабря 2026 года.",
            ),
            (
                "Дата: 23 декабря 2026 года по 24 декабря 2026 года.",
                "Дата: 23 декабря 2026 года по 24 декабря 2026 года.",
            ),
            (
                "Дата: 23 декабря 2026 года.5",
                "Дата: 23 декабря 2026 года.5",
            ),
        ] {
            check(a, b);
        }
    }

    #[test]
    fn ordinary_dictation_is_preserved_byte_for_byte() {
        for s in [
            "",
            "Привет, мир.",
            "Встретимся 23 декабря 2026 года.",
            "Номер пять, шесть.",
            "Дело семь дробь два.",
            "Фонд двадцать три, опись два.",
            "Архивные короба.",
            "Архиво хранилище документов.",
            "В архиве лист заверитель.",
            "Сумма 1,23 рубля.",
            "Версия 3.0.1.",
            "Дата: 29 февраля 2025 года.",
            "Сказал «Дата: 23 декабря 2026 года.»",
            "По цифрам: 0, 5\n2.",
            "Номер: 00555520.",
        ] {
            check(s, s);
        }
        let huge = "А".repeat(40000);
        check(&huge, &huge);
    }
}
