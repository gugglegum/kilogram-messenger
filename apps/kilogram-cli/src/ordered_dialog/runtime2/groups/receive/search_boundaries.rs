use super::*;
use crate::ordered_dialog::runtime2::account::fixture_search_open;
use crate::ordered_dialog::runtime2::search::{SearchPage, SearchProgress};
use db::reading::{Change as ReadingChange, Mark, Point, Target};
use kilogram_bootstrap_contract::{ACCOUNT_BOOTSTRAP_MODE, AccountBootstrapPublic};
use kilogram_runtime_ipc::{
    account3::Profile3Document,
    ordered2::{ProfileRoute2, ProfileRoutePolicy2},
};

struct Author {
    member: Member,
    owner: Owner2,
    mls: WorkingMls,
    leaf: Signed<group::Leaf>,
    sequence: u32,
    previous: Option<Id>,
}

impl Author {
    fn new(member: Member, owner: Owner2, mls: WorkingMls, leaf: Signed<group::Leaf>) -> Self {
        Self {
            member,
            owner,
            mls,
            leaf,
            sequence: 0,
            previous: None,
        }
    }

    fn text(&mut self, body: &str, parents: Vec<Id>) -> Result<(Id, Packet)> {
        let group = self.leaf.data.group;
        let head = record(&self.owner, group)?.head;
        self.sequence += 1;
        let mut request = [0; 16];
        request[..4].copy_from_slice(&self.sequence.to_be_bytes());
        let event = Signed::new(
            &self.member.device,
            group::EVENT,
            group::Event {
                group,
                head,
                member: self.leaf.data.id,
                request,
                sequence: self.sequence,
                previous: self.previous,
                parents: group::Limited::new(parents)?,
                text: body.into(),
            },
            group::MAX_APPLICATION,
        )?;
        let event_id = group::event_id(&event)?;
        self.previous = Some(event_id);
        let ciphertext = group::Limited::new(self.mls.encrypt(&self.leaf, &event)?)?;
        let packet = self.owner.group_packet(
            group,
            head,
            [0; 32],
            Payload::Text {
                event: event_id,
                ciphertext,
            },
        )?;
        Ok((event_id, packet))
    }
}

struct Room {
    _dir: tempfile::TempDir,
    id: Id,
    head: Head,
    a: Author,
    b: Author,
    reader: Owner2,
    document: Profile3Document,
}

impl Room {
    fn new() -> Result<Self> {
        let dir = disposable()?;
        let home = dir.path();
        let (a, b, c) = (
            Member::new(home, "a-root", 21)?,
            Member::new(home, "b-root", 22)?,
            Member::new(home, "c-root", 23)?,
        );
        let (pa, pb, pc) = (
            peer(&a.credential()?),
            peer(&b.credential()?),
            peer(&c.credential()?),
        );
        let id = [77; 32];
        let (aw, bw, cw) = (
            WorkingMls::empty(id),
            WorkingMls::empty(id),
            WorkingMls::empty(id),
        );
        let al = aw.create_leaf(&a.device, pa, [1; 32], [0; 32])?;
        let bl = bw.create_leaf(&b.device, pb, [2; 32], [12; 32])?;
        let cl = cw.create_leaf(&c.device, pc, [3; 32], [13; 32])?;
        aw.create(&al)?;
        let (parent, _, welcome) = aw.add(&al, &bl, &bw.key_package(&bl)?)?;
        let previous_roster = group::Roster::new(vec![al.clone(), bl.clone()])?;
        bw.welcome(&welcome, pa, &bl, parent, &previous_roster)?;
        let (head, commit, welcome) = aw.add(&al, &cl, &cw.key_package(&cl)?)?;
        let roster = group::Roster::new(vec![al.clone(), bl.clone(), cl.clone()])?;
        bw.advance(
            pa,
            &group::Transition {
                group: id,
                parent,
                head,
                previous_roster,
                roster: roster.clone(),
                commit: group::Limited::new(commit)?,
                change: group::Change::Add {
                    invitation: cl.data.invitation,
                    member: cl.data.id,
                },
            },
        )?;
        cw.welcome(&welcome, pa, &cl, head, &roster)?;
        let genesis = Signed::new(
            &a.device,
            group::GENESIS,
            group::Genesis {
                group: id,
                title: "Search boundaries".into(),
                creator: pa,
            },
            1024,
        )?;
        let (mut owner_a, mut owner_b, mut reader) = (
            a.owner(&home.join("a"), true)?,
            b.owner(&home.join("b"), true)?,
            c.owner(&home.join("c"), true)?,
        );
        install(
            &mut owner_a,
            &genesis,
            head,
            al.clone(),
            roster.clone(),
            &aw,
        )?;
        install(
            &mut owner_b,
            &genesis,
            head,
            bl.clone(),
            roster.clone(),
            &bw,
        )?;
        revision_layout(&mut reader)?;
        reading_room_layout(&mut reader)?;
        install(&mut reader, &genesis, head, cl, roster, &cw)?;
        let public = home.join("c-public");
        let document = Profile3Document {
            version: 3,
            profile_mode: ACCOUNT_BOOTSTRAP_MODE.into(),
            home: home.to_owned(),
            public: AccountBootstrapPublic {
                account_id: c.certificate.account_id(),
                device_id: c.device.device_id(),
                claim: hex(&c.claim),
                workspace_dir: home.join("fixture"),
                account_root_dir: home.join("c-root"),
                state_dir: home.join("c"),
                credential_file: public.join("credential.bin"),
                certificate_file: public.join("device.cert"),
                authority_file: public.join("authority.snapshot"),
                device_list_file: public.join("devices.snapshot"),
                receipt_file: public.join("ready.json"),
                root_key_protection: c.root.key_protection().as_str().into(),
            },
            ipc_file: home.join("account-connection/ipc.json"),
            locator_directory: home.join("account-connection/locators"),
            route: ProfileRoute2 {
                policy: ProfileRoutePolicy2::DirectOnly,
                bind: None,
                relay: None,
                lan_peer_ipv4: None,
            },
        };
        Ok(Self {
            _dir: dir,
            id,
            head,
            a: Author::new(a, owner_a, aw, al),
            b: Author::new(b, owner_b, bw, bl),
            reader,
            document,
        })
    }

    fn receive(&mut self, packet: Packet, from_b: bool, event: Id) -> Result<()> {
        let sender = if from_b {
            &self.b.member
        } else {
            &self.a.member
        };
        let receipt = self
            .reader
            .group_ingest_from(peer(&sender.credential()?), packet)?
            .context("Authenticated group receipt")?;
        ensure!(matches!(
            receipt.data.payload,
            Payload::Receipt {
                delivery: Delivery::Stored,
                ..
            }
        ));
        ensure!(
            self.reader
                .repository
                .group_event(self.id, event)?
                .is_some_and(|row| !row.waiting)
        );
        Ok(())
    }

    fn begin(&mut self, query: &str) -> Result<SearchPage> {
        Ok(serde_json::from_value(
            self.reader.search_begin(Target::Room(self.id), query)?,
        )?)
    }

    fn advance(&mut self, page: &SearchPage, next: bool) -> Result<SearchPage> {
        let step = page.step + 1;
        let response = self.reader.search_step(&page.token, step, next)?;
        ensure!(response == self.reader.search_step(&page.token, step, next)?);
        Ok(serde_json::from_value(response)?)
    }
}

#[test]
fn local_search_review_real_room_boundaries() -> Result<()> {
    let mut room = Room::new()?;
    let mut originals = Vec::new();
    for index in 1..=260 {
        let body = if index == 259 {
            "late exact match"
        } else {
            "ordinary original"
        };
        let (event, packet) = room.a.text(body, vec![])?;
        room.receive(packet, false, event)?;
        originals.push(event);
    }
    let mut page = room.begin("exact match")?;
    ensure!(page.total == 260 && page.scanned == 0);
    while page.progress == SearchProgress::Scanning {
        page = room.advance(&page, false)?;
        ensure!(page.total == 260 && page.page == 1 && page.hits.is_empty());
    }
    ensure!(
        page.progress == SearchProgress::Continue
            && page.scanned == 256
            && page.matches == 0
            && !page.coverage_limited
    );
    println!(
        "LOCAL_SEARCH_RAW_LIMIT total={} scanned={} before_hits=0 continue=true exact_step_replay=true",
        page.total, page.scanned
    );
    page = room.advance(&page, true)?;
    ensure!(
        page.progress == SearchProgress::Complete
            && page.scanned == 260
            && page.total == 260
            && page.page == 2
            && page.matches == 1
    );
    ensure!(page.hits.len() == 1 && page.hits[0].event == hex(&originals[258]));
    let open = |room: &mut Room, page: &SearchPage, event, binding| {
        fixture_search_open(&mut room.reader, &room.document, page, event, binding)
    };
    let target = Target::Room(room.id);
    let summary = reading_room_summary(&room.reader, room.id)?;
    let hit = originals[258];
    let binding = summary.binding;
    ensure!(
        open(&mut room, &page, hit, binding + 1)
            .unwrap_err()
            .to_string()
            == "Позиция результата недоступна"
    );
    let view = open(&mut room, &page, hit, binding)?;
    ensure!(
        view["rows"]
            .as_array()
            .context("opened history")?
            .iter()
            .any(|row| row["id"] == hex(&hit))
    );
    let exact: Point = serde_json::from_value(view["search_point"].clone())?;
    ensure!(exact.event() == hit && reading_room_summary(&room.reader, room.id)? == summary);
    let operation = db::AccountOperation::Reading(Mark {
        target,
        binding,
        change: ReadingChange::Park {
            expected: summary.anchor_revision,
            point: exact,
        },
    });
    let generation = room.reader.repository.generation();
    room.reader
        .repository
        .account_commit(generation, [92; 32], operation, &mut || Ok(()))?;
    ensure!(reading_room_summary(&room.reader, room.id)?.anchor == Some(exact));

    let old_begin = room.begin("original")?;
    let first_step = room.advance(&old_begin, false)?;
    ensure!(first_step.scanned == 4 && first_step.hits.len() == 4);
    // Another author's first event is independent. The delayed packet can be
    // committed under the same Head at a Position already passed by the scan.
    let b_first = room.b.text("original earlier arrival", vec![])?;
    room.receive(b_first.1, true, b_first.0)?;
    let stored = record(&room.reader, room.id)?;
    ensure!(stored.head == room.head && stored.events.len() == 261);
    let inserted = stored
        .events
        .iter()
        .position(|pos| pos.event == b_first.0)
        .context("late position")?;
    ensure!(inserted < 4);
    let mut scan = first_step.clone();
    let mut scanned_originals = Vec::new();
    loop {
        ensure!(scan.total == 260);
        match scan.progress {
            SearchProgress::Scanning => scan = room.advance(&scan, false)?,
            SearchProgress::Continue => {
                scanned_originals.extend(scan.hits.iter().map(|hit| hit.event.clone()));
                scan = room.advance(&scan, true)?;
            }
            SearchProgress::Complete => {
                scanned_originals.extend(scan.hits.into_iter().map(|hit| hit.event));
                ensure!(scan.scanned == 260 && scan.matches == 259);
                break;
            }
            SearchProgress::Unavailable => {
                anyhow::bail!("Captured room positions became unreadable")
            }
        }
    }
    ensure!(
        scanned_originals
            .into_iter()
            .eq(originals.iter().filter(|id| **id != hit).map(|id| hex(id)))
    );
    let parked = reading_room_summary(&room.reader, room.id)?;
    ensure!(parked.anchor == Some(exact));

    let current_begin = room.begin("earlier arrival")?;
    let current = room.advance(&current_begin, false)?;
    ensure!(
        current.total == 261
            && current.scanned == 4
            && current.matches == 1
            && current.hits[0].event == hex(&b_first.0)
    );
    let fresh = open(&mut room, &current, b_first.0, binding)?;
    crate::peer_chat::desktop::assert_delayed_search_replies(
        target,
        binding,
        (old_begin, first_step),
        (current_begin, current),
        b_first.0,
        fresh,
    )?;
    println!(
        "LOCAL_SEARCH_LATE_POSITION head={} late={} at={inserted} exact_later={} fixed_total=260 exact_ordered_hits=259 fresh_total=261 fresh_first_capture=true",
        hex(&room.head.id),
        hex(&b_first.0),
        hex(&hit)
    );

    // Persist an intentionally incomplete projection in the disposable Vault.
    // The signed and encrypted original exists at the author but was withheld.
    let (missing, _withheld) = room.b.text("withheld row", vec![originals[3]])?;
    let position = Position {
        epoch: room.head.epoch,
        height: 5,
        event: missing,
    };
    let mut control = Change::edit(record(&room.reader, room.id)?)?;
    let index = control
        .apply
        .record
        .events
        .binary_search(&position)
        .unwrap_err();
    ensure!((4..8).contains(&index));
    control.apply.record.events.insert(index, position)?;
    room.reader.save_group(control)?;
    ensure!(
        room.reader
            .repository
            .group_event(room.id, missing)?
            .is_none()
    );
    room.reader.recover()?;
    let page = room.begin("earlier arrival")?;
    let page = room.advance(&page, false)?;
    ensure!(page.scanned == 4 && page.matches == 1 && page.hits[0].event == hex(&b_first.0));
    let partial = room.advance(&page, false)?;
    ensure!(
        partial.progress == SearchProgress::Unavailable
            && partial.scanned == 4
            && partial.total == 262
    );
    ensure!(
        partial.matches == 1 && partial.hits.len() == 1 && partial.hits[0].event == hex(&b_first.0)
    );
    ensure!(
        room.reader
            .search_step(&partial.token, partial.step + 1, false)
            .is_err()
    );
    ensure!(open(&mut room, &partial, b_first.0, binding + 1).is_err());
    let shown = open(&mut room, &partial, b_first.0, binding)?;
    ensure!(serde_json::from_value::<Point>(shown["search_point"].clone())?.event() == b_first.0);
    ensure!(reading_room_summary(&room.reader, room.id)? == parked);
    println!(
        "LOCAL_SEARCH_UNAVAILABLE withheld={} at={} scanned={} total={} retained={} repeat=true wrong_binding_refused=true anchor_unchanged=true reopen=true",
        hex(&missing),
        index,
        partial.scanned,
        partial.total,
        hex(&b_first.0)
    );
    Ok(())
}

#[test]
fn conversation_files_sparse_signed_room_with_fixed_position_order() -> Result<()> {
    use crate::ordered_dialog::runtime2::conversation_files::{
        Action, Begin, Card, CopyState, Page, Progress, Step, Work,
    };
    use db::attachment_store::{AttachmentStore, ImportSource};
    use kilogram_protocol::group_files_v1::{self as file, GroupFileBinding, GroupFileScope};

    let mut room = Room::new()?;
    assert!(room.reader.repository.group_files_ready());
    for index in 0..257 {
        let (event, packet) = room.a.text(&format!("Earlier text {index}"), Vec::new())?;
        room.receive(packet, false, event)?;
    }
    let bound_record = record(&room.reader, room.id)?;
    let (scope, _) = GroupFileScope::from_roster(room.head, &room.a.leaf, &bound_record.roster)?;
    let source = room._dir.path().join("SAME.dat");
    std::fs::write(&source, b"immutable repeated content")?;
    let writer_home = room._dir.path().join("browser-source");
    std::fs::create_dir(&writer_home)?;
    let writer = AttachmentStore::under_profile(&writer_home)?;
    let mut originals = Vec::new();
    for number in [23_u8, 24] {
        let object = [number; 32];
        let attachment = [number + 10; 32];
        writer.reserve_object(object)?;
        let descriptor = writer.import(
            object,
            GroupFileBinding::new(attachment, scope, std::fs::metadata(&source)?.len())?,
            ImportSource::open(&source)?,
            || false,
        )?;
        room.a.sequence += 1;
        let signed = file::FileEvent {
            scope,
            request: [number; 16],
            sequence: room.a.sequence,
            previous: room.a.previous,
            parents: Default::default(),
            descriptor: descriptor.digest()?,
        }
        .sign(&room.a.member.device)?;
        let event = file::event_id(&signed)?;
        room.a.previous = Some(event);
        let ciphertext = group::Limited::new(room.a.mls.encrypt_file(
            &room.a.leaf,
            &signed,
            &descriptor,
        )?)?;
        let packet = room.a.owner.group_packet(
            room.id,
            room.head,
            [0; 32],
            Payload::File { event, ciphertext },
        )?;
        room.receive(packet, false, event)?;
        originals.push(hex(&event));
    }
    let instance = [44; 32];
    let begin = Begin {
        target: Target::Room(room.id),
        number: 10,
        selection: 2,
        query: "same.DAT".into(),
    };
    let mut page: Page = serde_json::from_value(room.reader.conversation_files(
        instance,
        Work::Begin {
            request: begin.clone(),
            instance,
        },
    )?)?;
    assert_eq!(page.total, 259);
    let advance = |owner: &mut Owner2, page: &Page, next, retry| -> Result<Page> {
        Ok(serde_json::from_value(owner.conversation_files(
            instance,
            Work::Step {
                request: Step {
                    cursor: page.cursor.clone(),
                    sequence: page.sequence + 1,
                    advance: next,
                    retry,
                },
            },
        )?)?)
    };
    page = advance(&mut room.reader, &page, false, false)?;
    let (earlier, packet) = room
        .b
        .text("Late arrival at an earlier position", Vec::new())?;
    room.receive(packet, true, earlier)?;
    assert!(
        record(&room.reader, room.id)?
            .events
            .iter()
            .position(|row| row.event == earlier)
            .context("Earlier position")?
            < 4
    );
    room.reader.conversation_files_faults(true, false);
    let stopped = advance(&mut room.reader, &page, false, false)?;
    assert_eq!(
        (stopped.scanned, stopped.progress),
        (4, Progress::Unavailable)
    );
    room.reader.conversation_files_faults(false, false);
    assert_eq!(advance(&mut room.reader, &page, false, false)?, stopped);
    page = advance(&mut room.reader, &stopped, false, true)?;
    while page.progress == Progress::Scanning {
        page = advance(&mut room.reader, &page, false, false)?;
    }
    assert!(page.changed && !page.partial);
    assert_eq!(
        (page.scanned, page.progress, page.rows.len()),
        (256, Progress::Continue, 0)
    );
    let final_page = advance(&mut room.reader, &page, true, false)?;
    assert_eq!(
        (final_page.scanned, final_page.total, final_page.progress),
        (259, 259, Progress::Complete)
    );
    assert_eq!(
        final_page
            .rows
            .iter()
            .map(|row| row.event.clone())
            .collect::<Vec<_>>(),
        originals
    );
    assert!(final_page.rows.iter().all(|row| row.name == "SAME.dat"));
    let reference = final_page.rows[0].reference();
    let binding = reading_room_summary(&room.reader, room.id)?.binding;
    let open = |reading| Work::Open {
        cursor: final_page.cursor.clone(),
        original: reference.clone(),
        reading,
        refresh: false,
        export: None,
    };
    room.reader.conversation_files_faults(false, true);
    let unavailable: Card = serde_json::from_value(
        room.reader
            .conversation_files(instance, open(Some(binding)))?,
    )?;
    assert_eq!(unavailable.copy, CopyState::Unavailable);
    assert_eq!(
        unavailable.message.map(|point| hex(&point.event())),
        Some(originals[0].clone())
    );
    let before = room.reader.repository.generation();
    assert!(
        room.reader
            .conversation_files(
                instance,
                Work::Action {
                    cursor: final_page.cursor.clone(),
                    original: reference.clone(),
                    shown: CopyState::Missing { downloadable: true },
                    action: Action::Download { paused: false },
                }
            )
            .is_err()
    );
    assert_eq!(room.reader.repository.generation(), before);
    room.reader.conversation_files_faults(false, false);
    let fresh: Page = serde_json::from_value(room.reader.conversation_files(
        instance,
        Work::Begin {
            request: Begin {
                number: 11,
                ..begin
            },
            instance,
        },
    )?)?;
    assert_eq!(fresh.total, 260);
    room.reader.conversation_files(
        instance,
        Work::Cancel {
            cursor: final_page.cursor,
        },
    )?;
    assert_eq!(advance(&mut room.reader, &fresh, false, false)?.scanned, 4);
    room.reader
        .conversation_files
        .expire(std::time::Instant::now() + std::time::Duration::from_secs(121));
    assert!(advance(&mut room.reader, &fresh, false, false).is_err());
    // Capacity fixture: fill the residual protected position catalogue only.
    // These intentionally absent rows are not qualified as accepted originals.
    let mut full = Change::edit(record(&room.reader, room.id)?)?;
    while full.apply.record.events.len() < store::HISTORY_LIMIT {
        let offset = full.apply.record.events.len();
        let mut event = [123; 32];
        event[..8].copy_from_slice(&(offset as u64).to_be_bytes());
        full.apply.record.events.insert(
            offset,
            Position {
                epoch: room.head.epoch,
                height: 8192 + offset as u32,
                event,
            },
        )?;
    }
    room.reader.save_group(full)?;
    let capacity: Page = serde_json::from_value(room.reader.conversation_files(
        instance,
        Work::Begin {
            request: Begin {
                target: Target::Room(room.id),
                number: 12,
                selection: 2,
                query: "same.dat".into(),
            },
            instance,
        },
    )?)?;
    assert_eq!(capacity.total, store::HISTORY_LIMIT as u64);
    assert_eq!(
        advance(&mut room.reader, &capacity, false, false)?.scanned,
        4
    );
    println!(
        "CONVERSATION_FILES_SPARSE scanned=256 late={earlier:?} originals={originals:?} fixed=259 fresh=260"
    );
    Ok(())
}
