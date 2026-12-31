//! The `buckets get` command fetches buckets from the server.

use crate::state::State;

use crate::cli::util::{
    cluster_identifiers_from, find_org_project_cluster_ids, get_active_cluster,
};
use crate::client::ManagementRequest;
use crate::remote_cluster::RemoteCluster;
use log::debug;
use std::ops::Add;
use std::sync::{Arc, Mutex};
use tokio::time::Instant;

use crate::cli::error::{
    bucket_not_found_error, client_error_to_shell_error, unexpected_status_code_error,
};
use nu_engine::command_prelude::Call;
use nu_engine::CallExt;
use nu_protocol::engine::{Command, EngineState, Stack};
use nu_protocol::{Category, PipelineData, ShellError, Signals, Signature, Span, SyntaxShape};

#[derive(Clone)]
pub struct BucketsFlush {
    state: Arc<Mutex<State>>,
}

impl BucketsFlush {
    pub fn new(state: Arc<Mutex<State>>) -> Self {
        Self { state }
    }
}

impl Command for BucketsFlush {
    fn name(&self) -> &str {
        "buckets flush"
    }

    fn signature(&self) -> Signature {
        Signature::build("buckets flush")
            .required("name", SyntaxShape::String, "the name of the bucket")
            .named(
                "clusters",
                SyntaxShape::String,
                "the clusters which should be contacted",
                None,
            )
            .category(Category::Custom("couchbase".to_string()))
    }

    fn description(&self) -> &str {
        "Flushes buckets through the HTTP API"
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        buckets_flush(self.state.clone(), engine_state, stack, call, input)
    }
}

fn buckets_flush(
    state: Arc<Mutex<State>>,
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
    _input: PipelineData,
) -> Result<PipelineData, ShellError> {
    let span = call.head;
    let signals = engine_state.signals().clone();

    let cluster_identifiers = cluster_identifiers_from(engine_state, stack, &state, call, true)?;
    let name: String = call.req(engine_state, stack, 0)?;
    let bucket: String = call
        .get_flag(engine_state, stack, "bucket")?
        .unwrap_or_default();

    debug!("Running buckets flush for bucket {:?}", &bucket);

    for identifier in cluster_identifiers {
        let guard = state.lock().unwrap();
        let active_cluster = get_active_cluster(identifier.clone(), &guard, span)?;

        if flush_via_capella(active_cluster) {
            let client = guard
                .named_or_active_org(active_cluster.capella_org())?
                .client();

            let (org_id, project_id, cluster_id) = find_org_project_cluster_ids(
                &client,
                signals.clone(),
                span,
                identifier,
                guard.named_or_active_project(active_cluster.project())?,
                active_cluster,
            )?;

            client
                .flush_bucket(
                    org_id,
                    project_id,
                    cluster_id,
                    name.clone(),
                    signals.clone(),
                )
                .map_err(|e| client_error_to_shell_error(e, span))?;
        } else {
            flush_server_bucket(active_cluster, name.clone(), signals.clone(), span)?;
        }
    }

    Ok(PipelineData::empty())
}

fn flush_via_capella(cluster: &RemoteCluster) -> bool {
    cluster.is_capella()
}

fn flush_server_bucket(
    cluster: &RemoteCluster,
    name: String,
    signals: Signals,
    span: Span,
) -> Result<(), ShellError> {
    let result = cluster
        .cluster()
        .http_client()
        .management_request(
            ManagementRequest::FlushBucket { name: name.clone() },
            Instant::now().add(cluster.timeouts().management_timeout()),
            signals,
        )
        .map_err(|e| client_error_to_shell_error(e, span))?;

    match result.status() {
        200 => {}
        404 => {
            if result
                .content()?
                .to_string()
                .to_lowercase()
                .contains("resource not found")
            {
                return Err(bucket_not_found_error(name, span));
            }
        }
        _ => {
            return Err(unexpected_status_code_error(
                result.status(),
                result.content()?,
                span,
            ));
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_cluster::{ClusterTimeouts, RemoteClusterResources, RemoteClusterType};
    use crate::test_support::{MockResponse, MockServer};

    fn remote_cluster(cluster_type: RemoteClusterType, hostnames: Vec<String>) -> RemoteCluster {
        RemoteCluster::new(
            RemoteClusterResources {
                hostnames,
                username: "Administrator".to_string(),
                password: "password".to_string(),
                active_bucket: None,
                active_scope: None,
                active_collection: None,
                display_name: None,
            },
            None,
            ClusterTimeouts::default(),
            None,
            None,
            100,
            cluster_type,
        )
    }

    fn node_services(port: u16) -> String {
        format!(
            r#"{{"nodesExt":[{{"hostname":"127.0.0.1","services":{{"mgmt":{}}}}}]}}"#,
            port
        )
    }

    #[test]
    fn flush_routes_only_provisioned_clusters_to_capella() {
        let capella = remote_cluster(
            RemoteClusterType::Provisioned,
            vec!["example.cloud.couchbase.com".to_string()],
        );
        let other = remote_cluster(RemoteClusterType::Other, vec!["127.0.0.1".to_string()]);

        assert!(flush_via_capella(&capella));
        assert!(!flush_via_capella(&other));
    }

    #[test]
    fn flush_server_bucket_uses_local_management_api() {
        let server = MockServer::start_with(|port| {
            vec![
                MockResponse::new(200, node_services(port)),
                MockResponse::new(200, ""),
            ]
        });
        let cluster = remote_cluster(
            RemoteClusterType::Other,
            vec![server.host_port().to_string()],
        );

        flush_server_bucket(
            &cluster,
            "travel-sample".to_string(),
            Signals::empty(),
            Span::unknown(),
        )
        .expect("flushing a Couchbase Server bucket should succeed");

        let config_request = server.next_request();
        assert_eq!("GET", config_request.method);
        assert_eq!("/pools/default/nodeServices", config_request.path);
        assert!(config_request
            .header("authorization")
            .is_some_and(|value| value.starts_with("Basic ")));

        let flush_request = server.next_request();
        assert_eq!("POST", flush_request.method);
        assert_eq!(
            "/pools/default/buckets/travel-sample/controller/doFlush",
            flush_request.path
        );
        assert!(flush_request.body.is_empty());
    }
}
