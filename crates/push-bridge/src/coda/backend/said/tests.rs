//! The engine's notices, in the words of the terminal.

use std::time::Duration;

use serde_json::json;

use super::*;

/// The notes of `events`, each `(method, params)`.
fn notes(events: &[(&str, Value)]) -> Vec<String> {
    let mut said = Said::default();
    let events = events
        .iter()
        .flat_map(|(method, params)| said.event(&format!("event/{method}"), params));
    let note = |event| match event {
        BackendEvent::Note(text) => Some(text),
        BackendEvent::TextEnded => None,
        other => panic!("{other:?}"),
    };
    events.filter_map(note).collect()
}

fn compaction(trigger: &str, outcome: &str) -> (&'static str, Value) {
    let message = format!("{trigger} {outcome}");
    let params = json!({"trigger": trigger, "outcome": outcome, "message": message});
    ("compaction", params)
}

#[test]
fn a_limit_ends_the_text_and_is_said() {
    let limit = json!({"kind": "max_tokens", "message": "The response was truncated."});
    let events = Said::default().event("event/limitReached", &limit);
    assert!(
        matches!(&events[..], [BackendEvent::TextEnded, BackendEvent::Note(text)]
            if text == "The response was truncated."),
        "{events:?}"
    );
}

#[test]
fn a_compaction_that_nobody_asked_for_is_said() {
    let events = [
        compaction("auto", "compacted"),
        compaction("overflow", "failed"),
        compaction("auto", "not_compacted"),
        compaction("auto", "cancelled"),
        compaction("manual", "compacted"),
        (
            "compactionCancelled",
            json!({"hookCommand": "check.sh", "trigger": "auto"}),
        ),
    ];
    assert_eq!(
        notes(&events),
        [
            "auto compacted",
            "overflow failed",
            "auto not_compacted",
            "Compaction cancelled by hook: check.sh"
        ]
    );
}

#[test]
fn a_context_window_that_is_not_as_expected_is_said_once() {
    let unknown = json!({"model": "m-1", "contextWindow": 128_000, "source": "fallback",
        "compactionThreshold": 1_500_000});
    let tier = json!({"model": "m-1", "contextWindow": 900, "source": "catalog",
        "compactionThreshold": 700, "requestedTier": "long_context", "tierNote": "tier_unavailable"});
    let fine = json!({"model": "m-1", "contextWindow": 900, "source": "catalog",
        "compactionThreshold": 700});
    let events = [unknown.clone(), tier.clone(), fine, unknown, tier];
    assert_eq!(
        notes(&events.map(|window| ("contextWindow", window))),
        [
            "Context window for m-1 is unknown; assuming 128K tokens (fallback). \
             Auto-compaction triggers at ~1M tokens. Set compactByModel in settings to override.",
            "Context tier long_context is not in effect (tier unavailable); using the provider \
             window. See /context tier."
        ]
    );
}

#[test]
fn what_a_hook_decides_is_said_when_it_changes_something() {
    let decided = |decision: &str| {
        let params = json!({"hookCommand": "h", "toolName": "Bash", "decision": decision});
        ("permissionDecided", params)
    };
    let rewritten = (
        "promptRewritten",
        json!({"hookCommand": "trim.sh", "modifiedPrompt": "x"}),
    );
    let events = [
        decided("allow"),
        decided("deny"),
        decided("deny"),
        rewritten.clone(),
        rewritten,
        (
            "subagentBlocked",
            json!({"hookCommand": "h", "reason": "too many"}),
        ),
    ];
    assert_eq!(
        notes(&events),
        [
            "Bash (decided by hook) \u{2192} denied",
            "Prompt rewritten by hook: trim.sh",
            "Subagent blocked: too many"
        ]
    );
}

#[test]
fn other_notices_are_said_once_and_the_rest_is_not() {
    let notice = json!({"kind": "permissionRuleRefused", "message": "A rule was refused."});
    let events = [
        ("notice", notice.clone()),
        ("notice", notice),
        ("notice", json!({"kind": "x"})),
        ("lifecycle", json!({"lifecycle": "ready"})),
        ("toolInputModified", json!({"hookCommand": "h"})),
    ];
    assert_eq!(notes(&events), ["A rule was refused."]);
}

fn said(said: &mut Said, method: &str, params: &Value) -> Vec<String> {
    let events = said.event(&format!("event/{method}"), params);
    let note = |event| match event {
        BackendEvent::Note(text) => Some(text),
        _ => None,
    };
    events.into_iter().filter_map(note).collect()
}

#[tokio::test(start_paused = true)]
async fn repeats_are_said_once_a_minute_with_their_number() {
    let denied = json!({"toolName": "Bash", "decision": "deny"});
    let other = json!({"toolName": "Edit", "decision": "deny"});
    let blocked = json!({"reason": "5 of 4 run"});
    let (mut told, text) = (Said::default(), "Bash (decided by hook) \u{2192} denied");
    assert_eq!(said(&mut told, "permissionDecided", &denied), [text]);
    for _ in 0..3 {
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert!(said(&mut told, "permissionDecided", &denied).is_empty());
    }
    assert_eq!(said(&mut told, "permissionDecided", &other).len(), 1);
    tokio::time::sleep(Duration::from_secs(31)).await;
    // Any event of Coda shows that a minute is over.
    let more = said(&mut told, "assistantText", &Value::Null);
    assert_eq!(more, [format!("{text} (3 more times)")]);
    assert!(said(&mut told, "assistantText", &Value::Null).is_empty());
    assert!(said(&mut told, "permissionDecided", &denied).is_empty());
    tokio::time::sleep(Duration::from_secs(61)).await;
    let more = said(&mut told, "assistantText", &Value::Null);
    assert_eq!(more, [format!("{text} (1 more time)")]);
    tokio::time::sleep(Duration::from_secs(61)).await;
    assert_eq!(said(&mut told, "permissionDecided", &denied), [text]);

    assert_eq!(said(&mut told, "subagentBlocked", &blocked).len(), 1);
    let blocked = json!({"reason": "6 of 4 run"});
    assert!(
        said(&mut told, "subagentBlocked", &blocked).is_empty(),
        "only a number"
    );
    let limit = json!({"message": ""});
    assert_eq!(
        said(&mut told, "limitReached", &limit),
        ["A limit was reached."]
    );
    assert!(said(&mut told, "limitReached", &limit).is_empty());
}

#[test]
fn a_hook_is_one_short_line_without_its_secrets() {
    let command = format!("check --token=hunter2\n{}", "long ".repeat(40));
    for method in ["promptRewritten", "compactionCancelled"] {
        let text = &notes(&[(method, json!({"hookCommand": command}))])[0];
        assert!(!text.contains('\n') && !text.contains("hunter2"), "{text}");
        assert!(text.chars().count() < 120, "{text}");
    }
}

#[test]
fn what_was_said_is_remembered_within_bounds_and_without_numbers() {
    let notice = |text: String| json!({"message": text});
    let mut told = Said::default();
    let first = notice("rule 1 of 9 is unknown".into());
    assert_eq!(said(&mut told, "notice", &first).len(), 1);
    let again = notice("rule 27 of 130 is unknown".into());
    assert!(said(&mut told, "notice", &again).is_empty());
    let word = |index: usize| "ab".repeat(index + 1);
    for index in 0..500 {
        let params = notice(word(index));
        assert_eq!(said(&mut told, "notice", &params).len(), 1);
        let denied = json!({"toolName": word(index), "decision": "deny"});
        assert_eq!(said(&mut told, "permissionDecided", &denied).len(), 1);
    }
    assert!(told.states.len() <= MAX_TOLD && told.events.len() <= MAX_TOLD);
    let windows = ["m-1", "m-2"].map(|model| json!({"model": model, "source": "fallback"}));
    for window in &windows {
        assert_eq!(
            said(&mut told, "contextWindow", window).len(),
            1,
            "another model"
        );
    }
}

#[test]
fn a_task_is_called_by_its_title() {
    let prompt = "You are a reviewer.\nRead everything.";
    for (params, title) in [
        (
            json!({"title": "Review", "description": prompt}),
            Some("Review"),
        ),
        (json!({"title": " ", "description": prompt}), None),
        (json!({"description": prompt}), None),
    ] {
        assert_eq!(task_title(&params).as_deref(), title);
    }
}
