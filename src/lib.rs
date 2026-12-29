use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Gatt,
    Pnp,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Gatt => "GATT",
            Source::Pnp => "PnP",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceReading {
    pub name: String,
    pub source: Source,
    pub level: u8,
    pub connected: bool,
}

/// Strips trailing classic Bluetooth HFP/AVRCP service suffixes for readable device names.
pub fn clean_hfp_name(name: &str) -> String {
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();
    for suffix in [
        " hands-free ag",
        " hands-free hf",
        " hands-free",
        " avrcp transport",
    ] {
        if let Some(stem) = lower.strip_suffix(suffix) {
            let cut = trimmed[..stem.len()].trim();
            if !cut.is_empty() {
                return cut.to_string();
            }
        }
    }
    trimmed.to_string()
}

/// Parses the first byte of a Bluetooth Battery Level characteristic (`0..=100`).
pub fn parse_level(bytes: &[u8]) -> Option<u8> {
    let &val = bytes.first()?;
    if val <= 100 { Some(val) } else { None }
}

/// Merges GATT and PnP readings by normalized name (trimmed, lowercased),
/// preferring connected readings and GATT over PnP.
pub fn merge(gatt: &[DeviceReading], pnp: &[DeviceReading]) -> Vec<DeviceReading> {
    let mut map: BTreeMap<String, DeviceReading> = BTreeMap::new();
    for item in pnp {
        let key = normalize_name(&item.name);
        match map.get(&key) {
            Some(existing) if existing.connected && !item.connected => {}
            _ => {
                map.entry(key)
                    .and_modify(|e| {
                        if !e.connected && item.connected {
                            *e = item.clone();
                        }
                    })
                    .or_insert_with(|| item.clone());
            }
        }
    }
    for item in gatt {
        let key = normalize_name(&item.name);
        map.insert(key, item.clone());
    }
    map.into_values().collect()
}

pub fn normalize_name(name: &str) -> String {
    name.trim().to_lowercase()
}

const MIN_BURN_SAMPLES: usize = 3;
const MIN_BURN_SPAN_SECS: f64 = 600.0;
const MAX_WINDOW_SECS: f64 = 7200.0;
const MAX_BURN_SAMPLES: usize = 7200;
const SLOPE_EPSILON: f64 = 1e-9;

pub struct BurnRate {
    samples: Vec<(f64, f64)>,
}

impl Default for BurnRate {
    fn default() -> Self {
        Self::new()
    }
}

impl BurnRate {
    pub fn new() -> Self {
        Self {
            samples: Vec::new(),
        }
    }

    pub fn record(&mut self, secs: f64, pct: u8) {
        if !secs.is_finite() || pct > 100 {
            return;
        }
        while self.samples.len() >= MAX_BURN_SAMPLES {
            self.samples.remove(0);
        }
        // Keep at least MIN_BURN_SAMPLES - 1 prior samples so pushing leaves >= MIN_BURN_SAMPLES.
        while self.samples.len() >= MIN_BURN_SAMPLES
            && self
                .samples
                .first()
                .is_some_and(|&(t0, _)| secs - t0 > MAX_WINDOW_SECS)
        {
            self.samples.remove(0);
        }
        self.samples.push((secs, f64::from(pct)));
    }

    fn slope(&self) -> Option<f64> {
        if self.samples.len() < MIN_BURN_SAMPLES {
            return None;
        }
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut sum_x = 0.0;
        let mut sum_y = 0.0;
        for &(x, y) in &self.samples {
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            sum_x += x;
            sum_y += y;
        }
        if max_x - min_x < MIN_BURN_SPAN_SECS {
            return None;
        }
        let n = self.samples.len() as f64;
        let mean_x = sum_x / n;
        let mean_y = sum_y / n;

        let mut num = 0.0;
        let mut den = 0.0;
        for &(x, y) in &self.samples {
            let dx = x - mean_x;
            num += dx * (y - mean_y);
            den += dx * dx;
        }
        if den <= 0.0 {
            return None;
        }
        let s = num / den;
        s.is_finite().then_some(s)
    }

    /// Returns estimated remaining runtime in seconds when discharging
    /// with at least 3 samples spanning at least 600 seconds.
    pub fn remaining_secs(&self) -> Option<u64> {
        let slope = self.slope()?;
        if slope >= -SLOPE_EPSILON {
            return None;
        }
        let &(_, last_pct) = self.samples.last()?;
        let secs = (-last_pct / slope).round();
        if secs.is_finite() && secs >= 0.0 && secs <= u64::MAX as f64 {
            Some(secs as u64)
        } else {
            None
        }
    }

    pub fn is_charging(&self) -> bool {
        self.slope().is_some_and(|s| s > SLOPE_EPSILON)
    }
}

pub fn format_eta(secs: u64) -> String {
    let hours = secs / 3_600;
    let mins = (secs % 3_600) / 60;
    format!("{hours}h {mins:02}m")
}

/// Hysteresis-guarded low-battery alarm: fires once at `<= low`, re-arms at `>= low + 5`.
pub struct LowAlarm {
    pub low: u8,
    armed: bool,
}

impl LowAlarm {
    pub fn new(low: u8) -> Self {
        Self { low, armed: true }
    }

    pub fn update(&mut self, pct: u8) -> bool {
        if self.armed && pct <= self.low {
            self.armed = false;
            true
        } else if !self.armed && pct >= self.low.saturating_add(5) {
            self.armed = true;
            false
        } else {
            false
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    List {
        include_all: bool,
    },
    Watch {
        interval_secs: u64,
        low: u8,
        log: bool,
    },
    Help,
}

pub fn parse_args(args: &[String]) -> Result<Command, String> {
    let Some(first) = args.first() else {
        return Ok(Command::Help);
    };
    match first.as_str() {
        "help" | "--help" | "-h" => Ok(Command::Help),
        "list" => {
            let mut include_all = false;
            for arg in &args[1..] {
                if arg == "--all" {
                    include_all = true;
                } else {
                    return Err(format!("unexpected argument for `list`: {arg}"));
                }
            }
            Ok(Command::List { include_all })
        }
        "watch" => {
            let mut interval_secs: u64 = 60;
            let mut low: u8 = 20;
            let mut log = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--interval" => {
                        let raw = args
                            .get(i + 1)
                            .ok_or_else(|| "missing value after `--interval`".to_string())?;
                        let val: u64 = raw
                            .parse()
                            .map_err(|_| format!("invalid `--interval` value: `{raw}`"))?;
                        if val == 0 {
                            return Err("`--interval` must be at least 1 second".to_string());
                        }
                        interval_secs = val;
                        i += 2;
                    }
                    "--low" => {
                        let raw = args
                            .get(i + 1)
                            .ok_or_else(|| "missing value after `--low`".to_string())?;
                        let val: u8 = raw
                            .parse()
                            .map_err(|_| format!("invalid `--low` value: `{raw}`"))?;
                        if val > 100 {
                            return Err("`--low` must be between 0 and 100".to_string());
                        }
                        low = val;
                        i += 2;
                    }
                    "--log" => {
                        log = true;
                        i += 1;
                    }
                    other => {
                        return Err(format!("unexpected argument for `watch`: {other}"));
                    }
                }
            }
            Ok(Command::Watch {
                interval_secs,
                low,
                log,
            })
        }
        other => Err(format!("unknown command `{other}` (try `hid-battery help`)")),
    }
}

fn csv_escape(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

pub fn csv_row(ts: &str, reading: &DeviceReading) -> String {
    format!(
        "{},{},{},{}",
        csv_escape(ts),
        csv_escape(&reading.name),
        reading.source.as_str(),
        reading.level
    )
}

/// Converts Unix epoch seconds into an ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`).
/// Uses Howard Hinnant's civil-from-days algorithm with zero external dependencies.
pub fn format_utc_timestamp(secs_since_epoch: u64) -> String {
    let days = (secs_since_epoch / 86_400) as i64;
    let rem = secs_since_epoch % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_level_validates_range() {
        assert_eq!(parse_level(&[]), None);
        assert_eq!(parse_level(&[101]), None);
        assert_eq!(parse_level(&[0]), Some(0));
        assert_eq!(parse_level(&[57]), Some(57));
        assert_eq!(parse_level(&[100, 99]), Some(100));
    }

    #[test]
    fn burn_rate_estimates_remaining_time_from_least_squares() {
        let mut br = BurnRate::new();
        br.record(0.0, 80);
        br.record(600.0, 79);
        br.record(1200.0, 78);
        assert_eq!(br.remaining_secs(), Some(46_800));
        assert_eq!(format_eta(46_800), "13h 00m");
        assert!(!br.is_charging());
    }

    #[test]
    fn burn_rate_requires_three_samples_spanning_600s() {
        let mut two = BurnRate::new();
        two.record(0.0, 80);
        two.record(600.0, 79);
        assert_eq!(two.remaining_secs(), None);

        let mut short = BurnRate::new();
        short.record(0.0, 80);
        short.record(200.0, 79);
        short.record(599.0, 78);
        assert_eq!(short.remaining_secs(), None);
    }

    #[test]
    fn burn_rate_detects_charging_when_slope_positive() {
        let mut br = BurnRate::new();
        br.record(0.0, 50);
        br.record(600.0, 55);
        br.record(1200.0, 60);
        assert!(br.is_charging());
        assert_eq!(br.remaining_secs(), None);
    }

    #[test]
    fn burn_rate_estimates_eta_with_fast_2s_interval() {
        let mut br = BurnRate::new();
        for i in 0..=350 {
            let secs = (i * 2) as f64;
            let pct = (80.0 - (secs / 350.0)).round() as u8;
            br.record(secs, pct);
        }
        assert!(br.remaining_secs().is_some());
        assert!(!br.is_charging());
    }

    #[test]
    fn low_alarm_uses_hysteresis_of_five_percent() {
        let mut alarm = LowAlarm::new(20);
        assert!(!alarm.update(25));
        assert!(alarm.update(20));
        assert!(!alarm.update(19));
        assert!(!alarm.update(26));
        assert!(alarm.update(18));
    }

    #[test]
    fn merge_prefers_gatt_by_normalized_name() {
        let gatt = vec![DeviceReading {
            name: "MX Master 3S".into(),
            source: Source::Gatt,
            level: 85,
            connected: true,
        }];
        let pnp = vec![
            DeviceReading {
                name: "  mx master 3s ".into(),
                source: Source::Pnp,
                level: 80,
                connected: true,
            },
            DeviceReading {
                name: "WH-1000XM5".into(),
                source: Source::Pnp,
                level: 60,
                connected: true,
            },
        ];
        let merged = merge(&gatt, &pnp);
        assert_eq!(
            merged,
            vec![
                DeviceReading {
                    name: "MX Master 3S".into(),
                    source: Source::Gatt,
                    level: 85,
                    connected: true,
                },
                DeviceReading {
                    name: "WH-1000XM5".into(),
                    source: Source::Pnp,
                    level: 60,
                    connected: true,
                },
            ]
        );
    }

    #[test]
    fn parse_args_supports_list_and_watch_flags() {
        assert_eq!(
            parse_args(&["list".into()]),
            Ok(Command::List { include_all: false })
        );
        assert_eq!(
            parse_args(&[
                "watch".into(),
                "--interval".into(),
                "30".into(),
                "--low".into(),
                "15".into(),
                "--log".into(),
            ]),
            Ok(Command::Watch {
                interval_secs: 30,
                low: 15,
                log: true,
            })
        );
        assert_eq!(
            parse_args(&["watch".into()]),
            Ok(Command::Watch {
                interval_secs: 60,
                low: 20,
                log: false,
            })
        );
        assert!(parse_args(&["watch".into(), "--low".into(), "101".into()]).is_err());
        assert!(parse_args(&["watch".into(), "--interval".into(), "0".into()]).is_err());
        assert!(parse_args(&["nope".into()]).is_err());
    }

    #[test]
    fn csv_row_quotes_names_with_commas_or_quotes() {
        let reading = DeviceReading {
            name: "Buds, \"Pro\"".into(),
            source: Source::Gatt,
            level: 72,
            connected: true,
        };
        assert_eq!(
            csv_row("2026-12-29T19:30:00Z", &reading),
            "2026-12-29T19:30:00Z,\"Buds, \"\"Pro\"\"\",GATT,72"
        );
    }

    #[test]
    fn clean_hfp_name_strips_hfp_suffixes() {
        assert_eq!(
            clean_hfp_name("QCY ArcBuds Lite Hands-Free AG"),
            "QCY ArcBuds Lite"
        );
        assert_eq!(
            clean_hfp_name("My Phone Hands-Free HF"),
            "My Phone"
        );
        assert_eq!(
            clean_hfp_name("  Soundcore Q10i Hands-Free  "),
            "Soundcore Q10i"
        );
        assert_eq!(
            clean_hfp_name("G435 Avrcp Transport"),
            "G435"
        );
        assert_eq!(clean_hfp_name("Hands-Free AG"), "Hands-Free AG");
    }

    #[test]
    fn parse_args_supports_list_all() {
        assert_eq!(
            parse_args(&["list".into()]),
            Ok(Command::List { include_all: false })
        );
        assert_eq!(
            parse_args(&["list".into(), "--all".into()]),
            Ok(Command::List { include_all: true })
        );
        assert!(parse_args(&["list".into(), "--bad".into()]).is_err());
    }

    #[test]
    fn format_utc_timestamp_formats_known_epoch_and_date() {
        assert_eq!(format_utc_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc_timestamp(1_798_572_024), "2026-12-29T19:20:24Z");
    }
}
