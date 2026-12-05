//! A private, dual-signed disclosure. A receipt records what the selected
//! peer confirmed; neither object participates in message or file authority.
use super::{Error, Id, MAX_AUTH, ParsedCredentialBundle, Result, RootVerifiedCredential, ScopedIdentityScope, ScopedPurpose, require};
use crate::groups_v1::{self as wire, Limited, Signed};
use kilogram_identity::DeviceIdentity;
use serde::{Deserialize, Serialize};

const OFFER: &[u8] = b"scoped-identity-link/v1/offer";
const RECEIPT: &[u8] = b"scoped-identity-link/v1/receipt";
pub const SCOPED_LINK_CAP: usize = 2 * MAX_AUTH + 2048;
pub const SCOPED_LINK_TTL: u64 = 24 * 60 * 60;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum DisclosedScope {
    Legacy,
    Scoped(ScopedIdentityScope),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedLinkPin {
    pub context: Id,
    pub scope: DisclosedScope,
    pub authority: Id,
    pub device: Id,
    pub credential: Id,
    pub generation: u64,
}

impl ScopedLinkPin {
    pub fn from_credential(context: Id, credential: &RootVerifiedCredential) -> Result<Self> {
        require(context != [0; 32], "link context")?;
        let scope = credential.scoped_grant().map_or(DisclosedScope::Legacy, |grant| {
            DisclosedScope::Scoped(grant.floor().scope)
        });
        if let DisclosedScope::Scoped(scope) = scope {
            require(scope.purpose == ScopedPurpose::Direct || scope.id == context, "link room context")?;
        }
        Ok(Self {
            context, scope,
            authority: *credential.certificate().account_id().as_bytes(),
            device: *credential.certificate().device_id().as_bytes(),
            credential: credential.reference(),
            generation: credential.authority().revision(),
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ScopedLinkPurpose {
    ConfirmCorrespondence,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedLinkIntent {
    pub disclosed: [ScopedLinkPin; 2],
    pub from: ScopedLinkPin,
    pub recipient: ScopedLinkPin,
    pub request: [u8; 16],
    pub purpose: ScopedLinkPurpose,
    pub expires: u64,
}

impl ScopedLinkIntent {
    fn check(&self, carrier: [&RootVerifiedCredential; 2], wall: u64) -> Result<()> {
        let context = self.from.context;
        require(self.recipient.context == context
            && self.from == ScopedLinkPin::from_credential(context, carrier[0])?
            && self.recipient == ScopedLinkPin::from_credential(context, carrier[1])?
            && self.from.device != self.recipient.device
            && self.disclosed[0].device != self.disclosed[1].device
            && self.disclosed[0].scope != self.disclosed[1].scope
            && !self.disclosed.iter().any(|pin| pin.device == self.recipient.device)
            && self.request != [0; 16] && wall < self.expires
            && self.expires - wall <= SCOPED_LINK_TTL, "private identity link binding")
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedLinkOffer {
    proofs: [Signed<ScopedLinkIntent>; 2],
    credentials: [Limited<u8, {MAX_AUTH}>; 2],
}

impl ScopedLinkOffer {
    pub fn sign(intent: ScopedLinkIntent, devices: [&DeviceIdentity; 2],
        disclosed: [&RootVerifiedCredential; 2], carrier: [&RootVerifiedCredential; 2], wall: u64,
    ) -> Result<Self> {
        for (index, device) in devices.into_iter().enumerate() {
            require(device.device_id().as_bytes() == &intent.disclosed[index].device, "link approval signer")?;
        }
        let value = Self {
            proofs: [signed(devices[0], &intent)?, signed(devices[1], &intent)?],
            credentials: [
                Limited::new(disclosed[0].raw().to_vec()).map_err(|_| Error::Invalid("first disclosure credential"))?,
                Limited::new(disclosed[1].raw().to_vec()).map_err(|_| Error::Invalid("second disclosure credential"))?,
            ],
        };
        value.verify(carrier, wall)?;
        Ok(value)
    }

    pub fn verify(&self, carrier: [&RootVerifiedCredential; 2], wall: u64) -> Result<()> {
        let intent = self.intent();
        intent.check(carrier, wall)?;
        for (index, raw) in self.credentials.iter().enumerate() {
            let credential = ParsedCredentialBundle::parse(raw)?.verify_root()?;
            let pin = intent.disclosed[index];
            require(&self.proofs[index].data == intent && ScopedLinkPin::from_credential(pin.context, &credential)? == pin,
                "disclosure credential changed")?;
            self.proofs[index]
                .verify(pin.device, OFFER, SCOPED_LINK_CAP).map_err(|_| Error::Invalid("disclosure signature"))?;
        }
        wire::encode(self, SCOPED_LINK_CAP).map_err(|_| Error::Invalid("disclosure envelope"))?;
        Ok(())
    }

    pub fn intent(&self) -> &ScopedLinkIntent { &self.proofs[0].data }

    pub fn reference(&self) -> Result<Id> {
        let raw = wire::encode(self, SCOPED_LINK_CAP).map_err(|_| Error::Invalid("disclosure envelope"))?;
        Ok(wire::digest(OFFER, &raw))
    }
}

fn signed(device: &DeviceIdentity, intent: &ScopedLinkIntent) -> Result<Signed<ScopedLinkIntent>> {
    Signed::new(device, OFFER, intent.clone(), SCOPED_LINK_CAP).map_err(|_| Error::Invalid("disclosure signature"))
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedLinkReceipt(Signed<(Id, ScopedLinkPin, [u8; 16])>);

impl ScopedLinkReceipt {
    pub fn sign(offer: &ScopedLinkOffer, device: &DeviceIdentity,
        carrier: [&RootVerifiedCredential; 2], wall: u64,
    ) -> Result<Self> {
        offer.verify(carrier, wall)?;
        let to = offer.intent().recipient;
        require(device.device_id().as_bytes() == &to.device, "disclosure receipt signer")?;
        Ok(Self(Signed::new(device, RECEIPT, (offer.reference()?, to, offer.intent().request), SCOPED_LINK_CAP)
            .map_err(|_| Error::Invalid("disclosure receipt"))?))
    }

    pub fn verify(&self, offer: &ScopedLinkOffer, carrier: [&RootVerifiedCredential; 2], wall: u64) -> Result<()> {
        offer.verify(carrier, wall)?;
        let to = offer.intent().recipient;
        require(self.0.data == (offer.reference()?, to, offer.intent().request), "disclosure receipt binding")?;
        self.0.verify(to.device, RECEIPT, SCOPED_LINK_CAP).map_err(|_| Error::Invalid("disclosure receipt signature"))
    }
}
