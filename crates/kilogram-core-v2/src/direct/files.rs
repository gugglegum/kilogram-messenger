//! File offers travel inside normal Olm messages. Data is pulled on demand
//! on the same authenticated QUIC connection. Only complete, verified
//! downloads enter the encrypted database. No remote paths or URLs.
use super::*;
use std::io::Read;

const LIMIT: usize = 16 * 1024 * 1024;
use sqlcipher::PART;
const MARK: &str = "\n\u{1f}kg-file-1 ";

struct Offer {
    name: String,
    len: usize,
    token: Id,
    digest: Id,
}

fn filename(name: &str) -> Result<()> {
    ensure!(
        !name.trim().is_empty()
            && name.len() <= 1024
            && !name.ends_with([' ', '.'])
            && !name.chars().any(|c| c.is_control()
                || "<>:\"/\\|?*".contains(c)
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')),
        "unsafe filename"
    );
    Ok(())
}

pub(super) fn prepare(path: &str) -> Result<(String, Id, Vec<u8>)> {
    let path = Path::new(path);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("bad filename")?;
    filename(name)?;
    let input = std::fs::File::open(path)?;
    let meta = input.metadata()?;
    ensure!(
        meta.is_file() && (1..=LIMIT as u64).contains(&meta.len()),
        "file size"
    );
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    input.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 == meta.len(), "file changed");
    let mut token = [0; 32];
    getrandom::fill(&mut token).map_err(|_| anyhow::anyhow!("random unavailable"))?;
    let offer = format!(
        "📎 {name}{MARK}{} {} {}",
        bytes.len(),
        encode(&token),
        encode(blake3::hash(&bytes).as_bytes())
    );
    Ok((offer, token, bytes))
}

impl Offer {
    fn parse(text: &str) -> Result<Self> {
        let (name, data) = text
            .strip_prefix("📎 ")
            .and_then(|s| s.split_once(MARK))
            .context("not a file")?;
        filename(name)?;
        let mut fields = data.split(' ');
        let len = fields.next().context("missing size")?.parse()?;
        ensure!((1..=LIMIT).contains(&len));
        let token = parse(fields.next().context("missing token")?)?;
        let digest = parse(fields.next().context("missing digest")?)?;
        ensure!(fields.next().is_none());
        Ok(Self {
            name: name.to_owned(),
            len,
            token,
            digest,
        })
    }

    fn verify(&self, data: &[u8]) -> Result<()> {
        ensure!(
            data.len() == self.len && blake3::hash(data).as_bytes() == &self.digest,
            "bad file"
        );
        Ok(())
    }

    fn ready(self, scope: String, data: &[u8]) -> Event {
        Event::FileReady {
            scope,
            name: self.name,
            data: encode(data),
        }
    }
}

pub(super) struct Download {
    offer: Offer,
    data: Vec<u8>,
    failures: u32,
    after: Option<Instant>,
}

impl Node {
    pub(super) fn get_file(
        &mut self,
        scope: String,
        view: u64,
        outgoing: bool,
        number: u64,
    ) -> Result<Event> {
        let dialog = self.selected(&scope, view)?;
        let id = dialog.scope();
        let offer = if !outgoing && let Some(row) = dialog.buffered(number)? {
            Offer::parse(&row.text)?
        } else {
            Offer::parse(&dialog.row(outgoing, number)?.0.text)?
        };
        if let Some(mut data) = self.database.file_part(id, offer.token, outgoing, 0)? {
            for part in 1..offer.len.div_ceil(PART) {
                data.extend(
                    self.database
                        .file_part(id, offer.token, outgoing, part as u32)?
                        .context("missing cached part")?,
                );
            }
            offer.verify(&data)?;
            return Ok(offer.ready(scope, &data));
        }
        ensure!(
            !outgoing && self.peers.values().all(|p| p.download.is_none()),
            "no file or busy"
        );
        let peer = self.peers.get_mut(&id).context("no peer")?;
        let total = offer.len;
        peer.download = Some(Download {
            offer,
            data: Vec::new(),
            failures: 0,
            after: None,
        });
        peer.prioritize_work();
        Ok(Event::Transfer {
            scope,
            received: 0,
            total,
        })
    }
}

impl Peer {
    pub(super) fn extra_work(
        &mut self,
        now: Instant,
        wake: &mut impl FnMut(Instant),
    ) -> Option<(Flight, Action)> {
        if let Some((active, at)) = self.typing.take()
            && self.routes.reachable()
            && now.saturating_duration_since(at) < Duration::from_secs(3)
        {
            return Some((Flight::Typing, Action::Typing(active)));
        }
        let download = self.download.as_ref()?;
        if let Some(at) = download.after
            && now < at
        {
            wake(at);
            return None;
        }
        Some((
            Flight::Fetch,
            Action::Fetch {
                token: download.offer.token,
                part: (download.data.len() / PART) as u32,
            },
        ))
    }

    pub(super) fn stop_download(&mut self, events: &mut Vec<Event>) {
        if self.download.take().is_some() {
            events.push(Event::FileFailed {
                scope: encode(&self.contact.scope),
            });
        }
    }

    pub(super) fn transfer_failure(&mut self, events: &mut Vec<Event>) {
        if let Some(download) = self.download.as_mut() {
            if download.failures >= 3 {
                self.stop_download(events);
            } else {
                download.after = Some(Instant::now() + Duration::from_secs(1 << download.failures));
                download.failures += 1;
            }
        }
    }

    pub(super) fn receive_part(
        &mut self,
        db: &WindowsProfile,
        bytes: Vec<u8>,
        events: &mut Vec<Event>,
    ) {
        let Some(mut download) = self.download.take() else {
            return;
        };
        let id = self.contact.scope;
        let scope = encode(&id);
        let total = download.offer.len;
        if bytes.len() == (total - download.data.len()).min(PART) {
            download.data.extend(bytes);
            let received = download.data.len();
            if received < total {
                if received.is_multiple_of(4 * PART) {
                    events.push(Event::Transfer {
                        scope,
                        received,
                        total,
                    });
                }
                download.failures = 0;
                download.after = None;
                self.download = Some(download);
                return;
            }
            if download.offer.verify(&download.data).is_ok()
                && db
                    .store_file(id, download.offer.token, &download.data)
                    .is_ok()
            {
                events.push(download.offer.ready(scope, &download.data));
                return;
            }
        }
        events.push(Event::FileFailed { scope });
    }
}
