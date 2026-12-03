//! Bounded read-only inspection of one explicitly selected live account pair.
//! No Root, repository, profile lease, retry, send or generic IPC command input.
use anyhow::{Context, Result, ensure};
use kilogram_runtime_ipc::{
    RuntimeIpcDescriptor,
    account3::{Client3, ContextRef3, Profile3Document},
};
use serde_json::{Value, json};
use std::path::PathBuf;

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    ensure!(
        args.len() == 3,
        "profile-file expected-owner-PID relationship required"
    );
    let path = PathBuf::from(&args[0]);
    ensure!(path.is_absolute(), "absolute profile file required");
    let expected: u64 = args[1].to_str().context("PID")?.parse()?;
    let relationship = args[2].to_str().context("relationship")?;
    ensure!(
        relationship.len() == 64 && relationship.bytes().all(|b| b.is_ascii_hexdigit()),
        "relationship shape"
    );
    let raw = std::fs::read(path)?;
    ensure!(raw.len() <= 256 * 1024, "profile cap");
    let doc: Profile3Document = serde_json::from_slice(&raw)?;
    doc.validate()?;
    let client = Client3::new(
        RuntimeIpcDescriptor::load(&doc.ipc_file)?,
        doc.public.account_id,
        doc.public.device_id,
    )?;
    let cat = client.blocking(json!({"op":"catalogue"}))?;
    ensure!(
        cat["pid"].as_u64() == Some(expected),
        "live owner PID changed"
    );
    let pair = cat["pairs"]
        .as_array()
        .context("pairs")?
        .iter()
        .find(|p| p["relationship"] == relationship)
        .context("selected relationship")?;
    let contexts = pair["contexts"].as_array().context("contexts")?;
    ensure!(contexts.len() == 2, "pair contexts");
    let mut result = Vec::new();
    for (slot, context) in contexts.iter().enumerate() {
        let context = context.as_str().context("context")?;
        let target = ContextRef3 {
            relationship: relationship.into(),
            context: context.into(),
        };
        target.validate()?;
        let status = client.blocking(json!({"op":"context-status","target":target}));
        let status = match status {
            Ok(v) => v,
            Err(e) => json!({"error":format!("{e:#}")}),
        };
        let history =
            client.blocking(json!({"op":"history","target":target,"cursor":null,"limit":8}));
        let history = match history {
            Ok(v) => {
                let items = v["items"].as_array().context("history items")?;
                let rows:Vec<Value>=items.iter().map(|r|json!({"event_id":r["event_id"],"request_id":r["request_id"],"role":r["role"],"ordinal":r["ordinal"],"text_matches_reported_original":r["text"].as_str()==Some("Привет"),"utf8_bytes":r["text"].as_str().map(str::len)})).collect();
                json!({"rows":rows,"finished":v["finished"],"authenticated_local_history":v["authenticated_local_history"]})
            }
            Err(e) => json!({"error":format!("{e:#}")}),
        };
        result.push(json!({"slot":slot,"target":target,"status":status,"history":history}));
    }
    println!(
        "{}",
        serde_json::to_string_pretty(
            &json!({"read_only":true,"pid":cat["pid"],"instance":cat["instance"],"incarnation":cat["incarnation"],"generation":cat["generation"],"account":cat["account"],"device":cat["device"],"pair":pair,"contexts":result})
        )?
    );
    Ok(())
}
