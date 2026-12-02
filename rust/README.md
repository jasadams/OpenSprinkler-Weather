# OpenSprinkler Weather Service (Rust, BoM)

A Rust rewrite of the BoM-backed part of this fork of the OpenSprinkler weather service. It speaks the same
HTTP API as the TypeScript service, so an OpenSprinkler controller (or the mobile app) can point at it
unchanged. It ships as a single static binary in a `scratch` image of about 11 MB.

## Run

```bash
docker build -t os-weather-bom rust
docker run --rm -p 3000:3000 --read-only os-weather-bom
curl -g 'http://localhost:3000/3?loc=-33.9465,151.1731&wto="baseETo":0.2,"elevation":20'
```

## Endpoints

| Request | Behaviour |
| --- | --- |
| `GET /weatherN.py`, `GET /N` | Watering scale. `N` is the adjustment method, with bit 7 set for the California restriction. Same query parameters (`loc`, `wto`, `format`) and response fields as the original. |
| `GET /weatherData` | Current conditions and forecast as JSON (same fields as upstream v3: `temp`, `humidity`, `wind`, `raining`, `description`, `icon`, `city`, `minTemp`, `maxTemp`, `precip`, `forecast[]` with per-day `precip`, `attribution` (BoM's copyright page), plus time data and `location`; upstream's `ttl` is not sent). Built from the BoM files: each current value is the newest report that has it, `icon` is an OpenWeatherMap code, and `minTemp`/`maxTemp`/`precip` come from the first forecast day that has both temperatures. Failures are plain text starting `Error:`. The original's BoM provider called Apple WeatherKit here and always failed. |
| `GET /baselineETo` | Average daily ETo for `loc`, read from `Baseline_ETo_Data.bin` (see `baselineEToData/README.md`). `503` when the file is missing. |
| `GET /` | `OpenSprinkler Weather Service v2.1.1` |

Adjustment methods: `0` manual and `3` ETo work. `1` (Zimmerman) and `2` (rain delay) need current conditions
the BoM provider cannot supply and answer `errCode=40`, as does a restriction flag on method `0`.

`loc` must be `latitude,longitude`. Place names need a geocoder; the original's default (Weather Underground
autocomplete) no longer exists, so they get `errCode=20` as before.

## BoM data

The ETo method reads the same BoM files as the original, over anonymous FTP: the observations tarball for one
station and the forecast XML for one area, combined into three days of observations plus two forecast days. As in
the original, the location in the request does not choose the station; it only affects sunrise/sunset and
solar radiation. The defaults are the Sydney products the original hardcoded, and can be changed:

| Variable | Default |
| --- | --- |
| `BOM_FTP_HOST` | `ftp.bom.gov.au` |
| `BOM_OBSERVATION_PRODUCT` | `IDN60910` |
| `BOM_STATION_ID` | `94767` (Sydney Airport) |
| `BOM_FORECAST_PRODUCT` | `IDN10064` |
| `BOM_FORECAST_AREA` | `NSW_PT131` (Sydney) |
| `HOST` / `PORT` | `127.0.0.1` / `3000` (the image sets `HOST=0.0.0.0`) |
| `BASELINE_ETO_FILE` | `/data/Baseline_ETo_Data.bin` |

## Differences from the TypeScript service

- Failures that the original turned into garbage or a crash are explicit error codes: missing humidity data,
  an unreadable forecast range or a non-finite scale give `errCode=11` or `1`; a BoM download failure gives `12`.
- Sunrise and sunset were an hour early in negative half-hour zones such as Newfoundland (UTC-3:30). They are now
  correct.
- The Weather Underground PWS stream, other weather providers and the on-disk geocoder cache are not included.
- The HTTP server is hand-written because hyper rejects the raw `"` that firmware sends in `wto`. It answers one
  request per connection.

## Tests

`cargo test` runs unit tests and `tests/compat.rs`, which replays 34 requests against the service with BoM data
downloaded on 2026-12-02 and compares them with the responses the original TypeScript service gave for the same
data and a frozen clock (`tests/fixtures/js_reference.json`).

## Publishing the image

Pushing a tag `rust-vX.Y.Z` runs `.github/workflows/rust-image.yml`, which tests and publishes a multi-arch
(amd64, arm64) image to `ghcr.io/<owner>/opensprinkler-weather-bom`.
