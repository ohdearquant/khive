//! Opt-in, process-wide measurement cohort. Ordinary telemetry is unchanged.

use std::sync::OnceLock;

pub(super) const MIN_ENV: &str = "KHIVE_WRITER_CAPTURE_REQUEST_ID_MIN";
pub(super) const MAX_ENV: &str = "KHIVE_WRITER_CAPTURE_REQUEST_ID_MAX_EXCLUSIVE";

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub(super) struct RequestIdRange {
    pub capture_request_id_min: u64,
    pub capture_request_id_max_exclusive: u64,
}

impl RequestIdRange {
    pub(super) fn includes(self, request_id: Option<u64>) -> bool {
        request_id.is_some_and(|id| {
            self.capture_request_id_min <= id && id < self.capture_request_id_max_exclusive
        })
    }
}

pub(super) fn parse(
    minimum: Option<&str>,
    maximum: Option<&str>,
) -> Result<Option<RequestIdRange>, ()> {
    let (minimum, maximum) = match (minimum, maximum) {
        (None, None) => return Ok(None),
        (Some(minimum), Some(maximum)) => (minimum, maximum),
        _ => return Err(()),
    };
    let decimal = |value: &str| {
        if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(());
        }
        value.parse::<u64>().map_err(|_| ())
    };
    let minimum = decimal(minimum)?;
    let maximum = decimal(maximum)?;
    if minimum >= maximum {
        return Err(());
    }
    Ok(Some(RequestIdRange {
        capture_request_id_min: minimum,
        capture_request_id_max_exclusive: maximum,
    }))
}

pub(super) fn configured() -> Option<RequestIdRange> {
    static CONFIG: OnceLock<Option<RequestIdRange>> = OnceLock::new();
    *CONFIG.get_or_init(|| {
        let minimum = std::env::var_os(MIN_ENV);
        let maximum = std::env::var_os(MAX_ENV);
        let result = if minimum
            .as_ref()
            .is_some_and(|value| value.to_str().is_none())
            || maximum
                .as_ref()
                .is_some_and(|value| value.to_str().is_none())
        {
            Err(())
        } else {
            parse(
                minimum.as_ref().and_then(|value| value.to_str()),
                maximum.as_ref().and_then(|value| value.to_str()),
            )
        };
        result.unwrap_or_else(|()| {
            // Invalid opt-in never silently suppresses rows. A measurement
            // reader must verify the advertised startup range before use.
            tracing::warn!(
                minimum_variable = MIN_ENV,
                maximum_variable = MAX_ENV,
                "invalid writer capture range; retaining ordinary telemetry"
            );
            None
        })
    })
}

pub(super) fn selected(range: Option<RequestIdRange>, request_id: Option<u64>) -> bool {
    range.is_none_or(|range| range.includes(request_id))
}
