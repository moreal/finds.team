use finds_domain::time::Instant;
use sqlx::encode::IsNull;
use sqlx::error::BoxDynError;
use sqlx::postgres::{PgArgumentBuffer, PgRow, PgTypeInfo, PgValueFormat, PgValueRef};
use sqlx::{Decode, Encode, Postgres, Row, Type};

use crate::Stored;

const POSTGRES_EPOCH_SECONDS: i64 = 946_684_800;

/// A `timestamptz` over PostgreSQL's whole range at its own microsecond precision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Timestamp(pub Instant);

impl Type<Postgres> for Timestamp {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::with_name("timestamptz")
    }
}

impl Encode<'_, Postgres> for Timestamp {
    fn encode_by_ref(&self, buffer: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        let micros = self
            .0
            .epoch_seconds()
            .checked_sub(POSTGRES_EPOCH_SECONDS)
            .and_then(|seconds| seconds.checked_mul(1_000_000))
            .and_then(|micros| micros.checked_add(i64::from(self.0.subsec_nanos() / 1000)))
            .ok_or("Timestamp is outside the PostgreSQL range")?;
        buffer.extend(&micros.to_be_bytes());
        Ok(IsNull::No)
    }
}

impl Decode<'_, Postgres> for Timestamp {
    fn decode(value: PgValueRef<'_>) -> Result<Self, BoxDynError> {
        if value.format() != PgValueFormat::Binary {
            return Err("Expected a binary timestamp".into());
        }
        let micros = i64::from_be_bytes(value.as_bytes()?.try_into()?);
        if matches!(micros, i64::MIN | i64::MAX) {
            return Err("Infinite timestamps are not supported".into());
        }
        let seconds = micros.div_euclid(1_000_000) + POSTGRES_EPOCH_SECONDS;
        let fraction = std::time::Duration::from_micros(micros.rem_euclid(1_000_000).unsigned_abs());
        Ok(Self(Instant::from_epoch_seconds(seconds).saturating_add(fraction)))
    }
}

pub(crate) fn at(row: &PgRow, column: &str) -> Stored<Instant> {
    Ok(row.try_get::<Timestamp, _>(column)?.0)
}

pub(crate) fn optional_at(row: &PgRow, column: &str) -> Stored<Option<Instant>> {
    Ok(row.try_get::<Option<Timestamp>, _>(column)?.map(|timestamp| timestamp.0))
}
