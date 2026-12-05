use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use gnom_db::TenantTx;
use gnom_db::idempotency::{
    SaveIdempotentResponse, get_idempotent_response, save_idempotent_response,
};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::error::ApiError;

pub fn extract_idempotency_key(headers: &HeaderMap) -> Result<Option<String>, ApiError> {
    let Some(raw) = headers.get("idempotency-key") else {
        return Ok(None);
    };
    let text = raw
        .to_str()
        .map_err(|_| ApiError::bad_request("Idempotency-Key header must be valid ASCII"))?
        .trim();
    if text.is_empty() || text.len() > 128 {
        return Err(ApiError::bad_request(
            "Idempotency-Key header must be 1-128 characters",
        ));
    }
    Ok(Some(text.to_owned()))
}

pub fn hash_request_payload<T: Serialize>(payload: &T) -> Result<String, ApiError> {
    let bytes = serde_json::to_vec(payload).map_err(|_| ApiError::internal())?;
    let digest = Sha256::digest(&bytes);
    Ok(hex::encode(digest))
}

/// Checks for a prior response under `Idempotency-Key`. Returns `Some(Response)` on replay,
/// `Err(409 Conflict)` if the key was reused with a different request body, or `None` if fresh.
pub async fn check_idempotent_replay(
    tx: &mut TenantTx<'_>,
    key: Option<&str>,
    request_hash: &str,
) -> Result<Option<Response>, ApiError> {
    let Some(key) = key else {
        return Ok(None);
    };

    let Some(cached) = get_idempotent_response(tx, key).await? else {
        return Ok(None);
    };

    if cached.request_hash != request_hash {
        return Err(ApiError::conflict(
            "Idempotency-Key was previously used with a different request payload",
        ));
    }

    let status = StatusCode::from_u16(cached.response_status as u16).unwrap_or(StatusCode::OK);
    Ok(Some(
        (status, axum::Json(cached.response_body)).into_response(),
    ))
}

pub async fn store_idempotent_response(
    tx: &mut TenantTx<'_>,
    key: Option<&str>,
    method: &str,
    path: &str,
    request_hash: &str,
    status: StatusCode,
    body: &Value,
) -> Result<(), ApiError> {
    let Some(key) = key else {
        return Ok(());
    };
    save_idempotent_response(
        tx,
        &SaveIdempotentResponse {
            key,
            method,
            path,
            request_hash,
            response_status: i32::from(status.as_u16()),
            response_body: body,
            ttl_hours: 24,
        },
    )
    .await?;
    Ok(())
}
