//! Ported from `src/hoi4_agent_tools/map/world.ts (weatherBlock)`.

use super::math::js_round;
use crate::positions::to_fixed;

/// `Math.sign`: zero (of either sign) and NaN keep their value.
fn js_sign(value: f64) -> f64 {
    if value > 0.0 {
        1.0
    } else if value < 0.0 {
        -1.0
    } else {
        value
    }
}

/// `weatherBlock`: approximate seasonal weather of a strategic region; signed latitude is
/// positive north of the equator. Exactly the TS text, tabs and newlines included.
pub fn weather_block(signed_latitude: f64, desert: bool) -> String {
    let latitude = signed_latitude.abs();
    let mut periods: Vec<String> = Vec::with_capacity(12);
    let days = [30, 27, 30, 29, 30, 29, 30, 30, 29, 30, 29, 30];
    for (month, day) in days.iter().enumerate() {
        let season = (((month as f64 - 6.5) / 12.0) * std::f64::consts::PI * 2.0).cos();
        let mean = 30.0 - latitude * 45.0 + season * (6.0 + latitude * 18.0) * js_sign(signed_latitude);
        let low = js_round(mean - 8.0);
        let high = js_round(mean + 8.0);
        let snow = 0f64.max(0.6f64.min((-mean + 2.0) / 20.0));
        let rain = if desert { 0.1 } else { 0.2f64.max(0.9 - snow) };
        periods.push(
            [
                "\t\tperiod={".to_string(),
                format!("\t\t\tbetween={{ 0.{month} {day}.{month} }}"),
                format!("\t\t\ttemperature={{ {} {} }}", to_fixed(low, 1), to_fixed(high, 1)),
                "\t\t\tno_phenomenon=0.500".to_string(),
                format!("\t\t\train_light={}", to_fixed(rain, 3)),
                format!("\t\t\train_heavy={}", to_fixed(rain * 0.15, 3)),
                format!("\t\t\tsnow={}", to_fixed(snow, 3)),
                format!("\t\t\tblizzard={}", to_fixed(snow * 0.25, 3)),
                "\t\t\tarctic_water=0.000".to_string(),
                format!("\t\t\tmud={}", to_fixed(if desert { 0.05 } else { 0.3 }, 3)),
                format!("\t\t\tsandstorm={}", to_fixed(if desert { 0.2 } else { 0.0 }, 3)),
                format!("\t\t\tmin_snow_level={}", to_fixed(if snow > 0.3 { 0.1 } else { 0.0 }, 3)),
                "\t\t}".to_string(),
            ]
            .join("\n"),
        );
    }
    format!("\tweather={{\n{}\n\t}}", periods.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equator_weather_is_warm_and_wet() {
        let text = weather_block(0.0, false);
        assert!(text.starts_with("\tweather={\n\t\tperiod={\n\t\t\tbetween={ 0.0 30.0 }\n\t\t\ttemperature={ 22.0 38.0 }\n"));
        assert!(text.contains("\t\t\train_light=0.900\n\t\t\train_heavy=0.135\n\t\t\tsnow=0.000\n\t\t\tblizzard=0.000\n"));
        assert!(text.contains("\t\t\tbetween={ 0.11 30.11 }"));
        assert!(text.ends_with("\t\t\tmin_snow_level=0.000\n\t\t}\n\t}"));
        assert_eq!(text.matches("period={").count(), 12);
    }

    #[test]
    fn polar_and_desert_weather() {
        // Latitude 1 in January (season cos(-6.5/12*2pi) < 0): mean = -15 + season*24, snow 0.6.
        let north = weather_block(1.0, false);
        assert!(north.contains("\t\t\tsnow=0.600\n\t\t\tblizzard=0.150\n"));
        assert!(north.contains("min_snow_level=0.100"));
        assert!(north.contains("rain_light=0.300"));
        let desert = weather_block(-0.3, true);
        assert!(desert.contains("rain_light=0.100\n\t\t\train_heavy=0.015\n"));
        assert!(desert.contains("mud=0.050\n\t\t\tsandstorm=0.200\n"));
    }
}
