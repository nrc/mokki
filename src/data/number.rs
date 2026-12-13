use std::{
    cmp::Ordering,
    fmt,
    hash::{Hash, Hasher},
    ops::Range,
    str::FromStr,
};

use serde::{Deserialize, Serialize};

/// A number, from the log or from a typed line.
///
/// A whole number is kept whole rather than as an `f64`, which cannot tell
/// integers apart past 2^53 -- and ids and times in nanoseconds are past it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(untagged, from = "serde_json::Number")]
pub enum Number {
    /// From `i64::MIN` to `u64::MAX`, which are the whole numbers read whole
    /// from JSON.
    Int(i128),
    /// Never a whole number in the range of an `Int`, so that equal numbers
    /// are equal however they were written: made with `From<f64>`, which sees
    /// to it.
    Float(f64),
}

impl Number {
    /// The number, or the nearest an `f64` has to it, for arithmetic.
    pub fn as_f64(self) -> f64 {
        match self {
            Number::Int(i) => i as f64,
            Number::Float(f) => f,
        }
    }
}

impl From<f64> for Number {
    fn from(f: f64) -> Number {
        // The end is 2^64, which is what `u64::MAX` rounds up to.
        const WHOLE: Range<f64> = i64::MIN as f64..u64::MAX as f64;
        match f.fract() == 0.0 && WHOLE.contains(&f) {
            true => Number::Int(f as i128),
            false => Number::Float(f),
        }
    }
}

impl From<u64> for Number {
    fn from(n: u64) -> Number {
        Number::Int(n.into())
    }
}

/// How a session file holds one. Files used to hold every number as a float,
/// so `3.0` has to read as `3`.
impl From<serde_json::Number> for Number {
    fn from(n: serde_json::Number) -> Number {
        n.as_i128()
            .map_or_else(|| n.as_f64().unwrap_or(f64::NAN).into(), Number::Int)
    }
}

impl FromStr for Number {
    type Err = std::num::ParseFloatError;

    fn from_str(s: &str) -> Result<Number, Self::Err> {
        match s.parse() {
            Ok(i) if (i64::MIN.into()..=u64::MAX.into()).contains(&i) => Ok(Number::Int(i)),
            _ => s.parse::<f64>().map(Number::from),
        }
    }
}

impl PartialOrd for Number {
    fn partial_cmp(&self, other: &Number) -> Option<Ordering> {
        match (*self, *other) {
            (Number::Int(a), Number::Int(b)) => Some(a.cmp(&b)),
            (Number::Float(a), Number::Float(b)) => a.partial_cmp(&b),
            // Never equal, and as `f64`s only look it when the whole number
            // has been rounded up to the limit the float is at.
            (Number::Int(a), Number::Float(b)) => {
                Some((a as f64).partial_cmp(&b)?.then(Ordering::Less))
            }
            (Number::Float(_), Number::Int(_)) => other.partial_cmp(self).map(Ordering::reverse),
        }
    }
}

/// By hand for the float, which has no `Hash` of its own. Two which are equal
/// have the same bits, since zero is an `Int`.
impl Hash for Number {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Number::Int(i) => i.hash(state),
            Number::Float(f) => f.to_bits().hash(state),
        }
    }
}

impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Number::Int(i) => i.fmt(f),
            Number::Float(x) => x.fmt(f),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number(text: &str) -> Number {
        text.parse().unwrap()
    }

    #[test]
    fn whole_numbers_an_f64_cannot_tell_apart_are_told_apart() {
        let (a, b) = (number("9007199254740992"), number("9007199254740993"));
        assert_eq!(a.as_f64(), b.as_f64());
        assert!(a < b);
        assert_eq!(b.to_string(), "9007199254740993");
    }

    #[test]
    fn a_number_is_the_same_however_it_was_written() {
        assert_eq!(number("3.0"), number("3"));
        assert_eq!(number("-0.0"), number("0"));
        assert_eq!(number("3.50"), number("3.5"));
    }

    #[test]
    fn whole_numbers_and_floats_are_ordered_together() {
        let sorted = [
            "-1e300",
            "-2",
            "-1.5",
            "0",
            "1.5",
            "2",
            "9223372036854775807",
            "9223372036854775808",
            "18446744073709551615",
            "1e300",
        ];
        for pair in sorted.windows(2) {
            let (a, b) = (number(pair[0]), number(pair[1]));
            assert!(a < b && b > a, "{a} {b}");
        }
        // The one pair which rounds to the same `f64`.
        assert!(number("18446744073709551615") < number("18446744073709551616"));
    }

    #[test]
    fn a_number_goes_through_a_session_file_and_one_saved_as_a_float_still_reads() {
        for (json, expected) in [
            ("3", "3"),
            ("3.0", "3"),
            ("1.5", "1.5"),
            ("9007199254740993", "9007199254740993"),
            ("18446744073709551615", "18446744073709551615"),
        ] {
            let read: Number = serde_json::from_str(json).unwrap();
            assert_eq!(read, number(expected), "{json}");
            assert_eq!(serde_json::to_string(&read).unwrap(), expected);
        }
    }
}
