use gnom_core::DomainError;
use metrics_exporter_prometheus::{PrometheusBuilder, PrometheusHandle};
use opentelemetry::global;
use opentelemetry::trace::TracerProvider as _;
use opentelemetry_otlp::{SpanExporter, WithExportConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::SdkTracerProvider;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

pub struct TelemetryGuard {
    pub prometheus: PrometheusHandle,
    tracer_provider: Option<SdkTracerProvider>,
}

impl TelemetryGuard {
    pub fn shutdown(self) {
        if let Some(provider) = self.tracer_provider {
            let _ = provider.shutdown();
        }
    }
}

/// Initializes structured JSON logging, Prometheus metrics recorder, and optional OpenTelemetry
/// OTLP HTTP tracing with W3C TraceContext propagation.
pub fn init_telemetry(
    service_name: &str,
    otlp_endpoint: Option<&str>,
) -> Result<TelemetryGuard, DomainError> {
    global::set_text_map_propagator(TraceContextPropagator::new());

    let prometheus = PrometheusBuilder::new()
        .install_recorder()
        .map_err(|e| DomainError::Internal(format!("install prometheus recorder: {e}")))?;

    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,sqlx=warn,tower_http=info"));

    let json_layer = tracing_subscriber::fmt::layer()
        .json()
        .with_current_span(true)
        .with_span_list(true)
        .with_target(true);

    if let Some(endpoint) = otlp_endpoint {
        let exporter = SpanExporter::builder()
            .with_http()
            .with_endpoint(endpoint)
            .build()
            .map_err(|e| DomainError::Internal(format!("build OTLP span exporter: {e}")))?;

        let provider = SdkTracerProvider::builder()
            .with_batch_exporter(exporter)
            .with_resource(
                Resource::builder()
                    .with_service_name(service_name.to_owned())
                    .build(),
            )
            .build();

        let tracer = provider.tracer("gnom");
        global::set_tracer_provider(provider.clone());
        let otel_layer = tracing_opentelemetry::layer().with_tracer(tracer);

        tracing_subscriber::registry()
            .with(env_filter)
            .with(json_layer)
            .with(otel_layer)
            .try_init()
            .map_err(|e| DomainError::Internal(format!("init tracing subscriber: {e}")))?;

        Ok(TelemetryGuard {
            prometheus,
            tracer_provider: Some(provider),
        })
    } else {
        tracing_subscriber::registry()
            .with(env_filter)
            .with(json_layer)
            .try_init()
            .map_err(|e| DomainError::Internal(format!("init tracing subscriber: {e}")))?;

        Ok(TelemetryGuard {
            prometheus,
            tracer_provider: None,
        })
    }
}
