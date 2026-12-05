//! Read-only delivery observations for the two-image disposable desktop check.
use std::{env, fs, path::Path};

use anyhow::{Context, Result, ensure};
use kilogram_runtime_ipc::{
    RuntimeIpcDescriptor,
    account3::{Client3, ContextRef3, Profile3Document},
};
use serde_json::json;

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    ensure!(
        (3..=4).contains(&args.len()),
        "expected profile, relationship, context and optional request"
    );
    let profile = fs::canonicalize(&args[0])?;
    let lab = fs::canonicalize(Path::new(".tmp/usable-peer-chat"))?;
    let relative = profile
        .strip_prefix(&lab)
        .context("profile is outside the disposable lab")?;
    ensure!(
        relative.components().next().is_some_and(|component| {
            component
                .as_os_str()
                .to_string_lossy()
                .starts_with("gui-public-olm-")
        }) && profile.ends_with("profile"),
        "expected the dedicated Olm compatibility profile",
    );

    let document: Profile3Document =
        serde_json::from_slice(&fs::read(profile.join("account-connection/profile.json"))?)?;
    document.validate()?;
    ensure!(
        fs::canonicalize(&document.home)? == profile,
        "profile home changed"
    );
    ensure!(
        fs::canonicalize(&document.ipc_file)?.starts_with(&profile),
        "IPC descriptor outside profile"
    );
    let client = Client3::new(
        RuntimeIpcDescriptor::load(&document.ipc_file)?,
        document.public.account_id,
        document.public.device_id,
    )?;
    let target = ContextRef3 {
        relationship: args[1].clone(),
        context: args[2].clone(),
    };
    target.validate()?;
    let status = client.blocking(json!({"op":"context-status","target":target}))?;
    ensure!(
        status["installed"] == true && status["context"] == target.context,
        "context status mismatch"
    );
    let request = match args.get(3) {
        Some(id) => client.blocking(json!({"op":"request","target":target,"request":id}))?,
        None => serde_json::Value::Null,
    };
    println!(
        "{}",
        json!({
            "context": target.context,
            "identity_mode": status["identity_mode"],
            "native_generation": status["native_generation"],
            "debt": status["counts"]["debt"],
            "request": request,
        })
    );
    Ok(())
}
