//! The `/baselineETo` data file, ported from `routes/baselineETo.ts`. The file format is documented in
//! `baselineEToData/README.md`.

use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;

pub struct Baseline {
    file: File,
    width: u32,
    height: u32,
    /// The ETo that a pixel value of 0 represents (in inches per year).
    minimum_eto: f32,
    /// The increase in ETo for each increase in pixel value (in inches per year).
    scaling_factor: f32,
    origin_x: u32,
    origin_y: u32,
}

/// Why a lookup failed, with the HTTP status and message the original sent.
#[derive(Debug, PartialEq, Eq)]
pub struct LookupError {
    pub status: u16,
    pub message: &'static str,
}

const HEADER_LENGTH: u64 = 32;

impl Baseline {
    pub fn open(path: &Path) -> Result<Baseline, String> {
        let file = File::open(path).map_err(|e| e.to_string())?;
        let mut header = [0u8; 18];
        file.read_exact_at(&mut header, 0).map_err(|e| e.to_string())?;

        let version = header[0];
        if version != 1 {
            return Err(format!("Unsupported data file version {version}. The maximum supported version is 1."));
        }
        let width = u32::from_be_bytes(header[1..5].try_into().unwrap());
        let height = u32::from_be_bytes(header[5..9].try_into().unwrap());
        let bit_depth = header[9];
        if bit_depth != 8 {
            return Err("Bit depths other than 8 are not currently supported.".to_string());
        }
        Ok(Baseline {
            file,
            width,
            height,
            minimum_eto: f32::from_be_bytes(header[10..14].try_into().unwrap()),
            scaling_factor: f32::from_be_bytes(header[14..18].try_into().unwrap()),
            origin_x: width / 2,
            // Account for the 30+10 cropped degrees.
            origin_y: (height as f64 / (180.0 - 10.0 - 30.0) * (90.0 - 10.0)).floor() as u32,
        })
    }

    /// The average daily potential ETo for the location, in inches per day.
    pub fn average_daily_eto(&self, latitude: f64, longitude: f64) -> Result<f64, LookupError> {
        let x = (self.origin_x as f64 + self.width as f64 * longitude / 360.0).floor();
        // Account for the 30+10 cropped degrees.
        let y = (self.origin_y as f64 - self.height as f64 * latitude / (180.0 - 30.0 - 10.0)).floor();
        let offset = y * self.width as f64 + x;

        // Reject coordinates that are invalid or fall in a cropped part of the map.
        if offset < 0.0 || offset >= self.width as f64 * self.height as f64 {
            return Err(LookupError { status: 404, message: "Specified location is out of bounds." });
        }

        let mut byte = [0u8; 1];
        if let Err(err) = self.file.read_exact_at(&mut byte, HEADER_LENGTH + offset as u64) {
            eprintln!("An error occurred while reading the baseline ETo data file for ({latitude}, {longitude}): {err}");
            return Err(LookupError {
                status: 500,
                message: "An unexpected error occurred while retrieving the baseline ETo for this location.",
            });
        }

        // The maximum value indicates that no data is available for this point.
        if byte[0] == u8::MAX {
            return Err(LookupError { status: 404, message: "ETo data is not available for this location." });
        }

        Ok((byte[0] as f64 * self.scaling_factor as f64 + self.minimum_eto as f64) / 365.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A 4x4 file: pixel value is `10 * row + column`, except the last pixel which is 255 (no data).
    fn write_file(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("os-weather-{}-{name}", std::process::id()));
        let mut bytes = vec![1u8];
        bytes.extend(4u32.to_be_bytes());
        bytes.extend(4u32.to_be_bytes());
        bytes.push(8);
        bytes.extend(10.0f32.to_be_bytes());
        bytes.extend(2.0f32.to_be_bytes());
        bytes.resize(32, 0);
        for row in 0..4u8 {
            for column in 0..4u8 {
                bytes.push(if row == 3 && column == 3 { 255 } else { 10 * row + column });
            }
        }
        File::create(&path).unwrap().write_all(&bytes).unwrap();
        path
    }

    #[test]
    fn reads_the_pixel_for_a_coordinate() {
        let path = write_file("lookup");
        let baseline = Baseline::open(&path).unwrap();
        // origin_x = 2, origin_y = floor(4 / 140 * 80) = 2. Longitude 0 is column 2; latitude 0 is row 2.
        // Pixel 22: (22 * 2 + 10) / 365.
        let eto = baseline.average_daily_eto(0.0, 0.0).unwrap();
        assert!((eto - 54.0 / 365.0).abs() < 1e-9, "{eto}");
        // One quarter of the 140 degrees north of the origin row moves up a row: row 1, column 2 = 12.
        let eto = baseline.average_daily_eto(35.0, 0.0).unwrap();
        assert!((eto - 34.0 / 365.0).abs() < 1e-9, "{eto}");
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn reports_missing_data_and_out_of_bounds() {
        let path = write_file("errors");
        let baseline = Baseline::open(&path).unwrap();
        // Row 3, column 3 holds 255: longitude 90 is column 3, latitude -35 is row 3.
        let err = baseline.average_daily_eto(-35.0, 90.0).unwrap_err();
        assert_eq!(err, LookupError { status: 404, message: "ETo data is not available for this location." });
        // 80 degrees north is above the top row.
        let err = baseline.average_daily_eto(80.0, 0.0).unwrap_err();
        assert_eq!(err, LookupError { status: 404, message: "Specified location is out of bounds." });
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn rejects_unsupported_files() {
        let path = std::env::temp_dir().join(format!("os-weather-{}-bad", std::process::id()));
        std::fs::write(&path, [2u8; 32]).unwrap();
        assert!(Baseline::open(&path).is_err());
        std::fs::remove_file(path).ok();
    }
}
