//! Timezone and sunrise/sunset for a location, ported from `getTimeData` and `getTimezone` in `weather.ts`.

use crate::error::ErrorCode;
use crate::suncalc;
use chrono::{DateTime, Offset, TimeZone, Utc};
use std::sync::OnceLock;

pub struct TimeData {
    /// The UTC offset in minutes (positive east of Greenwich).
    pub timezone: i32,
    /// Minutes after local midnight; `None` when the sun does not rise.
    pub sunrise: Option<i64>,
    /// Minutes after local midnight; `None` when the sun does not set.
    pub sunset: Option<i64>,
}

fn finder() -> &'static tzf_rs::DefaultFinder {
    static FINDER: OnceLock<tzf_rs::DefaultFinder> = OnceLock::new();
    FINDER.get_or_init(tzf_rs::DefaultFinder::new)
}

/// Warms the timezone boundary data so the first request does not pay for loading it.
pub fn preload() {
    finder();
}

pub fn get_time_data(now: DateTime<Utc>, latitude: f64, longitude: f64) -> Result<TimeData, ErrorCode> {
    let name = finder().get_tz_name(longitude, latitude);
    let zone: chrono_tz::Tz = name.parse().map_err(|_| ErrorCode::UnexpectedError)?;
    let offset_minutes = zone.offset_from_utc_datetime(&now.naive_utc()).fix().local_minus_utc() / 60;

    let (rise, set) = suncalc::rise_and_set(now.timestamp_millis() as f64, latitude, longitude, suncalc::SUNRISE_ANGLE);
    let minutes_of_day = |ms: f64| {
        if ms.is_nan() {
            None
        } else {
            let shifted = ms + offset_minutes as f64 * 60_000.0;
            Some(((shifted / 60_000.0).floor() as i64).rem_euclid(24 * 60))
        }
    };

    Ok(TimeData { timezone: offset_minutes, sunrise: minutes_of_day(rise), sunset: minutes_of_day(set) })
}

/// Encodes a UTC offset (in minutes) in the format the OpenSprinkler firmware expects: quarter hours, offset
/// by 12 hours.
pub fn encode_timezone(offset_minutes: i32) -> i32 {
    let mut hour = (offset_minutes as f64 / 60.0).floor();
    let minute = (offset_minutes % 60) as f64;
    let quarters = ((minute / 15.0).trunc()) / 4.0;
    hour += if hour >= 0.0 { quarters } else { -quarters };
    ((hour + 12.0) * 4.0).trunc() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_timezones_like_the_original() {
        assert_eq!(encode_timezone(0), 48);
        assert_eq!(encode_timezone(660), 92); // Sydney, UTC+11
        assert_eq!(encode_timezone(600), 88); // UTC+10
        assert_eq!(encode_timezone(-300), 28); // New York, UTC-5
        assert_eq!(encode_timezone(330), 70); // India, UTC+5:30
        // Expected values come from running the original `getTimezone` under Node.
        assert_eq!(encode_timezone(-210), 34); // Newfoundland, UTC-3:30
        assert_eq!(encode_timezone(-570), 10);
        assert_eq!(encode_timezone(545), 84); // Nepal, UTC+5:45 is not a whole quarter in the original
        assert_eq!(encode_timezone(765), 99); // Chatham Islands, UTC+12:45
    }

    #[test]
    fn sydney_time_data() {
        let now = DateTime::from_timestamp(1796198490, 0).unwrap();
        let data = get_time_data(now, -33.9465, 151.1731).unwrap();
        assert_eq!(data.timezone, 660);
        assert_eq!(data.sunrise, Some(338));
        assert_eq!(data.sunset, Some(1193));
    }
}
