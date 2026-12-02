//! Potential evapotranspiration (ETo) maths, ported from `EToAdjustmentMethod.ts`.

use crate::suncalc;
use chrono::{DateTime, Datelike, Utc};
use std::f64::consts::PI;

/// Data used to calculate ETo, taken from a window of several days.
#[derive(Clone, Debug)]
pub struct EToData {
    /// Unix epoch seconds of the start of the window.
    pub period_start_time: i64,
    /// Fahrenheit.
    pub min_temp: f64,
    /// Fahrenheit.
    pub max_temp: f64,
    /// Percent.
    pub min_humidity: f64,
    /// Percent.
    pub max_humidity: f64,
    /// kWh per square metre per day.
    pub solar_radiation: f64,
    /// Miles per hour.
    pub wind_speed: f64,
    /// Inches.
    pub precip: f64,
    pub precip_observed: f64,
    pub precip_forecast: f64,
}

/// Cloud coverage over a period of time. Times are milliseconds since the Unix epoch.
#[derive(Clone, Copy, Debug)]
pub struct CloudCoverInfo {
    pub start_ms: i64,
    pub end_ms: i64,
    /// Fraction of the sky covered, 0 to 1.
    pub cloud_cover: f64,
}

/// Reference potential evapotranspiration using the Penman-Monteith (FAO-56) method.
/// `elevation` is in feet; the result is in inches per day.
pub fn calculate_eto(eto: &EToData, elevation: f64, latitude: f64) -> f64 {
    let min_temp = (eto.min_temp - 32.0) * 5.0 / 9.0;
    let max_temp = (eto.max_temp - 32.0) * 5.0 / 9.0;
    let elevation = elevation / 3.281;
    let wind_speed = eto.wind_speed / 2.237;
    let solar_radiation = eto.solar_radiation * 3.6;

    let avg_temp = (max_temp + min_temp) / 2.0;

    let es_slope = 4098.0 * 0.6108 * (17.27 * avg_temp / (avg_temp + 237.3)).exp()
        / (avg_temp + 237.3).powi(2);

    let pressure = 101.3 * ((293.0 - 0.0065 * elevation) / 293.0).powf(5.26);

    let psychrometric_constant = 0.000665 * pressure;

    let delta_term = es_slope / (es_slope + psychrometric_constant * (1.0 + 0.34 * wind_speed));

    let psi_term = psychrometric_constant / (es_slope + psychrometric_constant * (1.0 + 0.34 * wind_speed));

    let temp_term = (900.0 / (avg_temp + 273.0)) * wind_speed;

    let min_svp = 0.6108 * (17.27 * min_temp / (min_temp + 237.3)).exp();
    let max_svp = 0.6108 * (17.27 * max_temp / (max_temp + 237.3)).exp();
    let avg_svp = (min_svp + max_svp) / 2.0;

    let actual_vp = (min_svp * eto.max_humidity / 100.0 + max_svp * eto.min_humidity / 100.0) / 2.0;

    let day_of_year = day_of_year(eto.period_start_time) as f64;

    let inverse_distance = 1.0 + 0.033 * (2.0 * PI / 365.0 * day_of_year).cos();

    let declination = 0.409 * (2.0 * PI / 365.0 * day_of_year - 1.39).sin();

    let lat_rads = PI / 180.0 * latitude;

    let sunset_hour_angle = (-lat_rads.tan() * declination.tan()).acos();

    let extraterrestrial_radiation = 24.0 * 60.0 / PI
        * 0.082
        * inverse_distance
        * (sunset_hour_angle * lat_rads.sin() * declination.sin()
            + lat_rads.cos() * declination.cos() * sunset_hour_angle.sin());

    let clear_sky_radiation = (0.75 + 2e-5 * elevation) * extraterrestrial_radiation;

    let net_short_wave = (1.0 - 0.23) * solar_radiation;

    let net_long_wave = 4.903e-9 * ((max_temp + 273.16).powi(4) + (min_temp + 273.16).powi(4)) / 2.0
        * (0.34 - 0.14 * actual_vp.sqrt())
        * (1.35 * solar_radiation / clear_sky_radiation - 0.35);

    let net_radiation = net_short_wave - net_long_wave;

    let radiation_term = delta_term * 0.408 * net_radiation;

    let wind_term = psi_term * temp_term * (avg_svp - actual_vp);

    (wind_term + radiation_term) / 25.4
}

/// The day of the year (1-366) of a Unix timestamp, in UTC.
fn day_of_year(unix_seconds: i64) -> u32 {
    DateTime::<Utc>::from_timestamp(unix_seconds, 0)
        .expect("period start time is a valid timestamp")
        .ordinal()
}

/// Total solar radiation (kWh per square metre) for the windows, given their cloud cover, using the formula
/// from http://www.shodor.org/os411/courses/_master/tools/calculators/solarrad/
pub fn approximate_solar_radiation(windows: &[CloudCoverInfo], latitude: f64, longitude: f64) -> f64 {
    // The sun is too low to emit significant radiation when the clear sky formula goes negative.
    let radiation_angle = (30.0f64 / 990.0).asin() * 180.0 / PI;

    windows.iter().fold(0.0, |total, window| {
        let (radiation_start, _) =
            suncalc::rise_and_set(window.end_ms as f64, latitude, longitude, radiation_angle);
        let (_, radiation_end) =
            suncalc::rise_and_set(window.start_ms as f64, latitude, longitude, radiation_angle);

        let start = if radiation_start > window.start_ms as f64 { radiation_start } else { window.start_ms as f64 };
        let end = if radiation_end < window.end_ms as f64 { radiation_end } else { window.end_ms as f64 };

        // Window length in hours, from whole-second timestamps as moment's `unix()` does.
        let window_length = ((end / 1000.0).floor() - (start / 1000.0).floor()) / 60.0 / 60.0;

        if window_length <= 0.0 {
            return total;
        }

        let start_altitude = suncalc::sun_altitude(start, latitude, longitude);
        let end_altitude = suncalc::sun_altitude(end, latitude, longitude);
        let solar_elevation_angle = (start_altitude + end_altitude) / 2.0;

        let clear_sky_insolation = (990.0 * solar_elevation_angle.sin() - 30.0) / 1000.0 * window_length;

        total + clear_sky_insolation * (1.0 - 0.75 * window.cloud_cover.powf(3.4))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Data and expected ETo values from `test/etoTest.json`, which the original service tests against.
    #[test]
    fn eto_matches_reference_data() {
        #[derive(serde::Deserialize)]
        struct Location {
            description: String,
            #[serde(rename = "startTimestamp")]
            start_timestamp: i64,
            elevation: f64,
            coordinates: [f64; 2],
            entries: Vec<Entry>,
        }
        #[derive(serde::Deserialize)]
        struct Entry {
            eto: f64,
            data: Data,
        }
        #[derive(serde::Deserialize)]
        struct Data {
            #[serde(rename = "minTemp")]
            min_temp: f64,
            #[serde(rename = "maxTemp")]
            max_temp: f64,
            #[serde(rename = "minHumidity")]
            min_humidity: f64,
            #[serde(rename = "maxHumidity")]
            max_humidity: f64,
            #[serde(rename = "solarRadiation")]
            solar_radiation: f64,
            #[serde(rename = "windSpeed")]
            wind_speed: f64,
        }

        let locations: Vec<Location> =
            serde_json::from_str(include_str!("../../test/etoTest.json")).unwrap();
        assert!(!locations.is_empty());
        for location in locations {
            let mut start = location.start_timestamp;
            for entry in location.entries {
                let data = EToData {
                    period_start_time: start,
                    min_temp: entry.data.min_temp,
                    max_temp: entry.data.max_temp,
                    min_humidity: entry.data.min_humidity,
                    max_humidity: entry.data.max_humidity,
                    solar_radiation: entry.data.solar_radiation,
                    wind_speed: entry.data.wind_speed,
                    precip: 0.0,
                    precip_observed: 0.0,
                    precip_forecast: 0.0,
                };
                let calculated = calculate_eto(&data, location.elevation, location.coordinates[0]);
                assert!(
                    (calculated - entry.eto).abs() <= 0.003,
                    "{}: calculated {calculated}, expected {}",
                    location.description,
                    entry.eto
                );
                start += 86400;
            }
        }
    }
}
