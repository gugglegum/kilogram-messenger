//! Local coordinator integration only. Stable DTOs are owned by first-dialog.
use super::*;
use crate::peer_chat::decision::selection::Binding;
use kilogram_first_dialog::composer::Service;

pub(super) fn start(host: &Arc<Host>, profile: &mut Profile, catalogue: &Value) -> Result<Service> {
    let mut pairs = Vec::new();
    for pair in catalogue["pairs"]
        .as_array()
        .context("Authenticated contact catalogue")?
    {
        let relationship = pair["relationship"].as_str().context("Relationship")?;
        let value: PairRecord = serde_json::from_slice(&host.client.blocking_pair(relationship)?)?;
        value.validate(&profile.home, &profile.ready()?)?;
        pairs.push(value);
    }
    let incarnation = catalogue["incarnation"]
        .as_str()
        .context("Authenticated repository incarnation")?
        .to_owned();
    // Completing the profile conversion is an account-start barrier. Only a
    // subsequent open failure of an already-Ready store may degrade to the
    // service's unavailable-drafts projection with authenticated history.
    let input = profile
        .prepare_composer(incarnation, &pairs)
        .context("Composer initialization did not reach Ready")?;
    let weak = host.ui.desktop.as_ref().map(Arc::downgrade);
    let service = Service::start(
        Ok(input),
        profile.ownership.clone(),
        Arc::new(move || {
            if let Some(port) = weak.as_ref().and_then(std::sync::Weak::upgrade) {
                port.refresh_composers();
            }
        }),
    )?;
    *host
        .composers
        .lock()
        .map_err(|_| anyhow::anyhow!("Composer ownership"))? = Some(service.handle.clone());
    if let Some(port) = &host.ui.desktop {
        port.install_composers(service.handle.clone())?;
    }
    register(host, catalogue)?;
    Ok(service)
}
pub(super) fn register(host: &Host, catalogue: &Value) -> Result<()> {
    let bindings = display::choices(catalogue)?
        .values()
        .map(Binding::draft_binding)
        .collect();
    // A local draft-store failure has its own projection. It does not erase the
    // authenticated catalogue/history or downgrade a global IPC failure.
    let composer = host.composer()?;
    let scoped_contexts = display::scoped_contacts(catalogue)?
        .into_iter().flat_map(|contact| contact.contexts).collect::<std::collections::BTreeSet<_>>();
    let _local_outcome = if !scoped_contexts.is_empty() {
        composer.register_scoped(bindings, scoped_contexts)
    } else {
        composer.register(bindings)
    };
    Ok(())
}
