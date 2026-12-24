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
fn small_cardinal(words: &[&str]) -> Option<u32> {
    let n: Vec<u32> = words
        .iter()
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
const SCALES: &[(&str, u64)] = &[
    ("тысяча", 1_000),
    ("тысячи", 1_000),
    ("тысяч", 1_000),
    ("миллион", 1_000_000),
    ("миллиона", 1_000_000),
    ("миллионов", 1_000_000),
    ("миллиард", 1_000_000_000),
    ("миллиарда", 1_000_000_000),
    ("миллиардов", 1_000_000_000),
];
fn cardinal(s: &str) -> Option<u64> {
    let lower = s.to_lowercase();
    let words: Vec<_> = lower.split_whitespace().collect();
    let mut total = 0u64;
    let mut start = 0;
    let mut previous_scale = u64::MAX;
    for (i, word) in words.iter().enumerate() {
        let Some((_, scale)) = SCALES.iter().find(|(w, _)| w == word) else {
            continue;
        };
        if *scale >= previous_scale {
            return None;
        }
        let value = if i == start {
            if i != 0 {
                return None;
            }
            1
        } else {
            u64::from(small_cardinal(&words[start..i])?)
        };
        if value == 0 {
            return None;
        }
        total = total.checked_add(value.checked_mul(*scale)?)?;
        previous_scale = *scale;
        start = i + 1;
    }
    if start == words.len() && start > 0 {
        Some(total)
    } else {
        let rest = u64::from(small_cardinal(&words[start..])?);
        if start > 0 && rest == 0 {
            return None;
        }
        total.checked_add(rest)
    }
}
fn literal(s: &str) -> Option<String> {
    if ascii_digits(s) {
        Some(s.to_owned())
    } else {
        cardinal(s).map(|n| n.to_string())
    }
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
fn numeric_atom() -> String {
    format!(
        "(?:[0-9]+|{}|{})",
        number_alt(),
        alt(SCALES.iter().map(|(s, _)| *s))
    )
}

/// Parse uninterrupted groups. A valid whole cardinal has priority (e.g.
/// "сорок два" = 42), otherwise use the longest valid cardinal group, or
/// each already-written digit chunk. No integer parse of written chunks:
/// leading zeros are data. Reject malformed number-word combinations rather
/// than guessing a value.
fn speech_groups(s: &str) -> Option<Vec<String>> {
    let lower = s.to_lowercase();
    let words: Vec<_> = lower.split_whitespace().collect();
    if words.is_empty() {
        return None;
    }
    if let Some(value) = cardinal(&lower) {
        return Some(vec![value.to_string()]);
    }
    let all_digits = words
        .iter()
        .all(|w| ascii_digits(w) || lookup(DIGITS, w).is_some());
    if all_digits {
        return words.iter().map(|w| literal(w)).collect();
    }
    // Scale words must form one valid cardinal, not a guessed series
    // of thousands/millions. Other number words can form separate spoken
    // groups even when every group is a multi-digit cardinal ("сорок двадцать").
    if words
        .iter()
        .any(|word| SCALES.iter().any(|(w, _)| w == word))
    {
        return None;
    }
    let mut result = Vec::new();
    let mut i = 0;
    while i < words.len() {
        if ascii_digits(words[i]) {
            result.push(words[i].to_owned());
            i += 1;
            continue;
        }
        let mut found = None;
        // At most twelve words are needed by the supported billion-scale
        // grammar; bounded look-ahead keeps long sequences linear.
        for end in (i + 1..=words.len().min(i + 16)).rev() {
            if let Some(value) = cardinal(&words[i..end].join(" ")) {
                found = Some((end, value));
                break;
            }
        }
        let (end, value) = found?;
        result.push(value.to_string());
        i = end;
    }
    Some(result)
}

fn comma_groups(s: &str) -> Option<Vec<Vec<String>>> {
    s.split(',').map(speech_groups).collect()
}

fn numeric_part(s: &str, singular: bool) -> Option<String> {
    if !singular
        && s.matches(',').count() == 1
        && s.match_indices(',')
            .any(|(i, _)| !s[i + 1..].starts_with(char::is_whitespace))
    {
        return None;
    }
    let parts = comma_groups(s)?;
    let flat: Vec<_> = parts.iter().flatten().collect();
    if parts.len() <= 1 {
        return Some(parts.into_iter().flatten().collect::<String>());
    }
    // Commas produced between digit-by-digit ASR tokens are not necessarily
    // list separators. A singular identifier or a sufficiently clear series
    // of single digits is evidence of one continuous number. Without either,
    // preserve comma-separated multi-digit entries, even with leading zeros.
    let all_digits = flat.iter().all(|v| v.len() == 1);
    let digit_sequence = all_digits && (flat.len() >= 4 || (flat.len() >= 2 && flat[0] == "0"));
    if singular || digit_sequence {
        Some(parts.into_iter().flatten().collect::<String>())
    } else {
        Some(
            parts
                .into_iter()
                .map(|v| v.concat())
                .collect::<Vec<_>>()
                .join(", "),
        )
    }
}

/// Whole-utterance numeric context is sufficient: no special trigger phrase.
/// A slash or spoken "дробь" separates the numerator and suffix of an
/// archive identifier; plural labels and conjunctions are handled as lists.
fn grouped_identifier(s: &str) -> Option<String> {
    static R: OnceLock<Regex> = OnceLock::new();
    let r = R.get_or_init(|| {
        let h = r"[ \t\u{00a0}\u{202f}]";
        let atom = numeric_atom();
        let group = format!(r"{atom}(?:(?:{h}+|{h}*,{h}*){atom})*");
        let label = format!(
            r"(?:(?:фонд|опись|дело|лист|том|короб)(?:{h}+(?:номер|№))?|архивный{h}+номер|номер|индекс|по{h}+цифрам|цифра{h}+за{h}+цифрой)"
        );
        Regex::new(&format!(
            r"(?i)^(?P<prefix>{h}*(?:(?P<label>{label})(?:{h}*[:№]{h}*|{h}+)|№{h}*)?)(?P<left>{group})(?:(?P<slash>{h}*/{h}*|{h}+дробь{h}+)(?P<right>{group}))?(?P<suffix>[.!?;]?{h}*)$"
        ))
        .unwrap()
    });
    let c = r.captures(s)?;
    let singular =
        c.name("label").is_some() || c["prefix"].contains('№') || c.name("slash").is_some();
    let joined_left = numeric_part(&c["left"], singular)?;
    let mut result = format!("{}{joined_left}", &c["prefix"]);
    if let Some(slash) = c.name("slash") {
        if slash.as_str().contains('/') {
            result.push_str(slash.as_str());
        } else {
            result.push('/');
        }
        result.push_str(&numeric_part(&c["right"], true)?);
    }
    result.push_str(&c["suffix"]);
    Some(result)
}

/// Explicit plural labels, conjunctions or semicolons separate different
/// numbers. Convert each complete number independently, never concatenate
/// across a list separator.
fn number_list_utterance(s: &str) -> Option<String> {
    static R: OnceLock<Regex> = OnceLock::new();
    static SEP: OnceLock<Regex> = OnceLock::new();
    let r = R.get_or_init(|| {
        let h = r"[ \t\u{00a0}\u{202f}]";
        let atom = numeric_atom();
        let group = format!(r"{atom}(?:{h}+{atom})*");
        let sep = format!(r"(?:{h}*[,;]{h}+|{h}+(?:и|или){h}+)");
        Regex::new(&format!(
            r"(?i)^(?P<prefix>{h}*(?:(?:(?P<plural>номера|индексы|дела|фонды|описи|листы|тома|короба|перечень{h}+номеров)|(?:номер|дело{h}+номер))(?:{h}*[:№]{h}*|{h}+))?)(?P<value>{group}(?:{sep}{group})+)(?P<suffix>[.!?;]?{h}*)$"
        )).unwrap()
    });
    let sep = SEP.get_or_init(|| Regex::new(r"(?i)[ \t\u{00a0}\u{202f}]*[,;][ \t\u{00a0}\u{202f}]+|[ \t\u{00a0}\u{202f}]+(?:и|или)[ \t\u{00a0}\u{202f}]+").unwrap());
    let c = r.captures(s)?;
    let value = &c["value"];
    // Without an explicit list label, a bare comma-separated utterance may
    // be digit-by-digit. Let the whole-number rule decide that case.
    if c.name("plural").is_none() && !sep.find_iter(value).any(|m| !m.as_str().contains(',')) {
        return None;
    }
    let mut result = c["prefix"].to_string();
    let mut pos = 0;
    for m in sep.find_iter(value) {
        result.push_str(&speech_groups(&value[pos..m.start()])?.concat());
        result.push_str(m.as_str());
        pos = m.end();
    }
    result.push_str(&speech_groups(&value[pos..])?.concat());
    result.push_str(&c["suffix"]);
    Some(result)
}

fn fields(s: &str) -> String {
    static R: OnceLock<Regex> = OnceLock::new();
    let r = R.get_or_init(|| {
        let h = r"[ \t\u{00a0}\u{202f}]";
        let atom = numeric_atom();
        let group = format!(r"{atom}(?:(?:{h}+|{h}*,{h}*){atom})*");
        let label = format!(r"(?:(?:фонд|опись|дело|лист|том|короб)(?:{h}+(?:номер|№))?|архивный{h}+номер|номер|индекс|по{h}+цифрам|цифра{h}+за{h}+цифрой)");
        Regex::new(&format!(r"(?i)(?P<prefix>(?:\b{label}(?:{h}*[:№]{h}*|{h}+)|№{h}*))(?P<left>{group})(?:(?P<slash>{h}*/{h}*|{h}+дробь{h}+)(?P<right>{group}))?\b")).unwrap()
    });
    replace(s, r, |c| {
        let tail = &s[c.get(0)?.end()..];
        if digit_after_punctuation(tail, ".,")
            || tail.trim_start().starts_with('/')
            || tail.trim_start().starts_with("дробь")
        {
            return None;
        }
        // Currency and quantity units disambiguate a comma as a decimal,
        // not a split archive identifier.
        if c["left"].contains(',') {
            let word = tail.trim_start().to_lowercase();
            if [
                "рубл",
                "копе",
                "доллар",
                "евро",
                "килограмм",
                "метр",
                "процент",
            ]
            .iter()
            .any(|unit| word.starts_with(unit))
            {
                return None;
            }
        }
        // Do not collapse a prefix of an unfinished comma-separated value.
        // A following archive field is a genuine boundary.
        if let Some(rest) = tail.trim_start().strip_prefix(',') {
            let rest = rest.trim_start().to_lowercase();
            if ![
                "номер",
                "номера",
                "фонд",
                "опись",
                "дело",
                "лист",
                "том",
                "короб",
            ]
            .iter()
            .any(|label| rest.starts_with(label))
            {
                return None;
            }
        }
        let left = numeric_part(&c["left"], true)?;
        let mut result = format!("{}{left}", &c["prefix"]);
        if let Some(slash) = c.name("slash") {
            if slash.as_str().contains('/') {
                result.push_str(slash.as_str());
            } else {
                result.push('/');
            }
            result.push_str(&numeric_part(&c["right"], true)?);
        }
        Some(result)
    })
}
fn year(s: &str) -> Option<u32> {
    let s = s.to_lowercase();
    if ascii_digits(&s) {
        return (s.len() == 4).then(|| s.parse().ok()).flatten();
    }
    if let Some(value) = cardinal(&s).and_then(|n| u32::try_from(n).ok()) {
        return (1000..=2999).contains(&value).then_some(value);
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
    let d=D.get_or_init(||{let ord=alt(DAY.iter().map(|(x,_)|*x));let n=number_alt();let day=format!("(?:{ord}|{n}(?:\\s+{n})?)");let mon=alt(MONTHS.iter().map(|(x,_)|*x));let num=alt(VALUES.iter().chain(YEAR_ORD.iter()).map(|(x,_)|*x));Regex::new(&format!(r"(?i)(?P<day>[0-9]{{1,2}}|{day})\s+(?P<month>{mon})\s+(?P<year>[0-9]{{4}}|двухтысячного|(?:тысяча|две\s+тысячи)(?:\s+{num}){{0,3}})(?:\s+(?:года|год))?\b")).unwrap()});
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
        if digit_after_punctuation(tail, ".,")
            || tail.trim_start().starts_with("по ")
            || tail.trim_start().starts_with("до ")
            || prefix.trim_end().ends_with(" по")
            || prefix.trim_end().ends_with(" до")
        {
            return None;
        }
        let day = c["day"].to_lowercase();
        let dd = if ascii_digits(&day) {
            day.parse().ok()?
        } else {
            lookup(DAY, &day).or_else(|| cardinal(&day).and_then(|n| u32::try_from(n).ok()))?
        };
        let mm = lookup(MONTHS, &c["month"].to_lowercase())?;
        let yy = year(&c["year"])?;
        if !date_valid(dd, mm, yy) {
            return None;
        };
        Some(format!("{dd:02}.{mm:02}.{yy:04}"))
    })
}

/// Format a numeric utterance, contextual archive numbers and complete dates.
/// Preserve ordinary prose and separate list entries; never drop recognised digits.
pub(crate) fn format_dictated_text(text: &str) -> String {
    // Avoid scanning unexpectedly large inputs; keep the original text.
    if text.len() > 64 * 1024 || text.contains(['\n', '\r', '«', '»', '"', '`', '“', '”']) {
        return text.to_owned();
    }
    if let Some(list) = number_list_utterance(text) {
        return list;
    }
    if let Some(identifier) = grouped_identifier(text) {
        return identifier;
    }
    let text = dates(text);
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
            ("По цифрам: 12, 34.", "По цифрам: 1234."),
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
            "12, 34, 56.",
            "04 42 13/5/2.",
            "0, 3, 1, 6, 7, 1.5",
            "0, 3, 1, 6, 7, 1, неизвестно.",
            "Сумма 1 234 567 рублей.",
            "Дата: 04.12.2026.",
            "12:34.",
            "Номер: 1, 23 рубля.",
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
            ("Номер: пять, шесть.", "Номер: 56."),
            ("Номер: пять пять.", "Номер: 55."),
            ("Номер: сто двадцать пятнадцать.", "Номер: 12015."),
            ("Номер: 007/03.", "Номер: 007/03."),
            ("Дело номер семь дробь два, три.", "Дело номер 7/23."),
        ] {
            check(a, b);
        }
    }

    #[test]
    fn natural_numeric_utterances_and_lists() {
        for (a, b) in [
            ("Ноль три один шесть семь один.", "031671."),
            ("Ноль четыре сорок два тринадцать дробь пять.", "044213/5."),
            (
                "Номер ноль четыре сорок два тринадцать дробь пять.",
                "Номер 044213/5.",
            ),
            ("Номер: 12, 34.", "Номер: 1234."),
            ("Номер 42, тринадцать, пять.", "Номер 42135."),
            ("Номер: 1,23.", "Номер: 123."),
            ("Номер пять, шесть.", "Номер 56."),
            ("Дело семь дробь два.", "Дело 7/2."),
            ("Фонд двадцать три, опись два.", "Фонд 23, опись 2."),
            (
                "В архиве дело номер: 03 1 6 7 1.",
                "В архиве дело номер: 031671.",
            ),
            ("Номер: 03 1 6 7 1, опись 2.", "Номер: 031671, опись 2."),
            ("Один ноль пять пять два.", "10552."),
            ("Сорок два тринадцать пять.", "42135."),
            ("Сорок двадцать тридцать.", "402030."),
            ("Номер сорок, двадцать, тридцать.", "Номер 402030."),
            ("0042, 0013.", "0042, 0013."),
            ("04, 42, 13.", "04, 42, 13."),
            ("Номер 04, 42, 13.", "Номер 044213."),
            ("Сто двадцать три.", "123."),
            ("Две тысячи двадцать шесть.", "2026."),
            (
                "Один миллион сто двадцать три тысячи сорок пять.",
                "1123045.",
            ),
            ("1 234 567.", "1234567."),
            ("Сорок два, тринадцать, пять.", "42, 13, 5."),
            ("Номера сорок два, тринадцать и пять.", "Номера 42, 13 и 5."),
            ("Номера 04, 42, 13.", "Номера 04, 42, 13."),
            ("Номера один, два, три, четыре.", "Номера 1, 2, 3, 4."),
            ("Сорок два и тринадцать.", "42 и 13."),
            ("Номер сорок два и тринадцать.", "Номер 42 и 13."),
            ("Один, два, три.", "1, 2, 3."),
            ("Ноль, три, один, шесть, семь, один.", "031671."),
            ("0,3,1,6,7,1.", "031671."),
            ("0,3.", "0,3."),
        ] {
            check(a, b);
        }
    }

    #[test]
    fn dates_without_a_command() {
        for (a, b) in [
            ("Встретимся 23 декабря 2026 года.", "Встретимся 23.12.2026."),
            (
                "Двадцать третье декабря две тысячи двадцать шестого года.",
                "23.12.2026.",
            ),
            (
                "Двадцать три декабря две тысячи двадцать шесть.",
                "23.12.2026.",
            ),
            (
                "Пятнадцатое мая тысяча девятьсот восемьдесят пятого года.",
                "15.05.1985.",
            ),
            ("29 февраля 2024.", "29.02.2024."),
            (
                "Документ составлен пятнадцатого мая 2013 года в Москве.",
                "Документ составлен 15.05.2013 в Москве.",
            ),
            (
                "Двадцать девятое февраля две тысячи двадцать пятого года.",
                "Двадцать девятое февраля две тысячи двадцать пятого года.",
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
