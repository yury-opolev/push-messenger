use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub level: Level,
    #[serde(deserialize_with = "read_until", serialize_with = "write_until")]
    pub until: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Verbose,
}

fn read_until<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    let text = String::deserialize(deserializer)?;
    chrono::DateTime::parse_from_rfc3339(&text)
        .ok()
        .and_then(|date| date.timestamp().try_into().ok())
        .ok_or_else(|| serde::de::Error::custom("invalid diagnostics deadline"))
}

fn write_until<S: Serializer>(until: &u64, serializer: S) -> Result<S::Ok, S::Error> {
    let date = i64::try_from(*until)
        .ok()
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        .ok_or_else(|| serde::ser::Error::custom("invalid diagnostics deadline"))?;
    serializer.serialize_str(&date.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}
