//! Port of the parts of suncalc 1.8.0 (https://github.com/mourner/suncalc) that the service uses.
//!
//! Times are milliseconds since the Unix epoch as `f64`, truncated the way a JavaScript `Date` truncates
//! them. A time that does not occur (polar day/night) is `NaN`.

use std::f64::consts::PI;

const RAD: f64 = PI / 180.0;
const DAY_MS: f64 = 1000.0 * 60.0 * 60.0 * 24.0;
const J1970: f64 = 2440588.0;
const J2000: f64 = 2451545.0;
const J0: f64 = 0.0009;
const OBLIQUITY: f64 = RAD * 23.4397;

/// The sun angle (in degrees) at which sunrise and sunset are defined.
pub const SUNRISE_ANGLE: f64 = -0.833;

fn to_julian(ms: f64) -> f64 {
    ms / DAY_MS - 0.5 + J1970
}

fn from_julian(j: f64) -> f64 {
    ((j + 0.5 - J1970) * DAY_MS).trunc()
}

fn to_days(ms: f64) -> f64 {
    to_julian(ms) - J2000
}

fn right_ascension(l: f64, b: f64) -> f64 {
    (l.sin() * OBLIQUITY.cos() - b.tan() * OBLIQUITY.sin()).atan2(l.cos())
}

fn declination(l: f64, b: f64) -> f64 {
    (b.sin() * OBLIQUITY.cos() + b.cos() * OBLIQUITY.sin() * l.sin()).asin()
}

fn altitude(h: f64, phi: f64, dec: f64) -> f64 {
    (phi.sin() * dec.sin() + phi.cos() * dec.cos() * h.cos()).asin()
}

fn sidereal_time(d: f64, lw: f64) -> f64 {
    RAD * (280.16 + 360.9856235 * d) - lw
}

fn solar_mean_anomaly(d: f64) -> f64 {
    RAD * (357.5291 + 0.98560028 * d)
}

fn ecliptic_longitude(m: f64) -> f64 {
    let c = RAD * (1.9148 * m.sin() + 0.02 * (2.0 * m).sin() + 0.0003 * (3.0 * m).sin());
    let p = RAD * 102.9372;
    m + c + p + PI
}

/// The altitude of the sun (in radians) above the horizon at the given time and place.
pub fn sun_altitude(ms: f64, lat: f64, lng: f64) -> f64 {
    let lw = RAD * -lng;
    let phi = RAD * lat;
    let d = to_days(ms);
    let m = solar_mean_anomaly(d);
    let l = ecliptic_longitude(m);
    let dec = declination(l, 0.0);
    let ra = right_ascension(l, 0.0);
    let h = sidereal_time(d, lw) - ra;
    altitude(h, phi, dec)
}

fn julian_cycle(d: f64, lw: f64) -> f64 {
    // `Math.round`
    crate::jsnum::round(d - J0 - lw / (2.0 * PI))
}

fn approx_transit(ht: f64, lw: f64, n: f64) -> f64 {
    J0 + (ht + lw) / (2.0 * PI) + n
}

fn solar_transit_j(ds: f64, m: f64, l: f64) -> f64 {
    J2000 + ds + 0.0053 * m.sin() - 0.0069 * (2.0 * l).sin()
}

fn hour_angle(h: f64, phi: f64, d: f64) -> f64 {
    ((h.sin() - phi.sin() * d.sin()) / (phi.cos() * d.cos())).acos()
}

/// The times at which the sun rises above and sets below `angle` degrees, on the solar day that contains
/// `ms`. Returns `(rise, set)`.
pub fn rise_and_set(ms: f64, lat: f64, lng: f64, angle: f64) -> (f64, f64) {
    let lw = RAD * -lng;
    let phi = RAD * lat;
    let d = to_days(ms);
    let n = julian_cycle(d, lw);
    let ds = approx_transit(0.0, lw, n);
    let m = solar_mean_anomaly(ds);
    let l = ecliptic_longitude(m);
    let dec = declination(l, 0.0);
    let j_noon = solar_transit_j(ds, m, l);

    let h0 = angle * RAD;
    let w = hour_angle(h0, phi, dec);
    let a = approx_transit(w, lw, n);
    let j_set = solar_transit_j(a, m, l);
    let j_rise = j_noon - (j_set - j_noon);
    (from_julian(j_rise), from_julian(j_set))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values were produced by running suncalc 1.8.0 under Node.

    #[test]
    fn sunrise_and_sunset_for_sydney() {
        // 2026-12-02T08:01:30Z at Sydney Airport.
        let (rise, set) = rise_and_set(1796198490000.0, -33.9465, 151.1731, SUNRISE_ANGLE);
        assert_eq!(rise, 1796150326513.0);
        assert_eq!(set, 1796201589894.0);
    }

    #[test]
    fn radiation_window_angle() {
        // 2026-12-01T12:34:56Z.
        let angle = (30.0f64 / 990.0).asin() * 180.0 / PI;
        let (rise, set) = rise_and_set(1796128496000.0, -33.9465, 151.1731, angle);
        assert_eq!(rise, 1796064763288.0);
        assert_eq!(set, 1796114308631.0);
    }

    #[test]
    fn solar_altitude() {
        // 2026-12-02T01:00:00Z.
        let alt = sun_altitude(1796173200000.0, -33.9465, 151.1731);
        assert!((alt - 1.298741892281185).abs() < 1e-12, "{alt}");
    }

    #[test]
    fn polar_day_has_no_sunrise() {
        // 2026-06-21T08:00:00Z at 78N.
        let (rise, set) = rise_and_set(1782028800000.0, 78.0, 15.0, SUNRISE_ANGLE);
        assert!(rise.is_nan() && set.is_nan());
    }
}
