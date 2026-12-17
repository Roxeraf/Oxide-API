//! Executes declarative workflow steps with a shared token cache.

use std::collections::BTreeMap;

use oxide_core::{Variables, vars::references, workflow::PreparedStep};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::{HttpEngine, TokenCache};

#[derive(Debug)]
pub struct StepResult {
    pub collection: String,
    pub request: String,
    pub status: Option<u16>,
    pub detail: String,
}

#[derive(Debug, Default)]
pub struct WorkflowResult {
    pub steps: Vec<StepResult>,
    pub passed: bool,
}

pub async fn run(
    plan: Vec<PreparedStep>,
    engine: &HttpEngine,
    tokens: &TokenCache,
    cancel: CancellationToken,
    check: impl Fn(&PreparedStep, &Variables) -> Result<(), String>,
) -> WorkflowResult {
    let mut result = WorkflowResult::default();
    let mut captured = BTreeMap::<String, String>::new();
    for mut item in plan {
        let mut row = StepResult {
            collection: item.collection_name.clone(),
            request: item.request_name.clone(),
            status: None,
            detail: "Passed".into(),
        };
        let outcome = async {
            if cancel.is_cancelled() {
                return Err("Cancelled.".into());
            }
            // Values returned by a server may appear in a later request's path,
            // query or body, but they must not redirect a credentialed request.
            let mut urls = vec![item.spec.url.as_str()];
            if let oxide_core::Auth::OAuth2(config) = &item.spec.auth {
                urls.push(&config.token_url);
            }
            for url in urls {
                let origin = url.split_once("://").map_or(url, |(_, rest)| rest);
                let host_template = origin.split(['/', '?', '#']).next().unwrap_or(origin);
                if references(host_template).any(|(_, _, name)| captured.contains_key(name)) {
                    return Err("A captured value cannot change the URL origin.".into());
                }
            }
            for (name, value) in &captured {
                item.variables.set_secret(name, value);
            }
            check(&item, &item.variables)?;
            let response = engine
                .send_authorized(&item.spec, &item.variables, tokens, cancel.clone())
                .await
                .map_err(|error| format!("Request failed during {}.", error.phase.label()))?;
            row.status = Some(response.status);
            let expected = item.step.status;
            if !expected.map_or((200..300).contains(&response.status), |status| {
                response.status == status
            }) {
                return Err(match expected {
                    Some(status) => {
                        format!("Expected HTTP {status}, received {}.", response.status)
                    }
                    None => format!(
                        "Expected a successful response, received HTTP {}.",
                        response.status
                    ),
                });
            }
            if item.step.capture.is_empty() && item.step.equals.is_empty() {
                return Ok(());
            }
            if response.body_truncated {
                return Err("The response was truncated.".into());
            }
            let body: Value = serde_json::from_slice(&response.body)
                .map_err(|_| "Expected a JSON body.".to_owned())?;
            for (pointer, value) in &item.step.equals {
                if body.pointer(pointer) != Some(value) {
                    return Err(format!("JSON check failed at {pointer:?}."));
                }
            }
            for (name, pointer) in &item.step.capture {
                let value = body
                    .pointer(pointer)
                    .ok_or_else(|| format!("Missing JSON value at {pointer:?}."))?;
                captured.insert(
                    name.clone(),
                    value
                        .as_str()
                        .map_or_else(|| value.to_string(), str::to_owned),
                );
            }
            Ok(())
        }
        .await;
        let failed = outcome.is_err();
        if let Err(error) = outcome {
            row.detail = error;
        }
        result.steps.push(row);
        if failed {
            return result;
        }
    }
    result.passed = true;
    result
}
