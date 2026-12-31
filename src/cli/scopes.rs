use crate::cli::collections::{get_bucket_or_active, Manifest};
use crate::cli::error::{
    client_error_to_shell_error, deserialize_error, scopes_not_found_error,
    unexpected_status_code_error,
};
use crate::cli::util::{
    cluster_identifiers_from, ensure_not_empty, find_org_project_cluster_ids, get_active_cluster,
    NuValueMap,
};
use crate::client::ManagementRequest;
use crate::remote_cluster::RemoteCluster;
use crate::state::State;
use log::debug;
use nu_engine::command_prelude::Call;
use nu_protocol::engine::{Command, EngineState, Stack};
use nu_protocol::{
    Category, IntoPipelineData, PipelineData, ShellError, Signals, Signature, Span, SyntaxShape,
    Value,
};
use std::ops::Add;
use std::sync::{Arc, Mutex};
use tokio::time::Instant;

#[derive(Clone)]
pub struct Scopes {
    state: Arc<Mutex<State>>,
}

impl Scopes {
    pub fn new(state: Arc<Mutex<State>>) -> Self {
        Self { state }
    }
}

impl Command for Scopes {
    fn name(&self) -> &str {
        "scopes"
    }

    fn signature(&self) -> Signature {
        Signature::build("scopes")
            .named(
                "bucket",
                SyntaxShape::String,
                "the name of the bucket",
                None,
            )
            .named(
                "clusters",
                SyntaxShape::String,
                "the clusters to query against",
                None,
            )
            .category(Category::Custom("couchbase".to_string()))
    }

    fn description(&self) -> &str {
        "Fetches scopes through the HTTP API"
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        run(self.state.clone(), engine_state, stack, call, input)
    }
}

fn run(
    state: Arc<Mutex<State>>,
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
    _input: PipelineData,
) -> Result<PipelineData, ShellError> {
    let span = call.head;
    let signals = engine_state.signals().clone();

    let cluster_identifiers = cluster_identifiers_from(engine_state, stack, &state, call, true)?;

    let guard = state.lock().unwrap();

    let mut results: Vec<Value> = vec![];
    let mut last_bucket = String::new();
    for identifier in cluster_identifiers {
        let active_cluster = get_active_cluster(identifier.clone(), &guard, span)?;

        let bucket = get_bucket_or_active(active_cluster, engine_state, stack, call)?;
        last_bucket = bucket.clone();

        debug!("Running scopes get for bucket {:?}", &bucket);

        let scopes = if active_cluster.is_capella() {
            let client = guard
                .named_or_active_org(active_cluster.capella_org())?
                .client();

            let (org_id, project_id, cluster_id) = find_org_project_cluster_ids(
                &client,
                signals.clone(),
                span,
                identifier.clone(),
                guard.named_or_active_project(active_cluster.project())?,
                active_cluster,
            )?;

            let scopes = client
                .list_scopes(
                    org_id,
                    project_id,
                    cluster_id,
                    bucket.clone(),
                    signals.clone(),
                )
                .map_err(|e| client_error_to_shell_error(e, span))?;

            scopes.scopes().iter().map(|s| s.name().clone()).collect()
        } else {
            get_server_scopes(active_cluster, bucket, signals.clone(), span)?
        };

        for scope in scopes {
            let mut collected = NuValueMap::default();
            collected.add_string("scope", scope, span);
            collected.add_string("cluster", identifier.clone(), span);
            results.push(collected.into_value(span));
        }
    }

    Ok(Value::list(finish_list(results, last_bucket, span)?, span).into_pipeline_data())
}

pub(super) fn finish_list(
    results: Vec<Value>,
    bucket: String,
    span: Span,
) -> Result<Vec<Value>, ShellError> {
    ensure_not_empty(results, || scopes_not_found_error(bucket, span))
}
fn get_server_scopes(
    cluster: &RemoteCluster,
    bucket: String,
    signals: Signals,
    span: Span,
) -> Result<Vec<String>, ShellError> {
    let response = cluster
        .cluster()
        .http_client()
        .management_request(
            ManagementRequest::GetScopes { bucket },
            Instant::now().add(cluster.timeouts().management_timeout()),
            signals.clone(),
        )
        .map_err(|e| client_error_to_shell_error(e, span))?;

    let manifest: Manifest = match response.status() {
        200 => serde_json::from_str(&response.content()?)
            .map_err(|e| deserialize_error(e.to_string(), span))?,
        _ => {
            return Err(unexpected_status_code_error(
                response.status(),
                response.content()?,
                span,
            ));
        }
    };

    Ok(manifest.scopes.iter().map(|s| s.name.clone()).collect())
}
