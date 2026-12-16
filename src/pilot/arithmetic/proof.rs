//! Independent result check. Nothing in this file generates control input.
//! Evaluate the proposed math against the original value, before any action,
//! then compare it with Calculator's final visible field. No expressions
//! are evaluated as code and no provider text can substitute for the field.
use super::Number;

fn field(s: &str) -> Option<(Number, usize)> {
    if s.is_empty() || s.len() > 72 || s.chars().any(char::is_whitespace) {
        return None;
    }
    let negative = s.starts_with(['−', '-']);
    let v = if negative {
        &s[s.chars().next()?.len_utf8()..]
    } else {
        s
    };
    let mut n = Number::decimal(v)?;
    if negative {
        n.0 = -n.0
    }
    Some((n, v.split_once('.').map_or(0, |(_, b)| b.len())))
}
struct Parser<'a> {
    text: &'a str,
    prior: Option<Number>,
    operations: u8,
    pattern: String,
    numbers: Vec<Number>,
}
impl Parser<'_> {
    fn take(&mut self, c: char) -> bool {
        if let Some(s) = self.text.strip_prefix(c) {
            self.text = s;
            true
        } else {
            false
        }
    }
    fn value(&mut self, depth: u8) -> Option<Number> {
        if depth > 10 {
            return None;
        }
        let negative = self.take('-');
        let mut v = if self.take('(') {
            let n = self.expr(depth + 1)?;
            if !self.take(')') {
                return None;
            }
            n
        } else if self.take('@') {
            self.prior?
        } else {
            let end = self
                .text
                .bytes()
                .take_while(|b| b.is_ascii_digit() || *b == b'.')
                .count();
            let (n, r) = self.text.split_at(end);
            self.text = r;
            let amount = Number::decimal(n)?;
            self.pattern.push('n');
            self.numbers.push(amount);
            amount
        };
        if negative {
            self.pattern.push('~');
            v.0 = -v.0
        }
        if self.take('%') {
            self.pattern.push('%');
            self.operations += 1;
            v = v.apply("/", Number(100, 1))?
        }
        Some(v)
    }
    fn product(&mut self, depth: u8) -> Option<Number> {
        let mut left = self.value(depth)?;
        loop {
            let op = if self.take('*') {
                "*"
            } else if self.take('/') {
                "/"
            } else {
                break;
            };
            self.operations += 1;
            left = left.apply(op, self.value(depth)?)?;
            self.pattern.push_str(op);
        }
        Some(left)
    }
    fn expr(&mut self, depth: u8) -> Option<Number> {
        let mut left = self.product(depth)?;
        loop {
            let op = if self.take('+') {
                "+"
            } else if self.take('-') {
                "-"
            } else {
                break;
            };
            self.operations += 1;
            left = left.apply(op, self.product(depth)?)?;
            self.pattern.push_str(op);
        }
        Some(left)
    }
}

/// A validated mathematical expression with no input, labels or prose. Only
/// a fresh result read back from the named app can bind it to another turn.
#[derive(Clone)]
pub(in crate::pilot) struct Expression {
    math: String,
    pattern: String,
    numbers: Vec<Number>,
}

/// An operator can correct one number in a verified expression. This only
/// checks the model's decision. No part of the expression can drive input.
pub(in crate::pilot) struct Correction {
    prior: Expression,
    replacement: Number,
    // If the operator named the old value too, constrain the change to
    // that one operand. A repeated operand has no unambiguous position.
    original: Option<Number>,
}
impl Correction {
    fn requested(raw: &str) -> Option<(Option<Number>,Number)> {
        if raw.len()>600 || raw.replace('−',"-").split('-').skip(1)
            .any(|part|part.trim_start().starts_with(|c:char|c.is_ascii_digit())){
            return None;
        }
        let lower = raw.to_lowercase();
        let words: Vec<_> = lower
            .split(|c: char| !c.is_alphanumeric() && !matches!(c, '.' | ','))
            .map(|s| s.trim_matches(',').trim_end_matches('.'))
            .filter(|s| !s.is_empty())
            .collect();
        let mut fields = Vec::with_capacity(2);
        let mut i = 0;
        while i < words.len() {
            let cap = words.len().min(i + 10);
            if let Some((end, n)) = (i + 1..=cap)
                .rev()
                .find_map(|end| super::operand(&words[i..end]).map(|n| (end, n)))
            {
                if fields.len()==2{return None}
                fields.push((i,end,n));
                i = end;
            } else {
                i += 1
            }
        }
        match fields.as_slice() {
            [(_,_,new)] => Some((None,*new)),
            [(_,end,first),(start,_,second)] => {
                // Parse the relationship, not the names or units in between.
                // This produces a postcondition only. Pilot still has to
                // observe the window, choose, enter and verify the expression.
                let between = &words[*end..*start];
                let reverse = between.windows(2).any(|s| matches!(s,["instead","of"]|["rather","than"]));
                let forward = between.contains(&"to") || (between.contains(&"with") && words.contains(&"replace"));
                match (reverse,forward) {
                    (true,false)=>Some((Some(*second),*first)),
                    (false,true)=>Some((Some(*first),*second)),
                    _=>None,
                }
            }
            _=>None
        }
    }
    pub fn new(prior: &Expression, raw: &str) -> Option<Self> {
        let (original, replacement) = Self::requested(raw)?;
        if let Some(old) = original {
            if old == replacement || prior.numbers.iter().filter(|&&n|n==old).count()!=1{return None}
        }
        Some(Self {
            prior: prior.clone(),
            original,
            replacement,
        })
    }
    pub fn has_named_source(&self) -> bool { self.original.is_some() }
    pub fn previous(&self) -> &str {
        &self.prior.math
    }
    pub fn accepts(&self, goal: &Goal) -> bool {
        let Some(next) = &goal.expression else {
            return false;
        };
        // Postorder notation distinguishes (a*b)+c from a*(b+c) and
        // tolerates equivalent formatting such as redundant parentheses.
        if self.prior.pattern != next.pattern {
            return false;
        }
        let mut changes = self
            .prior
            .numbers
            .iter()
            .zip(&next.numbers)
            .filter(|(old, new)| old != new);
        let Some((old, new)) = changes.next() else {
            return false;
        };
        self.original.is_none_or(|n|n==*old) && *new == self.replacement && changes.next().is_none()
    }
}

pub(in crate::pilot) struct Goal {
    result: Number,
    pub expression: Option<Expression>,
    pub continues: bool,
}
impl Goal {
    pub fn parse(formula: &str, prior: Option<&str>) -> Option<Self> {
        if formula.len() > 150 || formula.is_empty() {
            return None;
        }
        let clean = formula
            .replace('×', "*")
            .replace('÷', "/")
            .replace('−', "-");
        if !clean.is_ascii() {
            return None;
        }
        // Ignore spaces between tokens but never silently concatenate digits.
        let mut parts = String::new();
        for part in clean.split_ascii_whitespace() {
            if parts.ends_with(|c: char| c.is_ascii_digit() || c == '.')
                && part.starts_with(|c: char| c.is_ascii_digit() || c == '.')
            {
                return None;
            }
            parts.push_str(part);
        }
        let mut p = Parser {
            text: &parts,
            prior: prior.and_then(field).map(|v| v.0),
            operations: 0,
            pattern: String::new(),
            numbers: Vec::new(),
        };
        let result = p.expr(0)?;
        if !p.text.is_empty() || p.operations == 0 {
            return None;
        }
        let continues = parts.contains('@');
        Some(Self {
            result,
            continues,
            expression: (!continues).then_some(Expression {
                pattern: p.pattern,
                numbers: p.numbers,
                math: parts,
            }),
        })
    }
    pub fn matches(&self, actual: &str) -> bool {
        let Some((actual, places)) = field(actual) else {
            return false;
        };
        if actual.0 == self.result.0 && actual.1 == self.result.1 {
            return true;
        }
        // Non-terminating fractions are rounded by the real display. Never
        // count an integer, a cent, or a low precision guess as close enough.
        if places < 6 {
            return false;
        }
        let Some(delta) = self.result.apply("-", actual) else {
            return false;
        };
        delta
            .0
            .checked_abs()
            .and_then(|n| n.checked_mul(2 * 10_i128.pow(places as u32)))
            .is_some_and(|n| n <= delta.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_residual_expression_is_not_success() {
        let g = Goal::parse("214.80 / 4", Some("110.33+18.50")).unwrap();
        assert!(g.matches("53.7") && g.matches("53.70"));
        assert!(!g.continues && !g.matches("164.03") && !g.matches("53.71"));
        let g = Goal::parse("(@+18.50)/3", Some("110.33")).unwrap();
        assert!(g.continues && g.matches("42.94333333"));
        assert!(!g.matches("42.94") && !g.matches("116.49666667"));
        assert!(Goal::parse("@ * (1 + 18%)", Some("71.5"))
            .unwrap()
            .matches("84.37"));
        assert!(Goal::parse("(8 - 10) × 1000", None)
            .unwrap()
            .matches("−2,000"));
    }
    #[test]
    fn changing_one_term_preserves_the_verified_calculation() {
        let prior = Goal::parse("8*27.5+34", None).unwrap().expression.unwrap();
        for phrase in [
            "Make that 12 kits.",
            "Actually twelve, keep shipping the same.",
        ] {
            let change = Correction::new(&prior, phrase).unwrap();
            assert!(change.accepts(&Goal::parse("(12×27.50)+34.0", None).unwrap()));
            for bad in [
                "@+12",
                "8*27.50+34",
                "12*27.5+35",
                "12*(27.5+34)",
                "13*27.5+34",
                "12+27.5+34",
            ] {
                assert!(
                    !change.accepts(&Goal::parse(bad, Some("254")).unwrap()),
                    "{bad}"
                );
            }
        }
        assert!(Correction::new(&prior, "Change to 12 and 13").is_none());
        let change = Correction::new(&prior, "Use $29.95 instead.").unwrap();
        assert!(change.accepts(&Goal::parse("8*29.95+34", None).unwrap()));
        assert!(Goal::parse("@/2", Some("254"))
            .unwrap()
            .expression
            .is_none());
    }
    #[test]
    fn corrections_with_both_values_preserve_the_other_terms() {
        let previous=Goal::parse("18*7.25+14",None).unwrap().expression.unwrap();
        for words in [
            "Actually make it 24 badge reels instead of 18. Keep shipping the same.",
            "Please change the quantity from eighteen to twenty four.",
            "Use 24 units rather than 18", "Replace 18 items with 24."
        ] {
            let check=Correction::new(&previous,words).expect(words);
            assert!(check.accepts(&Goal::parse("24 * 7.25 + 14",None).unwrap()),"{words}");
            for wrong in ["18*24+14", "18*7.25+24","24*7.25+18","24*(7.25+14)"]{
                assert!(!check.accepts(&Goal::parse(wrong,None).unwrap()),"{words} {wrong}");
            }
        }
        let dollars=Correction::new(&previous,"Change $7.25 to $6.50").unwrap();
        assert!(dollars.accepts(&Goal::parse("18*6.50+14",None).unwrap()));
        let ambiguous=Goal::parse("6*(6+3)",None).unwrap().expression.unwrap();
        assert!(Correction::new(&ambiguous,"Replace 6 with 7").is_none());
        for words in [
            "Change from 20 to 24", "Change from 18 to 18", "Use 24 or 18",
            "Make it 24 instead of 18 and 12 for delivery", "Change 18 to -24",
            "Change 18 instead of 7.25 to 12", "Use 24 instead of 16"
        ]{assert!(Correction::new(&previous,words).is_none(),"{words}")}
    }
    #[test]
    fn reject_partial_arbitrary_and_invalid_values() {
        for s in [
            "",
            "  ",
            "@+1",
            "53.70",
            "two",
            "5/0",
            "11 9*2",
            "1+2=3",
            "5+1!",
            "()",
            "(2+2",
            "+",
            "*2",
            "1.0.2+3",
            "1+3;echo test",
            "999999999999999999999*999999999999999999999",
        ] {
            assert!(Goal::parse(s, None).is_none(), "{s}")
        }
        for v in ["0+7", "seven", "Error", "", "70", "7.01", "7,0", "7 "] {
            assert!(!Goal::parse("2+5", None).unwrap().matches(v))
        }
    }
}
