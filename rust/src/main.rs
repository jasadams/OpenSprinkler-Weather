
use os_weather::{app, baseline, bom, timedata};
use std::path::Path;
use std::sync::Arc;

#[tokio::main]
async fn main() {
    let host = std::env::var("HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
    let port = std::env::var("PORT").ok().and_then(|p| p.parse::<u16>().ok()).unwrap_or(3000);

    let bom_config = bom::BomConfig::from_env();
    let baseline_path = std::env::var("BASELINE_ETO_FILE").unwrap_or_else(|_| "/data/Baseline_ETo_Data.bin".to_string());
    let baseline = match baseline::Baseline::open(Path::new(&baseline_path)) {
        Ok(baseline) => {
            println!("Loaded baseline ETo data.");
            Some(baseline)
        }
        Err(err) => {
            eprintln!("An error occurred while reading the annual ETo data file header. Baseline ETo endpoint will be unavailable. {err}");
            None
        }
    };

    timedata::preload();

    let state = Arc::new(app::AppState {
        source: Box::new(bom::FtpSource::new(bom_config.clone())),
        bom: bom_config,
        baseline,
        clock: Box::new(chrono::Utc::now),
    });

    let address = format!("{host}:{port}");
    let listener = match tokio::net::TcpListener::bind(&address).await {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("Unable to listen on {address}: {err}");
            std::process::exit(1);
        }
    };
    println!("{} now listening on {host}:{port}", app::DESCRIPTION);

    os_weather::http::serve(listener, state).await;
}
