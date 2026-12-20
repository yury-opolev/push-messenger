fn normalize_scopes(scopes: &[String]) -> Vec<String> {
    let mut normalized: Vec<String> = Vec::new();
    for scope in scopes
        .iter()
        .flat_map(|value| value.split_ascii_whitespace())
    {
        if !normalized.iter().any(|value| value.as_str() == scope) {
            normalized.push(scope.to_owned());
        }
    }
    normalized
}

pub(super) fn refresh_scopes(saved: &[String], configured: &[String]) -> Vec<String> {
    let mut scopes = normalize_scopes(saved);
    let configured = normalize_scopes(configured);
    if scopes.is_empty() {
        return configured;
    }
    if configured.iter().any(|scope| scope == "offline_access")
        && !scopes.iter().any(|scope| scope == "offline_access")
    {
        scopes.push("offline_access".to_owned());
    }
    scopes
}
