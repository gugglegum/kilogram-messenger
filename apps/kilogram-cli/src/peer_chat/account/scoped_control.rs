//! Private cutover traffic on the already selected control relationship.
use super::*;
use kilogram_state::indexed_dialog::ScopedCutoverDecision;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::peer_chat) struct ScopedNotice {
    intent: String,
    decision: ScopedCutoverDecision,
    locators: Option<[String; 2]>,
}

#[derive(Deserialize)]
struct Stage {
    state: String,
    intent: String,
    contexts: [String; 2],
    local: Option<ScopedCutoverDecision>,
}

fn stage(host: &Host, id: &str, pair: &Pair) -> Result<Option<Stage>> {
    let target = host.target(id, 0, pair)?;
    let value = host
        .client
        .blocking(json!({"op":"scoped-cutover-status","target":target}))?;
    if value["state"] == "absent" {
        return Ok(None);
    }
    let stage: Stage = serde_json::from_value(value)?;
    ensure!(
        matches!(stage.state.as_str(), "prepared" | "ready" | "refused"),
        "Scoped cutover state"
    );
    kilogram_runtime_ipc::ordered2::id(&stage.intent)?;
    for context in &stage.contexts {
        kilogram_runtime_ipc::ordered2::id(context)?;
    }
    Ok(Some(stage))
}

pub(super) fn export(host: &Host, id: &str, pair: &Pair) -> Result<Option<ScopedNotice>> {
    if !host.scoped_enabled.load(Ordering::Acquire) {
        return Ok(None);
    }
    let Some(stage) = stage(host, id, pair)? else {
        return Ok(None);
    };
    let Some(decision) = stage.local else {
        return Ok(None);
    };
    let locators = if stage.state == "ready" {
        let export = |context: String| -> Result<String> {
            let target = ContextRef3 {
                relationship: id.into(),
                context,
            };
            let value = host
                .client
                .blocking(json!({"op":"export-locator","target":target}))?;
            Ok(value["raw"].as_str().context("Scoped locator")?.to_owned())
        };
        let [first, second] = stage.contexts.map(export);
        match (first, second) {
            (Ok(first), Ok(second)) => Some([first, second]),
            _ => None,
        }
    } else {
        None
    };
    Ok(Some(ScopedNotice {
        intent: stage.intent,
        decision,
        locators,
    }))
}

pub(super) fn import(host: &Host, id: &str, pair: &Pair, notice: ScopedNotice) -> Result<()> {
    ensure!(
        host.scoped_enabled.load(Ordering::Acquire),
        "Scoped identity profile is not Ready"
    );
    let target = host.target(id, 0, pair)?;
    host.client.blocking(json!({
        "op":"scoped-cutover-import","target":target,"intent":notice.intent,"decision":notice.decision,
    }))?;
    if let Some(locators) = notice.locators
        && let Some(stage) = stage(host, id, pair)?
        && stage.state == "ready" && stage.intent == notice.intent {
        host.client.blocking(json!({
            "op":"scoped-cutover-locators","target":target,"intent":stage.intent,"locators":locators,
        }))?;
    }
    Ok(())
}
