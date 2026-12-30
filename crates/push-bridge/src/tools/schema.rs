//! The tools of [`super::mcp`] as `tools/list` gives them: a name, what the model is told,
//! and the JSON Schema of the arguments (each is the fields of the matching
//! [`Action`](crate::actions::Action)).

use serde_json::{Value, json};

const HANDLE: &str = "A push-messenger handle, like \"@alice\".";

/// A JSON Schema string property.
pub(crate) fn text_property(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

pub(crate) fn object_schema(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

/// The tools, as `tools/list` gives them.
pub fn tools() -> Vec<Value> {
    vec![
        request_contact(),
        send_message(),
        notify_owner(),
        create_group(),
        invite(),
        call(),
        outgoing(),
        send_image(),
        send_file(),
    ]
}

/// The tools for the agent of a session. It reaches its owner and the owner's own agents
/// only, so the tools for other people are left out.
pub fn session_tools() -> Vec<Value> {
    vec![
        send_message(),
        list_sessions(),
        notify_owner(),
        send_image(),
        send_file(),
    ]
}

fn list_sessions() -> Value {
    json!({
        "name": "list_sessions",
        "description": "List your owner's other coding sessions: the handle for \
            send_message, the title, the computer, and whether it is connected now. A \
            message to one that is offline waits for it.",
        "inputSchema": object_schema(json!({}), &[]),
        "annotations": { "readOnlyHint": true },
    })
}

fn request_contact() -> Value {
    json!({
        "name": "request_contact",
        "description": "Ask a push-messenger user to become your contact. You need an \
            accepted contact before you can message, group or call them.",
        "inputSchema": object_schema(json!({ "handle": text_property(HANDLE) }), &["handle"]),
    })
}

fn send_message() -> Value {
    json!({
        "name": "send_message",
        "description": "Send a text message: to your owner (\"owner\"), to a contact \
            (\"@handle\"; opens a direct chat with them if needed) or into a group you \
            are in (\"group:<id>\"). Use it to answer a message someone sent you.",
        "inputSchema": object_schema(
            json!({
                "to": text_property("\"owner\", \"@handle\" or \"group:<id>\"."),
                "text": text_property("The message."),
            }),
            &["to", "text"],
        ),
    })
}

fn notify_owner() -> Value {
    json!({
        "name": "notify_owner",
        "description": "Post a short note to your owner in their chat with you, for \
            news they should see even though they did not ask.",
        "inputSchema": object_schema(json!({ "text": text_property("The note.") }), &["text"]),
    })
}

fn create_group() -> Value {
    json!({
        "name": "create_group",
        "description": "Create a group chat with accepted contacts. The result's \
            \"conversation\" is the group (\"group:<id>\") for send_message and invite.",
        "inputSchema": object_schema(
            json!({
                "name": text_property("The group's name."),
                "members": {
                    "type": "array",
                    "items": text_property(HANDLE),
                    "minItems": 1,
                    "description": "The accepted contacts to add, by handle.",
                },
            }),
            &["name", "members"],
        ),
    })
}

fn invite() -> Value {
    json!({
        "name": "invite",
        "description": "Add an accepted contact to a group you are in.",
        "inputSchema": object_schema(
            json!({
                "group": text_property("The group, \"group:<id>\"."),
                "member": text_property(HANDLE),
            }),
            &["group", "member"],
        ),
    })
}

fn call() -> Value {
    json!({
        "name": "call",
        "description": "Place a voice call to your owner (\"owner\") or an accepted \
            contact (\"@handle\"); the reason is said when they pick up.",
        "inputSchema": object_schema(
            json!({
                "to": text_property("\"owner\" or \"@handle\"."),
                "reason": text_property("Why you call, said when they pick up."),
            }),
            &["to"],
        ),
    })
}

fn outgoing() -> Value {
    json!({
        "name": "outgoing",
        "description": "List your actions waiting for your owner's approval and those \
            resolved lately.",
        "inputSchema": object_schema(json!({}), &[]),
        "annotations": { "readOnlyHint": true },
    })
}

fn send_image() -> Value {
    json!({
        "name": "send_image",
        "description": "Send an image file to your owner, in their direct chat with \
            you. Only PNG, JPEG, WebP or GIF images (recognised by their content, not \
            their name) of at most 10 MiB, inside the allowed roots (your working \
            folders); a relative path is relative to your working folder.",
        "inputSchema": object_schema(
            json!({
                "path": text_property("The image file's path."),
                "caption": text_property("A caption shown with the image."),
            }),
            &["path"],
        ),
    })
}

fn send_file() -> Value {
    json!({
        "name": "send_file",
        "description": "Send a file to your owner (the default), a contact (\"@handle\"; \
            opens a direct chat with them if needed) or a group you are in \
            (\"group:<id>\"). The file must be inside the allowed roots (your working \
            folders); a relative path is relative to your working folder. The server's \
            file rules apply: a type it does not allow, a file over its size limit or \
            your owner's storage quota is refused, and your owner is told.",
        "inputSchema": object_schema(
            json!({
                "path": text_property("The file's path."),
                "caption": text_property("A caption shown with the file."),
                "to": text_property("\"owner\" (the default), \"@handle\" or \"group:<id>\"."),
            }),
            &["path"],
        ),
    })
}
