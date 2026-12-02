//! The watering scale endpoint (`/weatherN.py` and `/N`), ported from `getWateringData` in `weather.ts`.

use crate::bom::{self, BomConfig, BomSource};
use crate::error::ErrorCode;
use crate::eto::{calculate_eto, EToData};
use crate::jsnum::{json_number, round_to};
use crate::location::resolve_coordinates;
use crate::timedata::{encode_timezone, get_time_data};
use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Map, Value};
use std::sync::LazyLock;

/// The adjustment methods the firmware can select. Zimmerman and rain delay need current-conditions data that
/// the BoM provider cannot supply, so they are reported as unsupported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Method {
    Manual,
    Zimmerman,
    RainDelay,
    ETo,
}

impl Method {
    fn from_id(id: i32) -> Option<Method> {
        match id {
            0 => Some(Method::Manual),
            1 => Some(Method::Zimmerman),
            2 => Some(Method::RainDelay),
            3 => Some(Method::ETo),
            _ => None,
        }
    }
}

/// Everything a request needs from outside the process.
pub struct Context<'a> {
    pub source: &'a dyn BomSource,
    pub bom: &'a BomConfig,
    pub now: DateTime<Utc>,
}

/// The parts of a watering request taken from the URL and headers.
pub struct WateringRequest<'a> {
    /// The digits matched in the URL path: the adjustment method with the restriction flag in bit 7.
    pub method_digits: &'a str,
    pub wto: &'a str,
    pub loc: &'a str,
    pub json_output: bool,
    /// The client address as the original computed it: the first `X-Forwarded-For` entry, else the peer.
    pub remote_address: &'a str,
}

/// An ordered list of response fields, formatted as either the firmware's query-string-like format or JSON.
pub struct WateringResponse {
    fields: Vec<(&'static str, Value)>,
    json: bool,
}

impl WateringResponse {
    pub fn is_json(&self) -> bool {
        self.json
    }

    pub fn to_body(&self) -> String {
        if self.json {
            let map: Map<String, Value> = self.fields.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
            Value::Object(map).to_string()
        } else {
            self.fields.iter().map(|(k, v)| format!("&{k}={}", query_value(v))).collect()
        }
    }
}

/// Formats a value for the query-string-like format. The firmware only decodes spaces, so only a few
/// characters are escaped.
fn query_value(value: &Value) -> String {
    let text = match value {
        Value::Null => "NaN".to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    match value {
        Value::Object(_) | Value::Array(_) | Value::String(_) => {
            text.replace(' ', "+").replace('\n', "\\n").replace('&', "AMPERSAND")
        }
        _ => text,
    }
}

/// An error response. These always use the query-string-like format, even when JSON was requested.
fn error_response(code: ErrorCode, reset_scale: bool) -> WateringResponse {
    let mut fields = vec![("errCode", Value::from(code.code()))];
    if reset_scale {
        fields.push(("scale", Value::from(100)));
    }
    WateringResponse { fields, json: false }
}

static OPTION_ESCAPE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\x").unwrap());
static PWS_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-zA-Z\d]+$").unwrap());
static PWS_KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-f\d]{32}$").unwrap());

/// `decodeURIComponent`: fails on malformed escapes and on bytes that are not valid UTF-8.
fn decode_uri_component(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = input.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Parses the `wto` parameter: the controller sends the inside of a JSON object, possibly with `\x` in place of
/// `%` escapes.
fn parse_adjustment_options(wto: &str) -> Option<Map<String, Value>> {
    let unescaped = OPTION_ESCAPE.replace_all(wto, "%");
    let decoded = decode_uri_component(&unescaped)?;
    match serde_json::from_str::<Value>(&format!("{{{decoded}}}")).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// Converts the dotted-quad address to the integer the firmware expects, or `None` (sent as `NaN` or `null`)
/// when it is not an IPv4 address, as in the original.
fn ip_to_int(address: &str) -> Option<u32> {
    address.split(',').next()?.trim().parse::<std::net::Ipv4Addr>().ok().map(u32::from)
}

/// JavaScript's `ToInt32` for a string of digits.
fn digits_to_int32(digits: &str) -> Option<i32> {
    digits.parse::<u64>().ok().map(|n| n as u32 as i32)
}

pub fn handle(ctx: &Context, req: &WateringRequest) -> WateringResponse {
    // The firmware packs the adjustment method and the restriction flag into one number.
    let id = digits_to_int32(req.method_digits);
    let method = id.and_then(|id| Method::from_id(id & !(1 << 7)));
    let check_restrictions = id.is_some_and(|id| (id >> 7) & 1 > 0);

    let Some(method) = method else {
        return error_response(ErrorCode::InvalidAdjustmentMethod, true);
    };
    let reset_scale = method != Method::Manual;

    let Some(options) = parse_adjustment_options(req.wto) else {
        return error_response(ErrorCode::MalformedAdjustmentOptions, reset_scale);
    };

    let (latitude, longitude) = match resolve_coordinates(req.loc) {
        Ok(coordinates) => coordinates,
        Err(code) => return error_response(code, reset_scale),
    };

    let time = match get_time_data(ctx.now, latitude, longitude) {
        Ok(time) => time,
        Err(code) => return error_response(code, reset_scale),
    };

    // A personal weather station is only checked for a plausible format: the BoM provider cannot use one.
    let mut has_pws = false;
    let pws = options.get("pws").and_then(Value::as_str).filter(|s| !s.is_empty());
    let key = options.get("key").and_then(Value::as_str).filter(|s| !s.is_empty());
    if let (Some(pws), Some(key)) = (pws, key) {
        if !PWS_ID.is_match(pws) {
            return error_response(ErrorCode::InvalidPwsId, reset_scale);
        }
        if !PWS_KEY.is_match(key) {
            return error_response(ErrorCode::InvalidPwsApiKey, reset_scale);
        }
        has_pws = true;
    }

    let calculated = match method {
        Method::Manual => Ok(Calculation { scale: None, raw_data: manual_raw_data(), eto_data: None }),
        Method::Zimmerman | Method::RainDelay => Err(ErrorCode::UnsupportedAdjustmentMethod),
        Method::ETo => calculate_eto_scale(ctx, &options, has_pws, latitude, longitude),
    };
    let mut calculation = match calculated {
        Ok(calculation) => calculation,
        Err(code) => return error_response(code, reset_scale),
    };

    if check_restrictions {
        // Restrictions need the watering data; only the ETo method has fetched it already.
        let Some(eto_data) = &calculation.eto_data else {
            return error_response(ErrorCode::UnsupportedAdjustmentMethod, reset_scale);
        };
        // California: no watering if more than 0.1" of precipitation is expected or has fallen.
        if eto_data.precip > 0.1 {
            calculation.scale = Some(0.0);
        }
    }

    let mut fields: Vec<(&'static str, Value)> = Vec::new();
    if let Some(scale) = calculation.scale {
        fields.push(("scale", json_number(scale)));
    }
    fields.push(("tz", Value::from(encode_timezone(time.timezone))));
    fields.push(("sunrise", time.sunrise.map_or(Value::Null, Value::from)));
    fields.push(("sunset", time.sunset.map_or(Value::Null, Value::from)));
    fields.push(("eip", ip_to_int(req.remote_address).map_or(Value::Null, Value::from)));
    fields.push(("rawData", Value::Object(calculation.raw_data)));
    fields.push(("errCode", Value::from(0)));
    WateringResponse { fields, json: req.json_output }
}

struct Calculation {
    scale: Option<f64>,
    raw_data: Map<String, Value>,
    eto_data: Option<EToData>,
}

fn manual_raw_data() -> Map<String, Value> {
    let mut raw = Map::new();
    raw.insert("wp".into(), Value::from("Manual"));
    raw
}

fn number_option(options: &Map<String, Value>, name: &str) -> Result<Option<f64>, ErrorCode> {
    match options.get(name) {
        None => Ok(None),
        Some(value) => value.as_f64().map(Some).ok_or(ErrorCode::MalformedAdjustmentOptions),
    }
}

fn calculate_eto_scale(
    ctx: &Context,
    options: &Map<String, Value>,
    has_pws: bool,
    latitude: f64,
    longitude: f64,
) -> Result<Calculation, ErrorCode> {
    if has_pws {
        return Err(ErrorCode::PwsNotSupported);
    }

    let eto_data = bom::get_eto_data(ctx.source, ctx.bom, ctx.now, latitude, longitude)?;

    let base_eto = number_option(options, "baseETo")?.ok_or(ErrorCode::MissingAdjustmentOption)?;
    // The default elevation is based on data from https://www.pnas.org/content/95/24/14009.
    let elevation = number_option(options, "elevation")?.unwrap_or(600.0);

    let eto = calculate_eto(&eto_data, elevation, latitude);
    let scale = ((eto - eto_data.precip) / base_eto * 100.0).clamp(0.0, 200.0).floor();
    if !scale.is_finite() || !eto.is_finite() {
        return Err(ErrorCode::BadWeatherData);
    }

    let mut raw = Map::new();
    raw.insert("wp".into(), Value::from("BoM"));
    let mut put = |name: &str, value: f64| raw.insert(name.into(), json_number(value));
    put("eto", round_to(eto, 1000.0));
    put("radiation", round_to(eto_data.solar_radiation, 100.0));
    put("minT", crate::jsnum::round(eto_data.min_temp));
    put("maxT", crate::jsnum::round(eto_data.max_temp));
    put("minH", crate::jsnum::round(eto_data.min_humidity));
    put("maxH", crate::jsnum::round(eto_data.max_humidity));
    put("wind", round_to(eto_data.wind_speed, 10.0));
    put("p", round_to(eto_data.precip, 100.0));
    put("pO", round_to(eto_data.precip_observed, 100.0));
    put("pF", round_to(eto_data.precip_forecast, 100.0));

    Ok(Calculation { scale: Some(scale), raw_data: raw, eto_data: Some(eto_data) })
}
