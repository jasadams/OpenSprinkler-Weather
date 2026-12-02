//! Request routing. The original used Express routes that are unanchored regular expressions, so requests are
//! dispatched here by hand to keep the same matching rules.

use crate::baseline::Baseline;
use crate::bom;
use crate::bom::{BomConfig, BomSource};
use crate::http::{Request, Response};
use crate::jsnum::{json_number, round_to};
use crate::location::resolve_coordinates;
use crate::error::ErrorCode;
use crate::timedata::{get_time_data, TimeData};
use crate::watering::{self, Context, WateringRequest};
use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Map, Value};
use std::sync::{Arc, LazyLock};

pub const DESCRIPTION: &str = "OpenSprinkler Weather Service";

pub struct AppState {
    pub source: Box<dyn BomSource>,
    pub bom: BomConfig,
    pub baseline: Option<Baseline>,
    /// The current time; replaceable so tests are deterministic.
    pub clock: Box<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

static WEATHER_PY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"weather(\d+)\.py").unwrap());
static DIGITS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d+)").unwrap());

pub async fn dispatch(state: Arc<AppState>, request: Request) -> Response {
    let (path, query) = request.target.split_once('?').unwrap_or((request.target.as_str(), ""));
    let get = request.method == "GET" || request.method == "HEAD";
    let options = request.method == "OPTIONS";

    if get {
        let digits = WEATHER_PY.captures(path).or_else(|| DIGITS.captures(path)).map(|c| c[1].to_string());
        if let Some(digits) = digits {
            // The first X-Forwarded-For entry if there is one, otherwise the address of the peer.
            let remote = request
                .header("x-forwarded-for")
                .filter(|v| !v.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| request.peer.ip().to_string());
            return watering_response(state, digits, query.to_string(), remote).await;
        }
    }
    if path.contains("weatherData") {
        if options {
            return preflight(request.header("access-control-request-headers"));
        }
        if get {
            return with_cors(weather_data(state, query.to_string()).await);
        }
    }
    if get && path == "/" {
        return text(200, format!("{DESCRIPTION} v{}", env!("CARGO_PKG_VERSION")));
    }
    if path.contains("baselineETo") {
        if options {
            return preflight(request.header("access-control-request-headers"));
        }
        if get {
            return with_cors(baseline_eto(&state, query));
        }
    }
    text(404, "Error: Request not found".to_string())
}

fn query_param(query: &str, name: &str) -> String {
    form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k == name).map(|(_, v)| v.into_owned()).unwrap_or_default()
}

async fn watering_response(state: Arc<AppState>, digits: String, query: String, remote: String) -> Response {
    // Fetching the BoM files is blocking network I/O, so it is kept off the async worker threads.
    let result = tokio::task::spawn_blocking(move || {
        let request = WateringRequest {
            method_digits: &digits,
            wto: &query_param(&query, "wto"),
            loc: &query_param(&query, "loc"),
            json_output: query_param(&query, "format") == "json",
            remote_address: &remote,
        };
        let ctx = Context { source: state.source.as_ref(), bom: &state.bom, now: (state.clock)() };
        let response = watering::handle(&ctx, &request);
        (response.to_body(), response.is_json())
    })
    .await;

    match result {
        Ok((body, true)) => json(200, body),
        Ok((body, false)) => text(200, body),
        Err(err) => {
            eprintln!("Watering request failed: {err}");
            text(500, "Internal Server Error".to_string())
        }
    }
}

/// `/weatherData`: current conditions and forecast, as the mobile app displays them.
async fn weather_data(state: Arc<AppState>, query: String) -> Response {
    let (latitude, longitude) = match resolve_coordinates(&query_param(&query, "loc")) {
        Ok(c) => c,
        // The original interpolated the error object, which prints as "Error".
        Err(_) => return text(200, "Error: Unable to resolve location (Error)".to_string()),
    };
    let result = tokio::task::spawn_blocking(move || -> Result<String, Response> {
        let time = get_time_data((state.clock)(), latitude, longitude)
            .map_err(|_| text(500, "Internal Server Error".to_string()))?;
        let weather = bom::get_weather_data(state.source.as_ref(), &state.bom, latitude, longitude).map_err(|code| {
            let message = match code {
                ErrorCode::MissingWeatherField => "Necessary field(s) were missing from weather information returned by BoM.",
                _ => "An error occurred while retrieving weather information from BoM.",
            };
            text(200, format!("Error: {message}"))
        })?;
        Ok(weather_data_json(&time, &weather, latitude, longitude))
    })
    .await;
    match result {
        Ok(Ok(body)) => json(200, body),
        Ok(Err(response)) => response,
        Err(err) => {
            eprintln!("Weather data request failed: {err}");
            text(500, "Internal Server Error".to_string())
        }
    }
}

fn weather_data_json(time: &TimeData, weather: &bom::WeatherData, latitude: f64, longitude: f64) -> String {
    let mut body = Map::new();
    body.insert("timezone".into(), Value::from(time.timezone));
    body.insert("sunrise".into(), time.sunrise.map_or(Value::Null, Value::from));
    body.insert("sunset".into(), time.sunset.map_or(Value::Null, Value::from));
    body.insert("weatherProvider".into(), Value::from("BoM"));
    body.insert("temp".into(), Value::from(weather.temp));
    body.insert("humidity".into(), Value::from(weather.humidity));
    body.insert("wind".into(), Value::from(weather.wind));
    body.insert("raining".into(), Value::from(weather.raining));
    body.insert("description".into(), Value::from(weather.description.as_str()));
    body.insert("icon".into(), Value::from(weather.icon.as_str()));
    body.insert("region".into(), Value::from(weather.region.as_str()));
    body.insert("city".into(), Value::from(weather.city.as_str()));
    body.insert("minTemp".into(), Value::from(weather.min_temp));
    body.insert("maxTemp".into(), Value::from(weather.max_temp));
    body.insert("precip".into(), json_number(weather.precip));
    let forecast: Vec<Value> = weather
        .forecast
        .iter()
        .map(|day| {
            let mut entry = Map::new();
            entry.insert("temp_min".into(), Value::from(day.temp_min));
            entry.insert("temp_max".into(), Value::from(day.temp_max));
            entry.insert("precip".into(), json_number(day.precip));
            entry.insert("date".into(), Value::from(day.date));
            entry.insert("icon".into(), Value::from(day.icon.as_str()));
            entry.insert("description".into(), Value::from(day.description.as_str()));
            Value::Object(entry)
        })
        .collect();
    body.insert("forecast".into(), Value::Array(forecast));
    let mut attribution = Map::new();
    attribution.insert("url".into(), Value::from("http://www.bom.gov.au/other/copyright.shtml"));
    body.insert("attribution".into(), Value::Object(attribution));
    body.insert("location".into(), Value::Array(vec![json_number(latitude), json_number(longitude)]));
    Value::Object(body).to_string()
}

fn baseline_eto(state: &AppState, query: &str) -> Response {
    let Some(baseline) = &state.baseline else {
        return text(503, "Baseline ETo calculation is currently unavailable.".to_string());
    };
    let (latitude, longitude) = match resolve_coordinates(&query_param(query, "loc")) {
        Ok(c) => c,
        Err(_) => return text(404, "Error: Unable to resolve coordinates for location (Error)".to_string()),
    };
    match baseline.average_daily_eto(latitude, longitude) {
        Ok(eto) => {
            let mut body = Map::new();
            body.insert("eto".into(), json_number(round_to(eto, 1000.0)));
            json(200, Value::Object(body).to_string())
        }
        Err(err) => text(err.status, err.message.to_string()),
    }
}

fn text(status: u16, body: String) -> Response {
    Response::new(status, "text/html; charset=utf-8", body)
}

fn json(status: u16, body: String) -> Response {
    Response::new(status, "application/json; charset=utf-8", body)
}

fn with_cors(mut response: Response) -> Response {
    response.headers.push(("Access-Control-Allow-Origin", "*".to_string()));
    response
}

/// The response the `cors` middleware sends to a preflight request.
fn preflight(requested_headers: Option<&str>) -> Response {
    let mut response = Response {
        status: 204,
        headers: vec![
            ("Access-Control-Allow-Origin", "*".to_string()),
            ("Access-Control-Allow-Methods", "GET,HEAD,PUT,PATCH,POST,DELETE".to_string()),
        ],
        body: String::new(),
    };
    if let Some(requested) = requested_headers {
        response.headers.push(("Vary", "Access-Control-Request-Headers".to_string()));
        response.headers.push(("Access-Control-Allow-Headers", requested.to_string()));
    }
    response
}
