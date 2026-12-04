//! The arguments of a tool call as the client's writer reads them: a JSON value seen as serde sees the typed value the
//! client would hold for the route.

use serde::ser::{Serialize, SerializeMap, Serializer};
use serde_json::{Number, Value};

/// The largest integer a float holds exactly, 2^53: an integral float under it is the integer it stands for.
const EXACT: f64 = 9_007_199_254_740_992.0;

/// An argument of a tool call, as serde sees the typed value the client would hold: `null`, or no argument, is a
/// `None`, which the writer leaves out or the route answers for; an integral float is the integer it stands for, as
/// JSON Schema counts `3.0` an integer; every other value is serde_json's own.
#[derive(Debug, Clone, Copy)]
pub(super) struct Json<'a>(pub(super) Option<&'a Value>);

impl Serialize for Json<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            None | Some(Value::Null) => serializer.serialize_none(),
            Some(Value::Bool(value)) => serializer.serialize_bool(*value),
            Some(Value::Number(number)) => serialize_number(number, serializer),
            Some(Value::String(text)) => serializer.serialize_str(text),
            Some(Value::Array(items)) => {
                serializer.collect_seq(items.iter().map(|item| Json(Some(item))))
            }
            Some(Value::Object(fields)) => {
                serializer.collect_map(fields.iter().map(|(name, value)| (name, Json(Some(value)))))
            }
        }
    }
}

/// `number` as an integer when it is one, an integral float under [`EXACT`] included, and as a float otherwise.
fn serialize_number<S: Serializer>(number: &Number, serializer: S) -> Result<S::Ok, S::Error> {
    if let Some(integer) = number.as_i64() {
        return serializer.serialize_i64(integer);
    }

    if let Some(integer) = number.as_u64() {
        return serializer.serialize_u64(integer);
    }

    let float = number.as_f64().unwrap_or(f64::NAN);

    if float.fract() == 0.0 && float.abs() < EXACT {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "an integral float under 2^53, which an i64 holds exactly"
        )]
        return serializer.serialize_i64(float as i64);
    }

    serializer.serialize_f64(float)
}

/// Keys of a query or fields of a form, each with its argument, written as a struct of the client's is: in their order,
/// a `None` left out and a list repeating its key.
#[derive(Debug)]
pub(super) struct Fields<'a>(pub(super) Vec<(&'a str, Json<'a>)>);

impl Serialize for Fields<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;

        for (name, value) in &self.0 {
            map.serialize_entry(name, value)?;
        }

        map.end()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn written(value: &Value) -> String {
        serde_json::to_string(&Json(Some(value))).expect("JSON")
    }

    #[test]
    fn an_integral_float_is_an_integer() {
        assert_eq!(written(&json!(3.0)), "3");
        assert_eq!(written(&json!(-4.0)), "-4");
        assert_eq!(written(&json!(1.5)), "1.5");
        assert_eq!(written(&json!(1e300)), "1e+300");
        assert_eq!(written(&json!(u64::MAX)), u64::MAX.to_string());
        assert_eq!(written(&json!({ "n": [2.0, 2.5] })), r#"{"n":[2,2.5]}"#);
    }

    #[test]
    fn null_and_no_argument_are_none() {
        assert_eq!(written(&Value::Null), "null");
        assert_eq!(serde_json::to_string(&Json(None)).expect("JSON"), "null");

        let (text, tags) = (json!("x"), json!(["p", 7.0]));
        let form = Fields(vec![
            ("a", Json(Some(&Value::Null))),
            ("b", Json(Some(&text))),
            ("c", Json(None)),
            ("tag", Json(Some(&tags))),
        ]);

        assert_eq!(
            serde_html_form::to_string(&form).expect("a form"),
            "b=x&tag=p&tag=7"
        );
    }
}
