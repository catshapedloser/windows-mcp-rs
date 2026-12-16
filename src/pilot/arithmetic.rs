//! A deliberately closed grammar for common spoken and typed arithmetic.
//! Entire utterance or nothing. No code evaluation, files, vision or provider.
#[cfg(any(target_os = "macos", test))]
pub(super) mod proof;
#[derive(Debug, PartialEq, Eq, Clone)]
pub struct Answer {
    pub expression: String,
    pub value: String,
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct Number(i128, i128);
impl Number {
    fn ratio(n: i128, d: i128) -> Option<Self> {
        if d == 0 {
            return None;
        }
        let (mut a, mut b) = (n.checked_abs()?, d.checked_abs()?);
        while b != 0 {
            (a, b) = (b, a % b)
        }
        let sign = d.signum();
        Some(Self(n / a * sign, d / a * sign))
    }
    fn decimal(raw: &str) -> Option<Self> {
        let (a, b) = if let Some((a, b)) = raw.split_once('.') {
            if b.is_empty() {
                return None;
            }
            (a, b)
        } else {
            (raw, "")
        };
        if a.is_empty() && b.is_empty() || b.len() > 12 {
            return None;
        }
        if a.contains(',') {
            let mut groups = a.split(',');
            if !(1..=3).contains(&groups.next()?.len()) || groups.any(|v| v.len() != 3) {
                return None;
            }
        }
        let t = format!("{}{b}", a.replace(',', ""));
        if t.len() > 22 || !t.bytes().all(|v| v.is_ascii_digit()) {
            return None;
        }
        Self::ratio(t.parse().ok()?, 10_i128.pow(b.len() as u32))
    }
    fn apply(self, op: &str, r: Self) -> Option<Self> {
        let Self(a, b) = self;
        let Self(c, d) = r;
        match op {
            "+" | "-" => {
                let q = a.checked_mul(d)?;
                let p = b.checked_mul(c)?;
                Self::ratio(
                    if op == "+" {
                        q.checked_add(p)?
                    } else {
                        q.checked_sub(p)?
                    },
                    b.checked_mul(d)?,
                )
            }
            "*" => Self::ratio(a.checked_mul(c)?, b.checked_mul(d)?),
            "/" => Self::ratio(a.checked_mul(d)?, b.checked_mul(c)?),
            _ => None,
        }
    }
    fn render(self) -> Option<String> {
        let n = self.0.checked_abs()?;
        let d = self.1;
        let mut output = (n / d).to_string();
        let mut rem = n % d;
        let mut decimals = 0;
        if rem != 0 {
            output.push('.')
        }
        while rem != 0 && decimals < 12 {
            rem = rem.checked_mul(10)?;
            output.push(char::from_digit((rem / d) as u32, 10)?);
            rem %= d;
            decimals += 1;
        }
        // Show nonterminating or very small results as an exact fraction.
        if rem != 0 {
            return Some(format!("{}/{}", self.0, self.1));
        }
        if self.0 < 0 {
            output.insert(0, '−')
        }
        Some(output)
    }
}
pub(super) fn small(s: &str) -> Option<i128> {
    [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
    ]
    .iter()
    .position(|&x| s == x)
    .map(|n| n as i128)
    .or_else(|| {
        [
            "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
        ]
        .iter()
        .position(|&x| s == x)
        .map(|n| 10 * (n as i128 + 2))
    })
}
fn spoken(words: &[&str]) -> Option<i128> {
    if let Some(i) = words.iter().position(|&w| w == "thousand") {
        let hi = spoken(&words[..i])?;
        let tail = &words[i + 1..];
        let lo = if tail.is_empty() {
            0
        } else {
            spoken(tail.strip_prefix(&["and"]).unwrap_or(tail))?
        };
        if !(1..1000).contains(&hi) || lo >= 1000 {
            return None;
        }
        return Some(hi * 1000 + lo);
    }
    if let [n, "hundred", tail @ ..] = words {
        let hi = small(n)?;
        let lo = if tail.is_empty() {
            0
        } else {
            spoken(tail.strip_prefix(&["and"]).unwrap_or(tail))?
        };
        if !(1..10).contains(&hi) || lo >= 100 {
            return None;
        }
        return Some(hi * 100 + lo);
    }
    match words {
        [n] => small(n),
        [t, n] if small(t)? >= 20 && (1..10).contains(&small(n)?) => Some(small(t)? + small(n)?),
        _ => None,
    }
}
fn operand(words: &[&str]) -> Option<Number> {
    let (negative, tail) = match words {
        ["negative" | "-", rest @ ..] => (true, rest),
        _ => (false, words),
    };
    let n = if let [digits] = tail {
        Number::decimal(digits).or_else(|| spoken(tail).map(|n| Number(n, 1)))?
    } else if let Some(i) = tail.iter().position(|s| *s == "point") {
        let whole = spoken(&tail[..i])?;
        let mut raw = format!("{whole}.");
        for s in &tail[i + 1..] {
            raw.push(char::from_digit(small(s)? as u32, 10)?)
        }
        Number::decimal(&raw)?
    } else {
        Number(spoken(tail)?, 1)
    };
    Some(if negative { Number(-n.0, n.1) } else { n })
}
pub fn calculate(input: &str) -> Option<Answer> {
    if input.len() > 256 {
        return None;
    }
    let raw = input
        .trim()
        .trim_end_matches(['?', '.', '!'])
        .to_ascii_lowercase()
        .replace('’', "'")
        .replace('−', "-")
        .replace("multiplied by", "*")
        .replace("divided by", "/")
        .replace("percent of", "%")
        .replace("% of", "%");
    let mut s = raw.trim();
    for p in [
        "hey pilot, ",
        "hey pilot ",
        "pilot, ",
        "pilot ",
        "please ",
        "can you tell me ",
        "tell me ",
        "what's ",
        "what is ",
        "how much is ",
        "calculate ",
        "compute ",
        "solve ",
    ] {
        if let Some(rest) = s.strip_prefix(p) {
            s = rest.trim()
        }
    }
    s = s.trim_end_matches(" please").trim_end_matches('=').trim();
    let chars = s.chars().collect::<Vec<_>>();
    let mut buf = String::new();
    for (i, c) in chars.iter().copied().enumerate() {
        let before = i.checked_sub(1).and_then(|n| chars.get(n));
        let after = chars.get(i + 1);
        if c == '-'
            && before.is_some_and(char::is_ascii_alphabetic)
            && after.is_some_and(char::is_ascii_alphabetic)
        {
            buf.push(' ');
        } else if matches!(c, '-' | '/')
            && before.is_some_and(char::is_ascii_digit)
            && after.is_some_and(char::is_ascii_digit)
        {
            // Glued digits are a phone number, date or range, not a sum.
            buf.push(c)
        } else if "+-*/×÷%".contains(c)
            || (c == 'x'
                && before.is_some_and(char::is_ascii_digit)
                && after.is_some_and(char::is_ascii_digit))
        {
            buf.extend([' ', c, ' ']);
        } else {
            buf.push(c)
        }
    }
    let parts = buf.split_whitespace().collect::<Vec<_>>();
    let mut kind = None;
    for (i, word) in parts.iter().copied().enumerate() {
        if i == 0 {
            continue;
        }
        let op = match word {
            "plus" | "+" => "+",
            "minus" | "-" => "-",
            "times" | "×" | "x" | "*" => "*",
            "/" | "÷" => "/",
            "%" => "%",
            _ => continue,
        };
        if kind.is_some() {
            return None;
        }
        kind = Some((op, i));
    }
    let (op, i) = kind?;
    let a = operand(&parts[..i])?;
    let b = operand(&parts[i + 1..])?;
    let sign = match op {
        "*" => "×",
        "/" => "÷",
        "-" => "−",
        "%" => "% of",
        _ => "+",
    };
    let expression = format!("{} {} {}", a.render()?, sign, b.render()?);
    let value = match op {
        "/" if b.0 == 0 => "Cannot divide by zero".into(),
        "%" => a.apply("/", Number(100, 1))?.apply("*", b)?.render()?,
        _ => a.apply(op, b)?.render()?,
    };
    Some(Answer { expression, value })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn natural_calculations() {
        for (text, answer) in [
            ("What’s seventeen times twenty-three?", "391"),
            ("17x23", "391"),
            ("66 × 11", "726"),
            ("6.25% of 1,200?", "75"),
            ("How much is twelve percent of two hundred and fifty?", "30"),
            ("what is two thousand and five divided by five?", "401"),
            ("One point five plus 3", "4.5"),
            ("0.10 + 0.20", "0.3"),
            ("1 / 3", "1/3"),
            ("four divided by zero", "Cannot divide by zero"),
            ("Pilot, calculate eleven minus 73 please.", "−62"),
            ("0.001 * 0.006", "0.000006"),
            ("17 multiplied by 15", "255"),
        ] {
            assert_eq!(
                calculate(text).map(|s| s.value),
                Some(answer.into()),
                "{text}"
            )
        }
    }
    #[test]
    fn no_partial_matches() {
        for text in [
            "Review 12 times 23 in a file",
            "100-20-2",
            "Friday at 1:30",
            "3*4 then send",
            "2026-12-21",
            "17 times",
            "two one plus six",
            "100,22 * 3",
            "2 * 99.2.2",
            "0;shutdown / 2",
            "a million+1",
            "999999999999999999999*999999999999999999999",
            "14% of 22 and open excel",
            "555-0134",
            "9-5",
            "12/21",
            "24/7",
        ] {
            assert_eq!(calculate(text), None, "{text}")
        }
    }
}
