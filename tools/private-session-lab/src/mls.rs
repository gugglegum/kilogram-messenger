use crate::{Frame, Pair};
use anyhow::{Context, Result, bail, ensure};
use openmls::prelude::tls_codec::{Deserialize, Serialize};
use openmls::prelude::*;
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::OpenMlsRustCrypto as Provider;

const SUITE: Ciphersuite = Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519;
struct Member {
    group: MlsGroup,
    provider: Provider,
    signer: SignatureKeyPair,
}

fn member(name: &str) -> Result<(Provider, SignatureKeyPair, CredentialWithKey)> {
    let provider = Provider::default();
    let signer = SignatureKeyPair::new(SUITE.signature_algorithm())?;
    signer.store(provider.storage())?;
    let cred = CredentialWithKey {
        credential: BasicCredential::new(name.as_bytes().to_vec()).into(),
        signature_key: signer.public().into(),
    };
    Ok((provider, signer, cred))
}

pub(super) struct Mls(Member, Member);
impl Pair for Mls {
    fn prepare() -> Result<Self> {
        let (a, sa, ca) = member("alice")?;
        let (b, sb, cb) = member("bob")?;
        let config = MlsGroupCreateConfig::builder()
            .ciphersuite(SUITE)
            .use_ratchet_tree_extension(true)
            .build();
        let mut ga = MlsGroup::new(&a, &sa, &config, ca)?;
        let package = KeyPackage::builder().build(SUITE, &b, &sb, cb)?;
        let (_, welcome, _) =
            ga.add_members(&a, &sa, std::slice::from_ref(package.key_package()))?;
        ga.merge_pending_commit(&a)?;
        let bytes = welcome.tls_serialize_detached()?;
        let MlsMessageBodyIn::Welcome(welcome) =
            MlsMessageIn::tls_deserialize_exact(bytes)?.extract()
        else {
            bail!("missing welcome")
        };
        let gb =
            StagedWelcome::new_from_welcome(&b, &MlsGroupJoinConfig::default(), welcome, None)?
                .into_group(&b)?;
        ensure!(
            ga.epoch_authenticator().as_slice() == gb.epoch_authenticator().as_slice()
                && ga.members().count() == 2
        );
        Ok(Self(
            Member {
                group: ga,
                provider: a,
                signer: sa,
            },
            Member {
                group: gb,
                provider: b,
                signer: sb,
            },
        ))
    }

    fn deliver(&mut self, reverse: bool, plain: &[u8]) -> Result<Frame> {
        let (a, b) = if reverse {
            (&mut self.1, &mut self.0)
        } else {
            (&mut self.0, &mut self.1)
        };
        let body = a
            .group
            .create_message(&a.provider, &a.signer, plain)?
            .tls_serialize_detached()?;
        let msg = MlsMessageIn::tls_deserialize_exact(&body)?.try_into_protocol_message()?;
        let result = b.group.process_message(&b.provider, msg)?;
        ensure!(result.sender() == &Sender::Member(a.group.own_leaf_index()));
        let ProcessedMessageContent::ApplicationMessage(payload) = result.into_content() else {
            bail!("expected application message")
        };
        ensure!(payload.into_bytes() == plain);
        Ok(Frame {
            body,
            prekey: false,
            pq_update: 0,
        })
    }

    fn roundtrip_state(&mut self) -> Result<[usize; 2]> {
        fn reload(member: &mut Member) -> Result<usize> {
            let store = member.provider.storage();
            member.group =
                MlsGroup::load(store, member.group.group_id())?.context("missing group")?;
            let records = store
                .values
                .read()
                .map_err(|_| anyhow::anyhow!("storage poisoned"))?;
            Ok(records.iter().map(|(k, v)| k.len() + v.len()).sum())
        }
        Ok([reload(&mut self.0)?, reload(&mut self.1)?])
    }
}
