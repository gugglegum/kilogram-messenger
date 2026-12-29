//! A ticket carries only public material. Both sides independently verify the
//! device, transport address and establishment of the same Olm session.
use super::*;
use vodozemac::{
    Curve25519PublicKey,
    olm::{Account, SessionConfig},
};

const VALID_FOR: u64 = 600;
const OFFER: &str = "kg.direct.v2.offer.2";
const PROPOSAL: &str = "kg.direct.v2.proposal.2";
const ANSWER: &str = "kg.direct.v2.answer.2";

#[derive(Serialize, Deserialize)]
struct Offer {
    route: Route,
    created: u64,
    curve: Id,
    one_time: Id,
    nonce: Id,
}
#[derive(Serialize, Deserialize)]
struct Ticket {
    offer: Offer,
    signature: Vec<u8>,
}

pub(super) struct Invitation {
    pub profile: Presentation,
    account: Account,
    hash: Id,
    expires: u64,
    returning: Option<Id>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Proposal {
    ticket: Id,
    route: Route,
    first: Vec<u8>,
    signature: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Answer {
    response: (usize, Vec<u8>),
    signature: Vec<u8>,
}

pub(super) struct Joining {
    session: Session,
    route: Route,
    challenge: Id,
    pub expires: u64,
}

pub(super) struct Review {
    pub contact: Contact,
    pub profile: Presentation,
    pub session: Session,
    pub expires: u64,
}

pub(super) fn now() -> Result<u64> {
    Ok(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs())
}

impl Review {
    fn new(
        local: DeviceId,
        remote: Route,
        session: Session,
        transcript: Id,
        expires: u64,
        profile: Presentation,
    ) -> Result<Self> {
        profile.check()?;
        let scope = Profile::generation(local, remote.device, &session)?;
        Ok(Self {
            contact: Contact {
                scope,
                remote,
                transcript,
            },
            session,
            expires,
            profile,
        })
    }

    pub fn code(&self) -> String {
        // Compare both independently displayed fingerprints over a trusted channel.
        let hex = blake3::Hash::from(self.contact.transcript).to_hex();
        hex[..24].to_owned()
    }
    pub fn event(&self) -> Event {
        Event::Compare {
            profile: self.profile.clone(),
            peer: self.contact.remote.device.to_string(),
            code: self.code(),
            expires: self.expires,
        }
    }
}

// A manual LAN callback authenticates the same signed challenge as the full
// proposal without copying the encrypted photo into the return code.
#[derive(Serialize, Deserialize)]
struct Callback {
    ticket: Id,
    route: Route,
    first_hash: Id,
    signature: Vec<u8>,
}

impl Callback {
    fn validate(&self, local: DeviceId, hash: Id) -> Result<Id> {
        ensure!(self.ticket == hash, "wrong invitation");
        self.route.check(local)?;
        let challenge = digest(&(PROPOSAL, hash, self.route, self.first_hash))?;
        self.route.device.verify(&challenge, &self.signature)?;
        Ok(challenge)
    }
}

impl Proposal {
    pub(super) fn route(&self) -> Route {
        self.route
    }
    fn callback(&self) -> Result<Callback> {
        Ok(Callback {
            ticket: self.ticket,
            route: self.route,
            first_hash: digest(&self.first)?,
            signature: self.signature.clone(),
        })
    }

    pub fn response(&self) -> Result<String> {
        Ok(encode(&postcard::to_allocvec(&self.callback()?)?))
    }
}

impl Invitation {
    /// An out-of-band response can start one return connection. It cannot
    /// consume the one-time key, approve a contact or substitute for QUIC.
    pub fn return_route(&self, local: DeviceId, text: &str) -> Result<(Route, Id)> {
        ensure!(
            self.returning.is_none() && now()? < self.expires && text.len() <= 2048,
            "invalid return code"
        );
        let p: Callback = decode(&unpack(text)?)?;
        Ok((p.route, p.validate(local, self.hash)?))
    }

    pub fn expect_return(&mut self, challenge: Id) {
        self.returning = Some(challenge);
    }

    pub fn awaiting(&self, challenge: Id) -> bool {
        self.returning == Some(challenge)
    }

    pub fn issue(local: Route, signer: &DeviceIdentity) -> Result<(Self, String)> {
        let mut account = Account::new();
        account.generate_one_time_keys(1);
        let one_time = account
            .one_time_keys()
            .into_values()
            .next()
            .context("missing one-time key")?
            .to_bytes();
        let created = now()?;
        let mut nonce = [0u8; 32];
        getrandom::fill(&mut nonce).map_err(|_| anyhow::anyhow!("random unavailable"))?;
        let offer = Offer {
            route: local,
            created,
            curve: account.curve25519_key().to_bytes(),
            one_time,
            nonce,
        };
        let hash = digest(&(OFFER, &offer))?;
        let signature = signer.sign(&hash).to_vec();
        let ticket = encode(&postcard::to_allocvec(&Ticket { offer, signature })?);
        Ok((
            Self {
                profile: Presentation::default(),
                account,
                hash,
                returning: None,
                expires: created + VALID_FOR,
            },
            ticket,
        ))
    }

    pub fn expires(&self) -> u64 {
        self.expires
    }

    pub fn receive(
        &mut self,
        signer: &DeviceIdentity,
        endpoint: Id,
        p: Proposal,
    ) -> Result<(Review, Answer)> {
        ensure!(
            p.ticket == self.hash && now()? < self.expires,
            "inactive invitation"
        );
        ensure!(p.route.endpoint == endpoint, "wrong peer connection");
        let challenge = p.callback()?.validate(signer.device_id(), self.hash)?;
        ensure!(
            self.returning.is_none_or(|expected| expected == challenge),
            "different respondent"
        );
        let OlmMessage::PreKey(first) = OlmMessage::from_parts(0, &p.first)? else {
            anyhow::bail!("missing prekey")
        };
        let mut inbound = self.account.create_inbound_session(
            SessionConfig::version_1(),
            first.identity_key(),
            &first,
        )?;
        let (proof, profile): (Id, Presentation) = decode(&inbound.plaintext)?;
        ensure!(
            proof == digest(&(PROPOSAL, self.hash, p.route))?,
            "wrong introduction"
        );
        let answer = postcard::to_allocvec(&(challenge, &self.profile))?;
        let response = inbound.session.encrypt(answer)?.to_parts();
        let transcript = digest(&(ANSWER, challenge, &response))?;
        let signature = signer.sign(&transcript).to_vec();
        Ok((
            Review::new(
                signer.device_id(),
                p.route,
                inbound.session,
                transcript,
                self.expires,
                profile,
            )?,
            Answer {
                response,
                signature,
            },
        ))
    }
}

impl Joining {
    pub(super) fn matches_reverse(&self, network: Network, c: &Connection) -> bool {
        c.remote_id().as_bytes() == &self.route.endpoint
            && transport::matches_route(network, c, self.route)
    }

    #[cfg(test)]
    pub fn begin(
        local: Route,
        signer: &DeviceIdentity,
        text: &str,
    ) -> Result<(Self, Route, Proposal)> {
        Self::introduce(local, signer, text, Presentation::default())
    }

    pub fn introduce(
        local: Route,
        signer: &DeviceIdentity,
        text: &str,
        profile: Presentation,
    ) -> Result<(Self, Route, Proposal)> {
        profile.check()?;
        ensure!(text.len() <= 1024, "oversize ticket");
        let Ticket { offer, signature } = decode::<Ticket>(&unpack(text)?)?;
        let hash = digest(&(OFFER, &offer))?;
        offer.route.check(local.device)?;
        offer.route.device.verify(&hash, &signature)?;
        let expires = offer
            .created
            .checked_add(VALID_FOR)
            .context("invalid expiry")?;
        let t = now()?;
        ensure!(
            offer.created <= t.saturating_add(30) && t < expires,
            "expired invitation"
        );
        let mut session = Account::new().create_outbound_session(
            SessionConfig::version_1(),
            Curve25519PublicKey::from_bytes(offer.curve),
            Curve25519PublicKey::from_bytes(offer.one_time),
        )?;
        let introduction = postcard::to_allocvec(&(digest(&(PROPOSAL, hash, local))?, profile))?;
        let (kind, first) = session.encrypt(introduction)?.to_parts();
        ensure!(kind == 0, "missing first prekey");
        let challenge = digest(&(PROPOSAL, hash, local, digest(&first)?))?;
        let signature = signer.sign(&challenge).to_vec();
        Ok((
            Self {
                session,
                route: offer.route,
                challenge,
                expires,
            },
            offer.route,
            Proposal {
                route: local,
                ticket: hash,
                first,
                signature,
            },
        ))
    }

    pub fn finish(mut self, local: DeviceId, answer: Answer) -> Result<Review> {
        ensure!(now()? < self.expires, "expired invitation");
        let transcript = digest(&(ANSWER, self.challenge, &answer.response))?;
        self.route.device.verify(&transcript, &answer.signature)?;
        let response = OlmMessage::from_parts(answer.response.0, &answer.response.1)?;
        let (challenge, profile): (Id, Presentation) = decode(&self.session.decrypt(&response)?)?;
        ensure!(challenge == self.challenge, "wrong response");
        Review::new(
            local,
            self.route,
            self.session,
            transcript,
            self.expires,
            profile,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(signer: &DeviceIdentity, n: u8) -> Route {
        Route {
            ip: Ipv4Addr::LOCALHOST,
            device: signer.device_id(),
            port: 31000 + u16::from(n),
            endpoint: *iroh::SecretKey::from_bytes(&[n; 32]).public().as_bytes(),
        }
    }

    #[test]
    fn direct_routes_require_explicit_private_addresses() -> Result<()> {
        let here = Ipv4Addr::new(192, 168, 0, 2);
        let there = Ipv4Addr::new(192, 168, 0, 3);
        assert!(Network::lan(here, here).is_err());
        for addr in [
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::new(192, 168, 0, 255),
            Ipv4Addr::new(203, 0, 113, 1),
        ] {
            assert!(Network::lan(here, addr).is_err());
        }
        let net = Network::lan(here, there)?;
        assert_eq!((net.bind, net.peer), (here, there));
        assert_eq!(Network::local().peer, Ipv4Addr::LOCALHOST);
        Ok(())
    }

    #[test]
    #[ignore = "integration"]
    fn direct_handshake_binds_ticket_endpoint_and_answer() -> Result<()> {
        let a = DeviceIdentity::generate()?;
        let b = DeviceIdentity::generate()?;
        let (ra, rb) = (route(&a, 1), route(&b, 2));
        let (mut invite, text) = Invitation::issue(ra, &a)?;
        invite.profile.name = "Алиса".into();
        invite.profile.about = "Проверка представления".into();
        let visible = Presentation {
            name: "Борис".into(),
            about: "Личный профиль".into(),
            avatar: String::new(),
        };
        let mut invalid = visible.clone();
        invalid.name.push('\u{202e}');
        assert!(Joining::introduce(rb, &b, &text, invalid).is_err());
        assert!(
            !unpack(&text)?
                .windows("Алиса".len())
                .any(|s| s == "Алиса".as_bytes())
        );
        assert!(Joining::begin(ra, &a, &text).is_err());
        let (join, _, proposal) = Joining::introduce(rb, &b, &text, visible.clone())?;
        let bytes = postcard::to_allocvec(&proposal)?;
        assert!(
            !bytes
                .windows(visible.name.len())
                .any(|s| s == visible.name.as_bytes())
        );
        assert!(invite.receive(&a, ra.endpoint, decode(&bytes)?).is_err());
        let mut changed: Proposal = decode(&bytes)?;
        changed.first[0] ^= 1;
        assert!(invite.receive(&a, rb.endpoint, changed).is_err());
        let mut changed: Proposal = decode(&bytes)?;
        changed.route.port += 1;
        assert!(invite.receive(&a, rb.endpoint, changed).is_err());
        let (mut other, _) = Invitation::issue(ra, &a)?;
        assert!(other.receive(&a, rb.endpoint, decode(&bytes)?).is_err());
        let (left, answer) = invite.receive(&a, rb.endpoint, proposal)?;
        let right = join.finish(rb.device, answer)?;
        assert_eq!(left.profile.name, visible.name);
        assert_eq!(right.profile.about, invite.profile.about);
        assert_eq!(
            serde_json::to_value(left.event())?["profile"]["name"],
            "Борис"
        );
        assert_eq!(
            serde_json::to_value(Event::Profile { profile: visible })?["name"],
            "Борис"
        );
        assert_eq!(left.contact.scope, right.contact.scope);
        assert_eq!(left.code(), right.code());

        let (mut invite, text) = Invitation::issue(ra, &a)?;
        let (join, _, proposal) = Joining::begin(rb, &b, &text)?;
        let (_, mut answer) = invite.receive(&a, rb.endpoint, proposal)?;
        answer.response.1[0] ^= 1;
        assert!(join.finish(rb.device, answer).is_err());
        let (mut invite, text) = Invitation::issue(ra, &a)?;
        let (_, _, p) = Joining::begin(rb, &b, &text)?;
        invite.expires = 0;
        assert!(invite.receive(&a, rb.endpoint, p).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "integration"]
    fn direct_callback_requires_exact_respondent() -> Result<()> {
        let a = DeviceIdentity::generate()?;
        let b = DeviceIdentity::generate()?;
        let (ra, rb) = (route(&a, 1), route(&b, 2));
        let (mut invite, text) = Invitation::issue(ra, &a)?;
        let (join, _, p) = Joining::introduce(
            rb,
            &b,
            &text,
            Presentation {
                name: "Участник".into(),
                about: "🌊".repeat(160),
                avatar: String::new(),
            },
        )?;
        let reply = p.response()?;
        assert!(reply.len() < 512);
        let (other, _) = Invitation::issue(ra, &a)?;
        assert!(other.return_route(ra.device, &reply).is_err());
        let (_, _, mut changed) = Joining::begin(rb, &b, &text)?;
        changed.signature[0] ^= 1;
        assert!(
            invite
                .return_route(ra.device, &changed.response()?)
                .is_err()
        );
        let (r, proof) = invite.return_route(ra.device, &reply)?;
        assert_eq!(r.endpoint, rb.endpoint);
        invite.expect_return(proof);
        assert!(invite.return_route(ra.device, &reply).is_err());
        let (_, _, fresh) = Joining::begin(rb, &b, &text)?;
        assert!(invite.receive(&a, rb.endpoint, fresh).is_err());
        let (left, answer) = invite.receive(&a, rb.endpoint, p)?;
        let right = join.finish(rb.device, answer)?;
        assert_eq!(left.code(), right.code());
        assert_eq!(left.contact.scope, right.contact.scope);
        Ok(())
    }
}
