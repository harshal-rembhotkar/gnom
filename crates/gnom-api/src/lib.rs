#![deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)]

//! Production Axum HTTP REST API, OIDC/JWKS authentication, RBAC, RFC 7807 error handling,
//! rate limiting, idempotency, OpenAPI 3.1 generation, and Prometheus metrics endpoint.

pub mod auth;
pub mod error;
pub mod idempotency;
pub mod openapi;
pub mod router;
pub mod routes;
pub mod state;

pub use auth::{AuthContext, OidcConfig, OidcVerifier, VerifiedIdentity};
pub use error::{ApiError, ProblemDetails};
pub use openapi::build_openapi;
pub use router::{RateLimitConfig, build_api_router, build_metrics_router};
pub use state::AppState;
