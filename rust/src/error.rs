//! Error codes sent to the OpenSprinkler firmware in the `errCode` field.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum ErrorCode {
    BadWeatherData = 1,
    MissingWeatherField = 11,
    WeatherApiError = 12,
    LocationServiceApiError = 20,
    InvalidLocationFormat = 22,
    PwsNotSupported = 33,
    InvalidPwsId = 30,
    InvalidPwsApiKey = 31,
    UnsupportedAdjustmentMethod = 40,
    InvalidAdjustmentMethod = 41,
    MalformedAdjustmentOptions = 50,
    MissingAdjustmentOption = 51,
    UnexpectedError = 99,
}

impl ErrorCode {
    pub fn code(self) -> i32 {
        self as i32
    }
}
