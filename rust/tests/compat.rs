//! End-to-end tests of the HTTP API. `fixtures/js_reference.json` holds the responses the original TypeScript
//! service gave for the same requests, with the same BoM data (`IDN60910.94767.json`, `IDN10064.xml`, both
//! downloaded from BoM on 2026-12-02) and the clock frozen at 2026-12-02T08:01:30Z.

use chrono::{DateTime, Utc};
use os_weather::app::AppState;
use os_weather::bom::{BomConfig, BomSource};
use os_weather::error::ErrorCode;
use serde::Deserialize;
use std::io::Write;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const STATION_JSON: &[u8] = include_bytes!("fixtures/IDN60910.94767.json");
const FORECAST_XML: &str = include_str!("fixtures/IDN10064.xml");

struct FixtureSource;

impl BomSource for FixtureSource {
    fn forecast_xml(&self) -> Result<String, ErrorCode> {
        Ok(FORECAST_XML.to_string())
    }

    fn observations_tgz(&self) -> Result<Vec<u8>, ErrorCode> {
        // The real tarball holds one file per station; include another so the right one has to be selected.
        let mut builder = tar::Builder::new(Vec::new());
        for (name, data) in [("IDN60910.94768.json", &b"{}"[..]), ("IDN60910.94767.json", STATION_JSON)] {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, name, data).unwrap();
        }
        let tar = builder.into_inner().unwrap();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&tar).unwrap();
        Ok(gz.finish().unwrap())
    }
}

struct FailingSource;

impl BomSource for FailingSource {
    fn forecast_xml(&self) -> Result<String, ErrorCode> {
        Err(ErrorCode::WeatherApiError)
    }

    fn observations_tgz(&self) -> Result<Vec<u8>, ErrorCode> {
        Err(ErrorCode::WeatherApiError)
    }
}

fn frozen_clock() -> DateTime<Utc> {
    "2026-12-02T08:01:30Z".parse().unwrap()
}

fn bom_config() -> BomConfig {
    BomConfig {
        ftp_host: String::new(),
        observation_product: "IDN60910".into(),
        station_id: "94767".into(),
        forecast_product: "IDN10064".into(),
        forecast_area: "NSW_PT131".into(),
    }
}

/// Starts the service on an ephemeral port and returns its address.
async fn serve(source: Box<dyn BomSource>) -> SocketAddr {
    let state = Arc::new(AppState { source, bom: bom_config(), baseline: None, clock: Box::new(frozen_clock) });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(os_weather::http::serve(listener, state));
    address
}

struct Reply {
    status: u16,
    content_type: Option<String>,
    body: String,
    headers: Vec<(String, String)>,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// Sends a request line exactly as written, so characters such as `"` reach the server unescaped as the
/// OpenSprinkler firmware sends them.
async fn send(address: SocketAddr, method: &str, path: &str) -> Reply {
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    let request = format!("{method} {path} HTTP/1.1\r\nHost: test\r\nX-Forwarded-For: 203.0.113.7\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let raw = String::from_utf8(raw).unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").expect("complete response");
    let mut lines = head.split("\r\n");
    let status = lines.next().unwrap().split(' ').nth(1).unwrap().parse().unwrap();
    let headers: Vec<(String, String)> =
        lines.map(|l| l.split_once(": ").map(|(k, v)| (k.to_string(), v.to_string())).unwrap()).collect();
    let content_type = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-type")).map(|(_, v)| v.clone());
    Reply { status, content_type, body: body.to_string(), headers }
}

#[derive(Deserialize)]
struct Reference {
    path: String,
    status: u16,
    content_type: String,
    body: String,
}

/// Requests where this service deliberately differs from the original (see the README).
const KNOWN_DIFFERENCES: &[&str] = &[
    // The original's BoM provider asked Apple WeatherKit for current conditions, which fails.
    "/weatherData?loc=-33.9465,151.1731",
    // The original's offset helper mishandles negative zones that are not a whole number of hours (here
    // UTC-3:30), putting sunrise and sunset an hour early. See `negative_half_hour_zone_is_correct`.
    "/3?loc=47.56,-52.71&wto=\"baseETo\":0.15,\"elevation\":100",
];

#[tokio::test]
async fn matches_the_original_service() {
    let references: Vec<Reference> =
        serde_json::from_str(include_str!("fixtures/js_reference.json")).unwrap();
    assert!(references.len() > 30);
    let app = serve(Box::new(FixtureSource)).await;

    let mut compared = 0;
    for reference in references {
        if KNOWN_DIFFERENCES.contains(&reference.path.as_str()) {
            continue;
        }
        let reply = send(app, "GET", &reference.path).await;
        assert_eq!(reply.body, reference.body, "body for {}", reference.path);
        assert_eq!(reply.status, reference.status, "status for {}", reference.path);
        assert_eq!(reply.content_type.as_deref(), Some(reference.content_type.as_str()), "type for {}", reference.path);
        compared += 1;
    }
    assert!(compared > 30);
}

#[tokio::test]
async fn weather_data_has_current_conditions_and_forecast() {
    let app = serve(Box::new(FixtureSource)).await;
    let reply = send(app, "GET", "/weatherData?loc=-33.9465,151.1731").await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.content_type.as_deref(), Some("application/json; charset=utf-8"));
    assert_eq!(reply.header("access-control-allow-origin"), Some("*"));
    let body: serde_json::Value = serde_json::from_str(&reply.body).unwrap();
    let keys: Vec<&str> = body.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        ["timezone", "sunrise", "sunset", "weatherProvider", "temp", "humidity", "wind", "raining", "description", "icon", "region",
            "city", "minTemp", "maxTemp", "precip", "forecast", "attribution", "location"]
    );
    assert_eq!(body["timezone"], 660);
    assert_eq!(body["sunrise"], 338);
    assert_eq!(body["weatherProvider"], "BoM");
    assert_eq!(body["temp"], 80);
    assert_eq!(body["humidity"], 53);
    assert_eq!(body["wind"], 24);
    assert_eq!(body["raining"], false);
    assert_eq!(body["attribution"]["url"], "http://www.bom.gov.au/other/copyright.shtml");
    assert_eq!(body["city"], "Sydney Airport");
    assert_eq!(body["minTemp"], 73);
    assert_eq!(body["maxTemp"], 95);
    assert_eq!(body["precip"], 0);
    assert_eq!(body["forecast"][0]["date"], 1796216400);
    let day_keys: Vec<&str> = body["forecast"][0].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(day_keys, ["temp_min", "temp_max", "precip", "date", "icon", "description"]);
    assert_eq!(body["forecast"][0]["icon"], "02d");
    assert_eq!(body["location"], serde_json::json!([-33.9465, 151.1731]));
}

#[tokio::test]
async fn weather_data_errors_are_plain_text() {
    let app = serve(Box::new(FailingSource)).await;
    let reply = send(app, "GET", "/weatherData?loc=-33.9465,151.1731").await;
    assert_eq!(reply.body, "Error: An error occurred while retrieving weather information from BoM.");
    let reply = send(app, "GET", "/weatherData?loc=nowhere").await;
    assert_eq!(reply.body, "Error: Unable to resolve location (Error)");
}

#[tokio::test]
async fn unsupported_adjustment_methods_report_an_error() {
    let app = serve(Box::new(FixtureSource)).await;
    for path in [
        "/1?loc=-33.9,151.1&wto=%22bh%22:30",
        "/2?loc=-33.9,151.1",
        // Manual method with the restriction flag needs watering data the provider cannot supply.
        "/128?loc=-33.9,151.1",
    ] {
        let reply = send(app, "GET", path).await;
        let scale = if path.starts_with("/128") { "" } else { "&scale=100" };
        assert_eq!(reply.body, format!("&errCode=40{scale}"), "{path}");
    }
}

#[tokio::test]
async fn bom_failures_are_reported_as_weather_api_errors() {
    let app = serve(Box::new(FailingSource)).await;
    let reply = send(app, "GET", "/3?loc=-33.9,151.1&wto=%22baseETo%22:0.2").await;
    assert_eq!(reply.body, "&errCode=12&scale=100");
    // The manual method does not use weather data at all.
    let reply = send(app, "GET", "/0?loc=-33.9,151.1").await;
    assert!(reply.body.ends_with("&rawData={\"wp\":\"Manual\"}&errCode=0"), "{}", reply.body);
}

#[tokio::test]
async fn restriction_flag_stops_watering_when_rain_is_expected() {
    // The fixture has 0.0" of precipitation, so the restriction does not trigger.
    let app = serve(Box::new(FixtureSource)).await;
    let reply = send(app, "GET", "/131?loc=-33.9465,151.1731&wto=%22baseETo%22:0.2").await;
    assert!(reply.body.starts_with("&scale=172&"), "{}", reply.body);
}

#[tokio::test]
async fn root_cors_and_not_found() {
    let app = serve(Box::new(FixtureSource)).await;
    let reply = send(app, "GET", "/").await;
    assert_eq!(reply.body, "OpenSprinkler Weather Service v2.1.1");
    assert_eq!(reply.content_type.as_deref(), Some("text/html; charset=utf-8"));

    let reply = send(app, "OPTIONS", "/weatherData").await;
    assert_eq!(reply.status, 204);
    assert_eq!(reply.header("access-control-allow-origin"), Some("*"));
    assert_eq!(reply.header("access-control-allow-methods"), Some("GET,HEAD,PUT,PATCH,POST,DELETE"));

    let reply = send(app, "GET", "/baselineETo?loc=-33.9,151.1").await;
    assert_eq!(reply.status, 503);
    assert_eq!(reply.body, "Baseline ETo calculation is currently unavailable.");

    let reply = send(app, "POST", "/nothing").await;
    assert_eq!(reply.status, 404);
    assert_eq!(reply.body, "Error: Request not found");
}

#[tokio::test]
async fn negative_half_hour_zone_is_correct() {
    // St John's, Newfoundland (UTC-3:30) on 2 December: sunrise about 07:30 and sunset about 16:13 local time.
    let app = serve(Box::new(FixtureSource)).await;
    let reply = send(app, "GET", "/0?loc=47.56,-52.71").await;
    assert!(reply.body.starts_with("&tz=34&sunrise=450&sunset=973&"), "{}", reply.body);
}
