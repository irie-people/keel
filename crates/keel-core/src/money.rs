//! Money: integer micro-dollars, never floats.

use crate::provider::Usage;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::iter::Sum;
use std::ops::{Add, AddAssign, Sub};

/// An amount of US dollars, in millionths of a dollar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Usd(i64);

impl Usd {
    pub const ZERO: Usd = Usd(0);

    pub const fn from_micros(micros: i64) -> Self {
        Self(micros)
    }

    pub const fn micros(self) -> i64 {
        self.0
    }

    pub const fn from_cents(cents: i64) -> Self {
        Self(cents * 10_000)
    }

    pub const fn from_dollars(dollars: i64) -> Self {
        Self(dollars * 1_000_000)
    }

    /// Parse `"5"`, `"5.25"`, `"$0.0123"`, `"0.000001"`. More than six decimals
    /// are rounded half up. Negative amounts are allowed (`"-1.5"`).
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let (neg, s) = match s.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, s),
        };
        let s = s.strip_prefix('$').unwrap_or(s);
        if s.is_empty() {
            return None;
        }
        let (int, frac) = match s.split_once('.') {
            Some((i, f)) => (i, f),
            None => (s, ""),
        };
        if !int.chars().all(|c| c.is_ascii_digit()) || !frac.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        if int.is_empty() && frac.is_empty() {
            return None;
        }
        let int: i64 = if int.is_empty() { 0 } else { int.parse().ok()? };
        let mut micros: i64 = 0;
        let digits: Vec<u8> = frac.bytes().map(|b| b - b'0').collect();
        for i in 0..6 {
            micros = micros * 10 + i64::from(*digits.get(i).unwrap_or(&0));
        }
        if digits.get(6).is_some_and(|d| *d >= 5) {
            micros += 1;
        }
        let total = int.checked_mul(1_000_000)?.checked_add(micros)?;
        Some(Self(if neg { -total } else { total }))
    }

    /// Cost of `tokens` at `per_million` dollars per million tokens, rounded half up.
    pub fn for_tokens(tokens: u64, per_million: Usd) -> Usd {
        let n = i128::from(tokens) * i128::from(per_million.0);
        let q = (n + 500_000).div_euclid(1_000_000);
        Usd(i64::try_from(q).unwrap_or(if q < 0 { i64::MIN } else { i64::MAX }))
    }

    /// Six-decimal plain string, the serialized form: `"1.234500"`.
    pub fn to_decimal_string(self) -> String {
        let sign = if self.0 < 0 { "-" } else { "" };
        let a = self.0.unsigned_abs();
        format!("{sign}{}.{:06}", a / 1_000_000, a % 1_000_000)
    }
}

impl fmt::Display for Usd {
    /// `$12.34` at a dollar or more, `$0.0123` below (four decimals), `$0.00` for zero.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sign = if self.0 < 0 { "-" } else { "" };
        let a = self.0.unsigned_abs();
        if a == 0 {
            return write!(f, "$0.00");
        }
        if a >= 1_000_000 {
            let cents = (a + 5_000) / 10_000;
            write!(f, "{sign}${}.{:02}", cents / 100, cents % 100)
        } else {
            // Four decimals, rounded half up; $0.99995 and above round to a dollar.
            let tenth_millis = (a + 50) / 100;
            if tenth_millis >= 10_000 {
                write!(f, "{sign}$1.00")
            } else {
                write!(f, "{sign}$0.{tenth_millis:04}")
            }
        }
    }
}

impl Add for Usd {
    type Output = Usd;
    fn add(self, rhs: Usd) -> Usd {
        Usd(self.0.saturating_add(rhs.0))
    }
}

impl AddAssign for Usd {
    fn add_assign(&mut self, rhs: Usd) {
        self.0 = self.0.saturating_add(rhs.0);
    }
}

impl Sub for Usd {
    type Output = Usd;
    fn sub(self, rhs: Usd) -> Usd {
        Usd(self.0.saturating_sub(rhs.0))
    }
}

impl Sum for Usd {
    fn sum<I: Iterator<Item = Usd>>(iter: I) -> Usd {
        iter.fold(Usd::ZERO, |a, b| a + b)
    }
}

impl Serialize for Usd {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_decimal_string())
    }
}

impl<'de> Deserialize<'de> for Usd {
    /// Accepts a string (`"5.25"`, `"$5"`), an integer (dollars) or a float
    /// (dollars, as written in a config file).
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            S(String),
            I(i64),
            F(f64),
        }
        match Raw::deserialize(d)? {
            Raw::S(s) => Usd::parse(&s)
                .ok_or_else(|| serde::de::Error::custom(format!("not a dollar amount: {s:?}"))),
            Raw::I(i) => Ok(Usd::from_dollars(i)),
            // Go through the shortest decimal form so 0.1 means exactly 100_000 micros.
            Raw::F(x) => Usd::parse(&format!("{x}"))
                .ok_or_else(|| serde::de::Error::custom(format!("not a dollar amount: {x}"))),
        }
    }
}

/// Prices of a model, in dollars per million tokens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pricing {
    pub input: Usd,
    pub output: Usd,
    pub cache_read: Usd,
    pub cache_write: Usd,
}

impl Pricing {
    pub const FREE: Pricing = Pricing {
        input: Usd::ZERO,
        output: Usd::ZERO,
        cache_read: Usd::ZERO,
        cache_write: Usd::ZERO,
    };

    /// All four prices, in micro-dollars per MTok.
    pub const fn new(
        input_micros: i64,
        output_micros: i64,
        cache_read_micros: i64,
        cache_write_micros: i64,
    ) -> Pricing {
        Pricing {
            input: Usd::from_micros(input_micros),
            output: Usd::from_micros(output_micros),
            cache_read: Usd::from_micros(cache_read_micros),
            cache_write: Usd::from_micros(cache_write_micros),
        }
    }

    /// Input, output and cache-read prices per MTok in micro-dollars, with
    /// cache writes at Anthropic's 5-minute rate of 1.25x input.
    ///
    /// Cache reads are not a fixed share of input, so they are passed in:
    /// Claude Opus 5.5 reads at a twentieth ($4 in, $0.20 reads), Claude
    /// Sonnet 5.5 too ($2, $0.10), Claude Fable 5.2 at a fortieth ($8, $0.20).
    pub const fn per_mtok(
        input_micros: i64,
        output_micros: i64,
        cache_read_micros: i64,
    ) -> Pricing {
        Pricing::new(
            input_micros,
            output_micros,
            cache_read_micros,
            input_micros * 5 / 4,
        )
    }

    /// What `usage` cost at these prices.
    pub fn cost(&self, usage: &Usage) -> Usd {
        Usd::for_tokens(usage.input_tokens, self.input)
            + Usd::for_tokens(usage.output_tokens, self.output)
            + Usd::for_tokens(usage.cache_read_tokens, self.cache_read)
            + Usd::for_tokens(usage.cache_write_tokens, self.cache_write)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn parse_and_display() {
        assert_eq!(Usd::parse("5"), Some(Usd::from_dollars(5)));
        assert_eq!(Usd::parse("$0.0123"), Some(Usd::from_micros(12_300)));
        assert_eq!(Usd::parse("0.0000005"), Some(Usd::from_micros(1)));
        assert_eq!(Usd::parse("-1.5"), Some(Usd::from_micros(-1_500_000)));
        assert_eq!(Usd::parse("abc"), None);
        assert_eq!(Usd::parse("."), None);
        assert_eq!(Usd::from_micros(12_345_678).to_string(), "$12.35");
        assert_eq!(Usd::from_micros(12_300).to_string(), "$0.0123");
        assert_eq!(Usd::ZERO.to_string(), "$0.00");
        assert_eq!(Usd::from_micros(999_949).to_string(), "$0.9999");
        assert_eq!(
            Usd::from_micros(999_950).to_string(),
            "$1.00",
            "rounding up to a dollar"
        );
        assert_eq!(Usd::from_micros(-999_999).to_string(), "-$1.00");
        assert_eq!(Usd::from_micros(1_000_000).to_string(), "$1.00");
        assert_eq!(
            Usd::from_micros(5).to_string(),
            "$0.0000",
            "below a hundredth of a cent"
        );
    }

    #[test]
    fn for_tokens_rounds_and_saturates() {
        assert_eq!(
            Usd::for_tokens(1_000_000, Usd::from_dollars(4)),
            Usd::from_dollars(4)
        );
        assert_eq!(
            Usd::for_tokens(1, Usd::from_dollars(4)),
            Usd::from_micros(4)
        );
        assert_eq!(
            Usd::for_tokens(1, Usd::from_micros(400_000)),
            Usd::ZERO,
            "0.4 micros rounds down"
        );
        assert_eq!(
            Usd::for_tokens(1, Usd::from_micros(500_000)),
            Usd::from_micros(1),
            "0.5 rounds up"
        );
        assert_eq!(
            Usd::for_tokens(u64::MAX, Usd::from_dollars(1_000_000)),
            Usd::from_micros(i64::MAX)
        );
        assert_eq!(
            Usd::for_tokens(u64::MAX, Usd::from_dollars(-1_000_000)),
            Usd::from_micros(i64::MIN)
        );
    }

    #[test]
    fn serde_forms() {
        let u: Usd = serde_json::from_str("\"2.5\"").unwrap();
        assert_eq!(u, Usd::from_micros(2_500_000));
        let u: Usd = serde_json::from_str("0.1").unwrap();
        assert_eq!(u, Usd::from_micros(100_000));
        let u: Usd = serde_json::from_str("3").unwrap();
        assert_eq!(u, Usd::from_dollars(3));
        assert_eq!(
            serde_json::to_string(&Usd::from_micros(1)).unwrap(),
            "\"0.000001\""
        );
    }

    #[test]
    fn pricing_cost() {
        let p = Pricing::per_mtok(4_000_000, 20_000_000, 200_000); // Opus 5.5: $4 / $20, reads $0.20
        let u = Usage {
            input_tokens: 1_000_000,
            output_tokens: 100_000,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        };
        assert_eq!(p.cost(&u), Usd::from_dollars(6));
        let cached = Usage {
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 1_000_000,
            cache_write_tokens: 1_000_000,
        };
        assert_eq!(
            p.cost(&cached),
            Usd::from_micros(200_000 + 5_000_000),
            "reads $0.20, writes $5"
        );
        assert_eq!(Pricing::FREE.cost(&cached), Usd::ZERO);
    }

    proptest! {
        #[test]
        fn decimal_string_round_trips(m in -10_000_000_000_000i64..10_000_000_000_000i64) {
            let u = Usd::from_micros(m);
            prop_assert_eq!(Usd::parse(&u.to_decimal_string()), Some(u));
        }
    }
}
