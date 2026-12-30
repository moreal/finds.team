use finds_domain::time::Instant;
use necrassrs::{JsonValue, Scalar, ScalarError, ScalarLiteral};

/// An ISO-8601 instant. Input is validated where it is used, so that each field reports its own error.
#[derive(Clone)]
pub struct DateTime(String);

impl Scalar for DateTime {
    fn parse_literal(value: &ScalarLiteral) -> Result<Self, ScalarError> {
        Self::parse(value.as_str())
    }

    fn parse_value(value: &JsonValue) -> Result<Self, ScalarError> {
        Self::parse(value.as_str())
    }

    fn serialize(&self) -> Result<JsonValue, ScalarError> {
        Ok(self.as_str().into())
    }
}

impl DateTime {
    fn parse(text: Option<&str>) -> Result<Self, ScalarError> {
        text.map(|text| Self(text.to_owned())).ok_or_else(|| ScalarError::new("DateTime must be a string"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<Instant> for DateTime {
    fn from(instant: Instant) -> Self {
        Self(instant.to_string())
    }
}
