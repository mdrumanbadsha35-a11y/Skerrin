//! Measures typed into Search ("10 km in miles", "72f to c"), worked out here:
//! no currencies, as their rates would have to come from the web (pure).

use super::calc::shown;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Of {
    Length,
    Weight,
    Heat,
    Volume,
    Speed,
    Area,
    Data,
    Time,
}

struct Unit {
    /// How it is written in the answer, then how else it is typed.
    names: &'static [&'static str],
    of: Of,
    /// In the measure's first unit; heat is worked out by itself.
    size: f64,
}

const fn unit(names: &'static [&'static str], of: Of, size: f64) -> Unit {
    Unit { names, of, size }
}

const UNITS: &[Unit] = &[
    unit(&["m", "meter", "meters", "metre", "metres"], Of::Length, 1.0),
    unit(&["km", "kilometer", "kilometers", "kilometre", "kilometres"], Of::Length, 1000.0),
    unit(&["cm", "centimeter", "centimeters", "centimetre", "centimetres"], Of::Length, 0.01),
    unit(&["mm", "millimeter", "millimeters", "millimetre", "millimetres"], Of::Length, 0.001),
    unit(&["mi", "mile", "miles"], Of::Length, 1609.344),
    unit(&["yd", "yard", "yards"], Of::Length, 0.9144),
    unit(&["ft", "foot", "feet"], Of::Length, 0.3048),
    unit(&["in", "inch", "inches"], Of::Length, 0.0254),
    unit(&["g", "gram", "grams"], Of::Weight, 1.0),
    unit(&["kg", "kilo", "kilos", "kilogram", "kilograms"], Of::Weight, 1000.0),
    unit(&["mg", "milligram", "milligrams"], Of::Weight, 0.001),
    unit(&["t", "ton", "tons", "tonne", "tonnes"], Of::Weight, 1_000_000.0),
    unit(&["lb", "lbs", "pound", "pounds"], Of::Weight, 453.592_37),
    unit(&["oz", "ounce", "ounces"], Of::Weight, 28.349_523_125),
    unit(&["°C", "c", "celsius", "°c"], Of::Heat, 0.0),
    unit(&["°F", "f", "fahrenheit", "°f"], Of::Heat, 0.0),
    unit(&["K", "k", "kelvin"], Of::Heat, 0.0),
    unit(&["l", "liter", "liters", "litre", "litres"], Of::Volume, 1.0),
    unit(&["ml", "milliliter", "milliliters", "millilitre", "millilitres"], Of::Volume, 0.001),
    unit(&["gal", "gallon", "gallons"], Of::Volume, 3.785_411_784),
    unit(&["cup", "cups"], Of::Volume, 0.236_588_236_5),
    unit(&["fl oz", "floz"], Of::Volume, 0.029_573_529_562_5),
    unit(&["km/h", "kmh", "kph"], Of::Speed, 1.0),
    unit(&["mph"], Of::Speed, 1.609_344),
    unit(&["m/s"], Of::Speed, 3.6),
    unit(&["kn", "knot", "knots"], Of::Speed, 1.852),
    unit(&["m²", "m2", "sqm"], Of::Area, 1.0),
    unit(&["km²", "km2"], Of::Area, 1_000_000.0),
    unit(&["ft²", "ft2", "sqft"], Of::Area, 0.092_903_04),
    unit(&["ha", "hectare", "hectares"], Of::Area, 10_000.0),
    unit(&["acre", "acres"], Of::Area, 4046.856_422_4),
    unit(&["B", "byte", "bytes"], Of::Data, 1.0),
    unit(&["KB", "kb"], Of::Data, 1024.0),
    unit(&["MB", "mb"], Of::Data, 1_048_576.0),
    unit(&["GB", "gb"], Of::Data, 1_073_741_824.0),
    unit(&["TB", "tb"], Of::Data, 1_099_511_627_776.0),
    unit(&["s", "sec", "second", "seconds"], Of::Time, 1.0),
    unit(&["min", "minute", "minutes"], Of::Time, 60.0),
    unit(&["h", "hour", "hours", "hr", "hrs"], Of::Time, 3600.0),
    unit(&["days", "day", "d"], Of::Time, 86_400.0),
    unit(&["weeks", "week"], Of::Time, 604_800.0),
];

fn named(name: &str) -> Option<&'static Unit> {
    let low = name.trim().to_lowercase();
    UNITS.iter().find(|u| u.names.iter().any(|n| *n == name.trim() || *n == low))
}

/// "10 km in miles" as "6.2137 mi"; `None`: no such question.
pub fn eval(text: &str) -> Option<String> {
    let text = text.trim();
    // The number, then what it is in, then what it is wanted in.
    let end = text.char_indices().find(|(i, c)| !(c.is_ascii_digit() || matches!(c, '.' | ',') || (*i == 0 && matches!(c, '-' | '+')))).map(|(i, _)| i)?;
    let number: f64 = decimal(&text[..end])?;
    let rest = text[end..].trim();
    let (from, to) = [" in ", " to ", " as ", "=", "→"].iter().find_map(|w| {
        let (a, b) = rest.split_once(w)?;
        Some((named(a)?, named(b)?))
    })?;
    if from.of != to.of || from.names[0] == to.names[0] {
        return None;
    }
    let v = if from.of == Of::Heat { heat(number, from.names[0], to.names[0])? } else { number * from.size / to.size };
    // As many places as mean something.
    let round = |v: f64, places: i32| (v * 10f64.powi(places)).round() / 10f64.powi(places);
    let v = if v.abs() >= 0.01 || v == 0.0 { round(v, 4) } else { v };
    Some(format!("{} {}", shown(v), to.names[0]))
}

/// "1.5" and "1,5"; not "1,500.5", which could be either.
fn decimal(s: &str) -> Option<f64> {
    if s.matches([',', '.']).count() > 1 {
        return None;
    }
    s.replace(',', ".").parse().ok()
}

fn heat(v: f64, from: &str, to: &str) -> Option<f64> {
    let c = match from {
        "°C" => v,
        "°F" => (v - 32.0) / 1.8,
        _ => v - 273.15,
    };
    if c < -273.15 - 1e-9 {
        return None;
    }
    Some(match to {
        "°C" => c,
        "°F" => c * 1.8 + 32.0,
        _ => c + 273.15,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_are_worked_out_however_they_are_written() {
        for (asked, answer) in [
            ("10 km in miles", "6.2137 mi"),
            ("10km to mi", "6.2137 mi"),
            ("72f to c", "22.2222 °C"),
            ("0 °C in °F", "32 °F"),
            ("-40 c in f", "-40 °F"),
            ("5 ft in cm", "152.4 cm"),
            ("12 in in cm", "30.48 cm"),
            ("1,5 kg in lbs", "3.3069 lb"),
            ("2 gb to mb", "2048 MB"),
            ("90 min in hours", "1.5 h"),
            ("100 km/h in mph", "62.1371 mph"),
        ] {
            assert_eq!(eval(asked).as_deref(), Some(answer), "{asked}");
        }
    }

    #[test]
    fn what_makes_no_sense_or_is_no_question_gets_no_answer() {
        for no in ["10 km", "km in miles", "10 km in kg", "10 km in km", "-300 c in f", "1,500.5 m in km", "10 apples in pears", "notes in word", "", "5"] {
            assert_eq!(eval(no), None, "{no}");
        }
    }

    #[test]
    fn no_two_units_are_typed_the_same() {
        let mut all: Vec<&str> = UNITS.iter().flat_map(|u| u.names.iter().copied()).collect();
        all.sort_unstable();
        let before = all.len();
        all.dedup();
        assert_eq!(before, all.len());
    }
}
