use std::collections::BTreeMap;
use std::time::Duration;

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

#[derive(Default)]
pub struct Variables(BTreeMap<String, String>);

impl FromIterator<(String, String)> for Variables {
    fn from_iter<T: IntoIterator<Item = (String, String)>>(variables: T) -> Self {
        Self(variables.into_iter().collect())
    }
}

impl Variables {
    pub fn text(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str).filter(|value| !value.trim().is_empty())
    }

    pub fn parsed<T>(&self, name: &str, default: T, parse: impl FnOnce(&str) -> Option<T>) -> Result<T, SettingsError> {
        match self.text(name) {
            Some(value) => parse(value.trim()).ok_or(SettingsError::new(name, "has an invalid value")),
            None => Ok(default),
        }
    }

    pub fn number<T: std::str::FromStr>(&self, name: &str, default: T) -> Result<T, SettingsError> {
        self.parsed(name, default, |value| value.parse().ok())
    }

    pub fn flag(&self, name: &str) -> Result<bool, SettingsError> {
        self.parsed(name, false, |value| value.to_ascii_lowercase().parse().ok())
    }

    pub fn duration(&self, name: &str, default: Duration) -> Result<Duration, SettingsError> {
        self.parsed(name, default, parse_duration)
    }

    /// A duration that must not be zero.
    pub fn interval(&self, name: &str, default: Duration) -> Result<Duration, SettingsError> {
        let value = self.duration(name, default)?;
        if value < Duration::from_millis(1) { Err(SettingsError::new(name, "must be positive")) } else { Ok(value) }
    }

    pub fn durations(&self, name: &str, default: &[Duration]) -> Result<Vec<Duration>, SettingsError> {
        self.parsed(name, default.to_vec(), |value| value.split(',').map(|item| parse_duration(item.trim())).collect())
    }

    pub fn list(&self, name: &str) -> Vec<&str> {
        let items = self.text(name).into_iter().flat_map(|value| value.split(','));
        items.map(str::trim).filter(|item| !item.is_empty()).collect()
    }

    pub fn versioned(&self, name: &str) -> Result<BTreeMap<i32, &str>, SettingsError> {
        let versions =
            self.0.iter().filter_map(|(key, value)| Some((key.strip_prefix(name)?.strip_prefix('_')?, value)));
        versions
            .filter(|(_, value)| !value.trim().is_empty())
            .map(|(version, value)| {
                let version = version.parse().ok().filter(|version| *version > 0);
                Ok((version.ok_or(SettingsError::new(name, "has an invalid key version"))?, value.trim()))
            })
            .collect()
    }
}

fn parse_duration(value: &str) -> Option<Duration> {
    let digits = value.bytes().take_while(u8::is_ascii_digit).count();
    let (amount, unit) = value.split_at(digits);
    let amount: u64 = amount.parse().ok()?;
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

    fn variables<const N: usize>(variables: [(&str, &str); N]) -> Variables {
        variables.into_iter().map(|(name, value)| (name.to_owned(), value.to_owned())).collect()
    }

    #[test]
    fn blank_values_are_unset() {
        let variables = variables([("FINDS_DB_USER", "app"), ("FINDS_PORT", " ")]);
        assert_eq!(variables.text("FINDS_DB_USER"), Some("app"));
        assert_eq!(variables.number("FINDS_PORT", 8080), Ok(8080));
    }

    #[test]
    fn versioned_values_need_a_positive_version() {
        let keys = variables([("KEYS_1", "one"), ("KEYS_2", "two"), ("KEYS_3", ""), ("KEYSTORE_1", "other")]);
        assert_eq!(keys.versioned("KEYS"), Ok(BTreeMap::from([(1, "one"), (2, "two")])));
        assert!(variables([("KEYS_0", "x")]).versioned("KEYS").is_err());
    }

    #[test]
    fn durations_need_a_unit() {
        for (text, milliseconds) in [("100ms", 100), ("5s", 5000), ("15m", 900_000), ("1d", 86_400_000)] {
            assert_eq!(parse_duration(text), Some(Duration::from_millis(milliseconds)), "{text}");
        }
        for text in ["", "250", "-1s", "5 s", "1w", "PT15M", "1h30m"] {
            assert_eq!(parse_duration(text), None, "{text}");
        }
    }
}
