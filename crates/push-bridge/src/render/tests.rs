use push_domain::templates::{ParamValue, RichBody, builtins};

use super::*;

/// Checks `body` against the built-in `tpl` and returns it parsed.
pub(crate) fn valid(body: &str, tpl: &str) -> RichBody {
    let definition = builtins()
        .into_iter()
        .find(|d| d.template_ref().to_string() == tpl)
        .expect("a built-in template");
    let parsed = RichBody::parse(body.as_bytes()).expect("a RICH body");
    parsed
        .check(&definition)
        .expect("the body fits its template");
    parsed
}

pub(crate) fn param(body: &RichBody, name: &str) -> Option<String> {
    match body.params.get(name) {
        Some(ParamValue::String(s)) => Some(s.clone()),
        _ => None,
    }
}

#[test]
fn a_page_without_a_break_is_cut_at_the_limit() {
    assert_eq!(pages(&"x".repeat(8_001)).len(), 3);
    assert_eq!(pages(&"x".repeat(8_001))[0].chars().count(), TEXT_PAGE);
    assert_eq!(pages(""), [""]);
}

#[test]
fn reply_bodies_page_long_text() {
    let bodies = reply_bodies(Some("Plan"), &"line\n".repeat(1_700));
    assert_eq!(bodies.len(), 3);
    for body in &bodies {
        let body = valid(body, "agent.reply@1");
        assert_eq!(param(&body, "title").as_deref(), Some("Plan"));
    }
    assert_eq!(reply_bodies(None, "").len(), 1);
}

fn secs(n: f64) -> Duration {
    Duration::from_secs_f64(n)
}

#[test]
fn durations_read_naturally() {
    assert_eq!(duration(secs(0.04)), "0.0 s");
    assert_eq!(duration(secs(59.99)), "59.9 s");
    assert_eq!(duration(secs(120.0)), "2 min");
    assert_eq!(duration(secs(3_725.0)), "1 h 2 min");
}

fn markdown_reply(text: &str) -> RichBody {
    let bodies = formatted_bodies(None, text, TextFormat::Markdown);
    assert_eq!(bodies.len(), 1);
    valid(&bodies[0], &crate::messenger::template(&bodies[0]))
}

#[test]
fn markdown_goes_out_as_reply_v2_with_its_markers_kept() {
    let text = "Right now it's **1:32 PM**.\n\n```sh\ndate\n```\nSee `man date`.";
    let body = markdown_reply(text);
    assert_eq!(body.template.to_string(), "agent.reply@2");
    assert_eq!(param(&body, "text").as_deref(), Some(text));
    assert_eq!(
        body.fallback,
        "Right now it's 1:32 PM.\n\ndate\nSee man date."
    );
}

#[test]
fn one_piece_that_the_server_refuses_leaves_the_rest_formatted() {
    let body = markdown_reply("A **Vec<String>** of [x](src/a.rs), see `<b>`.");
    assert_eq!(body.template.to_string(), "agent.reply@2");
    assert_eq!(
        param(&body, "text").as_deref(),
        Some("A **Vec\\<String\\>** of x (src/a.rs), see `<b>`.")
    );
    assert_eq!(body.fallback, "A Vec<String> of [x](src/a.rs), see <b>.");
}

#[test]
fn escaped_pages_keep_to_their_size() {
    let text = "a Vec<T> ".repeat(600);
    let bodies = formatted_bodies(None, &text, TextFormat::Markdown);
    let mut read = String::new();
    for body in &bodies {
        let text = param(&valid(body, "agent.reply@2"), "text").expect("a text");
        read.push_str(&text.replace('\\', ""));
    }
    assert_eq!((bodies.len(), read), (2, text));
}

#[test]
fn masking_reaches_inside_code_spans_and_fences() {
    let body = markdown_reply(
        "Run `authorization: bearer s3cr3t1` or:\n\n```sh\ncurl -H 'authorization: bearer t0k3n'\n```",
    );
    assert_eq!(body.template.to_string(), "agent.reply@2");
    let text = param(&body, "text").unwrap();
    assert!(
        !text.contains("s3cr3t1") && !text.contains("t0k3n"),
        "{text}"
    );
    assert_eq!(text.matches("«masked»").count(), 2, "{text}");
    assert!(!body.fallback.contains("t0k3n"));
}

#[test]
fn an_oversized_body_drops_thinking_first() {
    let long = "\u{754c}".repeat(3_999);
    let step = json!({"label": "\u{754c}".repeat(80), "status": "done"});
    let body = reply_body(None, &long, Some(&long), &vec![step; MAX_STEPS]);
    assert!(body.len() <= MAX_RICH_BYTES);
    let body = valid(&body, "agent.reply@1");
    assert_eq!(body.params.get("thinking"), None);
    assert!(matches!(body.params.get("steps"), Some(ParamValue::List(steps)) if steps.len() == 50));
}

#[test]
fn control_characters_never_reach_a_body() {
    let bodies = reply_bodies(
        Some("a\tb\u{1b}[0m"),
        "red \u{1b}[31mtext\r\nnext\u{200B}line\u{2028}end\ttab",
    );
    let text = param(&valid(&bodies[0], "agent.reply@1"), "text");
    assert_eq!(text.as_deref(), Some("red [31mtext\nnextline\nend    tab"));
}

#[test]
fn steps_are_counted() {
    assert_eq!(step_count(1, 0), "1 step");
    assert_eq!(step_count(3, 1), "3 steps, 1 failed");
}
