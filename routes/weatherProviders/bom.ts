import * as moment from "moment-timezone";
import * as jwt from "jsonwebtoken";

import { GeoCoordinates, WeatherData, ZimmermanWateringData } from "../../types";
import { httpJSONRequest } from "../weather";
import { WeatherProvider } from "./WeatherProvider";
import {approximateSolarRadiation, BoMEtoData, CloudCoverInfo, EToData} from "../adjustmentMethods/EToAdjustmentMethod";
import { CodedError, ErrorCode } from "../../errors";
import {Client, FTPContext, FTPResponse} from "basic-ftp";
import * as fs from 'fs';
import * as tar from 'tar-stream';
import * as zlib from 'zlib';
import { parseString } from 'xml2js';


export default class AppleWeatherProvider extends WeatherProvider {

    private readonly API_KEY: string;

    public constructor() {
        super();
    }

    // Not implemented yet
    public async getWateringData( coordinates: GeoCoordinates ): Promise< ZimmermanWateringData > {
        // The Unix timestamp of 24 hours ago.
        const yesterdayTimestamp: string = moment().subtract( 1, "day" ).toISOString();

        const yesterdayUrl = `https://weatherkit.apple.com/api/v1/weather/en/${ coordinates[ 0 ] }/${ coordinates[ 1 ] }?dataSets=forecastHourly&hourlyStart=${yesterdayTimestamp}&timezone=UTC`

        let yesterdayData;
        try {
            yesterdayData = await httpJSONRequest( yesterdayUrl, {Authorization: `Bearer ${this.API_KEY}`} );
        } catch ( err ) {
            console.error( "Error retrieving weather information from Apple:", err );
            throw new CodedError( ErrorCode.WeatherApiError );
        }

        if ( !yesterdayData.forecastHourly || !yesterdayData.forecastHourly.hours ) {
            throw new CodedError( ErrorCode.MissingWeatherField );
        }

        const samples = [
            ...yesterdayData.forecastHourly.hours
        ];

        // Fail if not enough data is available.
        // There will only be 23 samples on the day that daylight saving time begins.
        if ( samples.length < 23 ) {
            throw new CodedError( ErrorCode.InsufficientWeatherData );
        }

        const totals = { temp: 0, humidity: 0, precip: 0 };
        for ( const sample of samples ) {
            /*
             * If temperature or humidity is missing from a sample, the total will become NaN. This is intended since
             * calculateWateringScale will treat NaN as a missing value and temperature/humidity can't be accurately
             * calculated when data is missing from some samples (since they follow diurnal cycles and will be
             * significantly skewed if data is missing for several consecutive hours).
             */
            totals.temp += this.celsiusToFahrenheit(sample.temperature);
            totals.humidity += sample.humidity;
            // This field may be missing from the response if it is snowing.
            totals.precip += this.mmToInchesPerHour(sample.precipitationIntensity || 0);
        }

        return {
            weatherProvider: "Apple",
            temp: totals.temp / samples.length,
            humidity: totals.humidity / samples.length * 100,
            precip: totals.precip,
            raining: samples[ samples.length - 1 ].precipitationIntensity > 0
        };
    }

    // Not implemented yet
    public async getWeatherData( coordinates: GeoCoordinates ): Promise< WeatherData > {
        // const forecast = await bom.getForecastData(coordinates[0], coordinates[1]) // Sydney
        // const station = await bom.getNearestStation(coordinates[0], coordinates[1])
        const forecastUrl = `https://weatherkit.apple.com/api/v1/weather/en/${ coordinates[ 0 ] }/${ coordinates[ 1 ] }?dataSets=currentWeather,forecastDaily&timezone=UTC`

        let forecast;
        try {
            forecast = await httpJSONRequest( forecastUrl, {Authorization: `Bearer ${this.API_KEY}`} );
        } catch ( err ) {
            console.error( "Error retrieving weather information from Apple:", err );
            throw "An error occurred while retrieving weather information from Apple."
        }

        if ( !forecast.currentWeather || !forecast.forecastDaily || !forecast.forecastDaily.days ) {
            throw "Necessary field(s) were missing from weather information returned by Apple.";
        }

        const weather: WeatherData = {
            weatherProvider: "Apple",
            temp: Math.floor( this.celsiusToFahrenheit( forecast.currentWeather.temperature ) ),
            humidity: Math.floor( forecast.currentWeather.humidity * 100 ),
            wind: Math.floor( this.kphToMph( forecast.currentWeather.windSpeed ) ),
            description: "",
            icon: this.getOWMIconCode( forecast.currentWeather.conditionCode ),

            region: "",
            city: forecast.name,
            minTemp: Math.floor( this.celsiusToFahrenheit( forecast.forecastDaily.days[ 0 ].temperatureMin ) ),
            maxTemp: Math.floor( this.celsiusToFahrenheit( forecast.forecastDaily.days[ 0 ].temperatureMax ) ),
            precip: this.mmToInchesPerHour( forecast.currentWeather.precipitationIntensity ) * 24,
            forecast: []
        };

        for ( let index = 0; index < forecast.forecastDaily.days.length; index++ ) {
            weather.forecast.push( {
                temp_min: Math.floor( this.celsiusToFahrenheit( forecast.forecastDaily.days[ index ].temperatureMin ) ),
                temp_max: Math.floor( this.celsiusToFahrenheit( forecast.forecastDaily.days[ index ].temperatureMax ) ),
                date: moment(forecast.forecastDaily.days[ index ].forecastStart).unix(),
                icon: this.getOWMIconCode( forecast.forecastDaily.days[ index ].conditionCode ),
                description: forecast.forecastDaily.days[ index ].conditionCode
            } );
        }

        return weather;
    }

    public async getFtpFile(destination: string, remotePath: string): Promise<FTPResponse> {
        const observationsUrl = `ftp.bom.gov.au`
        const client = new Client()

        await client.access({
            host: observationsUrl,
            secure: false
        })
        return client.downloadTo(destination, remotePath)

    }

    protected _formatForecast(xmlStructure) {
        const obj = {
            ...xmlStructure.$
        }

        if (xmlStructure.element != undefined) {
            xmlStructure.element.map((e) => {
                if (e.$.type == 'precipitation_range') {
                    obj["precipitation_range_minimum"] = parseFloat(e._.slice(0, e._.indexOf(" to")));
                    obj["precipitation_range_maximum"] = parseFloat(e._.slice(e._.indexOf("to ") + 3, e._.indexOf(" mm")));
                } else {
                    const units = e.$.units ? e.$.units : undefined
                    const parsedValue = parseFloat(e._)
                    const value = isNaN(parsedValue) ? e._ : parsedValue
                    obj[e.$.type] = units ? {
                        value,
                        units
                    } : value

                }
            })
        }

        if (xmlStructure.text != undefined) {
            xmlStructure.text.map((e) => {
                obj[e.$.type] = e._
            })
        }

        return obj
    }

    public async getForecast(): Promise < any > {
        const self = this;
        try {
            await this.getFtpFile("IDN10064.xml", "/anon/gen/fwo/IDN10064.xml");
        } catch(err) {
            console.log(err)
        }
        return new Promise((resolve) => {
            const forecast = {};
            fs.readFile("IDN10064.xml", 'utf8', function(err, data) {
                if (err) throw err;
                parseString(data, (pErr, parsedData) => {
                    if (pErr) throw pErr;

                    parsedData.product.forecast["0"].area
                        .filter(area => area['forecast-period'])
                        .map(area => {
                            forecast[area.$.aac] =  {
                                aac: area.$.aac,
                                description: area.$.description,
                                parent_aac: area.$['parent-aac'],
                                type: area.$.type,
                                forecast: area['forecast-period'].map(f => self._formatForecast(f))
                            };
                        });
                    resolve(forecast);
                });
            });
        });
    }


    public async getObservations(): Promise< any > {


        const extract = tar.extract();
        const chunks = [];

        try {
            await this.getFtpFile("IDN60910.tgz", "/anon/gen/fwo/IDN60910.tgz");
        } catch(err) {
            console.log(err)
        }
        return new Promise((resolve) => {
            extract.on('entry', function (header, stream, next) {
                if (header.name == 'IDN60910.94767.json') {
                    stream.on('data', function (chunk) {
                        chunks.push(chunk);
                    });
                }

                stream.on('end', function () {
                    next();
                });

                stream.resume();
            });

            extract.on('finish', function () {
                let x = {};
                if (chunks.length) {
                    var data = Buffer.concat(chunks);
                    x = JSON.parse(data.toString());

                }
                resolve(x);
            });
            fs.createReadStream('IDN60910.tgz')
                .pipe(zlib.createGunzip())
                .pipe(extract);
        });
    }

    public async getEToData( coordinates: GeoCoordinates ): Promise< BoMEtoData > {

        const forecast = await this.getForecast();
        const historicData = await this.getObservations();
        let minHumidity: number = undefined;
        let maxHumidity: number = undefined;
        let minTemp: number = 999;
        let maxTemp: number = -999;
        let observedPrecip: number = 0;
        let lastMinutesSince9am: number = undefined;
        const cloudCoverInfo: CloudCoverInfo[] = [];
        let endTime = moment.utc();
        for ( const hour of historicData.observations.data ) {
            cloudCoverInfo.push({
                startTime: moment.utc( hour.aifstime_utc, "YYYYMMDDhhmmss" ),
                endTime: endTime,
                cloudCover: (hour.cloud_oktas || 0) / 8
            });
            endTime = moment.utc( hour.aifstime_utc, "YYYYMMDDhhmmss" );

            if (hour.air_temp !== undefined && hour.air_temp > 0) {
                minTemp = minTemp < hour.air_temp ? minTemp : hour.air_temp;
                maxTemp = maxTemp > hour.air_temp ? maxTemp : hour.air_temp;
            }
            if (lastMinutesSince9am == undefined || hour.duration_from_local_9am_date > lastMinutesSince9am) {
                observedPrecip += Number(hour.rain_trace.replace('-','0'));
            }
            lastMinutesSince9am = hour.duration_from_local_9am_date;
            // Skip hours where humidity measurement does not exist to prevent result from being NaN.
            if (hour.rel_hum === undefined || hour.rel_hum <= 0) {
                continue;
            }

            // If minHumidity or maxHumidity is undefined, these comparisons will yield false.
            minHumidity = minHumidity < hour.rel_hum ? minHumidity : hour.rel_hum;
            maxHumidity = maxHumidity > hour.rel_hum ? maxHumidity : hour.rel_hum;
        }

        let totalWindspeed: number = 0;
        for ( const hour of historicData.observations.data ) {
            totalWindspeed += hour.wind_spd_kmh;
        }
        let windSpeed = ( totalWindspeed ) / historicData.observations.data.length ;

        // add two days of forecast data
        let localForecastDays = forecast["NSW_PT131"].forecast;
        let forecastPrecip: number = 0;
        for (let i=0;i<2;i++) {
            let forecastDay = localForecastDays[i];
            let precipMin = 0;
            let precipMax = 0;
            if (forecastDay.hasOwnProperty("precipitation_range_minimum")) {
                precipMin = forecastDay.precipitation_range_minimum;
            }
            if (forecastDay.hasOwnProperty("precipitation_range_maximum")) {
                precipMax = forecastDay.precipitation_range_maximum;
            }

            forecastPrecip += (precipMin + precipMax) / 2;

            if (forecastDay.hasOwnProperty("air_temperature_minimum")) {
                minTemp = minTemp < forecastDay.air_temperature_minimum.value ? minTemp : forecastDay.air_temperature_minimum.value;
            }
            if (forecastDay.hasOwnProperty("air_temperature_maximum")) {
                maxTemp = maxTemp > forecastDay.air_temperature_maximum.value ? maxTemp : forecastDay.air_temperature_maximum.value;
            }

        }
        let totalPrecip: number = forecastPrecip + observedPrecip;
        return {
            weatherProvider: "BoM",
            periodStartTime: moment.utc( historicData.observations.data[historicData.observations.data.length-1].aifstime_utc, "YYYYMMDDhhmmss" ).unix(),
            minTemp: this.celsiusToFahrenheit( minTemp ),
            maxTemp: this.celsiusToFahrenheit( maxTemp ),
            minHumidity: minHumidity,
            maxHumidity: maxHumidity,
            solarRadiation: approximateSolarRadiation( cloudCoverInfo, coordinates ) / 3,
            // Assume wind speed measurements are taken at 2 meters.
            windSpeed: this.kphToMph( windSpeed ),
            precip: this.mmToInchesPerHour(  totalPrecip / 5 ),
            precipObserved: this.mmToInchesPerHour(  observedPrecip ),
            precipForecast: this.mmToInchesPerHour(  forecastPrecip )
        };
    }

    public shouldCacheWateringScale(): boolean {
        return false;
    }

    private getOWMIconCode(icon: string) {
        switch(icon.toLowerCase()) {
            case "mostlyclear":
            case "partlycloudy":
                return "02n";
            case "mostlycloudy":
            case "cloudy":
            case "smokey":
                return "03d";
            case "foggy":
            case "haze":
            case "windy":
            case "breezy":
                return "50d";
            case "sleet":
            case "snow":
            case "frigid":
            case "hail":
            case "flurries":
            case "sunflurries":
            case "wintrymix":
            case "blizzard":
            case "blowingsnow":
            case "freezingdrizzle":
            case "freezingrain":
            case "heavysnow":
                return "13d";
            case "rain":
            case "drizzle":
            case "heavyrain":
            case "isolatedthunderstorms":
            case "sunshowers":
            case "scatteredthunderstorms":
            case "strongstorms":
            case "thunderstorms":
                return "10d";
            case "clear":
            default:
                return "01d";
        }
    }

    private celsiusToFahrenheit(celsius) {
        return (celsius * 9/5) + 32;
    }

    private mmToInchesPerHour(mmPerHour) {
        return  mmPerHour * 0.03937007874;
    }

    private kphToMph(kph) {
        return kph * 0.621371;
    }

}
