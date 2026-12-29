//! File offers travel inside normal Olm messages. Fetches use the very same
//! authenticated route as text. Never follow a remote path or launch a file.
use super::*;
use std::io::{Read, Write};

pub const FILE_LIMIT: usize = 512 * 1024 * 1024;
const INLINE: usize = 16 * 1024 * 1024;
use sqlcipher::PART;
const WINDOW: usize = 4;
const MARK: &str = "\n\u{1f}kg-file-1 ";

struct Offer {
    name: String,
    len: usize,
    token: Id,
    digest: Id,
}

pub fn attachment_label(text: &str) -> Option<(String, usize)> {
    Offer::parse(text).ok().map(|o| (o.name, o.len))
}

pub(crate) fn attachment(text: &str) -> Option<Id> {
    Offer::parse(text).ok().map(|o| o.token)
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
    let base = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    ensure!(
        !matches!(
            base.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) && !["COM", "LPT"]
            .iter()
            .any(|p| base
                .strip_prefix(p)
                .is_some_and(|s| s.chars().count() == 1 && "0123456789¹²³".contains(s))),
        "device name"
    );
    Ok(())
}

pub(super) fn prepare(path: &str) -> Result<(String, Id, sqlcipher::Upload)> {
    let path = Path::new(path);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("bad filename")?;
    filename(name)?;
    let file = std::fs::File::open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && (1..=FILE_LIMIT as u64).contains(&meta.len()),
        "file size"
    );
    let len = usize::try_from(meta.len())?;
    let mut hash = blake3::Hasher::new();
    ensure!(
        std::io::copy(&mut (&file).take(meta.len() + 1), &mut hash)? == meta.len(),
        "file changed"
    );
    let digest = *hash.finalize().as_bytes();
    let mut token = [0; 32];
    getrandom::fill(&mut token).map_err(|_| anyhow::anyhow!("random unavailable"))?;
    Ok((
        format!(
            "📎 {name}{MARK}{len} {} {}",
            encode(&token),
            encode(&digest)
        ),
        token,
        sqlcipher::Upload { file, len, digest },
    ))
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
        ensure!((1..=FILE_LIMIT).contains(&len));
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

    fn read(&self, db: &WindowsProfile, id: Id, source: bool, out: &mut impl Write) -> Result<()> {
        let mut hash = blake3::Hasher::new();
        for start in (0..self.len).step_by(PART) {
            let part = db
                .file_part(id, self.token, source, (start / PART) as u32)?
                .context("missing cached part")?;
            ensure!(part.len() == (self.len - start).min(PART));
            hash.update(&part);
            out.write_all(&part)?;
        }
        ensure!(hash.finalize().as_bytes() == &self.digest, "bad file");
        Ok(())
    }
}

pub(super) struct Download {
    offer: Offer,
    received: usize,
    hash: Box<blake3::Hasher>,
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
        destination: Option<String>,
        inspect: bool,
    ) -> Result<Event> {
        let dialog = self.selected(&scope, view)?;
        let id = dialog.scope();
        let text = if !outgoing && let Some(row) = dialog.buffered(number)? {
            row.text.clone()
        } else {
            dialog.row(outgoing, number)?.0.text
        };
        let offer = Offer::parse(&text)?;
        if self.database.contains_file(id, offer.token, outgoing)? {
            if inspect {
                return Ok(Event::FileHandle {
                    scope,
                    token: encode(&offer.token),
                    name: offer.name,
                    len: offer.len,
                    outgoing,
                });
            }
            if let Some(path) = destination {
                let target = Path::new(&path);
                ensure!(target.is_absolute());
                filename(
                    target
                        .file_name()
                        .and_then(|s| s.to_str())
                        .context("invalid destination")?,
                )?;
                let mut file = std::fs::File::create_new(target)?;
                offer.read(&self.database, id, outgoing, &mut file)?;
                file.sync_all()?;
                return Ok(Event::FileSaved { scope });
            }
            ensure!(offer.len <= INLINE, "choose destination");
            let mut data = Vec::with_capacity(offer.len);
            offer.read(&self.database, id, outgoing, &mut data)?;
            return Ok(Event::FileReady {
                scope,
                name: offer.name,
                data: encode(&data),
            });
        }
        if inspect {
            return Ok(Event::Updated);
        }
        ensure!(!outgoing, "not found");
        self.database.queue_file(id, offer.token, &text)?;
        let peer = self.peers.get_mut(&id).context("no peer")?;
        peer.check_files = true;
        let received = peer
            .download
            .as_ref()
            .filter(|d| d.offer.token == offer.token)
            .map_or(0, |d| d.received);
        Ok(Event::Transfer {
            scope,
            received,
            total: offer.len,
        })
    }
}

impl Peer {
    pub(super) fn resume_file(&mut self, db: &WindowsProfile) -> Result<()> {
        if self.download.is_some() || !self.check_files {
            return Ok(());
        }
        let id = self.contact.scope;
        self.check_files = false;
        let Some((text, received)) = db.next_file(id)? else {
            return Ok(());
        };
        let offer = Offer::parse(&text)?;
        ensure!(received < offer.len && received.is_multiple_of(PART));
        let mut hash = Box::new(blake3::Hasher::new());
        for part in 0..received / PART {
            let bytes = db
                .file_part(id, offer.token, false, part as u32)?
                .context("missing checkpoint")?;
            ensure!(bytes.len() == PART);
            hash.update(&bytes);
        }
        self.download = Some(Download {
            offer,
            received,
            hash,
            failures: 0,
            after: None,
        });
        Ok(())
    }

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
        let d = self.download.as_ref()?;
        if let Some(at) = d.after
            && now < at
        {
            wake(at);
            return None;
        }
        Some((
            Flight::Fetch,
            Action::Fetch {
                token: d.offer.token,
                part: (d.received / PART) as u32,
                window: (d.offer.len - d.received).div_ceil(PART).min(WINDOW) as u8,
            },
        ))
    }

    pub(super) fn stop_download(&mut self, events: &mut Vec<Event>) {
        if self.download.take().is_some() {
            self.check_files = false;
            events.push(Event::FileFailed {
                scope: encode(&self.contact.scope),
            });
        }
    }

    pub(super) fn transfer_failure(&mut self, events: &mut Vec<Event>) {
        if let Some(d) = self.download.as_mut() {
            d.after = Some(Instant::now() + Duration::from_secs(1 << d.failures.min(6)));
            d.failures = d.failures.saturating_add(1);
            if d.failures == 4 {
                events.push(Event::FilePaused {
                    scope: encode(&self.contact.scope),
                });
            }
        }
    }

    pub(super) fn receive_part(
        &mut self,
        db: &WindowsProfile,
        bytes: Vec<u8>,
        events: &mut Vec<Event>,
    ) {
        let Some(d) = self.download.as_mut() else {
            return;
        };
        let id = self.contact.scope;
        let scope = encode(&id);
        let total = d.offer.len;
        let received = d.received + bytes.len();
        let token = d.offer.token;
        let last = received == total;
        d.hash.update(&bytes);
        if bytes.len() != (total - d.received).min(WINDOW * PART)
            || (last && d.hash.finalize().as_bytes() != &d.offer.digest)
        {
            self.stop_download(events);
            self.check_files = db.discard_file(id, token).is_ok();
            return;
        }
        if db.save_window(id, token, d.received, &bytes, last).is_err() {
            self.stop_download(events);
            return;
        }
        if last {
            self.download = None;
            self.check_files = true;
            events.push(Event::FileCached {
                scope,
                token: encode(&token),
            });
        } else {
            d.received = received;
            d.failures = 0;
            d.after = None;
            events.push(Event::Transfer {
                scope,
                received,
                total,
            });
        }
    }
}
