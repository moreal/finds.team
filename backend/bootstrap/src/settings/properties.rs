use std::collections::BTreeMap;
use std::time::Duration;

/// Names the setting, never its value, because values can be secrets.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("{setting}: {problem}")]
pub struct SettingsError {
    pub setting: String,
    pub problem: &'static str,
}

impl SettingsError {
    pub fn new(setting: impl Into<String>, problem: &'static str) -> Self {
        Self { setting: setting.into(), problem }
    }
}

/// Settings by dotted name, such as `finds.crawl.scan-interval`.
///
/// A `--name=value` argument wins over the environment, where a setting is found by its own name or
/// as `FINDS_CRAWL_SCANINTERVAL` or `FINDS_CRAWL_SCAN_INTERVAL`. Some settings also have an
/// alias, which has the lowest precedence. Blank values count as unset.
#[derive(Default)]
pub struct Properties {
    arguments: BTreeMap<String, String>,
    environment: BTreeMap<String, String>,
}

impl Properties {
    pub fn new(
        arguments: impl IntoIterator<Item = String>,
        environment: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Self, SettingsError> {
        let arguments = arguments.into_iter().map(|argument| {
            argument
                .strip_prefix("--")
                .and_then(|argument| argument.split_once('='))
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .ok_or(SettingsError::new("Command line", "arguments must have the form --name=value"))
        });
        Ok(Self { arguments: arguments.collect::<Result<_, _>>()?, environment: environment.into_iter().collect() })
    }

    pub fn text(&self, name: &str, alias: &str) -> Option<&str> {
        let [compact, separated] = environment_names(name);
        let environment = [name, &compact, &separated, alias].into_iter().map(|key| self.environment.get(key));
        std::iter::once(self.arguments.get(name))
            .chain(environment)
            .flatten()
            .map(String::as_str)
            .find(|value| !value.trim().is_empty())
    }

    pub fn parsed<T>(
        &self,
        name: &str,
        alias: &str,
        default: T,
        parse: impl FnOnce(&str) -> Option<T>,
    ) -> Result<T, SettingsError> {
        match self.text(name, alias) {
            Some(value) => parse(value.trim()).ok_or(SettingsError::new(name, "has an invalid value")),
            None => Ok(default),
        }
    }

    pub fn number<T: std::str::FromStr>(&self, name: &str, alias: &str, default: T) -> Result<T, SettingsError> {
        self.parsed(name, alias, default, |value| value.parse().ok())
    }

    pub fn flag(&self, name: &str, alias: &str) -> Result<bool, SettingsError> {
        self.parsed(name, alias, false, |value| value.to_ascii_lowercase().parse().ok())
    }

    pub fn duration(&self, name: &str, default: Duration) -> Result<Duration, SettingsError> {
        self.parsed(name, "", default, parse_duration)
    }

    /// A duration that must not be zero.
    pub fn interval(&self, name: &str, default: Duration) -> Result<Duration, SettingsError> {
        let value = self.duration(name, default)?;
        if value < Duration::from_millis(1) { Err(SettingsError::new(name, "must be positive")) } else { Ok(value) }
    }

    pub fn durations(&self, name: &str, default: &[Duration]) -> Result<Vec<Duration>, SettingsError> {
        self.parsed(name, "", default.to_vec(), |value| {
            value.split(',').map(|item| parse_duration(item.trim())).collect()
        })
    }

    pub fn list(&self, name: &str, alias: &str) -> Vec<&str> {
        let items = self.text(name, alias).into_iter().flat_map(|value| value.split(','));
        items.map(str::trim).filter(|item| !item.is_empty()).collect()
    }

    /// Values under `<name>.<version>`, such as `finds.security.hash-keys.2`.
    pub fn versioned(&self, name: &str) -> Result<BTreeMap<i32, &str>, SettingsError> {
        let [compact, separated] = environment_names(name).map(|name| name + "_");
        let dotted = format!("{name}.");
        let environment = self.environment.iter().filter_map(|(key, value)| {
            let version = [&compact, &separated, &dotted].into_iter().find_map(|prefix| key.strip_prefix(prefix))?;
            Some((version, value))
        });
        let arguments = self.arguments.iter().filter_map(|(key, value)| Some((key.strip_prefix(&dotted)?, value)));
        environment
            .chain(arguments)
            .filter(|(_, value)| !value.trim().is_empty())
            .map(|(version, value)| {
                let version = version.parse().ok().filter(|version| *version > 0);
                Ok((version.ok_or(SettingsError::new(name, "has an invalid key version"))?, value.trim()))
            })
            .collect()
    }
}

fn environment_names(name: &str) -> [String; 2] {
    let upper = name.to_ascii_uppercase().replace('.', "_");
    [upper.replace('-', ""), upper.replace('-', "_")]
}

/// `100ms`, `5s`, `15m`, `24h`, `1d`, ISO-8601 such as `PT15M`, or bare milliseconds.
fn parse_duration(value: &str) -> Option<Duration> {
    let value = value.to_ascii_lowercase();
    if let Some(iso) = value.strip_prefix('p') {
        let (days, time) = iso.split_once('t').unwrap_or((iso, ""));
        return sum_units(days, &["d"])?.checked_add(sum_units(time, &["h", "m", "s"])?).filter(|_| iso.len() > 1);
    }
    let digits = value.bytes().take_while(u8::is_ascii_digit).count();
    let (amount, unit) = value.split_at(digits);
    unit_duration(amount.parse().ok()?, if unit.is_empty() { "ms" } else { unit })
}

fn sum_units(mut value: &str, units: &[&str]) -> Option<Duration> {
    let mut total = Duration::ZERO;
    for unit in units {
        if let Some((amount, rest)) = value.split_once(unit) {
            total = total.checked_add(unit_duration(amount.parse().ok()?, unit)?)?;
            value = rest;
        }
    }
    value.is_empty().then_some(total)
}

fn unit_duration(amount: u64, unit: &str) -> Option<Duration> {
    let seconds = match unit {
        "ms" => return Some(Duration::from_millis(amount)),
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        _ => return None,
    };
    amount.checked_mul(seconds).map(Duration::from_secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_win_over_every_environment_spelling_and_blanks_are_unset() {
        let environment = [
            ("FINDS_CRAWL_SCANINTERVAL", "1m"),
            ("FINDS_MAIL_SCAN_INTERVAL", "2s"),
            ("FINDS_DB_USER", "alias"),
            ("SERVER_PORT", " "),
        ];
        let environment = environment.map(|(key, value)| (key.to_owned(), value.to_owned()));
        let properties = Properties::new(["--finds.mail.scan-interval=3s".to_owned()], environment).unwrap();
        assert_eq!(properties.text("finds.crawl.scan-interval", ""), Some("1m"));
        assert_eq!(properties.text("finds.mail.scan-interval", ""), Some("3s"));
        assert_eq!(properties.text("spring.datasource.username", "FINDS_DB_USER"), Some("alias"));
        assert_eq!(properties.number("server.port", "", 8080), Ok(8080));
        assert!(Properties::new(["serve".to_owned()], []).is_err());
    }

    #[test]
    fn versioned_values_come_from_arguments_and_the_environment() {
        let environment = [("FINDS_SECURITY_HASHKEYS_1".to_owned(), "one".to_owned())];
        let properties = Properties::new(["--finds.security.hash-keys.2=two".to_owned()], environment).unwrap();
        assert_eq!(properties.versioned("finds.security.hash-keys"), Ok(BTreeMap::from([(1, "one"), (2, "two")])));
        let invalid = Properties::new(["--finds.security.hash-keys.0=x".to_owned()], []).unwrap();
        assert!(invalid.versioned("finds.security.hash-keys").is_err());
    }

    #[test]
    fn durations_accept_units_iso_8601_and_milliseconds() {
        for (text, milliseconds) in [
            ("250", 250),
            ("100ms", 100),
            ("5s", 5000),
            ("15m", 900_000),
            ("PT1H30M", 5_400_000),
            ("P1DT5S", 86_405_000),
        ] {
            assert_eq!(parse_duration(text), Some(Duration::from_millis(milliseconds)), "{text}");
        }
        for text in ["", "-1s", "5 s", "1w", "P", "PT", "PT5", "1h30m"] {
            assert_eq!(parse_duration(text), None, "{text}");
        }
    }
}
