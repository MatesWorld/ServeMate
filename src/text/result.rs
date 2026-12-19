//! The `result` form: a reply as data rather than text, for
//! `POST /v1/text/result`. A provider returns it as the one call of a tool
//! named `result`, or as a reply its schema holds to. The tool does nothing
//! and reaches nothing; what each status means is the caller's business, said
//! in its instructions.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::TextError;

/// The tool's name, which the caller's instructions use.
pub const NAME: &str = "result";
pub const DESCRIPTION: &str =
    "Return text for the document, an answer for the user, or why neither is possible.";

/// What the model made of the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Write,
    Answer,
    CannotApply,
}

/// One filled-in form. Where a provider's schema must list every field, an
/// unused one comes back empty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Form {
    pub status: Status,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub reason: String,
}

/// The form as JSON Schema. `every_field` lists every field as required, for
/// strict schemas that allow nothing optional.
pub fn schema(every_field: bool) -> Value {
    let required: &[&str] = if every_field {
        &["status", "text", "reason"]
    } else {
        &["status"]
    };
    json!({
        "type": "object",
        "properties": {
            "status": {"type": "string", "enum": ["write", "answer", "cannot_apply"]},
            "text": {"type": "string"},
            "reason": {"type": "string"},
        },
        "required": required,
        "additionalProperties": false,
    })
}

/// The form in the OpenAPI subset of Gemini's function declarations.
pub fn gemini_schema() -> Value {
    json!({
        "type": "OBJECT",
        "properties": {
            "status": {
                "type": "STRING",
                "format": "enum",
                "enum": ["write", "answer", "cannot_apply"],
            },
            "text": {"type": "STRING"},
            "reason": {"type": "STRING"},
        },
        "required": ["status"],
    })
}

/// A form from a provider's arguments: one object of the form's shape, and
/// nothing else. None of what the model wrote goes into an error.
pub fn read(arguments: Value) -> Result<Form, TextError> {
    if !arguments.is_object() {
        return Err(malformed());
    }
    serde_json::from_value(arguments).map_err(|_| malformed())
}

/// The same, for arguments sent as a JSON string. It is read as the form
/// itself, so a field given twice is refused too.
pub fn read_str(arguments: &str) -> Result<Form, TextError> {
    if !arguments.trim_start().starts_with('{') {
        return Err(malformed());
    }
    serde_json::from_str(arguments).map_err(|_| malformed())
}

/// The one form among a reply's calls of the `result` tool.
pub fn only(mut forms: Vec<Result<Form, TextError>>) -> Result<Form, TextError> {
    match forms.len() {
        0 => Err(TextError::upstream(
            "the model replied without the result form",
        )),
        1 => forms.remove(0),
        _ => Err(TextError::upstream(
            "the model returned more than one result form",
        )),
    }
}

/// The form in a call of the tool `name`. A call of any other tool is no
/// form.
pub fn call(name: Option<&str>, arguments: Value) -> Result<Form, TextError> {
    if name == Some(NAME) {
        read(arguments)
    } else {
        Err(unknown_tool())
    }
}

/// Asks OpenAI's Responses API for the form as the reply's one call of a
/// strict function.
pub fn ask_openai(body: &mut Value) {
    body["tools"] = json!([{
        "type": "function",
        "name": NAME,
        "description": DESCRIPTION,
        "parameters": schema(true),
        "strict": true,
    }]);
    body["tool_choice"] = json!({"type": "function", "name": NAME});
    body["parallel_tool_calls"] = json!(false);
}

/// The form in one output item of OpenAI's Responses API, when the item is a
/// function call. A call of any other function is no form.
pub fn openai_call(item: &Value) -> Option<Result<Form, TextError>> {
    if item.get("type")?.as_str()? != "function_call" {
        return None;
    }
    Some(match (item["name"].as_str(), item["arguments"].as_str()) {
        (Some(NAME), Some(arguments)) => read_str(arguments),
        (Some(NAME), None) => Err(malformed()),
        _ => Err(unknown_tool()),
    })
}

fn unknown_tool() -> TextError {
    TextError::upstream("the model called an unknown tool")
}

fn malformed() -> TextError {
    TextError::upstream("the model's result form is malformed")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_a_form_of_the_right_shape() {
        let form = read_str(r#"{"status":"write","text":"Hi","reason":""}"#).unwrap();
        assert_eq!(form.status, Status::Write);
        assert_eq!(form.text, "Hi");
        // Fields a lenient schema left out are empty.
        let form = read(json!({"status":"cannot_apply","reason":"No."})).unwrap();
        assert_eq!((form.status, form.text.as_str()), (Status::CannotApply, ""));
        for bad in [
            r#"{"status":"insert","text":"Hi"}"#,
            r#"{"text":"Hi"}"#,
            r#"{"status":"write","text":"Hi","extra":true}"#,
            r#"{"status":"write","text":7}"#,
            r#"{"status":"write","text":"Hi","text":"Again"}"#,
            r#"["write","Hi"]"#,
            r#"{"status":"write","text":"Hi""#,
            "Hi",
            "",
        ] {
            assert!(read_str(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn exactly_one_form_is_taken() {
        let form = || read(json!({"status":"answer","text":"Yes."}));
        assert_eq!(only(vec![form()]).unwrap().status, Status::Answer);
        assert!(only(vec![]).is_err());
        assert!(only(vec![form(), form()]).is_err());
        assert!(only(vec![read(json!({}))]).is_err());
    }

    #[test]
    fn openai_is_asked_for_one_strict_call_of_the_form() {
        let mut body = json!({"model": "gpt", "stream": true});
        ask_openai(&mut body);
        assert_eq!(body["tools"][0]["name"], NAME);
        assert_eq!(body["tools"][0]["description"], DESCRIPTION);
        assert_eq!(body["tools"][0]["strict"], true);
        assert_eq!(body["tools"][0]["parameters"], schema(true));
        assert_eq!(
            body["tool_choice"],
            json!({"type": "function", "name": NAME})
        );
        assert_eq!(body["parallel_tool_calls"], false);
        assert_eq!(body["stream"], true);
        let call = json!({"type": "function_call", "name": NAME, "arguments": r#"{"status":"answer","text":"Yes.","reason":""}"#});
        assert_eq!(openai_call(&call).unwrap().unwrap().text, "Yes.");
        assert!(openai_call(&json!({"type": "message"})).is_none());
        let other = json!({"type": "function_call", "name": "shell", "arguments": "{}"});
        assert!(openai_call(&other).unwrap().is_err());
    }

    #[test]
    fn strict_schemas_list_every_field() {
        assert_eq!(
            schema(true)["required"],
            json!(["status", "text", "reason"])
        );
        assert_eq!(schema(false)["required"], json!(["status"]));
        assert_eq!(schema(false)["additionalProperties"], json!(false));
        let form = Form {
            status: Status::CannotApply,
            text: String::new(),
            reason: "Select the text to change first".into(),
        };
        assert_eq!(
            serde_json::to_value(form).unwrap(),
            json!({"status":"cannot_apply","text":"","reason":"Select the text to change first"})
        );
    }
}
