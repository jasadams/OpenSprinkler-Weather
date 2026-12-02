//! Helpers that reproduce the numeric behaviour of the JavaScript original.

use serde_json::{Number, Value};

/// `Math.round`: rounds half towards positive infinity.
pub fn round(x: f64) -> f64 {
    let floor = x.floor();
    if x - floor >= 0.5 { floor + 1.0 } else { floor }
}

/// `Math.round( x * factor ) / factor`.
pub fn round_to(x: f64, factor: f64) -> f64 {
    round(x * factor) / factor
}

/// Converts a number to a JSON value the way `JSON.stringify` prints it: integral values without a
/// fractional part and non-finite values as `null`.
pub fn json_number(x: f64) -> Value {
    if !x.is_finite() {
        return Value::Null;
    }
    if x.fract() == 0.0 && x.abs() < 1e15 {
        return Value::Number(Number::from(x as i64));
    }
    Number::from_f64(x).map(Value::Number).unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_matches_math_round() {
        assert_eq!(round(0.5), 1.0);
        assert_eq!(round(1.5), 2.0);
        assert_eq!(round(-0.5), 0.0);
        assert_eq!(round(-1.5), -1.0);
        assert_eq!(round(2.4999), 2.0);
        assert_eq!(round(0.49999999999999994), 0.0);
    }

    #[test]
    fn json_number_formats_like_json_stringify() {
        assert_eq!(json_number(5.0).to_string(), "5");
        assert_eq!(json_number(-0.0).to_string(), "0");
        assert_eq!(json_number(0.345).to_string(), "0.345");
        assert_eq!(json_number(f64::NAN).to_string(), "null");
        assert_eq!(json_number(f64::INFINITY).to_string(), "null");
    }
}
