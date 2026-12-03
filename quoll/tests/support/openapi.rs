//! The check of an OpenAPI document against the schema of OpenAPI 3.1.

use std::sync::LazyLock;

use serde_json::Value;

/// The validator of OpenAPI 3.1 documents, from the schema the OpenAPI Initiative publishes.
static VALIDATOR: LazyLock<jsonschema::Validator> = LazyLock::new(|| {
    let schema: Value = serde_json::from_str(include_str!("../openapi/schema-3.1.json"))
        .expect("the schema is JSON");

    jsonschema::validator_for(&schema).expect("the schema is a valid JSON Schema")
});

/// What makes `document` an invalid OpenAPI 3.1 document, each error with where it is.
pub(crate) fn errors(document: &Value) -> Vec<String> {
    VALIDATOR
        .iter_errors(document)
        .map(|error| format!("{} at {}", error, error.instance_path()))
        .collect()
}

/// Checks that `document` is a valid OpenAPI 3.1 document.
#[track_caller]
pub(crate) fn assert_valid(document: &Value) {
    let errors = errors(document);

    assert!(errors.is_empty(), "{errors:#?}");
}
