//! Bounded device-approved renewal transaction. It grants no messaging capability.
use crate::{artifact, consent};
use anyhow::{Result, ensure};
use kilogram_identity::{DeviceId, DeviceIdentity};
use kilogram_protocol::ordered_dialog_v2::{self as wire, a, b, u};
use serde::{Deserialize, Serialize};

pub const CAP: usize = 48 * 1024;
const DOMAIN: &[u8] = b"kilogram:peer-consent-renewal-approval:v1\0";
const DECLINE: &[u8] = b"kilogram:peer-consent-renewal-decline:v1\0";
type Ids = [String; 2];
pub fn public_payload(raw: &str) -> Result<Vec<u8>> {
    artifact::unhex(raw, 16 * 1024)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Body {
    pub version: u8,
    pub id: String,
    pub invitation: String,
    pub contexts: Ids,
    /// Canonical role order: account, authorized device, certificate reference.
    pub peers: [[String; 3]; 2],
    pub proposed_bodies: Ids,
    pub not_before: u64,
    pub expires: u64,
}
fn id(s: &str) -> Result<[u8; 32]> {
    artifact::canonical_id(s)?;
    Ok(artifact::unhex(s, 32)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("Renewal ID"))?)
}
pub fn peers(p: &[wire::RootVerifiedCredential; 2]) -> [[String; 3]; 2] {
    p.each_ref().map(|p| {
        [
            artifact::hex(p.certificate().account_id().as_bytes()),
            artifact::hex(p.certificate().device_id().as_bytes()),
            artifact::hex(&p.cert_ref()),
        ]
    })
}
pub fn consent_body(
    c: [u8; 32],
    p: &[wire::RootVerifiedCredential; 2],
    nb: u64,
    end: u64,
) -> wire::Value {
    a([
        u(2),
        b(c),
        b(p[0].cert_ref()),
        b(p[1].cert_ref()),
        u(1),
        u(2),
        wire::Origin::Fresh.value(),
        u(1),
        u(nb),
        u(end),
    ])
}
fn body_hash(value: &wire::Value) -> Result<String> {
    Ok(artifact::hex(&wire::hash(
        b"kg:peer-renewal:consent-body/v1\0",
        &wire::encode(value, 4096)?,
    )))
}
impl Body {
    pub fn new(
        invitation: String,
        contexts: Ids,
        p: &[wire::RootVerifiedCredential; 2],
        nb: u64,
        ttl: u64,
    ) -> Result<Self> {
        let expires = nb
            .checked_add(ttl)
            .ok_or_else(|| anyhow::anyhow!("Renewal interval"))?;
        let hashes = [
            body_hash(&consent_body(id(&contexts[0])?, p, nb, expires))?,
            body_hash(&consent_body(id(&contexts[1])?, p, nb, expires))?,
        ];
        let out = Self {
            version: 1,
            id: artifact::id()?,
            invitation,
            contexts,
            peers: peers(p),
            proposed_bodies: hashes,
            not_before: nb,
            expires,
        };
        out.validate()?;
        Ok(out)
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(self.version == 1, "Renewal version");
        for value in std::iter::once(&self.id)
            .chain(std::iter::once(&self.invitation))
            .chain(self.contexts.iter())
            .chain(self.proposed_bodies.iter())
            .chain(self.peers.iter().flatten())
        {
            id(value)?;
        }
        ensure!(
            self.contexts[0] != self.contexts[1]
                && self.peers[0][0] != self.peers[1][0]
                && self.peers[0][1] < self.peers[1][1],
            "Renewal distinct canonical peers/contexts"
        );
        ensure!(
            self.expires > self.not_before && self.expires - self.not_before <= consent::TTL,
            "Renewal interval"
        );
        Ok(())
    }
    pub fn canonical(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let ids = |v: &Ids| -> Result<wire::Value> { Ok(a([b(id(&v[0])?), b(id(&v[1])?)])) };
        let person = |p: &[String; 3]| -> Result<wire::Value> {
            Ok(a([b(id(&p[0])?), b(id(&p[1])?), b(id(&p[2])?)]))
        };
        Ok(wire::encode(
            &a([
                b(DOMAIN),
                u(1),
                b(id(&self.id)?),
                b(id(&self.invitation)?),
                ids(&self.contexts)?,
                a([person(&self.peers[0])?, person(&self.peers[1])?]),
                ids(&self.proposed_bodies)?,
                u(self.not_before),
                u(self.expires),
            ]),
            4096,
        )?)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    /// Exact local CAS predecessors at this device's explicit approval.
    pub previous: Ids,
    pub signature: String,
}
fn decision_bytes(body: &Body, role: usize, previous: &Ids, decline: bool) -> Result<Vec<u8>> {
    Ok(wire::encode(
        &a([
            b(if decline { DECLINE } else { DOMAIN }),
            b(body.canonical()?),
            u(role as u64),
            a([b(id(&previous[0])?), b(id(&previous[1])?)]),
        ]),
        8192,
    )?)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Packet {
    pub body: Body,
    pub approvals: [Option<Decision>; 2],
    #[serde(default)]
    pub declines: [Option<Decision>; 2],
    pub proposals: Option<Ids>,
    pub finals: Option<Ids>,
}
impl Packet {
    pub fn draft(body: Body) -> Self {
        Self {
            body,
            approvals: [None, None],
            declines: [None, None],
            proposals: None,
            finals: None,
        }
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let raw = serde_json::to_vec(self)?;
        ensure!(raw.len() <= CAP, "Renewal packet cap");
        Ok(raw)
    }
    pub fn decode(raw: &[u8]) -> Result<Self> {
        ensure!(raw.len() <= CAP, "Renewal packet cap");
        let out: Self = serde_json::from_slice(raw)?;
        out.validate()?;
        Ok(out)
    }
    pub fn validate(&self) -> Result<()> {
        self.body.validate()?;
        for (role, decision) in self.approvals.iter().enumerate() {
            if let Some(decision) = decision {
                ensure!(decision.signature.len() == 128, "Renewal signature cap");
                DeviceId::from_bytes(id(&self.body.peers[role][1])?).verify(
                    &decision_bytes(&self.body, role, &decision.previous, false)?,
                    &artifact::unhex(&decision.signature, 64)?,
                )?;
            }
        }
        for (role, decision) in self.declines.iter().enumerate() {
            if let Some(decision) = decision {
                ensure!(
                    self.approvals[role].is_none() && decision.signature.len() == 128,
                    "Approval cannot be replaced by decline"
                );
                DeviceId::from_bytes(id(&self.body.peers[role][1])?).verify(
                    &decision_bytes(&self.body, role, &decision.previous, true)?,
                    &artifact::unhex(&decision.signature, 64)?,
                )?;
            }
        }
        for raw in self.proposals.iter().chain(self.finals.iter()).flatten() {
            ensure!(raw.len() <= 32 * 1024, "Renewal slot payload cap");
            let _ = artifact::unhex(raw, 16 * 1024)?;
        }
        ensure!(serde_json::to_vec(self)?.len() <= CAP, "Renewal packet cap");
        Ok(())
    }
    pub fn approve(&mut self, signing: &DeviceIdentity, previous: Ids) -> Result<()> {
        let role = self
            .body
            .peers
            .iter()
            .position(|p| p[1] == artifact::hex(signing.device_id().as_bytes()))
            .ok_or_else(|| anyhow::anyhow!("Renewal signer outside pair"))?;
        ensure!(
            self.declines[role].is_none(),
            "Previously declined proposal requires a new transaction"
        );
        let decision = Decision {
            signature: artifact::hex(
                &signing.sign(&decision_bytes(&self.body, role, &previous, false)?),
            ),
            previous,
        };
        ensure!(
            self.approvals[role]
                .as_ref()
                .is_none_or(|old| old == &decision),
            "Renewal approval conflict"
        );
        self.approvals[role] = Some(decision);
        self.validate()
    }
    pub fn reject(&mut self, signing: &DeviceIdentity, previous: Ids) -> Result<()> {
        let role = self
            .body
            .peers
            .iter()
            .position(|p| p[1] == artifact::hex(signing.device_id().as_bytes()))
            .ok_or_else(|| anyhow::anyhow!("Decline signer outside pair"))?;
        ensure!(
            self.approvals[role].is_none(),
            "Persisted approval is not revocation"
        );
        let decision = Decision {
            signature: artifact::hex(
                &signing.sign(&decision_bytes(&self.body, role, &previous, true)?),
            ),
            previous,
        };
        ensure!(
            self.declines[role]
                .as_ref()
                .is_none_or(|old| old == &decision),
            "Renewal decline conflict"
        );
        self.declines[role] = Some(decision);
        self.validate()
    }
    pub fn complete(&self) -> bool {
        self.approvals.iter().all(Option::is_some)
            && self.declines.iter().all(Option::is_none)
            && self.finals.is_some()
    }
    pub fn verify(&self, p: &[wire::RootVerifiedCredential; 2], wall: Option<u64>) -> Result<()> {
        self.validate()?;
        ensure!(
            self.body.peers == peers(p),
            "Renewal exact peer/certificate bindings"
        );
        if let Some(wall) = wall {
            consent::valid_interval(self.body.not_before, self.body.expires, wall)?;
        }
        for slot in 0..2 {
            let c = id(&self.body.contexts[slot])?;
            let expected = consent_body(c, p, self.body.not_before, self.body.expires);
            ensure!(
                self.body.proposed_bodies[slot] == body_hash(&expected)?,
                "Renewal proposed body hash"
            );
            if let Some(proposals) = &self.proposals {
                let raw = artifact::unhex(&proposals[slot], 16 * 1024)?;
                let proposal = wire::verify_fresh_proposal2(&raw, c, p, self.body.not_before)?;
                ensure!(proposal.fields(7)?[4] == expected, "Renewal proposal body");
            }
            if let Some(finals) = &self.finals {
                let raw = artifact::unhex(&finals[slot], 16 * 1024)?;
                let value = wire::decode(&raw, 16 * 1024)?;
                let f = value.fields(6)?;
                ensure!(
                    f[0].uint()? == 2 && f[1].fixed::<32>()? == c,
                    "Renewal final context"
                );
                for role in 0..2 {
                    ensure!(
                        wire::ParsedCredentialBundle::parse(f[2 + role].bytes()?)?
                            .verify_root()?
                            .cert_ref()
                            == p[role].cert_ref(),
                        "Renewal final certificate"
                    );
                }
                wire::verify_membership(c, p, f[4].bytes()?)?;
                let parsed = wire::ParsedConsent2::parse(f[5].bytes()?)?;
                parsed.verify(p)?;
                let signed = wire::decode(f[5].bytes()?, 4096)?;
                ensure!(signed.fields(3)?[0] == expected, "Renewal final body");
                let proposals = self
                    .proposals
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("Renewal final without proposal"))?;
                let proposal =
                    wire::decode(&artifact::unhex(&proposals[slot], 16 * 1024)?, 16 * 1024)?;
                let pf = proposal.fields(7)?;
                ensure!(
                    f[4] == pf[3] && signed.fields(3)?[1] == pf[5],
                    "Renewal exact proposal lineage"
                );
            }
        }
        Ok(())
    }
    pub fn references(&self) -> Result<Ids> {
        let finals = self
            .finals
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Renewal finals incomplete"))?;
        let parse = |raw: &str| -> Result<String> {
            let v = wire::decode(&artifact::unhex(raw, 16 * 1024)?, 16 * 1024)?;
            Ok(artifact::hex(
                &wire::ParsedConsent2::parse(v.fields(6)?[5].bytes()?)?.reference(),
            ))
        };
        Ok([parse(&finals[0])?, parse(&finals[1])?])
    }
    /// Exact-byte idempotent union, never overwrite a signed leg or transaction.
    pub fn merge(&mut self, other: &Self) -> Result<bool> {
        self.validate()?;
        other.validate()?;
        ensure!(self.body == other.body, "Renewal transaction conflict");
        fn leg<T: Clone + PartialEq>(old: &mut Option<T>, new: &Option<T>) -> Result<bool> {
            if let Some(new) = new {
                if let Some(old) = old {
                    ensure!(old == new, "Renewal changed signed leg");
                } else {
                    *old = Some(new.clone());
                    return Ok(true);
                }
            }
            Ok(false)
        }
        let mut next = self.clone();
        let mut changed = false;
        for i in 0..2 {
            changed |= leg(&mut next.approvals[i], &other.approvals[i])?;
        }
        for i in 0..2 {
            changed |= leg(&mut next.declines[i], &other.declines[i])?;
        }
        changed |= leg(&mut next.proposals, &other.proposals)?;
        changed |= leg(&mut next.finals, &other.finals)?;
        next.validate()?;
        *self = next;
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn continuity_approval_binds_every_transaction_field_and_device() -> Result<()> {
        let mut keys = [DeviceIdentity::generate()?, DeviceIdentity::generate()?];
        keys.sort_by_key(|k| *k.device_id().as_bytes());
        let body = Body {
            version: 1,
            id: "01".repeat(32),
            invitation: "02".repeat(32),
            contexts: ["03".repeat(32), "04".repeat(32)],
            peers: [
                [
                    "05".repeat(32),
                    artifact::hex(keys[0].device_id().as_bytes()),
                    "06".repeat(32),
                ],
                [
                    "07".repeat(32),
                    artifact::hex(keys[1].device_id().as_bytes()),
                    "08".repeat(32),
                ],
            ],
            proposed_bodies: ["0b".repeat(32), "0c".repeat(32)],
            not_before: 100,
            expires: 200,
        };
        let mut p = Packet::draft(body);
        p.approve(&keys[0], ["09".repeat(32), "0a".repeat(32)])?;
        p.approve(&keys[1], ["19".repeat(32), "1a".repeat(32)])?;
        p.validate()?;
        for field in 0..8 {
            let mut q = p.clone();
            match field {
                0 => q.body.id = "11".repeat(32),
                1 => q.body.invitation = "12".repeat(32),
                2 => q.body.contexts[0] = "13".repeat(32),
                3 => {
                    q.approvals[0]
                        .as_mut()
                        .ok_or_else(|| anyhow::anyhow!("Approval"))?
                        .previous[1] = "14".repeat(32)
                }
                4 => q.body.proposed_bodies[0] = "15".repeat(32),
                5 => q.body.not_before += 1,
                6 => q.body.expires += 1,
                _ => q.body.peers[0][2] = "16".repeat(32),
            }
            assert!(q.validate().is_err());
        }
        let mut q = p.clone();
        q.approvals.swap(0, 1);
        assert!(q.validate().is_err());
        assert!(
            p.approve(
                &DeviceIdentity::generate()?,
                ["09".repeat(32), "0a".repeat(32)]
            )
            .is_err()
        );
        let raw = p.encode()?;
        assert_eq!(Packet::decode(&raw)?, p);
        assert!(!p.merge(&Packet::decode(&raw)?)?);
        assert!(Packet::decode(&vec![0; CAP + 1]).is_err());
        Ok(())
    }
    #[test]
    fn continuity_decline_is_separate_signed_decision_and_cannot_authorize() -> Result<()> {
        let mut keys = [DeviceIdentity::generate()?, DeviceIdentity::generate()?];
        keys.sort_by_key(|k| *k.device_id().as_bytes());
        let body = Body {
            version: 1,
            id: "21".repeat(32),
            invitation: "22".repeat(32),
            contexts: ["23".repeat(32), "24".repeat(32)],
            peers: [
                [
                    "25".repeat(32),
                    artifact::hex(keys[0].device_id().as_bytes()),
                    "26".repeat(32),
                ],
                [
                    "27".repeat(32),
                    artifact::hex(keys[1].device_id().as_bytes()),
                    "28".repeat(32),
                ],
            ],
            proposed_bodies: ["2b".repeat(32), "2c".repeat(32)],
            not_before: 100,
            expires: 200,
        };
        let mut p = Packet::draft(body);
        let previous = ["29".repeat(32), "2a".repeat(32)];
        p.approve(&keys[0], previous.clone())?;
        p.reject(&keys[1], previous.clone())?;
        p.validate()?;
        assert!(!p.complete());
        assert!(p.approve(&keys[1], previous.clone()).is_err());
        assert!(p.reject(&keys[0], previous).is_err());
        let mut crossed = p.clone();
        crossed.approvals[1] = crossed.declines[1].take();
        assert!(crossed.validate().is_err());
        let mut changed = p.clone();
        changed.body.id = "31".repeat(32);
        assert!(changed.validate().is_err());
        Ok(())
    }
}
