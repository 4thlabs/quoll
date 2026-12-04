//! The definitions of the tools, as the API of a model takes them in its request.

use std::sync::Arc;

use serde::ser::{Serialize, SerializeSeq, Serializer};
use serde_json::{Value, json};

use super::Limits;
use super::catalog::Tool;

/// The API whose request [`Definitions`] are written for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Format {
    /// Anthropic's Messages API: `{"name", "description", "input_schema"}`.
    Anthropic,
    /// OpenAI's Responses API: `{"type": "function", "name", "description", "parameters", "strict": false}`.
    OpenAi,
    /// OpenAI's Chat Completions API, and the APIs that copy it: `{"type": "function", "function": {"name",
    /// "description", "parameters", "strict": false}}`.
    OpenAiChat,
}

/// The definitions of the exposed tools, from [`Tools::definitions`](super::Tools::definitions): a JSON array, the
/// `tools` of a request to the API of their [`Format`].
///
/// It is written with serde, as `serde_json::json!` writes it into a request:
///
/// ```
/// use quoll::tools::{Format, Tools};
///
/// quoll::api! {
///     pub api Api = "/api";
///
///     pub group Health {
///         GET "/health" => check() -> String;
///     }
/// }
///
/// # struct App;
/// # impl HealthServer for App {
/// #     async fn check(&self) -> quoll::Result<quoll::Response<String>> {
/// #         Ok(quoll::Response::new("ok".into()))
/// #     }
/// # }
/// let tools = Tools::new(Api::openapi(), Api::router(ApiServices { health: App })).all();
///
/// assert_eq!(
///     serde_json::to_value(tools.definitions(Format::OpenAiChat)).unwrap(),
///     serde_json::json!([{
///         "type": "function",
///         "function": {
///             "name": "health_check",
///             "description": "GET /api/health",
///             "parameters": { "type": "object", "properties": {} },
///             "strict": false,
///         },
///     }])
/// );
/// ```
///
/// The OpenAI formats say `"strict": false`: the schemas of a contract, with optional fields and bounds, are not the
/// schemas of OpenAI's strict mode.
#[derive(Debug, Clone)]
pub struct Definitions {
    format: Format,
    tools: Vec<Arc<Tool>>,
    limits: Limits,
}

impl Definitions {
    pub(super) fn new<'a>(
        format: Format,
        tools: impl IntoIterator<Item = &'a Arc<Tool>>,
        limits: Limits,
    ) -> Self {
        Self {
            format,
            tools: tools.into_iter().cloned().collect(),
            limits,
        }
    }

    /// The definition of `tool` in the format.
    fn definition(&self, tool: &Tool) -> Value {
        let name = &tool.name;
        let description = tool.full_description();
        let schema = tool.input_schema(self.limits);

        match self.format {
            Format::Anthropic => json!({
                "name": name,
                "description": description,
                "input_schema": schema,
            }),
            Format::OpenAi => json!({
                "type": "function",
                "name": name,
                "description": description,
                "parameters": schema,
                "strict": false,
            }),
            Format::OpenAiChat => json!({
                "type": "function",
                "function": {
                    "name": name,
                    "description": description,
                    "parameters": schema,
                    "strict": false,
                },
            }),
        }
    }
}

impl Serialize for Definitions {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut sequence = serializer.serialize_seq(Some(self.tools.len()))?;

        for tool in &self.tools {
            sequence.serialize_element(&self.definition(tool))?;
        }

        sequence.end()
    }
}
