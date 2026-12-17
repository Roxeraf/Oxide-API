//! Declarative sequences of saved API requests and response checks.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    RequestSpec, Variables,
    collection::{Collection, Environment, layered_variables},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workflow {
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub collection: String,
    /// Saved request ID, exact name, or folder-qualified path.
    pub request: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// JSON Pointer to expected JSON value.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub equals: BTreeMap<String, Value>,
    /// Variable name to JSON Pointer in this response.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub capture: BTreeMap<String, String>,
}

pub struct PreparedStep {
    pub step: Step,
    pub spec: RequestSpec,
    pub variables: Variables,
    pub collection_id: String,
    pub collection_name: String,
    pub request_name: String,
}

impl Workflow {
    pub fn parse(text: &str) -> Result<Self, String> {
        let workflow: Self = serde_json::from_str(text).map_err(|error| error.to_string())?;
        if workflow.steps.is_empty() {
            return Err("Add at least one request step.".into());
        }
        for (index, step) in workflow.steps.iter().enumerate() {
            if step
                .status
                .is_some_and(|status| !(100..=599).contains(&status))
            {
                return Err(format!("Step {} has an invalid HTTP status.", index + 1));
            }
            if step.capture.keys().any(|name| !valid_name(name))
                || step
                    .equals
                    .keys()
                    .chain(step.capture.values())
                    .any(|pointer| !valid_pointer(pointer))
            {
                return Err(format!(
                    "Step {} has an invalid variable name or JSON Pointer.",
                    index + 1
                ));
            }
        }
        Ok(workflow)
    }

    pub fn prepare(
        self,
        collections: &[Collection],
        env: Option<&Environment>,
    ) -> Result<Vec<PreparedStep>, String> {
        self.steps
            .into_iter()
            .map(|step| {
                let mut matching = collections.iter().filter(|c| {
                    c.id == step.collection || c.name.eq_ignore_ascii_case(&step.collection)
                });
                let collection = matching
                    .next()
                    .ok_or_else(|| format!("Unknown collection: {}.", step.collection))?;
                if matching.next().is_some() {
                    return Err(format!(
                        "Ambiguous collection: {}. Use its ID.",
                        step.collection
                    ));
                }
                let mut matches = Vec::new();
                collection.for_each_request(|parents, request| {
                    let full = parents
                        .iter()
                        .copied()
                        .chain([request.name.as_str()])
                        .collect::<Vec<_>>()
                        .join("/");
                    if request.id == step.request
                        || full.eq_ignore_ascii_case(&step.request)
                        || request.name.eq_ignore_ascii_case(&step.request)
                    {
                        matches.push(request);
                    }
                });
                let [request] = matches.as_slice() else {
                    return Err(format!(
                        "Expected one request matching {} / {}. Use its full path or ID.",
                        step.collection, step.request
                    ));
                };
                let mut spec = request.spec.clone();
                spec.auth = collection.effective_auth(&request.id).unwrap_or_default();
                Ok(PreparedStep {
                    step,
                    spec,
                    collection_id: collection.id.clone(),
                    collection_name: collection.name.clone(),
                    request_name: request.name.clone(),
                    variables: layered_variables(Some(collection), env),
                })
            })
            .collect()
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
}

fn valid_pointer(pointer: &str) -> bool {
    (pointer.is_empty() || pointer.starts_with('/'))
        && pointer
            .match_indices('~')
            .all(|(index, _)| matches!(pointer.as_bytes().get(index + 1), Some(b'0' | b'1')))
}
