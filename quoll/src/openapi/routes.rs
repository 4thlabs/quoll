//! What `tools` reads of a document: its JSON and the api it was built from, with each route's group.

use serde_json::Value;

use super::Document;
use crate::__private::openapi::{Api, Group, Route};

impl Document {
    /// The document as JSON, which `tools` reads.
    pub(crate) fn value(&self) -> &Value {
        &self.value
    }

    /// The api the document describes, whose prefix and fixed headers `tools` writes.
    pub(crate) fn api(&self) -> &'static Api {
        self.api.0
    }

    /// The route of `operation_id`, `notes_get`, with its group: what `tools` writes its request from.
    pub(crate) fn route(&self, operation_id: &str) -> Option<(&'static Group, &'static Route)> {
        self.api.0.groups.iter().find_map(|&group| {
            let route = group
                .routes
                .iter()
                .find(|route| route.info.id == operation_id)?;

            Some((group, route))
        })
    }
}
