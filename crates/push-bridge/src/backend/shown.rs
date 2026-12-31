//! What the logs show of requests and answers: their kind and how long their text is.

use std::fmt;

use super::{Answer, RequestKind};

/// `<n chars>`: how much text there is, never the text.
pub(super) struct Length<'a>(pub(super) &'a str);

impl fmt::Debug for Length<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "<{} chars>", self.0.chars().count())
    }
}

impl fmt::Debug for RequestKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Permission { tool, preview } => formatter
                .debug_struct("Permission")
                .field("tool", tool)
                .field("preview", &Length(preview))
                .finish(),
            Self::Question {
                question,
                options,
                multi_select,
                allow_free_text,
            } => formatter
                .debug_struct("Question")
                .field("question", &Length(question))
                .field("options", &options.len())
                .field("multi_select", multi_select)
                .field("allow_free_text", allow_free_text)
                .finish(),
            Self::Plan { plan } => formatter
                .debug_struct("Plan")
                .field("plan", &Length(plan))
                .finish(),
        }
    }
}

impl fmt::Debug for Answer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Permission(allow) => write!(formatter, "Permission({allow})"),
            Self::Question(answer) => write!(formatter, "Question({:?})", Length(answer)),
            Self::Plan(approve) => write!(formatter, "Plan({approve})"),
            Self::Decline => formatter.write_str("Decline"),
        }
    }
}
