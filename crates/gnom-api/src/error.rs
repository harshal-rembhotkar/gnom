use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use gnom_core::{DomainError, error::FieldError};
use gnom_db::DbError;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// RFC 7807 `application/problem+json` response body.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProblemDetails {
    #[serde(rename = "type")]
    pub problem_type: String,
    pub title: String,
    pub status: u16,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub errors: Vec<FieldError>,
}

#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub problem_type: &'static str,
    pub title: &'static str,
    pub detail: String,
    pub errors: Vec<FieldError>,
    pub request_id: Option<String>,
}

impl ApiError {
    pub fn with_request_id(mut self, request_id: Option<String>) -> Self {
        self.request_id = request_id;
        self
    }

    pub fn bad_request(detail: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            problem_type: "https://gnom.dev/problems/bad-request",
            title: "Bad Request",
            detail: detail.into(),
            errors: Vec::new(),
            request_id: None,
        }
    }

    pub fn unauthorized(detail: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            problem_type: "https://gnom.dev/problems/unauthorized",
            title: "Unauthorized",
            detail: detail.into(),
            errors: Vec::new(),
            request_id: None,
        }
    }

    pub fn forbidden(detail: impl Into<String>) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            problem_type: "https://gnom.dev/problems/forbidden",
            title: "Forbidden",
            detail: detail.into(),
            errors: Vec::new(),
            request_id: None,
        }
    }

    pub fn not_found(detail: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            problem_type: "https://gnom.dev/problems/not-found",
            title: "Not Found",
            detail: detail.into(),
            errors: Vec::new(),
            request_id: None,
        }
    }

    pub fn conflict(detail: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            problem_type: "https://gnom.dev/problems/conflict",
            title: "Conflict",
            detail: detail.into(),
            errors: Vec::new(),
            request_id: None,
        }
    }

    pub fn validation(detail: impl Into<String>, errors: Vec<FieldError>) -> Self {
        Self {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            problem_type: "https://gnom.dev/problems/validation-error",
            title: "Unprocessable Entity",
            detail: detail.into(),
            errors,
            request_id: None,
        }
    }

    pub fn rate_limited(detail: impl Into<String>) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            problem_type: "https://gnom.dev/problems/rate-limited",
            title: "Too Many Requests",
            detail: detail.into(),
            errors: Vec::new(),
            request_id: None,
        }
    }

    pub fn internal() -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            problem_type: "https://gnom.dev/problems/internal-error",
            title: "Internal Server Error",
            detail: "an unexpected internal error occurred".to_owned(),
            errors: Vec::new(),
            request_id: None,
        }
    }
}

impl From<DomainError> for ApiError {
    fn from(err: DomainError) -> Self {
        match err {
            DomainError::Validation { message, fields } => Self::validation(message, fields),
            DomainError::CurrencyMismatch { left, right } => Self::validation(
                format!("cannot combine mismatched currencies ({left} and {right})"),
                Vec::new(),
            ),
            DomainError::Unauthorized(msg) => Self::unauthorized(msg),
            DomainError::Forbidden(msg) => Self::forbidden(msg),
            DomainError::NotFound(msg) => Self::not_found(msg),
            DomainError::Conflict(msg) => Self::conflict(msg),
            DomainError::RateLimited(msg) => Self::rate_limited(msg),
            DomainError::QuotaExceeded(msg) => Self::rate_limited(msg),
            DomainError::AwsAuthFailed(msg) => Self {
                status: StatusCode::BAD_GATEWAY,
                problem_type: "https://gnom.dev/problems/aws-auth-failed",
                title: "AWS Authentication Failed",
                detail: format!("failed to assume AWS role or verify read-only permissions: {msg}"),
                errors: Vec::new(),
                request_id: None,
            },
            DomainError::AwsThrottled(_) => Self {
                status: StatusCode::SERVICE_UNAVAILABLE,
                problem_type: "https://gnom.dev/problems/aws-throttled",
                title: "AWS API Throttled",
                detail: "upstream AWS API throttled the request; please retry shortly".to_owned(),
                errors: Vec::new(),
                request_id: None,
            },
            DomainError::ExternalService(msg) => {
                tracing::error!(error = %msg, "upstream external service error");
                Self {
                    status: StatusCode::BAD_GATEWAY,
                    problem_type: "https://gnom.dev/problems/external-service-error",
                    title: "Bad Gateway",
                    detail: "upstream cloud service returned an unexpected error".to_owned(),
                    errors: Vec::new(),
                    request_id: None,
                }
            }
            DomainError::Internal(msg) => {
                tracing::error!(error = %msg, "internal domain error");
                Self::internal()
            }
        }
    }
}

impl From<DbError> for ApiError {
    fn from(err: DbError) -> Self {
        DomainError::from(err).into()
    }
}

impl From<validator::ValidationErrors> for ApiError {
    fn from(err: validator::ValidationErrors) -> Self {
        let mut fields = Vec::new();
        for (field, field_errs) in err.field_errors() {
            for fe in field_errs {
                let msg = fe
                    .message
                    .as_ref()
                    .map(|m| m.to_string())
                    .unwrap_or_else(|| format!("invalid value ({})", fe.code));
                fields.push(FieldError {
                    field: field.to_string(),
                    message: msg,
                });
            }
        }
        Self::validation("request input failed validation", fields)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = ProblemDetails {
            problem_type: self.problem_type.to_owned(),
            title: self.title.to_owned(),
            status: self.status.as_u16(),
            detail: self.detail,
            request_id: self.request_id,
            errors: self.errors,
        };
        let payload = serde_json::to_string(&body).unwrap_or_else(|_| {
            r#"{"type":"about:blank","title":"Internal Server Error","status":500,"detail":"serialization error"}"#.to_owned()
        });
        (
            self.status,
            [(axum::http::header::CONTENT_TYPE, "application/problem+json")],
            payload,
        )
            .into_response()
    }
}
