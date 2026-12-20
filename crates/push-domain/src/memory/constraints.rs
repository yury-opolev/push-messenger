//! The constraints of the schema that the in-memory store checks as PostgreSQL would.

use crate::error::{DomainError, DomainResult};
use crate::model::{StoredTemplate, TemplateStatus};

pub(super) fn missing(what: &str) -> DomainError {
    DomainError::Store(format!("foreign key violation: {what} does not exist"))
}

/// The CHECK constraints of `template_version`: a version is reviewed unless pending, and
/// has a change number exactly when approved or revoked.
pub(super) fn check_template_status(template: &StoredTemplate) -> DomainResult<()> {
    let status = template.status;
    if (status == TemplateStatus::Pending) != template.reviewed_at.is_none() {
        return Err(DomainError::Store(format!(
            "check violation: a {} template {} a review time",
            status.as_str(),
            if template.reviewed_at.is_some() {
                "has"
            } else {
                "lacks"
            }
        )));
    }
    let listed = matches!(status, TemplateStatus::Approved | TemplateStatus::Revoked);
    if listed != template.change_seq.is_some() {
        return Err(DomainError::Store(format!(
            "check violation: a {} template {} a change number",
            status.as_str(),
            if listed { "lacks" } else { "has" }
        )));
    }
    Ok(())
}
