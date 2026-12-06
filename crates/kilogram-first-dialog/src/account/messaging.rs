//! Reuse the existing protected intent/reconciliation state machine for one
//! relationship. This object owns no runtime, keys or selected UI target.
use super::*;
use crate::send_recovery::{OriginalStatus, Projection, Recovery, RequestOperation, RequestResult, SendRuntime};
use crate::send_intent::Intent;
use kilogram_runtime_ipc::{
    account3::{Client3, ContextRef3, Profile3Document},
    ordered2::{
        Delivery2, LanDiscovery2, MessageError2, Profile2Document, RequestStatus2, SendReceipt2,
    },
};
use serde_json::{Value, json};
use zeroize::Zeroizing;
#[cfg(all(test, windows))]
mod draft_conversion_tests;
#[cfg(all(test, windows))]
mod draft_tests;

pub struct AccountMessenger {
    runtime: ScopedRuntime,
    recovery: Recovery,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScopedDirectContact {
    pub relationship: String,
    pub scope: String,
    pub incarnation: String,
    pub contexts: [String; 2],
    pub peer_authority: String,
    pub peer_device: String,
    pub peer_certificate: String,
}
struct ScopedRuntime {
    client: Client3,
    targets: [ContextRef3; 2],
    captured_peer: Option<String>,
}
fn unavailable(error: anyhow::Error) -> MessageError2 {
    if format!("{error:#}").contains("RequestIdConflict") {
        MessageError2::RequestIdConflict
    } else {
        MessageError2::Unavailable
    }
}
impl ScopedRuntime {
    fn target(&self, slot: u8) -> Result<&ContextRef3> {
        self.targets
            .get(usize::from(slot))
            .context("Context outside retained pair")
    }
    fn command(&self, command: Value) -> std::result::Result<Value, MessageError2> {
        self.client.blocking(command).map_err(unavailable)
    }

    fn reply_status(&self, original: &Intent, send: bool) -> std::result::Result<OriginalStatus, MessageError2> {
        let captured = original.capture.as_ref().and_then(|capture| capture.reply).ok_or(MessageError2::InvalidInput)?;
        let target = self.target(original.slot).map_err(|_| MessageError2::InvalidInput)?;
        let value = self.command(json!({"op":"direct-reply","target":target,
            "captured":captured,"request":artifact::hex(&original.request),"text":original.text,"send":send}))?;
        let state = value["state"].as_str().ok_or(MessageError2::InvalidReply)?;
        match state {
            "absent" => return Ok(OriginalStatus::UnknownRequest),
            "terminal" => return Ok(OriginalStatus::Terminal),
            "refused" if send => return Err(MessageError2::InvalidInput),
            "queued" | "event" => {}
            _ => return Err(MessageError2::InvalidReply),
        }
        let event = value["event"].as_str().map(kilogram_runtime_ipc::ordered2::id).transpose()
            .map_err(|_| MessageError2::InvalidReply)?;
        let delivery = match (value["delivery"].as_u64(), event) {
            (Some(0), None) if state == "queued" => Delivery2::Queued,
            (Some(1), Some(_)) if state == "event" => Delivery2::Materialized,
            (Some(2), Some(_)) if state == "event" => Delivery2::Delivered,
            _ => return Err(MessageError2::InvalidReply),
        };
        let queue_sequence = value["queue_sequence"].as_u64().filter(|sequence| *sequence > 0)
            .ok_or(MessageError2::InvalidReply)?;
        Ok(OriginalStatus::Accepted(RequestStatus2 { receipt: SendReceipt2 { queue_sequence, event }, delivery }))
    }
}
impl SendRuntime for ScopedRuntime {
    fn lookup_original(&mut self, original: &Intent) -> std::result::Result<OriginalStatus, MessageError2> {
        if original.capture.as_ref().is_some_and(|capture| capture.reply.is_some()) {
            return self.reply_status(original, false);
        }
        Ok(self.lookup(original.slot, original.request)?.map_or(OriginalStatus::UnknownRequest, OriginalStatus::Accepted))
    }

    fn send_original(&mut self, original: &Intent) -> std::result::Result<SendReceipt2, MessageError2> {
        if original.capture.as_ref().is_some_and(|capture| capture.reply.is_some()) {
            return match self.reply_status(original, true)? {
                OriginalStatus::Accepted(status) => Ok(status.receipt),
                _ => Err(MessageError2::Unavailable),
            };
        }
        self.send(original.slot, original.request, &original.text)
    }
    fn check_send(&mut self, slot: u8) -> std::result::Result<(), MessageError2> {
        let target = self.target(slot).map_err(|_| MessageError2::InvalidInput)?;
        if let Some(peer) = &self.captured_peer {
            let approved = self.command(json!({"op":"scoped-send-check","target":target,"captured_peer":peer}))?;
            return if approved == true { Ok(()) } else { Err(MessageError2::Unavailable) };
        }
        let status = self.command(json!({"op":"context-status","target":target}))?;
        if status["installed"] == true
            && status["active"] == true
            && status["phase"] == 3
            && status["permission_current"] == true
            && status["accepts_originals"] != false
        {
            Ok(())
        } else {
            Err(MessageError2::Unavailable)
        }
    }
    fn check_new_send(&mut self, slot: u8, request: [u8; 16]) -> Result<(), &'static str> {
        let Some(peer) = &self.captured_peer else {
            return crate::send_recovery::check_new_request(self, slot, request);
        };
        let target = self.target(slot).map_err(|_| "invalid_context")?;
        let value = self.command(json!({"op":"scoped-send-check","target":target,
            "captured_peer":peer,"request":artifact::hex(&request)})).map_err(|_| "send_unavailable")?;
        match value.as_str() {
            Some("request_known") => Err("request_known"),
            Some("context_conflict") => Err("context_conflict"),
            _ if value == true => Ok(()),
            _ => Err("send_unavailable"),
        }
    }
    fn lookup(
        &mut self,
        slot: u8,
        request: [u8; 16],
    ) -> std::result::Result<Option<RequestStatus2>, MessageError2> {
        let target = self.target(slot).map_err(|_| MessageError2::InvalidInput)?;
        let value = self
            .command(json!({"op":"request","target":target,"request":artifact::hex(&request)}))?;
        if value["accepted"] == false {
            return Ok(None);
        }
        let invalid = || MessageError2::InvalidReply;
        let queue_sequence = value["queue_sequence"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or_else(invalid)?;
        let event = value["event_id"]
            .as_str()
            .map(kilogram_runtime_ipc::ordered2::id)
            .transpose()
            .map_err(|_| invalid())?;
        let delivery = match (value["delivery"].as_u64(), event) {
            (Some(0), None) => Delivery2::Queued,
            (Some(1), Some(_)) => Delivery2::Materialized,
            (Some(2), Some(_)) => Delivery2::Delivered,
            _ => return Err(invalid()),
        };
        Ok(Some(RequestStatus2 {
            receipt: SendReceipt2 {
                queue_sequence,
                event,
            },
            delivery,
        }))
    }
    fn send(
        &mut self,
        slot: u8,
        request: [u8; 16],
        text: &str,
    ) -> std::result::Result<SendReceipt2, MessageError2> {
        let target = self.target(slot).map_err(|_| MessageError2::InvalidInput)?;
        let value = self.command(
            json!({"op":"send","target":target,"request":artifact::hex(&request),"text":text,
                   "captured_peer":self.captured_peer}),
        )?;
        if value["accepted"] != true {
            return Err(MessageError2::InvalidReply);
        }
        let queue_sequence = value["queue_sequence"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or(MessageError2::InvalidReply)?;
        let event = value["event_id"]
            .as_str()
            .map(kilogram_runtime_ipc::ordered2::id)
            .transpose()
            .map_err(|_| MessageError2::InvalidReply)?;
        Ok(SendReceipt2 {
            queue_sequence,
            event,
        })
    }
}
impl AccountMessenger {
    pub fn scoped(
        contact: &ScopedDirectContact,
        profile: &Profile3Document,
        client: Client3,
        composers: crate::composer::Handle,
    ) -> Result<Self> {
        profile.validate()?;
        let binding = crate::send_intent::Binding::from_scoped(contact, profile)?;
        let targets = contact.contexts.each_ref().map(|context| ContextRef3 {
            relationship: contact.relationship.clone(), context: context.clone(),
        });
        for target in &targets {
            target.validate()?;
        }
        let mut this = Self {
            runtime: ScopedRuntime { client, targets, captured_peer: Some(contact.peer_certificate.clone()) },
            recovery: Recovery::account(Ok(crate::composer::AccountIntentView {
                handle: composers, relationship: contact.relationship.clone(), binding,
            })),
        };
        this.recovery.refresh(&mut this.runtime);
        Ok(this)
    }

    pub fn new(
        setup: &Setup,
        relationship: &str,
        profile: &Profile3Document,
        client: Client3,
        composers: crate::composer::Handle,
    ) -> Result<Self> {
        setup.ready()?;
        ensure!(
            crate::account::relationship(&setup.record.invitation, &setup.record.contexts)?
                == relationship,
            "Messenger relationship binding"
        );
        // An immutable v2 PAIR VIEW for the unchanged DPAPI intent binding.
        // It is never written, launched or interpreted as the account runtime.
        let projection = Profile2Document {
            version: 2,
            profile_mode: "ordered-dialog-v2".into(),
            state_dir: profile.public.state_dir.clone(),
            account: profile.public.account_id.to_string(),
            claim: profile.public.claim.clone(),
            device: profile.public.device_id.to_string(),
            contexts: setup.record.contexts.clone(),
            enabled: vec![0, 1],
            ipc_file: profile.ipc_file.clone(),
            locator_directory: profile.locator_directory.clone(),
            route: profile.route.clone(),
            lan_discovery: LanDiscovery2::default(),
            logical_quota: None,
            physical_quota: None,
        };
        let store = crate::send_intent::Store::new(setup, &projection).map(|validated| {
            crate::composer::AccountIntentView {
                handle: composers,
                relationship: relationship.into(),
                binding: validated.binding.clone(),
            }
        });
        let runtime = ScopedRuntime {
            client,
            targets: setup.record.contexts.each_ref().map(|c| ContextRef3 {
                relationship: relationship.into(),
                context: c.clone(),
            }),
            captured_peer: None,
        };
        let mut this = Self {
            runtime,
            recovery: Recovery::account(store),
        };
        this.recovery.refresh(&mut this.runtime);
        Ok(this)
    }
    pub fn request(
        &mut self,
        slot: u8,
        request: [u8; 16],
        operation: RequestOperation,
    ) -> RequestResult {
        self.recovery
            .request(&mut self.runtime, slot, request, operation)
    }
    pub fn refresh(&mut self) {
        self.recovery.refresh(&mut self.runtime);
    }

    pub fn refresh_for_display(&mut self) {
        self.recovery.refresh_for_display(&mut self.runtime);
    }
    pub fn request_captured(
        &mut self,
        slot: u8,
        request: [u8; 16],
        operation: RequestOperation,
        capture: Option<crate::composer::Capture>,
    ) -> RequestResult {
        self.recovery
            .request_captured(&mut self.runtime, slot, request, operation, capture)
    }
    pub fn resume_captured(
        &mut self,
        slot: u8,
        request: [u8; 16],
        text: Zeroizing<String>,
        capture: Option<crate::composer::Capture>,
    ) -> RequestResult {
        self.recovery
            .resume_captured(&mut self.runtime, slot, request, text, capture)
    }
    pub fn resume_original(
        &mut self,
        slot: u8,
        request: [u8; 16],
        text: Zeroizing<String>,
    ) -> RequestResult {
        self.recovery.resume(&mut self.runtime, slot, request, text)
    }
    pub fn projection(&self) -> Projection {
        self.recovery.projection()
    }
}
