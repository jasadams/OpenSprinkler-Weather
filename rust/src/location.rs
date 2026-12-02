//! Resolving the `loc` parameter to coordinates.

use crate::error::ErrorCode;
use regex::Regex;
use std::sync::LazyLock;

static PWS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:pws|icao|zmw):").unwrap());

static GPS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[-+]?([1-8]?\d(\.\d+)?|90(\.0+)?),\s*[-+]?(180(\.0+)?|((1[0-7]\d)|([1-9]?\d))(\.\d+)?)$").unwrap()
});

/// Resolves a location to `(latitude, longitude)`. Only `latitude,longitude` pairs are supported: the original's
/// default geocoder, the Weather Underground autocomplete service, no longer exists, so any other place name
/// gets the error the original gives when that service cannot be reached.
pub fn resolve_coordinates(location: &str) -> Result<(f64, f64), ErrorCode> {
    if location.is_empty() || PWS.is_match(location) {
        return Err(ErrorCode::InvalidLocationFormat);
    }
    if !GPS.is_match(location) {
        return Err(ErrorCode::LocationServiceApiError);
    }
    let (lat, lon) = location.split_once(',').expect("the pattern requires a comma");
    let parse = |s: &str| s.trim().parse::<f64>().map_err(|_| ErrorCode::InvalidLocationFormat);
    Ok((parse(lat)?, parse(lon)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_coordinate_pairs() {
        assert_eq!(resolve_coordinates("-33.9465,151.1731"), Ok((-33.9465, 151.1731)));
        assert_eq!(resolve_coordinates("+40, -74.5"), Ok((40.0, -74.5)));
        assert_eq!(resolve_coordinates("90,180"), Ok((90.0, 180.0)));
    }

    #[test]
    fn rejects_everything_else() {
        for bad in ["", "pws:KNYNEWYO1", "icao:YSSY", "zmw:00000.1.94767"] {
            assert_eq!(resolve_coordinates(bad), Err(ErrorCode::InvalidLocationFormat), "{bad}");
        }
        for bad in ["01002", "91,0", "0,181", "1,2,3", "Sydney"] {
            assert_eq!(resolve_coordinates(bad), Err(ErrorCode::LocationServiceApiError), "{bad}");
        }
    }
}
