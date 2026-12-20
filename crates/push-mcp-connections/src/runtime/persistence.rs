use super::*;

pub(super) async fn clear_known(
    c: &Connection,
    store: &dyn TokenStore,
    known: &mut BTreeSet<String>,
) -> Result<(), String> {
    let previous = store.get(&c.key).await;
    if let Ok(Some(key)) = &previous
        && key.starts_with(&format!("{}/", c.key))
    {
        known.insert(key.clone());
    }
    let mut result = Ok(());
    for key in known.iter() {
        result = result.and(store.clear(key).await);
    }
    result = result.and(store.clear(&c.key).await);
    result?;
    // A successful group deletion does not require decoding its old index.
    if let Err(error) = previous
        && !store::invalid_record(&error)
    {
        return Err(error);
    }
    known.clear();
    Ok(())
}
