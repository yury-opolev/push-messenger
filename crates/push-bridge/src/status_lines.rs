//! The lines of `status` about the voice adapter.

use push_bridge_control::{AdapterMetrics, AdapterStatus, LatencyInfo};

use crate::config::CallsConfig;

/// `status`'s voice line: with a voice adapter, its state in the running bridge
/// (`adapter`; `None` when it does not run). `now_ms`: now in Unix ms.
pub fn voice_status(
    calls: Option<&CallsConfig>,
    voice_built: bool,
    adapter: Option<&AdapterStatus>,
    now_ms: i64,
) -> String {
    match calls {
        None => "off (no calls section)".to_owned(),
        Some(calls) if calls.adapter.is_none() => "off (no calls.adapter)".to_owned(),
        Some(_) if !voice_built => {
            "configured, but this build has no voice (build with --features voice)".to_owned()
        }
        Some(_) => match adapter {
            Some(adapter) => adapter_line(adapter, now_ms),
            None => "adapter configured (the bridge is not running)".to_owned(),
        },
    }
}

/// The voice adapter's state for people.
pub fn adapter_line(adapter: &AdapterStatus, now_ms: i64) -> String {
    match adapter.state.as_str() {
        "ready" => {
            let capabilities = adapter.capabilities.clone().unwrap_or_default();
            let who = format!(
                "{} {}; {}",
                adapter.name.as_deref().unwrap_or("?"),
                adapter.version.as_deref().unwrap_or("?"),
                if capabilities.is_empty() {
                    "no capabilities".to_owned()
                } else {
                    capabilities
                        .iter()
                        .map(|name| name.replace('_', "-"))
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            );
            if capabilities.iter().any(|name| name == "stt") {
                format!("adapter ready ({who})")
            } else {
                format!(
                    "adapter ready ({who}), but calls are not advertised: the adapter cannot listen (no stt)"
                )
            }
        }
        "starting" => "adapter starting".to_owned(),
        "handshaking" => "adapter starting (handshake)".to_owned(),
        "backoff" => {
            let left_ms = adapter
                .retry_at
                .map_or(0, |at| at.saturating_sub(now_ms).max(0));
            let seconds = (left_ms + 999) / 1000;
            match &adapter.reason {
                Some(reason) => format!("adapter backing off {seconds} s ({reason})"),
                None => format!("adapter backing off {seconds} s"),
            }
        }
        "off" => "adapter off".to_owned(),
        other => format!("adapter {other}"),
    }
}

/// The voice adapter's counters for people.
pub fn adapter_metrics(metrics: &AdapterMetrics) -> String {
    let latency = |name: &str, latency: Option<&LatencyInfo>| match latency {
        Some(latency) => format!(
            "{name} last {} ms, avg {} ms, max {} ms",
            latency.last_ms, latency.avg_ms, latency.max_ms
        ),
        None => format!("{name} none yet"),
    };
    format!(
        "calls {}; frames to adapter {}, from adapter {}; dropped to adapter {}, from adapter {}; restarts {}; {}; {}",
        metrics.calls,
        metrics.frames_to_adapter,
        metrics.frames_from_adapter,
        metrics.dropped_to_adapter,
        metrics.dropped_from_adapter,
        metrics.restarts,
        latency("speak latency", metrics.final_to_speak.as_ref()),
        latency("audio latency", metrics.speak_to_audio.as_ref()),
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn with_adapter() -> CallsConfig {
        serde_json::from_value(json!({"adapter": {"connect": {"pipe": "push-voice-me"}}})).unwrap()
    }

    #[test]
    fn without_an_adapter_voice_is_off() {
        let without: CallsConfig = serde_json::from_value(json!({"answer": "ask"})).unwrap();
        let line = |calls: Option<&CallsConfig>, built| voice_status(calls, built, None, 0);
        assert_eq!(line(None, true), "off (no calls section)");
        assert_eq!(line(Some(&without), true), "off (no calls.adapter)");
        assert_eq!(line(Some(&without), false), "off (no calls.adapter)");
    }

    #[test]
    fn the_voice_line_shows_the_running_adapter() {
        let calls = with_adapter();
        let line = |adapter: Option<&AdapterStatus>, built| {
            voice_status(Some(&calls), built, adapter, 10_000)
        };
        assert_eq!(
            line(None, false),
            "configured, but this build has no voice (build with --features voice)"
        );
        assert_eq!(
            line(None, true),
            "adapter configured (the bridge is not running)"
        );
        let ready = |capabilities: &[&str]| AdapterStatus {
            state: "ready".into(),
            name: Some("whisper".into()),
            version: Some("1.2.3".into()),
            capabilities: Some(capabilities.iter().map(|name| (*name).to_owned()).collect()),
            ..AdapterStatus::default()
        };
        assert_eq!(
            line(Some(&ready(&["stt", "tts", "vad", "barge_in"])), true),
            "adapter ready (whisper 1.2.3; stt, tts, vad, barge-in)"
        );
        assert_eq!(
            line(Some(&ready(&["tts"])), true),
            "adapter ready (whisper 1.2.3; tts), but calls are not advertised: the adapter cannot listen (no stt)"
        );
        let state = |state: &str| AdapterStatus {
            state: state.into(),
            ..AdapterStatus::default()
        };
        assert_eq!(line(Some(&state("starting")), true), "adapter starting");
        assert_eq!(
            line(Some(&state("handshaking")), true),
            "adapter starting (handshake)"
        );
        let backoff = AdapterStatus {
            reason: Some("no voice adapter is listening on push-voice-me".into()),
            retry_at: Some(13_500),
            ..state("backoff")
        };
        assert_eq!(
            line(Some(&backoff), true),
            "adapter backing off 4 s (no voice adapter is listening on push-voice-me)"
        );
    }

    #[test]
    fn the_adapter_s_counters_are_counts_and_durations() {
        let metrics = AdapterMetrics {
            calls: 2,
            frames_to_adapter: 1200,
            frames_from_adapter: 800,
            dropped_to_adapter: 1,
            dropped_from_adapter: 3,
            restarts: 4,
            speaks: 9,
            final_to_speak: Some(LatencyInfo {
                last_ms: 12,
                avg_ms: 14,
                max_ms: 30,
            }),
            speak_to_audio: None,
        };
        assert_eq!(
            adapter_metrics(&metrics),
            "calls 2; frames to adapter 1200, from adapter 800; dropped to adapter 1, from adapter 3; \
             restarts 4; speak latency last 12 ms, avg 14 ms, max 30 ms; audio latency none yet"
        );
    }
}
