//! Australian Bureau of Meteorology data: half-hourly observations plus the daily forecast, combined into the
//! inputs for the ETo calculation. This is a port of `getEToData` in `routes/weatherProviders/bom.ts`.

use crate::error::ErrorCode;
use crate::eto::{approximate_solar_radiation, CloudCoverInfo, EToData};
use chrono::{DateTime, NaiveDateTime, Utc};
use serde::Deserialize;
use std::io::Read;
use std::time::Duration;

/// Which BoM products to read. The defaults are the Sydney products the original service hardcoded.
#[derive(Clone, Debug)]
pub struct BomConfig {
    pub ftp_host: String,
    /// The observation product, e.g. `IDN60910`. Its tarball holds one JSON file per station.
    pub observation_product: String,
    /// The WMO id of the observation station, e.g. `94767`.
    pub station_id: String,
    /// The forecast product, e.g. `IDN10064`.
    pub forecast_product: String,
    /// The forecast area code, e.g. `NSW_PT131`.
    pub forecast_area: String,
}

impl BomConfig {
    pub fn from_env() -> Self {
        let var = |name: &str, default: &str| std::env::var(name).unwrap_or_else(|_| default.to_string());
        BomConfig {
            ftp_host: var("BOM_FTP_HOST", "ftp.bom.gov.au"),
            observation_product: var("BOM_OBSERVATION_PRODUCT", "IDN60910"),
            station_id: var("BOM_STATION_ID", "94767"),
            forecast_product: var("BOM_FORECAST_PRODUCT", "IDN10064"),
            forecast_area: var("BOM_FORECAST_AREA", "NSW_PT131"),
        }
    }
}

/// Where the raw BoM files come from.
pub trait BomSource: Send + Sync {
    /// The forecast product XML.
    fn forecast_xml(&self) -> Result<String, ErrorCode>;
    /// The gzipped tarball of observations for every station in the observation product.
    fn observations_tgz(&self) -> Result<Vec<u8>, ErrorCode>;
}

/// Downloads the files from the BoM anonymous FTP server.
pub struct FtpSource {
    config: BomConfig,
}

impl FtpSource {
    pub fn new(config: BomConfig) -> Self {
        FtpSource { config }
    }

    fn download(&self, path: &str) -> Result<Vec<u8>, ErrorCode> {
        use std::net::ToSocketAddrs;
        use suppaftp::FtpStream;

        let fail = |what: &str, err: &dyn std::fmt::Display| {
            eprintln!("Error retrieving {path} from BoM ({what}): {err}");
            ErrorCode::WeatherApiError
        };
        let addr = (self.config.ftp_host.as_str(), 21)
            .to_socket_addrs()
            .map_err(|e| fail("resolve", &e))?
            .next()
            .ok_or_else(|| fail("resolve", &"no address"))?;
        let mut ftp = FtpStream::connect_timeout(addr, Duration::from_secs(15)).map_err(|e| fail("connect", &e))?;
        ftp.login("anonymous", "anonymous").map_err(|e| fail("login", &e))?;
        ftp.transfer_type(suppaftp::types::FileType::Binary).map_err(|e| fail("type", &e))?;
        let data = ftp.retr_as_buffer(path).map_err(|e| fail("download", &e))?.into_inner();
        // The data connection is already complete; a failing QUIT does not affect the result.
        let _ = ftp.quit();
        Ok(data)
    }
}

impl BomSource for FtpSource {
    fn forecast_xml(&self) -> Result<String, ErrorCode> {
        let bytes = self.download(&format!("/anon/gen/fwo/{}.xml", self.config.forecast_product))?;
        String::from_utf8(bytes).map_err(|_| ErrorCode::WeatherApiError)
    }

    fn observations_tgz(&self) -> Result<Vec<u8>, ErrorCode> {
        self.download(&format!("/anon/gen/fwo/{}.tgz", self.config.observation_product))
    }
}

/// One half-hourly observation. Fields BoM reports as `null` are `None`.
#[derive(Debug, Deserialize)]
struct Observation {
    aifstime_utc: String,
    air_temp: Option<f64>,
    rel_hum: Option<f64>,
    wind_spd_kmh: Option<f64>,
    rain_trace: Option<String>,
    duration_from_local_9am_date: Option<f64>,
    cloud_oktas: Option<f64>,
    cloud: Option<String>,
    weather: Option<String>,
    rain_hour: Option<f64>,
}

#[derive(Deserialize)]
struct ObservationFile {
    observations: ObservationList,
}

#[derive(Deserialize)]
struct ObservationList {
    header: Vec<ObservationHeader>,
    data: Vec<Observation>,
}

/// The station an observation file is for.
#[derive(Debug, Deserialize)]
struct ObservationHeader {
    name: String,
    state: String,
}

/// A station's observations, newest first, as BoM publishes them.
struct Observations {
    station_name: String,
    state: String,
    data: Vec<Observation>,
}

/// One forecast day. Only the fields the ETo calculation needs are kept.
#[derive(Debug, Default, PartialEq)]
struct ForecastDay {
    /// Unix seconds of the start of the forecast period.
    start: Option<i64>,
    icon_code: Option<u32>,
    precis: Option<String>,
    precipitation_min: Option<f64>,
    precipitation_max: Option<f64>,
    temperature_min: Option<f64>,
    temperature_max: Option<f64>,
}

fn parse_observations(tgz: &[u8], config: &BomConfig) -> Result<Observations, ErrorCode> {
    let file_name = format!("{}.{}.json", config.observation_product, config.station_id);
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(tgz));
    let entries = archive.entries().map_err(|_| ErrorCode::WeatherApiError)?;
    for entry in entries {
        let mut entry = entry.map_err(|_| ErrorCode::WeatherApiError)?;
        let is_station = entry.path().map_err(|_| ErrorCode::WeatherApiError)?.to_string_lossy() == file_name;
        if !is_station {
            continue;
        }
        let mut json = Vec::new();
        entry.read_to_end(&mut json).map_err(|_| ErrorCode::WeatherApiError)?;
        let file: ObservationFile = serde_json::from_slice(&json).map_err(|_| ErrorCode::MissingWeatherField)?;
        let header = file.observations.header.into_iter().next().ok_or(ErrorCode::MissingWeatherField)?;
        return Ok(Observations { station_name: header.name, state: header.state, data: file.observations.data });
    }
    Err(ErrorCode::MissingWeatherField)
}

fn parse_forecast(xml: &str, config: &BomConfig) -> Result<Vec<ForecastDay>, ErrorCode> {
    let doc = roxmltree::Document::parse(xml).map_err(|_| ErrorCode::WeatherApiError)?;
    let area = doc
        .descendants()
        .find(|n| n.has_tag_name("area") && n.attribute("aac") == Some(config.forecast_area.as_str()))
        .ok_or(ErrorCode::MissingWeatherField)?;

    let mut days = Vec::new();
    for period in area.children().filter(|n| n.has_tag_name("forecast-period")) {
        let start = period
            .attribute("start-time-local")
            .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.timestamp());
        let mut day = ForecastDay { start, ..Default::default() };
        for text in period.children().filter(|n| n.has_tag_name("text")) {
            if text.attribute("type") == Some("precis") {
                day.precis = text.text().map(str::to_string);
            }
        }
        for element in period.children().filter(|n| n.has_tag_name("element")) {
            let text = element.text().unwrap_or("");
            match element.attribute("type") {
                Some("precipitation_range") => {
                    let (min, max) = parse_precipitation_range(text)?;
                    day.precipitation_min = Some(min);
                    day.precipitation_max = Some(max);
                }
                Some("forecast_icon_code") => day.icon_code = Some(parse_number(text)? as u32),
                Some("air_temperature_minimum") => day.temperature_min = Some(parse_number(text)?),
                Some("air_temperature_maximum") => day.temperature_max = Some(parse_number(text)?),
                _ => {}
            }
        }
        days.push(day);
    }
    Ok(days)
}

fn parse_number(text: &str) -> Result<f64, ErrorCode> {
    text.trim().parse::<f64>().map_err(|_| ErrorCode::MissingWeatherField)
}

/// Parses text such as `0 to 2 mm` into its minimum and maximum.
fn parse_precipitation_range(text: &str) -> Result<(f64, f64), ErrorCode> {
    let (min, rest) = text.split_once(" to ").ok_or(ErrorCode::MissingWeatherField)?;
    let max = rest.strip_suffix(" mm").ok_or(ErrorCode::MissingWeatherField)?;
    Ok((parse_number(min)?, parse_number(max)?))
}

fn parse_time(text: &str) -> Result<DateTime<Utc>, ErrorCode> {
    NaiveDateTime::parse_from_str(text, "%Y%m%d%H%M%S")
        .map(|t| t.and_utc())
        .map_err(|_| ErrorCode::MissingWeatherField)
}

fn celsius_to_fahrenheit(celsius: f64) -> f64 {
    (celsius * 9.0 / 5.0) + 32.0
}

fn mm_to_inches(mm: f64) -> f64 {
    mm * 0.03937007874
}

fn kph_to_mph(kph: f64) -> f64 {
    kph * 0.621371
}

/// Combines observations (newest first, as BoM publishes them) and the next two forecast days into ETo inputs.
fn build_eto_data(
    observations: &[Observation],
    forecast: &[ForecastDay],
    now: DateTime<Utc>,
    latitude: f64,
    longitude: f64,
) -> Result<EToData, ErrorCode> {
    if observations.is_empty() {
        return Err(ErrorCode::MissingWeatherField);
    }

    let mut min_humidity: Option<f64> = None;
    let mut max_humidity: Option<f64> = None;
    let mut min_temp: Option<f64> = None;
    let mut max_temp: Option<f64> = None;
    let mut observed_precip = 0.0;
    let mut last_minutes_since_9am: Option<f64> = None;
    let mut cloud_cover = Vec::with_capacity(observations.len());
    let mut end_time = now;

    for hour in observations {
        let time = parse_time(&hour.aifstime_utc)?;
        cloud_cover.push(CloudCoverInfo {
            start_ms: time.timestamp_millis(),
            end_ms: end_time.timestamp_millis(),
            cloud_cover: hour.cloud_oktas.unwrap_or(0.0) / 8.0,
        });
        end_time = time;

        if let Some(temp) = hour.air_temp.filter(|t| *t > 0.0) {
            min_temp = Some(min_temp.map_or(temp, |m| m.min(temp)));
            max_temp = Some(max_temp.map_or(temp, |m| m.max(temp)));
        }

        // `rain_trace` is the rainfall since 9am, so it is only counted once for each 9am-to-9am day: for the
        // newest observation and for the first observation after the minutes-since-9am counter wraps around.
        let counts = match (last_minutes_since_9am, hour.duration_from_local_9am_date) {
            (None, _) => true,
            (Some(last), Some(duration)) => duration > last,
            (Some(_), None) => false,
        };
        if counts {
            let trace = hour.rain_trace.as_deref().ok_or(ErrorCode::MissingWeatherField)?;
            observed_precip += parse_number(&trace.replace('-', "0"))?;
        }
        last_minutes_since_9am = hour.duration_from_local_9am_date;

        // Skip hours where the humidity measurement does not exist.
        if let Some(humidity) = hour.rel_hum.filter(|h| *h > 0.0) {
            min_humidity = Some(min_humidity.map_or(humidity, |m| m.min(humidity)));
            max_humidity = Some(max_humidity.map_or(humidity, |m| m.max(humidity)));
        }
    }

    let total_wind: f64 = observations.iter().map(|o| o.wind_spd_kmh.unwrap_or(0.0)).sum();
    let wind_speed = total_wind / observations.len() as f64;

    // Add two days of forecast data.
    if forecast.len() < 2 {
        return Err(ErrorCode::MissingWeatherField);
    }
    let mut forecast_precip = 0.0;
    for day in forecast.iter().take(2) {
        forecast_precip += (day.precipitation_min.unwrap_or(0.0) + day.precipitation_max.unwrap_or(0.0)) / 2.0;
        if let Some(t) = day.temperature_min {
            min_temp = Some(min_temp.map_or(t, |m| m.min(t)));
        }
        if let Some(t) = day.temperature_max {
            max_temp = Some(max_temp.map_or(t, |m| m.max(t)));
        }
    }
    let total_precip = forecast_precip + observed_precip;

    let oldest = observations.last().expect("observations is not empty");
    Ok(EToData {
        period_start_time: parse_time(&oldest.aifstime_utc)?.timestamp(),
        min_temp: celsius_to_fahrenheit(min_temp.ok_or(ErrorCode::MissingWeatherField)?),
        max_temp: celsius_to_fahrenheit(max_temp.ok_or(ErrorCode::MissingWeatherField)?),
        min_humidity: min_humidity.ok_or(ErrorCode::MissingWeatherField)?,
        max_humidity: max_humidity.ok_or(ErrorCode::MissingWeatherField)?,
        solar_radiation: approximate_solar_radiation(&cloud_cover, latitude, longitude) / 3.0,
        // Assume wind speed measurements are taken at 2 meters.
        wind_speed: kph_to_mph(wind_speed),
        precip: mm_to_inches(total_precip / 5.0),
        precip_observed: mm_to_inches(observed_precip),
        precip_forecast: mm_to_inches(forecast_precip),
    })
}

/// Retrieves BoM data and calculates the ETo inputs for the given location.
pub fn get_eto_data(
    source: &dyn BomSource,
    config: &BomConfig,
    now: DateTime<Utc>,
    latitude: f64,
    longitude: f64,
) -> Result<EToData, ErrorCode> {
    let forecast = parse_forecast(&source.forecast_xml()?, config)?;
    let observations = parse_observations(&source.observations_tgz()?, config)?;
    build_eto_data(&observations.data, &forecast, now, latitude, longitude)
}

/// Current conditions and forecast for the `/weatherData` endpoint.
#[derive(Debug, PartialEq)]
pub struct WeatherData {
    /// Fahrenheit, rounded down.
    pub temp: i64,
    /// Percent, rounded down.
    pub humidity: i64,
    /// Miles per hour, rounded down.
    pub wind: i64,
    /// Whether the newest observation reports rain in the last hour.
    pub raining: bool,
    pub description: String,
    /// An OpenWeatherMap icon code.
    pub icon: String,
    pub region: String,
    pub city: String,
    /// The first forecast day that has both temperatures: Fahrenheit, rounded down.
    pub min_temp: i64,
    pub max_temp: i64,
    /// The middle of that day's forecast precipitation range, in inches.
    pub precip: f64,
    pub forecast: Vec<ForecastEntry>,
}

#[derive(Debug, PartialEq)]
pub struct ForecastEntry {
    pub temp_min: i64,
    pub temp_max: i64,
    /// The middle of the forecast precipitation range, in inches.
    pub precip: f64,
    pub date: i64,
    pub icon: String,
    pub description: String,
}

/// Maps a BoM forecast icon code (http://reg.bom.gov.au/info/forecast_icons.shtml) to an OpenWeatherMap icon.
fn forecast_icon(code: u32) -> Result<&'static str, ErrorCode> {
    Ok(match code {
        1 => "01d",
        2 => "01n",
        3 => "02d",
        4 => "04d",
        6 | 9 | 10 | 13 => "50d",
        8 | 12 => "10d",
        11 | 17 | 18 => "09d",
        14 | 15 => "13d",
        16 | 19 => "11d",
        _ => return Err(ErrorCode::MissingWeatherField),
    })
}

/// The OpenWeatherMap icon for observed conditions.
fn observed_icon(oktas: f64, raining: bool, daytime: bool) -> String {
    let base = if raining {
        "10"
    } else if oktas <= 1.0 {
        "01"
    } else if oktas <= 3.0 {
        "02"
    } else if oktas <= 5.0 {
        "03"
    } else {
        "04"
    };
    format!("{base}{}", if daytime { "d" } else { "n" })
}

fn build_weather_data(observations: &Observations, forecast: &[ForecastDay], latitude: f64, longitude: f64) -> Result<WeatherData, ErrorCode> {
    // Not every half-hourly report includes every measurement, so each value comes from the newest report that has it.
    let latest = |value: fn(&Observation) -> Option<f64>| observations.data.iter().find_map(value);
    let temp = latest(|o| o.air_temp).ok_or(ErrorCode::MissingWeatherField)?;
    let humidity = latest(|o| o.rel_hum).ok_or(ErrorCode::MissingWeatherField)?;
    let wind = latest(|o| o.wind_spd_kmh).ok_or(ErrorCode::MissingWeatherField)?;
    let sky = observations
        .data
        .iter()
        .find(|o| o.cloud_oktas.is_some())
        .ok_or(ErrorCode::MissingWeatherField)?;
    let newest = observations.data.first().ok_or(ErrorCode::MissingWeatherField)?;

    let sky_time = parse_time(&sky.aifstime_utc)?;
    let daytime = crate::suncalc::sun_altitude(sky_time.timestamp_millis() as f64, latitude, longitude) > 0.0;
    let raining = newest.rain_hour.is_some_and(|r| r > 0.0);
    let description = sky
        .weather
        .iter()
        .chain(sky.cloud.iter())
        .find(|t| t.as_str() != "-")
        .cloned()
        .ok_or(ErrorCode::MissingWeatherField)?;

    let mut days = Vec::new();
    for day in forecast {
        let (Some(min), Some(max)) = (day.temperature_min, day.temperature_max) else { continue };
        days.push((day, min, max));
    }
    let (today, today_min, today_max) = *days.first().ok_or(ErrorCode::MissingWeatherField)?;
    let precip = mm_to_inches((today.precipitation_min.unwrap_or(0.0) + today.precipitation_max.unwrap_or(0.0)) / 2.0);

    let mut entries = Vec::new();
    for (day, min, max) in days {
        entries.push(ForecastEntry {
            temp_min: celsius_to_fahrenheit(min).floor() as i64,
            temp_max: celsius_to_fahrenheit(max).floor() as i64,
            precip: mm_to_inches((day.precipitation_min.unwrap_or(0.0) + day.precipitation_max.unwrap_or(0.0)) / 2.0),
            date: day.start.ok_or(ErrorCode::MissingWeatherField)?,
            icon: forecast_icon(day.icon_code.ok_or(ErrorCode::MissingWeatherField)?)?.to_string(),
            description: day.precis.clone().ok_or(ErrorCode::MissingWeatherField)?,
        });
    }

    Ok(WeatherData {
        temp: celsius_to_fahrenheit(temp).floor() as i64,
        humidity: humidity.floor() as i64,
        wind: kph_to_mph(wind).floor() as i64,
        raining,
        description,
        icon: observed_icon(sky.cloud_oktas.unwrap_or(0.0), raining, daytime),
        region: observations.state.clone(),
        city: observations.station_name.clone(),
        min_temp: celsius_to_fahrenheit(today_min).floor() as i64,
        max_temp: celsius_to_fahrenheit(today_max).floor() as i64,
        precip,
        forecast: entries,
    })
}

/// Retrieves BoM data and builds the current conditions and forecast for the given location.
pub fn get_weather_data(source: &dyn BomSource, config: &BomConfig, latitude: f64, longitude: f64) -> Result<WeatherData, ErrorCode> {
    let forecast = parse_forecast(&source.forecast_xml()?, config)?;
    let observations = parse_observations(&source.observations_tgz()?, config)?;
    build_weather_data(&observations, &forecast, latitude, longitude)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> BomConfig {
        BomConfig {
            ftp_host: String::new(),
            observation_product: "IDN60910".into(),
            station_id: "94767".into(),
            forecast_product: "IDN10064".into(),
            forecast_area: "NSW_PT131".into(),
        }
    }

    #[test]
    fn parses_precipitation_range() {
        assert_eq!(parse_precipitation_range("0 to 2 mm"), Ok((0.0, 2.0)));
        assert_eq!(parse_precipitation_range("5 to 10 mm"), Ok((5.0, 10.0)));
        assert_eq!(parse_precipitation_range("Less than 1 mm"), Err(ErrorCode::MissingWeatherField));
    }

    #[test]
    fn parses_forecast_fixture() {
        let xml = include_str!("../tests/fixtures/IDN10064.xml");
        let days = parse_forecast(xml, &config()).unwrap();
        // Today has no temperatures; tomorrow does; the day after has a rain range.
        assert_eq!(days[0].temperature_min, None);
        assert_eq!(days[0].icon_code, Some(2));
        assert_eq!(days[0].precis.as_deref(), Some("Clear."));
        assert_eq!(days[0].start, Some(1796187600)); // 2026-12-02T16:00:00+11:00
        assert_eq!(days[1].temperature_min, Some(23.0));
        assert_eq!(days[1].temperature_max, Some(35.0));
        assert_eq!(days[2].precipitation_min, Some(0.0));
        assert_eq!(days[2].precipitation_max, Some(2.0));
    }

    #[test]
    fn unknown_forecast_area_is_an_error() {
        let mut config = config();
        config.forecast_area = "XX_PT999".into();
        let xml = include_str!("../tests/fixtures/IDN10064.xml");
        assert_eq!(parse_forecast(xml, &config).unwrap_err(), ErrorCode::MissingWeatherField);
    }

    fn observation(time: &str, air_temp: Option<f64>, rel_hum: Option<f64>, rain: &str, since_9am: f64) -> Observation {
        Observation {
            aifstime_utc: time.into(),
            air_temp,
            rel_hum,
            wind_spd_kmh: Some(10.0),
            rain_trace: Some(rain.into()),
            duration_from_local_9am_date: Some(since_9am),
            cloud_oktas: None,
            cloud: None,
            weather: None,
            rain_hour: None,
        }
    }

    #[test]
    fn rain_is_counted_once_per_9am_day() {
        // Newest first. 1.2mm had fallen by 9:30 the day before, 0.4mm by 10:00 today.
        let obs = [
            observation("20261202000000", Some(20.0), Some(60.0), "0.4", 60.0),
            observation("20261201233000", Some(19.0), Some(70.0), "0.2", 30.0),
            observation("20261201230000", Some(18.0), Some(80.0), "0.0", 0.0),
            observation("20261201223000", Some(21.0), Some(65.0), "1.2", 1410.0),
            observation("20261201220000", Some(22.0), Some(55.0), "-", 1380.0),
        ];
        let days = [
            ForecastDay { temperature_min: Some(15.0), temperature_max: Some(30.0), ..Default::default() },
            ForecastDay { precipitation_min: Some(2.0), precipitation_max: Some(4.0), ..Default::default() },
        ];
        let now = DateTime::from_timestamp(1796170000, 0).unwrap();
        let eto = build_eto_data(&obs, &days, now, -33.9, 151.2).unwrap();
        // 0.4 (newest day) + 1.2 (counter wrapped at 22:30) = 1.6mm.
        assert!((eto.precip_observed - mm_to_inches(1.6)).abs() < 1e-12);
        assert!((eto.precip_forecast - mm_to_inches(3.0)).abs() < 1e-12);
        assert!((eto.precip - mm_to_inches(4.6 / 5.0)).abs() < 1e-12);
        assert_eq!(eto.min_humidity, 55.0);
        assert_eq!(eto.max_humidity, 80.0);
        assert!((eto.min_temp - celsius_to_fahrenheit(15.0)).abs() < 1e-12);
        assert!((eto.max_temp - celsius_to_fahrenheit(30.0)).abs() < 1e-12);
        assert_eq!(eto.period_start_time, 1796162400); // 2026-12-01T22:00:00Z
    }

    #[test]
    fn missing_humidity_is_an_error() {
        let obs = [observation("20261202000000", Some(20.0), None, "0.0", 60.0)];
        let days = [ForecastDay::default(), ForecastDay::default()];
        let now = DateTime::from_timestamp(1796170000, 0).unwrap();
        assert_eq!(build_eto_data(&obs, &days, now, -33.9, 151.2).unwrap_err(), ErrorCode::MissingWeatherField);
    }

    fn fixture_observations() -> Observations {
        let file: ObservationFile = serde_json::from_slice(include_bytes!("../tests/fixtures/IDN60910.94767.json")).unwrap();
        let header = file.observations.header.into_iter().next().unwrap();
        Observations { station_name: header.name, state: header.state, data: file.observations.data }
    }

    #[test]
    fn builds_weather_data_from_fixtures() {
        let days = parse_forecast(include_str!("../tests/fixtures/IDN10064.xml"), &config()).unwrap();
        let data = build_weather_data(&fixture_observations(), &days, -33.9465, 151.1731).unwrap();
        // 26.9C, 53%, 39km/h at Sydney Airport, clear sky at 19:00 local time in summer.
        assert_eq!(data.temp, 80);
        assert_eq!(data.humidity, 53);
        assert_eq!(data.wind, 24);
        assert_eq!(data.description, "Clear");
        assert_eq!(data.icon, "01d");
        assert_eq!(data.city, "Sydney Airport");
        assert_eq!(data.region, "New South Wales");
        // The first forecast day with temperatures is 3 December: 23-35C, no rain.
        assert_eq!((data.min_temp, data.max_temp, data.precip), (73, 95, 0.0));
        assert_eq!(data.forecast[0], ForecastEntry {
            temp_min: 73,
            temp_max: 95,
            precip: 0.0,
            date: 1796216400, // 2026-12-03T00:00:00+11:00
            icon: "02d".into(),
            description: "Mostly sunny.".into(),
        });
        // 4 December: 25-38C, showers, 0 to 2mm.
        assert_eq!(data.forecast[1].icon, "09d");
        assert!((data.forecast[1].precip - mm_to_inches(1.0)).abs() < 1e-12);
        assert!(!data.raining);
        assert_eq!(data.forecast[1].temp_max, 100);
        assert!(data.forecast.len() >= 5);
    }

    #[test]
    fn maps_icons() {
        assert_eq!(forecast_icon(16), Ok("11d"));
        assert_eq!(forecast_icon(5), Err(ErrorCode::MissingWeatherField));
        assert_eq!(observed_icon(0.0, false, false), "01n");
        assert_eq!(observed_icon(8.0, false, true), "04d");
        assert_eq!(observed_icon(2.0, true, true), "10d");
    }
}
