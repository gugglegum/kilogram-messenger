use super::*;
fn binding(n: u8) -> Binding {
    Binding {
        account: [1; 32],
        incarnation: [2; 32],
        context: ContextRef {
            relationship: [n; 32],
            context: [n + 1; 32],
        },
        peer_account: [n + 2; 32],
        peer_device: [n + 3; 32],
        peer_certificate: [n + 4; 32],
    }
}
fn ready() -> Result<(Ui, decision::Ingress)> {
    let (ui, ingress) = Ui::channel(true);
    ui.prompts.selection.choices(BTreeMap::from([
        ("B".into(), binding(10)),
        ("C".into(), binding(30)),
        ("1".into(), binding(10)),
        ("2".into(), binding(11)),
    ]))?;
    let change = ui
        .prompts
        .selection
        .begin("/chat B")?
        .context("Initial selection")?;
    ui.prompts.selection.publish(&change, |_| true)?;
    Ok((ui, ingress))
}

#[test]
fn four_cards_show_both_generations_with_a_bounded_selection_list() -> Result<()> {
    let (ui, _) = Ui::channel(true);
    let mut choices = BTreeMap::new();
    for card in 0..4_u8 {
        for lane in 0..4_u8 {
            let mut choice = binding(10 + 4 * card + lane);
            choice.context.relationship = [50 + card; 32];
            choices.insert(format!("{card}/{lane}"), choice);
        }
    }
    ui.prompts.selection.choices(choices.clone())?;
    assert_eq!(ui.prompts.selection.try_listed()?.len(), 16);
    choices.insert("overflow".into(), binding(70));
    assert!(ui.prompts.selection.choices(choices).is_err());
    assert_eq!(ui.prompts.selection.try_listed()?.len(), 16);
    Ok(())
}

#[test]
fn a_default_cannot_replace_an_explicitly_chosen_previous_context() -> Result<()> {
    let (ui, _) = ready()?;
    let primary = binding(10);
    let mut previous = primary.clone();
    previous.context.context = [21; 32];
    let selection = &ui.prompts.selection;
    selection.choices(BTreeMap::from([
        ("B".into(), primary), ("B/прежняя".into(), previous.clone()),
    ]))?;
    let choices = selection.listed();
    let previous_choice = choices.iter().find(|choice| choice.binding == previous).context("Previous choice")?;
    let default_choice = choices.iter().find(|choice| choice.label == "B").context("Default choice")?;
    let selected = selection.begin_choice(previous_choice, || {})?;
    assert!(selection.begin_default_choice(default_choice, || {})?.is_none());
    assert_eq!(selection.publish(&selected, |_| true)?.binding, previous);
    assert!(selection.begin_default_choice(default_choice, || {})?.is_none());
    Ok(())
}
#[test]
fn multi_contact_legacy_selector_uses_ingress_displayed_pair_not_a_later_selection()->Result<()> {
    let (ui,ingress)=Ui::channel(true);
    let b=binding(10);let mut b2=b.clone();b2.context.context=[12;32];
    let choices=BTreeMap::from([("B".into(),b.clone()),("B/2".into(),b2.clone()),("C".into(),binding(30))]);
    ui.prompts.selection.choices(choices.clone())?;
    let change=ui.prompts.selection.begin("/chat B")?.unwrap();ui.prompts.selection.publish(&change,|_|true)?;
    ui.prompts.selection.choices(choices)?;
    assert_eq!(ui.prompts.selection.capture().unwrap().binding,b);
    ingress.line("/use 2".into())?;ingress.line("not yet selected".into())?;
    let select=ui.input.lock().unwrap().recv()?;
    let following=ui.input.lock().unwrap().recv()?;assert!(following.target.is_none());
    ui.prompts.selection.publish(select.selection.as_ref().unwrap(),|_|true)?;
    assert_eq!(ui.prompts.selection.capture().unwrap().binding,b2);
    ingress.line("/chat C".into())?;ingress.line("/use 1".into())?;
    let c=ui.input.lock().unwrap().recv()?;let no_prior=ui.input.lock().unwrap().recv()?;
    ui.prompts.selection.publish(c.selection.as_ref().unwrap(),|_|true).ok();
    assert!(ui.prompts.selection.publish(no_prior.selection.as_ref().unwrap(),|_|true).is_err());
    Ok(())
}
#[test]
fn multi_contact_ingress_selection_binds_old_and_leaves_following_text_unsent() -> Result<()> {
    let (ui, ingress) = ready()?;
    ingress.line("for B".into())?;
    ingress.line("/chat C".into())?;
    ingress.line("unbound".into())?;
    let input = ui.input.lock().unwrap();
    let old = input.recv()?;
    assert_eq!(old.target.as_ref().map(|t| &t.binding), Some(&binding(10)));
    let command = input.recv()?;
    assert!(command.target.is_none());
    ui.prompts
        .selection
        .publish(command.selection.as_ref().unwrap(), |_| true)?;
    let following = input.recv()?;
    assert!(following.target.is_none());
    assert_eq!(old.target.as_ref().map(|t| &t.binding), Some(&binding(10)));
    assert_eq!(
        ui.prompts.selection.capture().as_ref().map(|t| &t.binding),
        Some(&binding(30))
    );
    Ok(())
}
#[test]
fn multi_contact_initial_decisions_bind_displayed_command_subject_and_generation() -> Result<()> {
    let (ui, ingress) = ready()?;
    ingress.line("/accept".into())?;
    let early = ui.input.lock().unwrap().recv()?;
    ui.prompts
        .publish_confirmation("/accept", "B/credential/proposal-X", || true)?;
    assert!(
        ui.prompts
            .apply_confirmation(
                &early,
                "/accept",
                "B/credential/proposal-X",
                &ui.stop,
                || Ok(())
            )
            .is_err()
    );
    ingress.line("/accept".into())?;
    let x = ui.input.lock().unwrap().recv()?;
    ui.prompts.clear();
    ui.prompts
        .publish_confirmation("/accept", "C/credential/proposal-Y", || true)?;
    let mut mutations = 0;
    assert!(
        ui.prompts
            .apply_confirmation(&x, "/accept", "C/credential/proposal-Y", &ui.stop, || {
                mutations += 1;
                Ok(())
            })
            .is_err()
    );
    // ABA and read-only input do not resurrect a consumed/replaced prompt.
    ui.prompts.clear();
    ui.prompts
        .publish_confirmation("/accept", "B/credential/proposal-X", || true)?;
    ingress.line("/status".into())?;
    ingress.line("/help".into())?;
    assert!(
        ui.prompts
            .apply_confirmation(&x, "/accept", "B/credential/proposal-X", &ui.stop, || {
                mutations += 1;
                Ok(())
            })
            .is_err()
    );
    ingress.line("/accept".into())?;
    let fresh = ui.input.lock().unwrap().recv()?;
    ui.prompts.apply_confirmation(
        &fresh,
        "/accept",
        "B/credential/proposal-X",
        &ui.stop,
        || {
            mutations += 1;
            Ok(())
        },
    )?;
    assert_eq!(mutations, 1);
    assert!(
        ui.prompts
            .apply_confirmation(
                &fresh,
                "/accept",
                "B/credential/proposal-X",
                &ui.stop,
                || Ok(())
            )
            .is_err()
    );
    Ok(())
}
#[test]
fn multi_contact_selection_during_prompt_output_cannot_publish_stale_confirmation() -> Result<()> {
    let (ui, ingress) = ready()?;
    let prompts = ui.prompts.clone();
    let (entered, visible) = mpsc::sync_channel(1);
    let (release, wait) = mpsc::sync_channel(1);
    let publishing = std::thread::spawn(move || {
        prompts.publish_confirmation("/accept", "B/subject", || {
            entered.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(2)).is_ok()
        })
    });
    visible.recv_timeout(Duration::from_secs(2))?;
    let before = ui.prompts.revoked.load(Ordering::Acquire);
    let producer = ingress.clone();
    let selecting = std::thread::spawn(move || producer.line("/chat C".into()));
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while ui.prompts.revoked.load(Ordering::Acquire) == before {
        ensure!(
            std::time::Instant::now() < deadline,
            "Prompt revocation not reached"
        );
        std::thread::yield_now();
    }
    release.send(())?;
    assert!(!publishing.join().unwrap()?);
    selecting.join().unwrap()?;
    ingress.line("/accept".into())?;
    let input = ui.input.lock().unwrap();
    let _selection = input.recv()?;
    let stale = input.recv()?;
    assert!(
        ui.prompts
            .apply_confirmation(&stale, "/accept", "B/subject", &ui.stop, || Ok(()))
            .is_err()
    );
    Ok(())
}
#[test]
fn multi_contact_ingress_full_queue_single_stdin_never_retargets_following_text() -> Result<()> {
    let (ui, ingress) = ready()?;
    for _ in 0..16 {
        ingress.line("old B".into())?;
    }
    // EXACT production single-reader loop. It must consume both already typed
    // lines without waiting for the dispatcher to make room/publish C.
    let (done, completed) = mpsc::sync_channel(1);
    let producer = ingress.clone();
    let reader = std::thread::spawn(move || {
        producer.read_lines(&mut std::io::Cursor::new(
            b"/chat C\nfollowing typed text\n",
        ));
        let _ = done.send(());
    });
    completed.recv_timeout(Duration::from_secs(2))?;
    reader.join().unwrap();
    assert!(ui.prompts.selection.capture().is_none());
    let queue = ui.input.lock().unwrap();
    for _ in 0..16 {
        let old = queue.recv()?;
        assert_eq!(old.text, "old B");
        assert_eq!(old.target.as_ref().map(|t| &t.binding), Some(&binding(10)));
    }
    assert!(matches!(queue.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert!(ui.stop.load(Ordering::Acquire));
    Ok(())
}
#[test]
fn multi_contact_ingress_failed_lookup_rapid_switches_and_aba_do_not_restore_target() -> Result<()>
{
    let (ui, ingress) = ready()?;
    ingress.line("/chat absent".into())?;
    ingress.line("unsent".into())?;
    let input = ui.input.lock().unwrap();
    let bad = input.recv()?;
    assert!(
        ui.prompts
            .selection
            .publish(bad.selection.as_ref().unwrap(), |_| true)
            .is_err()
    );
    assert!(input.recv()?.target.is_none());
    assert!(ui.prompts.selection.capture().is_none());
    ingress.line("/chat C".into())?;
    ingress.line("/chat B".into())?;
    let first = input.recv()?;
    let latest = input.recv()?;
    assert!(
        ui.prompts
            .selection
            .publish(first.selection.as_ref().unwrap(), |_| true)
            .is_err()
    );
    ui.prompts
        .selection
        .publish(latest.selection.as_ref().unwrap(), |_| true)?;
    assert!(
        ui.prompts
            .selection
            .publish(first.selection.as_ref().unwrap(), |_| true)
            .is_err()
    );
    assert_eq!(
        ui.prompts.selection.capture().as_ref().map(|t| &t.binding),
        Some(&binding(10))
    );
    ingress.close();
    assert!(ui.prompts.selection.capture().is_none());
    assert!(
        ui.prompts
            .selection
            .publish(latest.selection.as_ref().unwrap(), |_| true)
            .is_err()
    );
    Ok(())
}
#[test]
fn multi_contact_ingress_legacy_selection_and_output_failure_keep_following_unsent() -> Result<()> {
    let (ui, ingress) = ready()?;
    ingress.line("/use 2".into())?;
    ingress.line("following".into())?;
    let input = ui.input.lock().unwrap();
    let item = input.recv()?;
    assert!(
        ui.prompts
            .selection
            .publish(item.selection.as_ref().unwrap(), |_| false)
            .is_err()
    );
    assert!(input.recv()?.target.is_none());
    assert!(ui.prompts.selection.capture().is_none());
    Ok(())
}

#[test]
fn multi_contact_ingress_reopen_and_changed_choices_refuse_old_callbacks() -> Result<()> {
    let (ui, ingress) = ready()?;
    ingress.line("/chat C".into())?;
    let old = ui
        .input
        .lock()
        .unwrap()
        .recv()?
        .selection
        .context("Old selection")?;
    let (new, new_ingress) = ready()?;
    new_ingress.line("/chat C".into())?;
    let current = new
        .input
        .lock()
        .unwrap()
        .recv()?
        .selection
        .context("Current selection")?;
    assert!(new.prompts.selection.publish(&old, |_| true).is_err());
    new.prompts.selection.publish(&current, |_| true)?;
    ingress.line("/chat B".into())?;
    let captured = ui
        .input
        .lock()
        .unwrap()
        .recv()?
        .selection
        .context("Captured selection")?;
    ui.prompts
        .selection
        .choices(BTreeMap::from([("B".into(), binding(50))]))?;
    assert!(ui.prompts.selection.publish(&captured, |_| true).is_err());
    assert!(ui.prompts.selection.capture().is_none());
    Ok(())
}

#[test]
fn multi_contact_ingress_new_barrier_during_prior_output_cannot_restore_old_target() -> Result<()> {
    let (ui, ingress) = ready()?;
    ingress.line("/chat C".into())?;
    let old = ui
        .input
        .lock()
        .unwrap()
        .recv()?
        .selection
        .context("Old selection")?;
    let old_generation = old.generation;
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let (release, release_rx) = mpsc::sync_channel(1);
    let prompts = ui.prompts.clone();
    let publishing = std::thread::spawn(move || {
        prompts.selection.publish(&old, |_| {
            entered_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(2)).is_ok()
        })
    });
    entered_rx.recv_timeout(Duration::from_secs(2))?;
    let producer = ingress.clone();
    let newer = std::thread::spawn(move || producer.line("/chat B".into()));
    let before = std::time::Instant::now();
    while ui.prompts.selection.barrier.load(Ordering::Acquire) == old_generation {
        ensure!(
            before.elapsed() < Duration::from_secs(2),
            "New ingress barrier not observed"
        );
        std::thread::yield_now();
    }
    ingress.line("must stay unsent".into())?;
    release.send(())?;
    assert!(publishing.join().unwrap().is_err());
    newer.join().unwrap()?;
    let input = ui.input.lock().unwrap();
    let mut selected = None;
    let mut unsent = None;
    for _ in 0..2 {
        let item = input.recv_timeout(Duration::from_secs(2))?;
        if item.selection.is_some() {
            selected = item.selection
        } else {
            unsent = Some(item);
        }
    }
    ui.prompts
        .selection
        .publish(&selected.context("New selection")?, |_| true)?;
    assert!(unsent.context("Unsent text")?.target.is_none());
    Ok(())
}

#[test]
fn multi_contact_ingress_queue_closure_stops_instead_of_restoring_target() -> Result<()> {
    let (ui, ingress) = ready()?;
    for _ in 0..16 {
        ingress.line("queued B".into())?;
    }
    let producer = ingress.clone();
    let blocked = std::thread::spawn(move || producer.line("/chat C".into()));
    blocked.join().unwrap()?;
    let before = std::time::Instant::now();
    while ui.prompts.selection.capture().is_some() {
        ensure!(
            before.elapsed() < Duration::from_secs(2),
            "Queue barrier not reached"
        );
        std::thread::yield_now();
    }
    let (_, replacement) = mpsc::channel();
    drop(std::mem::replace(
        &mut *ui.input.lock().unwrap(),
        replacement,
    ));
    assert!(ingress.line("after queue closure".into()).is_err());
    assert!(ui.stop.load(Ordering::Acquire));
    assert!(ui.prompts.selection.capture().is_none());
    assert!(ingress.line("late text".into()).is_err());
    Ok(())
}
