//! The fixed sets of words that the audit configuration accepts.

use serde::{Deserialize, Serialize};

/// Defines a setting that takes one of a fixed set of words.
///
/// An unknown word is refused with the path of the setting, in the same words as the chart.
macro_rules! choice {
    ($(#[$meta:meta])* $name:ident at $path:literal {
        $($(#[$variant_meta:meta])* $variant:ident = $text:literal),+ $(,)?
    }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "&'static str")]
        pub enum $name {
            $($(#[$variant_meta])* $variant),+
        }

        impl $name {
            /// The word for this value in the configuration.
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }
        }

        impl From<$name> for &'static str {
            fn from(value: $name) -> Self {
                value.as_str()
            }
        }

        impl TryFrom<String> for $name {
            type Error = String;

            fn try_from(value: String) -> Result<Self, String> {
                match value.as_str() {
                    $($text => Ok(Self::$variant),)+
                    _ => Err(format!("{}: unknown value {:?}", $path, value)),
                }
            }
        }
    };
}

choice! {
    /// Which conversations can be recorded.
    Scope at "audit.scope" {
        #[default]
        All = "all",
        /// Only conversations with at least one agent member.
        Agents = "agents",
    }
}

choice! {
    /// How much of each event is kept.
    Content at "audit.content" {
        #[default]
        Full = "full",
        /// No bodies and no argument values.
        Metadata = "metadata",
    }
}

choice! {
    /// A family of recorded events.
    EventFamily at "audit.include" {
        #[default]
        Messages = "messages",
        Edits = "edits",
        Deletes = "deletes",
        System = "system",
        Attachments = "attachments",
        Calls = "calls",
        AgentActions = "agentActions",
    }
}

choice! {
    /// What the trail keeps of an attachment.
    AttachmentMode at "audit.attachments" {
        /// A copy of the encrypted object. It needs an object store for attachments.
        Bytes = "bytes",
        /// The SHA-256 and the metadata.
        #[default]
        Hash = "hash",
        Metadata = "metadata",
    }
}

choice! {
    /// Whether a member may opt out of recording.
    OptOutRule at "audit.optOut" {
        #[default]
        Disallowed = "disallowed",
        Allowed = "allowed",
    }
}

choice! {
    /// What an erasure request does to the trail.
    Erasure at "audit.erasure" {
        #[default]
        None = "none",
        /// Destroys the person's data keys, so their payloads cannot be read.
        CryptoShred = "cryptoShred",
    }
}

choice! {
    /// The kind of primary sink.
    SinkType at "audit.sink.primary.type" {
        #[default]
        ImmutableBlob = "immutableBlob",
    }
}

choice! {
    /// The cloud that holds the immutable archive.
    BlobProvider at "audit.sink.primary.provider" {
        #[default]
        Azure = "azure",
        S3 = "s3",
        Gcs = "gcs",
    }
}

choice! {
    /// The file format of the daily archive, compressed with zstd.
    ArchiveFormat at "audit.sink.format" {
        #[default]
        Jsonl = "jsonl",
        Parquet = "parquet",
    }
}

choice! {
    /// An optional sink that copies records to another system.
    ExportSinkType at "audit.sink.export.type" {
        #[default]
        Otlp = "otlp",
        Syslog = "syslog",
        Webhook = "webhook",
    }
}

choice! {
    /// Where the hot store keeps recent records for fast export.
    HotBackend at "audit.hot.backend" {
        #[default]
        Postgres = "postgres",
        Tables = "tables",
        /// Exports read the archive.
        None = "none",
    }
}

choice! {
    /// How the hot store signs in to PostgreSQL.
    PostgresAuth at "audit.hot.postgres.auth" {
        #[default]
        Password = "password",
        Entra = "entra",
    }
}

choice! {
    /// The table service of the hot store.
    TablesProvider at "audit.hot.tables.provider" {
        #[default]
        Azure = "azure",
    }
}

choice! {
    /// How the hot store signs in to the table service.
    TablesAuth at "audit.hot.tables.auth" {
        #[default]
        WorkloadIdentity = "workloadIdentity",
        Key = "key",
    }
}

choice! {
    /// What happens to sends while the sink is down.
    SinkFailure at "audit.onSinkFailure" {
        /// Keep records in a bounded outbox; messages still flow.
        #[default]
        Buffer = "buffer",
        /// Refuse sends in recorded conversations.
        FailClosed = "failClosed",
    }
}

impl EventFamily {
    /// Every family, in the order of the documentation.
    pub const ALL: [Self; 7] = [
        Self::Messages,
        Self::Edits,
        Self::Deletes,
        Self::System,
        Self::Attachments,
        Self::Calls,
        Self::AgentActions,
    ];
}
