use super::{Details, Stage};

pub(super) fn permits(stage: Stage, detail: &Details) -> bool {
    use Stage::*;
    // The slots are HTTP, OS, callback outcome, provider fields, and timeout.
    let allowed = match stage {
        Discovery | TokenExchange | IdVerify | Refresh | UpstreamRequest => {
            [true, false, false, true, true]
        }
        Callback => [false, false, true, true, true],
        AuthorizeOpened | AdapterConnect => [false, true, false, false, true],
        _ => [false, true, false, false, false],
    };
    let present = [
        detail.http_status.is_some(),
        detail.os_error.is_some(),
        detail.callback_outcome.is_some(),
        provider_fields_present(detail),
        detail.timed_out.is_some(),
    ];
    allowed
        .into_iter()
        .zip(present)
        .all(|(allowed, present)| allowed || !present)
}

fn provider_fields_present(detail: &Details) -> bool {
    detail.oauth_code.is_some()
        || detail.oauth_error.is_some()
        || !detail.error_codes.is_empty()
        || detail.trace_id.is_some()
        || detail.request_id.is_some()
        || detail.correlation_id.is_some()
        || detail.description.is_some()
}
