pub mod accounts;
pub mod costs;
pub mod health;
pub mod jobs;
pub mod tenants;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::error::ApiError;

pub fn encode_cursor(ts: DateTime<Utc>, id: Uuid) -> String {
    let raw = format!(
        "{}|{id}",
        ts.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
    );
    URL_SAFE_NO_PAD.encode(raw.as_bytes())
}

pub fn decode_cursor(cursor: &str) -> Result<(DateTime<Utc>, Uuid), ApiError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(cursor.trim())
        .map_err(|_| ApiError::bad_request("invalid pagination cursor"))?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| ApiError::bad_request("invalid pagination cursor"))?;
    let Some((ts_str, id_str)) = text.split_once('|') else {
        return Err(ApiError::bad_request("malformed pagination cursor"));
    };
    let ts = DateTime::parse_from_rfc3339(ts_str)
        .map_err(|_| ApiError::bad_request("invalid timestamp in pagination cursor"))?
        .with_timezone(&Utc);
    let id = Uuid::parse_str(id_str)
        .map_err(|_| ApiError::bad_request("invalid identifier in pagination cursor"))?;
    Ok((ts, id))
}
