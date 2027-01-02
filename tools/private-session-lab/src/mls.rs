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

fn member(
    name: &str,
    suite: Ciphersuite,
) -> Result<(Provider, SignatureKeyPair, CredentialWithKey)> {
    let provider = Provider::default();
    let signer = SignatureKeyPair::new(suite.signature_algorithm())?;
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
        let (a, sa, ca) = member("alice", SUITE)?;
        let (b, sb, cb) = member("bob", SUITE)?;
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
        accept(b, &body, a.group.own_leaf_index(), plain)?;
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

// Exercise real Welcome, membership change and message delivery. Sizes are
// serialized MLS objects; no transport, long-term identity or database included.
fn accept(member: &mut Member, bytes: &[u8], expected: LeafNodeIndex, plain: &[u8]) -> Result<()> {
    let msg = MlsMessageIn::tls_deserialize_exact(bytes)?.try_into_protocol_message()?;
    let result = member.group.process_message(&member.provider, msg)?;
    ensure!(result.sender() == &Sender::Member(expected));
    let ProcessedMessageContent::ApplicationMessage(payload) = result.into_content() else {
        bail!("expected application message")
    };
    ensure!(payload.into_bytes() == plain);
    Ok(())
}

pub(super) fn groups() -> Result<()> {
    use Ciphersuite::*;
    for (name, suite) in [
        ("classic", SUITE),
        ("hybrid", MLS_128_MLKEM768X25519_AES256GCM_SHA384_Ed25519),
        (
            "hybrid-pq-sign",
            MLS_128_MLKEM768X25519_CHACHA20POLY1305_SHA384_MLDSA44,
        ),
    ] {
        for n in [3, 16, 64] {
            one_group(name, suite, n).with_context(|| format!("{name}, {n} members"))?;
        }
    }
    Ok(())
}

fn one_group(name: &str, suite: Ciphersuite, n: usize) -> Result<()> {
    let caps = Capabilities::new(None, Some(&[suite]), None, None, None);
    let config = MlsGroupCreateConfig::builder()
        .ciphersuite(suite)
        .capabilities(caps.clone())
        .use_ratchet_tree_extension(true)
        .build();
    let (a, sa, ca) = member("creator", suite)?;
    let mut group = MlsGroup::new(&a, &sa, &config, ca)?;
    let mut peers = vec![];
    let mut packages = vec![];
    for idx in 1..n {
        let (p, s, c) = member(&format!("member-{idx}"), suite)?;
        let package = KeyPackage::builder()
            .leaf_node_capabilities(caps.clone())
            .build(suite, &p, &s, c)?;
        packages.push(package.key_package().clone());
        peers.push((p, s));
    }
    let package_bytes = packages[0].tls_serialize_detached()?.len();
    let (commit, welcome, _) = group.add_members(&a, &sa, &packages)?;
    group.merge_pending_commit(&a)?;
    let welcome = welcome.tls_serialize_detached()?;
    let mut joined = vec![];
    for (provider, signer) in peers {
        let MlsMessageBodyIn::Welcome(w) = MlsMessageIn::tls_deserialize_exact(&welcome)?.extract()
        else {
            bail!("expected welcome")
        };
        let g =
            StagedWelcome::new_from_welcome(&provider, &MlsGroupJoinConfig::default(), w, None)?
                .into_group(&provider)?;
        ensure!(
            g.ciphersuite() == suite
                && g.members().count() == n
                && g.epoch_authenticator().as_slice() == group.epoch_authenticator().as_slice()
        );
        joined.push(Member {
            group: g,
            provider,
            signer,
        });
    }
    let text = [42u8; 17];
    let body = group
        .create_message(&a, &sa, &text)?
        .tls_serialize_detached()?;
    for user in &mut joined {
        accept(user, &body, group.own_leaf_index(), &text)?;
    }
    let target = joined
        .last()
        .context("missing target")?
        .group
        .own_leaf_index();
    let (removal, _, _) = group.remove_members(&a, &sa, &[target])?;
    group.merge_pending_commit(&a)?;
    ensure!(group.members().count() == n - 1);
    let removal = removal.tls_serialize_detached()?;
    let next = group
        .create_message(&a, &sa, &text)?
        .tls_serialize_detached()?;
    for user in &mut joined {
        let removed = user.group.own_leaf_index() == target;
        let msg = MlsMessageIn::tls_deserialize_exact(&removal)?.try_into_protocol_message()?;
        let result = user.group.process_message(&user.provider, msg)?;
        let ProcessedMessageContent::StagedCommitMessage(c) = result.into_content() else {
            bail!("expected removal")
        };
        ensure!(c.self_removed() == removed);
        user.group.merge_staged_commit(&user.provider, *c)?;
        ensure!(user.group.is_active() != removed);
        if removed {
            let msg = MlsMessageIn::tls_deserialize_exact(&next)?.try_into_protocol_message()?;
            ensure!(user.group.process_message(&user.provider, msg).is_err());
        } else {
            ensure!(
                user.group.epoch_authenticator().as_slice()
                    == group.epoch_authenticator().as_slice()
            );
            accept(user, &next, group.own_leaf_index(), &text)?;
        }
    }
    println!(
        "{}",
        serde_json::json!({"suite":name,"id":suite as u16,"members":n,"key_package":package_bytes,"add":commit.tls_serialize_detached()?.len(),"welcome":welcome.len(),"message":body.len(),"remove":removal.len(),"next":next.len()})
    );
    Ok(())
}
