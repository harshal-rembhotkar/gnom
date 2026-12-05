#![deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)]

//! Least-privilege read-only AWS integration using cross-account STS `AssumeRole` + `ExternalId`,
//! Organizations linked-account discovery, and Cost Explorer daily slice ingestion.

pub mod cost_explorer;
pub mod credentials;
pub mod onboarding;
pub mod templates;

pub use cost_explorer::AwsCostExplorerSource;
pub use credentials::{AwsClientFactory, AwsEndpointOverrides};
pub use onboarding::AwsAccountVerifier;
pub use templates::{OnboardingTemplates, render_tier0_templates};
