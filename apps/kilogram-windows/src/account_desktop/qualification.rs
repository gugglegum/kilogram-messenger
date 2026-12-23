//! Opt-in disposable-window qualification. Compiled only with debug assertions.
//! It injects egui RawInput into already rendered widgets, never business calls.
//! No executable/file-update/admin commands and no recovery-secret export.
use super::*;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{BufRead, Read as _, Write},
    sync::mpsc,
    thread::JoinHandle,
};

pub(super) struct Prepared {
    directory: PathBuf,
    file_fixture_root: PathBuf,
    scope: String,
    background_position: Option<[i32; 2]>,
}
impl Prepared {
    pub fn load(
        directory: PathBuf,
        home: &std::path::Path,
        background_position: Option<[i32; 2]>,
    ) -> Result<Self> {
        ensure!(
            std::env::var("KILOGRAM_GUI_QUALIFICATION").is_ok_and(|v| v == "1"),
            "Explicit disposable qualification environment required"
        );
        let allowed = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.tmp/usable-peer-chat")
            .canonicalize()?;
        let file_fixture_root = directory.join("attachment-fixtures");
        let directory = directory.canonicalize()?;
        let relative = directory
            .strip_prefix(&allowed)
            .context("Own workspace qualification only")?;
        ensure!(
            relative
                .components()
                .next()
                .is_some_and(|p| p.as_os_str().to_string_lossy().starts_with("gui-public-")),
            "Fresh GUI-public case required"
        );
        ensure!(
            home.is_absolute() && home.file_name().is_some_and(|p| p == "profile"),
            "Explicit disposable profile required"
        );
        let parent = home.parent().context("Profile parent")?.canonicalize()?;
        ensure!(
            parent == directory,
            "Qualification directory must own the profile directly"
        );
        ensure!(
            !std::fs::symlink_metadata(&directory)?
                .file_type()
                .is_symlink(),
            "Plain case directory required"
        );
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|e| anyhow::anyhow!("Window nonce: {e}"))?;
        Ok(Self {
            directory,
            file_fixture_root,
            scope: nonce.iter().map(|b| format!("{b:02x}")).collect(),
            background_position,
        })
    }
    pub fn background_position(&self) -> Option<[i32; 2]> {
        self.background_position
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    scope: String,
    seq: u64,
    command: Command,
}
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum Command {
    Inspect,
    NarrowWorkspace,
    ReadingObservation { enabled: bool },
    Notification { command: NotificationCommand },
    Click {
        widget: String,
        id: u64,
    },
    ScrollRecoveryForm {
        widget: String,
        id: u64,
        points: i16,
    },
    ScrollGroupHistory {
        widget: String,
        id: u64,
        points: i16,
    },
    Text {
        widget: String,
        id: u64,
        text: String,
        #[serde(default)]
        replace: bool,
    },
    Enter,
    Escape,
    Watch {
        text: String,
    },
    FilePicker { export: bool, name: String },
    Screenshot,
    Close,
}
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case", deny_unknown_fields)]
pub(super) enum NotificationCommand {
    Set { foreground: bool, outcome: u8 },
    Activate,
    HoldShow { held: bool },
    HoldReply { kind: Option<kilogram_cli::peer_app::NotificationFixtureReply> },
}
#[derive(Clone)]
struct Widget {
    id: egui::Id,
    rect: egui::Rect,
    enabled: bool,
    interact_rect: egui::Rect,
    eligible_center: bool,
    clicked: bool,
    hovered: bool,
    pointer_down_on: bool,
}
#[derive(Clone)]
struct Capture {
    seq: u64,
    marker: Option<(usize, usize, egui::Color32, String)>,
    save: bool,
}
enum Output {
    Json(Value),
    Capture(Capture, Arc<egui::ColorImage>),
}
pub(super) struct Qualification {
    scope: String,
    input: mpsc::Receiver<Result<Input, String>>,
    output: Option<mpsc::SyncSender<Output>>,
    readers: Vec<JoinHandle<Result<()>>>,
    fault: Arc<AtomicBool>,
    widgets: BTreeMap<String, Widget>,
    inspect: Option<u64>,
    press_report: Option<u64>,
    watch: Option<(u64, String)>,
    pending_capture: bool,
    drawn_watch: Option<Capture>,
    last_seq: u64,
    finishing: bool,
    joined: bool,
    release: Option<(u64, String, egui::Id, egui::Pos2)>,
    background: bool,
    native_focused: Option<bool>,
    reading_observation: bool,
    file_fixture_root: PathBuf,
    file_pick: Option<(bool, PathBuf)>,
    notification: Option<NotificationCommand>,
}
impl Qualification {
    pub fn start(prepared: Prepared, ctx: egui::Context) -> Result<Self> {
        let (sender, input) = mpsc::sync_channel(16);
        let (output, receiver) = mpsc::sync_channel(32);
        let fault = Arc::new(AtomicBool::new(false));
        let directory = prepared.directory;
        let file_fixture_root = prepared.file_fixture_root;
        let scope = prepared.scope;
        let outgoing_scope = scope.clone();
        let background_position = prepared.background_position;
        let writer_fault = fault.clone();
        let writer=std::thread::Builder::new().name("gui-qualification-output".into()).spawn(move||->Result<()> {
            let result=(||->Result<()> {
                let stdout=std::io::stdout();let mut stdout=stdout.lock();
                let hello=json!({"kind":"hello","scope":outgoing_scope,"pid":std::process::id(),"real_eframe":true,"raw_input_only":true,"background":background_position.is_some(),"offscreen_position":background_position,"modeled_local_focus":background_position.is_some()});
                serde_json::to_writer(&mut stdout,&hello)?;stdout.write_all(b"\n")?;stdout.flush()?;
                let mut message_proof_saved=false;
                while let Ok(event)=receiver.recv(){
                    let value=match event {
                        Output::Json(value)=>value,
                        Output::Capture(tag,image)=>{
                            ensure!(image.size[0]<=4096 && image.size[1]<=4096,"Capture size bound");
                            let mut hash=blake3::Hasher::new();for pixel in &image.pixels{hash.update(&pixel.to_array());}
                            let witness=tag.marker.as_ref().map(|(x,y,color,event)|json!({"x":x,"y":y,"event_id":event,"expected":color.to_array(),"actual":image.pixels.get(y.saturating_mul(image.size[0]).saturating_add(*x)).map(|p|p.to_array()),"passed":image.pixels.get(y.saturating_mul(image.size[0]).saturating_add(*x))==Some(color)}));
                            let save=tag.save || tag.marker.is_some() && (!message_proof_saved || witness.as_ref().is_some_and(|w|w["passed"]!=true));
                            if tag.marker.is_some(){message_proof_saved=true;}
                            let file=if save {
                                let name=format!("capture-{}-{}.ppm",outgoing_scope,tag.seq);let mut file=std::fs::OpenOptions::new().write(true).create_new(true).open(directory.join(&name))?;
                                write!(file,"P6\n{} {}\n255\n",image.size[0],image.size[1])?;
                                let mut bytes=Vec::with_capacity(image.pixels.len()*3);for pixel in &image.pixels{bytes.extend_from_slice(&pixel.to_array()[..3]);}file.write_all(&bytes)?;file.sync_all()?;Some(name)
                            }else{None};
                            json!({"kind":"render","seq":tag.seq,"size":image.size,"rgba_blake3":hash.finalize().to_hex().to_string(),"witness":witness,"file":file,"meaning":if tag.marker.is_some(){"GPU readback after actual visible message widget; not queue/model ACK or DWM/physical-network proof"}else{"GPU readback of ordinary eframe frame; no message-delivery inference"}})
                        }
                    };
                    let encoded=serde_json::to_vec(&value)?;ensure!(encoded.len()<=512*1024,"Qualification output bound");stdout.write_all(&encoded)?;stdout.write_all(b"\n")?;stdout.flush()?;
                }Ok(())
            })();if result.is_err(){writer_fault.store(true,Ordering::Release);}result
        })?;
        let reader_fault = fault.clone();
        let reader = match std::thread::Builder::new()
            .name("gui-qualification-input".into())
            .spawn(move || -> Result<()> {
                let result = (|| -> Result<()> {
                    let stdin = std::io::stdin();
                    let mut input = stdin.lock();
                    loop {
                        let mut raw = Vec::new();
                        let count = input.by_ref().take(32769).read_until(b'\n', &mut raw)?;
                        if count == 0 {
                            return Ok(());
                        }
                        ensure!(
                            count <= 32768 && raw.last() == Some(&b'\n'),
                            "Qualification input bound"
                        );
                        let command =
                            serde_json::from_slice::<Input>(&raw).map_err(|e| e.to_string());
                        raw.zeroize();
                        sender
                            .send(command)
                            .map_err(|_| anyhow::anyhow!("Window input closed"))?;
                        ctx.request_repaint();
                    }
                })();
                if result.is_err() {
                    reader_fault.store(true, Ordering::Release);
                }
                result
            }) {
            Ok(reader) => reader,
            Err(error) => {
                drop(output);
                let cleanup = writer.join();
                ensure!(
                    matches!(cleanup, Ok(Ok(()))),
                    "Qualification writer startup cleanup"
                );
                return Err(error.into());
            }
        };
        Ok(Self {
            scope,
            input,
            output: Some(output),
            readers: vec![reader, writer],
            fault,
            widgets: BTreeMap::new(),
            inspect: None,
            press_report: None,
            watch: None,
            pending_capture: false,
            drawn_watch: None,
            last_seq: 0,
            finishing: false,
            joined: false,
            release: None,
            background: background_position.is_some(),
            native_focused: None,
            reading_observation: false,
            file_fixture_root,
            file_pick: None,
            notification: None,
        })
    }

    pub fn choose_file(&mut self, export: bool) -> Option<PathBuf> {
        let (expected, path) = self.file_pick.take()?;
        (expected == export).then_some(path)
    }

    pub fn reading_observation(&self) -> bool {
        self.background && self.native_focused == Some(false) && self.reading_observation
    }

    pub fn take_notification(&mut self) -> Option<NotificationCommand> {
        self.notification.take()
    }
    fn emit(&self, value: Value) {
        if self
            .output
            .as_ref()
            .is_none_or(|sender| sender.try_send(Output::Json(value)).is_err())
        {
            self.fault.store(true, Ordering::Release);
        }
    }
    pub fn record(&mut self, tag: impl Into<String>, response: &egui::Response) {
        self.widgets.insert(
            tag.into(),
            Widget {
                id: response.id,
                rect: response.rect,
                enabled: response.enabled(),
                interact_rect: response.interact_rect,
                eligible_center: response.interact_rect.contains(response.rect.center())
                    && response.ctx.layer_id_at(response.rect.center()) == Some(response.layer_id),
                clicked: response.clicked(),
                hovered: response.hovered(),
                pointer_down_on: response.is_pointer_button_down_on(),
            },
        );
    }
    pub fn copied(&self, link: &str) {
        self.emit(json!({"kind":"private-copied-invitation","invitation":link}));
    }
    pub fn applied(&self, batch: &HistoryBatch, selected: bool) {
        self.emit(json!({"kind":"history-applied","batch":batch.id,"context":batch.context,"background":batch.background,"selected":selected,"has_more":batch.continuation.is_some(),"problem":batch.problem,"items":batch.rows.iter().map(attachment_history_row).collect::<Vec<_>>()}));
    }
    pub fn failed(&self) -> bool {
        self.fault.load(Ordering::Acquire)
    }
    pub fn joined(&self) -> bool {
        self.joined
    }
    pub fn reject(&self, error: &str) {
        self.fault.store(true, Ordering::Release);
        self.emit(json!({"kind":"qualification-refused","error":error}));
    }
    pub fn begin(
        &mut self,
        ctx: &egui::Context,
        input: &mut egui::RawInput,
        secret_visible: bool,
    ) -> Result<()> {
        // Keep the OS observation distinct from the test-local egui focus.
        // No Windows focus/input API is invoked by this channel.
        self.native_focused = Some(input.focused);
        if self.background {
            ensure!(!input.focused, "Background native focus invariant failed");
            input.focused = true;
            input
                .viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .focused = Some(true);
            input
                .events
                .retain(|event| !matches!(event, egui::Event::WindowFocused(_)));
        }
        for event in &input.events {
            if let egui::Event::Screenshot {
                user_data, image, ..
            } = event
                && let Some(tag) = user_data
                    .data
                    .as_ref()
                    .and_then(|d| d.downcast_ref::<Capture>())
            {
                ensure!(!secret_visible, "Secret cannot be captured");
                self.pending_capture = false;
                if tag.marker.is_some() {
                    self.watch = None;
                }
                if self.output.as_ref().is_none_or(|sender| {
                    sender
                        .try_send(Output::Capture(tag.clone(), image.clone()))
                        .is_err()
                }) {
                    self.fault.store(true, Ordering::Release);
                }
            }
        }
        if self.finishing {
            return Ok(());
        }
        ensure!(!self.failed(), "Qualification IO failure");
        if let Some((seq, tag, id, pos)) = self.release.take() {
            isolate_modeled_motion(input);
            input.events.extend([
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                },
            ]);
            ensure!(
                self.widgets.get(&tag).is_some_and(|widget| widget.id == id),
                "Widget replaced during held pointer"
            );
            self.inspect = Some(seq);
            ctx.request_repaint();
            return Ok(());
        }
        let Ok(next) = self.input.try_recv() else {
            return Ok(());
        };
        let next = next.map_err(anyhow::Error::msg)?;
        ensure!(
            next.scope == self.scope
                && next.seq == self.last_seq.checked_add(1).context("Sequence exhausted")?,
            "Window scope/replay mismatch"
        );
        self.last_seq = next.seq;
        let seq = next.seq;
        match next.command {
            Command::Inspect => self.inspect = Some(seq),
            Command::Notification { command } => {
                ensure!(self.background, "Notification sink requires offscreen qualification");
                self.notification = Some(command);
                self.inspect = Some(seq);
            }
            Command::NarrowWorkspace => {
                ensure!(self.background, "Narrow workspace requires an offscreen case");
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(680.0, 520.0)));
                self.inspect = Some(seq);
            }
            Command::FilePicker { export, name } => {
                let name = std::path::Path::new(&name);
                ensure!(name.file_name() == Some(name.as_os_str()) && name.as_os_str().len() <= 240, "Fixture file name");
                let root = self.file_fixture_root.canonicalize()?;
                let expected_parent = self.file_fixture_root.parent().context("Disposable file case")?.canonicalize()?;
                ensure!(root.file_name().is_some_and(|name| name == "attachment-fixtures")
                    && root.parent() == Some(expected_parent.as_path()), "Fixture directory must be physically inside the disposable case");
                self.file_pick = Some((export, self.file_fixture_root.join(name)));
                self.inspect = Some(seq);
            }
            Command::Click { widget, id } => {
                let tag = widget;
                let widget = self.widgets.get(&tag).context("No displayed widget")?;
                ensure!(
                    widget.id.value() == id && widget.enabled,
                    "Widget changed or disabled"
                );
                let pos = widget.rect.center();
                isolate_modeled_motion(input);
                self.press_report = Some(seq);
                self.release = Some((seq, tag, widget.id, pos));
                input.events.extend([
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: Default::default(),
                    },
                ]);
            }
            Command::ScrollRecoveryForm { widget, id, points } => {
                ensure!(matches!(widget.as_str(), "scope-recovery-viewport" | "account-restore-viewport"),
                    "Scroll requires a displayed recovery form");
                let anchor = self.widgets.get(&widget).context("No displayed recovery form")?;
                ensure!(anchor.id.value() == id && anchor.eligible_center && (1..=240).contains(&points.unsigned_abs()),
                    "Recovery form scroll geometry changed or exceeded bounds");
                isolate_modeled_motion(input);
                input.events.extend([
                    egui::Event::PointerMoved(anchor.rect.center()),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0.0, f32::from(points)),
                        modifiers: Default::default(),
                    },
                ]);
                self.inspect = Some(seq);
            }
            Command::ScrollGroupHistory { widget, id, points } => {
                ensure!(
                    widget.starts_with("group-file:") || widget.starts_with("group-row:"),
                    "Scroll requires a displayed group history anchor"
                );
                let anchor = self.widgets.get(&widget).context("No displayed group history anchor")?;
                ensure!(
                    anchor.id.value() == id && anchor.eligible_center && (1..=240).contains(&points.unsigned_abs()),
                    "Group history scroll geometry changed or exceeded bounds"
                );
                isolate_modeled_motion(input);
                input.events.extend([
                    egui::Event::PointerMoved(anchor.rect.center()),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0.0, f32::from(points)),
                        modifiers: Default::default(),
                    },
                ]);
                self.inspect = Some(seq);
            }
            Command::Text { widget, id, text, replace } => {
                ensure!(text.len() <= 16383, "Text input bound");
                let secret_entry = matches!(widget.as_str(), "account-restore-words" | "account-restore-password"
                    | "account-prepare-words" | "scope-recovery-passphrase");
                ensure!(!secret_entry || (secret_visible && self.background), "Protected synthetic input requires a disposable secret screen");
                let widget = self.widgets.get(&widget).context("No displayed editor")?;
                ensure!(
                    widget.id.value() == id
                        && widget.enabled
                        && ctx.memory(|m| m.focused()) == Some(widget.id),
                    "Editor focus changed"
                );
                if replace {
                    input.events.push(egui::Event::Key {
                        key: egui::Key::A,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers { ctrl: true, command: true, ..Default::default() },
                    });
                }
                input.events.push(if secret_entry { egui::Event::Text(text) } else { egui::Event::Paste(text) });
                self.inspect = Some(seq);
            }
            Command::Enter | Command::Escape => {
                let key = if matches!(next.command, Command::Enter) {
                    egui::Key::Enter
                } else {
                    egui::Key::Escape
                };
                for pressed in [true, false] {
                    input.events.push(egui::Event::Key {
                        key,
                        physical_key: Some(key),
                        pressed,
                        repeat: false,
                        modifiers: Default::default(),
                    });
                }
                self.inspect = Some(seq);
            }
            Command::Watch { text } => {
                ensure!(
                    text.len() <= 4096 && self.watch.is_none() && !self.pending_capture,
                    "One bounded render watch"
                );
                self.watch = Some((seq, text));
                self.emit(json!({"kind":"watching","seq":seq}));
            }
            Command::ReadingObservation { enabled } => {
                ensure!(self.background && !secret_visible, "Modeled reading requires the background fixture");
                self.reading_observation = enabled;
                self.inspect = Some(seq);
            }
            Command::Screenshot => {
                ensure!(
                    !secret_visible && !self.pending_capture,
                    "Capture not admissible"
                );
                self.pending_capture = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::new(
                    Capture {
                        seq,
                        marker: None,
                        save: true,
                    },
                )));
            }
            Command::Close => {
                input
                    .viewports
                    .entry(egui::ViewportId::ROOT)
                    .or_default()
                    .events
                    .push(egui::ViewportEvent::Close);
                self.inspect = Some(seq);
            }
        }
        ctx.request_repaint();
        Ok(())
    }
    pub fn message(&mut self, ui: &egui::Ui, row: &HistoryRow, response: &egui::Response) {
        self.message_text(ui, row.attachment.as_ref().map_or_else(|| row.text.as_str(), |file| file.name.as_str()), &row.event_id, response);
    }

    pub fn message_text(&mut self, ui: &egui::Ui, body: &str, event: &str, response: &egui::Response) {
        let Some((seq, text)) = &self.watch else {
            return;
        };
        if body != text {
            return;
        }
        let rect = response.rect.intersect(ui.clip_rect());
        if !ui.clip_rect().contains_rect(response.rect)
            || rect.width() < 12.0
            || rect.height() < 10.0
        {
            return;
        }
        // The marker is drawn only when the actual message label is visible.
        // A fixed viewport position survives the one-frame-later GPU capture;
        // scrolling the message out of view removes it and makes proof FAIL.
        let viewport = ui.ctx().content_rect();
        let point = egui::pos2(viewport.right() - 8.0, viewport.top() + 8.0);
        let color =
            egui::Color32::from_rgb(35, 64 + (*seq % 128) as u8, 64 + ((*seq / 128) % 128) as u8);
        ui.ctx()
            .layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("disposable-render-witness"),
            ))
            .rect_filled(
                egui::Rect::from_center_size(point, egui::vec2(6.0, 6.0)),
                0.0,
                color,
            );
        let ppp = ui.ctx().pixels_per_point();
        let marker = (
            (point.x * ppp).round().max(0.0) as usize,
            (point.y * ppp).round().max(0.0) as usize,
            color,
            event.to_owned(),
        );
        self.drawn_watch = Some(Capture {
            seq: *seq,
            marker: Some(marker),
            save: false,
        });
    }
    pub fn snapshot(&mut self, value: Value) {
        if let Some(seq) = self.press_report.take() {
            self.emit(json!({"kind":"pointer-press","seq":seq,"scope":self.scope,"view":value.clone(),"widgets":self.widgets.iter().map(|(tag,w)|json!({"tag":tag,"id":w.id.value(),"enabled":w.enabled,"clicked":w.clicked,"hovered":w.hovered,"pointer_down_on":w.pointer_down_on,"rect":[w.rect.min.x,w.rect.min.y,w.rect.max.x,w.rect.max.y]})).collect::<Vec<_>>()}));
        }
        if let Some(seq) = self.inspect.take() {
            self.emit(json!({"kind":"frame","seq":seq,"scope":self.scope,"view":value,"widgets":self.widgets.iter().map(|(tag,w)|json!({"tag":tag,"id":w.id.value(),"enabled":w.enabled,"rect":[w.rect.min.x,w.rect.min.y,w.rect.max.x,w.rect.max.y],"interact_rect":[w.interact_rect.min.x,w.interact_rect.min.y,w.interact_rect.max.x,w.interact_rect.max.y],"eligible_center":w.eligible_center,"clicked":w.clicked,"hovered":w.hovered,"pointer_down_on":w.pointer_down_on})).collect::<Vec<_>>()}));
        }
    }
    pub fn clear_widgets(&mut self) {
        self.widgets.clear();
        self.drawn_watch = None;
    }
    pub fn end_paint(&mut self, ctx: &egui::Context) {
        if !ctx.will_discard()
            && !self.pending_capture
            && let Some(tag) = self.drawn_watch.take()
        {
            self.pending_capture = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::new(tag)));
        }
        // Glow applies viewport actions after painting and delivers readback
        // as later input. Only this finite capture keeps repainting until then.
        if self.pending_capture {
            ctx.request_repaint_after(Duration::from_millis(8));
        }
    }
    pub fn finish(
        &mut self,
        report: &CloseReport,
        draft_flush_confirmed: bool,
        draft_explicit_unsaved: bool,
        notification_cleanup_failed: bool,
    ) -> Result<bool> {
        if !self.finishing {
            self.emit(json!({"kind":"closed","clean":report.clean() && !self.failed() && !notification_cleanup_failed,"draft_flush_confirmed":draft_flush_confirmed,"draft_explicit_unsaved":draft_explicit_unsaved,"qualification_failed":self.failed(),"notification_cleanup_failed":notification_cleanup_failed,"owner_started":report.owner_started,"primary":report.primary,"cleanup":report.cleanup,"graceful":report.graceful,"forced":report.forced,"reaped":report.reaped,"eof":report.eof,"empty_owned_job":report.empty_owned_job,"worker_joined":report.worker_joined,"lease_released":report.lease_released,"helper_cleanup_confirmed":report.helper_cleanup_confirmed}));
            self.output.take();
            self.finishing = true;
        }
        if self.readers.iter().any(|reader| !reader.is_finished()) {
            return Ok(false);
        }
        if !self.joined {
            for reader in self.readers.drain(..) {
                match reader.join() {
                    Ok(Ok(())) => {}
                    _ => self.fault.store(true, Ordering::Release),
                }
            }
            self.joined = true;
        }
        ensure!(
            !self.fault.load(Ordering::Acquire),
            "Qualification IO did not close normally"
        );
        Ok(true)
    }
}

fn isolate_modeled_motion(input: &mut egui::RawInput) {
    // Only the two frames of an explicitly requested synthetic click own its
    // motion. Inspect/native frames, keys (including Escape), physical button
    // events and viewport close requests remain untouched.
    input.events.retain(|event| {
        !matches!(
            event,
            egui::Event::PointerMoved(_) | egui::Event::MouseMoved(_) | egui::Event::PointerGone
        )
    });
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in super::super) fn widget_fixture() -> Qualification {
        fixture().0
    }

    pub(in super::super) fn fixture_widget(q: &Qualification, name: &str) -> Option<(egui::Id, egui::Rect)> {
        q.widgets.get(name).map(|widget| (widget.id, widget.rect))
    }

    pub(in super::super) fn clear_fixture_widgets(q: &mut Qualification) {
        q.widgets.clear();
    }

    fn fixture() -> (Qualification, mpsc::SyncSender<Result<Input, String>>) {
        let (sender, input) = mpsc::sync_channel(16);
        let (output, _receiver) = mpsc::sync_channel(32);
        (
            Qualification {
                scope: "own-fixture".into(),
                input,
                output: Some(output),
                readers: vec![],
                fault: Arc::new(AtomicBool::new(false)),
                widgets: BTreeMap::new(),
                inspect: None,
                press_report: None,
                watch: None,
                pending_capture: false,
                drawn_watch: None,
                last_seq: 0,
                finishing: false,
                joined: false,
                release: None,
                background: false,
                native_focused: None,
                reading_observation: false,
                file_fixture_root: PathBuf::new(),
                file_pick: None,
                notification: None,
            },
            sender,
        )
    }
    fn raw(events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 720.0),
            )),
            events,
            ..Default::default()
        }
    }
    fn draw(ctx: &egui::Context, q: &mut Qualification, input: egui::RawInput) -> bool {
        let mut clicked = false;
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let response = ui.button("Create account");
                clicked = response.clicked();
                q.record("create-account", &response);
            });
        });
        clicked
    }
    #[test]
    fn desktop_background_native_options_are_opt_in_and_ordinary_builder_is_unchanged() {
        for background in [None, Some([-8192, -8192])] {
            let options = Options {
                home: PathBuf::new(),
                helpers: PathBuf::new(),
                relay: None,
                notification_mode: Default::default(),
                notification_probe_cleanup: None,
                qualification: background.map(|position| Prepared {
                    directory: PathBuf::new(),
                    file_fixture_root: PathBuf::new(),
                    scope: "builder-only-fixture".into(),
                    background_position: Some(position),
                }),
            };
            let mut native = eframe::NativeOptions::default();
            native.viewport = native
                .viewport
                .with_title("ordinary")
                .with_inner_size([900.0, 720.0]);
            let before = native.viewport.clone();
            options.configure_native(&mut native);
            if background.is_none() {
                assert_eq!(native.viewport, before);
            } else {
                assert_eq!(native.viewport.active, Some(false));
                assert_eq!(native.viewport.visible, Some(false));
                assert_eq!(native.viewport.taskbar, Some(false));
                assert_eq!(native.viewport.position, Some(egui::pos2(-8192.0, -8192.0)));
            }
        }
    }
    #[test]
    fn desktop_background_input_models_only_local_focus_and_refuses_native_focus() -> Result<()> {
        let ctx = egui::Context::default();
        let (mut q, _sender) = fixture();
        q.background = true;
        let mut input = raw(vec![egui::Event::WindowFocused(false)]);
        input.focused = false;
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .events
            .push(egui::ViewportEvent::Close);
        q.begin(&ctx, &mut input, false)?;
        assert_eq!(q.native_focused, Some(false));
        assert!(input.focused && input.viewports[&egui::ViewportId::ROOT].focused == Some(true));
        assert!(input.viewports[&egui::ViewportId::ROOT].close_requested());
        assert!(input.events.is_empty());
        let mut focused = raw(vec![]);
        focused.focused = true;
        assert!(q.begin(&ctx, &mut focused, false).is_err());
        assert_eq!(q.native_focused, Some(true));
        Ok(())
    }
    #[test]
    fn desktop_background_still_refuses_stale_scope_and_widget() -> Result<()> {
        for wrong_scope in [false, true] {
            let ctx = egui::Context::default();
            let (mut q, sender) = fixture();
            q.background = true;
            draw(&ctx, &mut q, raw(vec![]));
            let id = q.widgets["create-account"].id.value();
            sender.send(Ok(Input {
                scope: if wrong_scope {
                    "other-window".into()
                } else {
                    q.scope.clone()
                },
                seq: 1,
                command: Command::Click {
                    widget: "create-account".into(),
                    id: if wrong_scope { id } else { id ^ 1 },
                },
            }))?;
            let mut input = raw(vec![]);
            input.focused = false;
            assert!(q.begin(&ctx, &mut input, false).is_err());
            assert!(q.release.is_none() && input.events.is_empty());
        }
        Ok(())
    }
    #[test]
    fn desktop_modelled_click_owns_motion_but_keeps_native_inspect_and_escape() -> Result<()> {
        for corrected in [false, true] {
            let ctx = egui::Context::default();
            let (mut q, sender) = fixture();
            draw(&ctx, &mut q, raw(vec![]));
            draw(&ctx, &mut q, raw(vec![]));
            let id = q.widgets["create-account"].id.value();
            sender.send(Ok(Input {
                scope: q.scope.clone(),
                seq: 1,
                command: Command::Click {
                    widget: "create-account".into(),
                    id,
                },
            }))?;
            let mut press = raw(vec![]);
            q.begin(&ctx, &mut press, false)?;
            draw(&ctx, &mut q, press);
            // Exact extra motion observed in failed public07's release frame.
            let motion = egui::Event::PointerMoved(egui::pos2(543.0, 191.0));
            let escape = egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            };
            let mut release = raw(vec![motion.clone(), escape]);
            release
                .viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .events
                .push(egui::ViewportEvent::Close);
            q.begin(&ctx, &mut release, false)?;
            assert!(release.events.iter().any(|e| matches!(
                e,
                egui::Event::Key {
                    key: egui::Key::Escape,
                    ..
                }
            )));
            assert!(release.viewports[&egui::ViewportId::ROOT].close_requested());
            if !corrected {
                release.events.insert(0, motion);
            }
            let clicked = draw(&ctx, &mut q, release);
            assert_eq!(
                clicked, corrected,
                "Actual begin/widget replay; corrected={corrected}"
            );
            sender.send(Ok(Input {
                scope: q.scope.clone(),
                seq: 2,
                command: Command::Inspect,
            }))?;
            let mut native = raw(vec![egui::Event::PointerMoved(egui::pos2(543.0, 191.0))]);
            q.begin(&ctx, &mut native, false)?;
            assert!(matches!(
                native.events.as_slice(),
                [egui::Event::PointerMoved(_)]
            ));
            println!(
                "QUALIFIED_POINTER_REPLAY corrected={corrected} clicked={clicked} Escape_and_Close_retained=true native_Inspect_unchanged=true"
            );
        }
        Ok(())
    }
    #[test]
    fn desktop_modelled_pointer_still_refuses_wrong_scope_and_widget() -> Result<()> {
        for wrong_scope in [false, true] {
            let ctx = egui::Context::default();
            let (mut q, sender) = fixture();
            draw(&ctx, &mut q, raw(vec![]));
            let id = q.widgets["create-account"].id.value();
            sender.send(Ok(Input {
                scope: if wrong_scope {
                    "another-window".into()
                } else {
                    q.scope.clone()
                },
                seq: 1,
                command: Command::Click {
                    widget: "create-account".into(),
                    id: if wrong_scope { id } else { id ^ 1 },
                },
            }))?;
            let mut input = raw(vec![egui::Event::PointerMoved(egui::pos2(543.0, 191.0))]);
            assert!(q.begin(&ctx, &mut input, false).is_err());
            assert!(q.release.is_none());
            assert!(matches!(
                input.events.as_slice(),
                [egui::Event::PointerMoved(_)]
            ));
        }
        Ok(())
    }
}

impl AccountDesktopApp {
    pub(super) fn qualify_snapshot(&mut self, ctx: &egui::Context, view: &AccountView) {
        let notification = self.notification_observation();
        let Some(q) = &mut self.qualification else {
            return;
        };
        // The paint-only GPU watch does not emit a model snapshot. Build the
        // full payload only for a requested inspect or pointer-press report.
        if q.inspect.is_none() && q.press_report.is_none() {
            return;
        }
        let active = self.active.as_ref().and_then(|c| self.history.get(c));
        let history:Vec<_>=active.into_iter().flat_map(|h|h.rows.iter()).map(attachment_history_row).collect();
        let files = self.handle.as_ref().zip(self.target.as_ref()).and_then(|(handle,target)|handle.file_status(target));
        let pointer=ctx.input(|i|json!({"down":i.pointer.any_down(),"click":i.pointer.primary_clicked(),"dragging":i.pointer.is_decidedly_dragging(),"position":i.pointer.latest_pos().map(|p|[p.x,p.y]),"events":i.events.iter().filter_map(|e|match e {egui::Event::PointerMoved(p)=>Some(json!({"move":[p.x,p.y]})),egui::Event::PointerButton{pos,pressed,..}=>Some(json!({"button":[pos.x,pos.y],"pressed":pressed})),egui::Event::PointerGone=>Some(json!({"gone":true})),_=>None}).collect::<Vec<_>>()}));
        let hits =
            ctx.interaction_snapshot(|s| s.contains_pointer.iter().copied().collect::<Vec<_>>());
        let hit_details:Vec<_>=hits.into_iter().filter_map(|id|ctx.read_response(id).map(|r|json!({"id":id.value(),"rect":[r.rect.min.x,r.rect.min.y,r.rect.max.x,r.rect.max.y],"sense":format!("{:?}",r.sense),"enabled":r.enabled(),"down":r.is_pointer_button_down_on()}))).collect();
        let interaction=ctx.interaction_snapshot(|s|json!({"clicked":s.clicked.map(|id|id.value()),"dragged":s.dragged.map(|id|id.value()),"hits":hit_details}));
        let mut snapshot = json!({"frame":self.frame,"lifecycle":format!("{:?}",view.lifecycle),"native_focused":q.native_focused,"egui_focused":ctx.input(|i|i.focused),"background":q.background,"modeled_local_focus":q.background,"qualification_pointer":pointer,"qualification_interaction":interaction,"ime_pending":self.ime.waiting(),"account":view.account,"device":view.device,"owner":view.owner.as_ref().map(|o|json!({"pid":o.pid,"instance":o.instance,"incarnation":o.incarnation})),"selected":self.active,"notice":view.notice,"network_issue":view.network_issue,"problem":self.problem,"network_waiting":view.network_waiting,"control_network_ready":view.control_network_ready,
            "contacts":view.contacts.iter().map(|c|json!({"label":c.label,"relationship":c.relationship,"peer_account":c.peer_account,"approved":c.approved,"can_cancel":c.cancel.is_some(),"needs_decision":c.needs_decision,"setup_phase":c.setup.code(),"setup_status":c.setup_label(view.network_waiting),"contexts":c.conversations.iter().map(|v|json!({"context":v.choice.key(),"installed":v.installed,"history_ready":v.history_ready,"queue_ready":v.queue_ready,"permission_current":v.permission_is_current(),"permission_id":v.permission_id,"expires":v.permission_expires,"connected":v.connected,"route":v.route_label(),"unread":self.reading.qualification_count(v.choice.reading_target()).unwrap_or(0)})).collect::<Vec<_>>()})).collect::<Vec<_>>(),
            "decision":view.decision.as_ref().map(|d|json!({"generation":d.offer.generation(),"renewal":d.renewal,"relationship":d.relationship,"presented":self.decision.as_ref().is_some_and(|p|p.generation()==d.offer.generation())})),"focused_contact":view.focused_contact,"selected_setup_status":self.active.as_ref().and_then(|key|view.contacts.iter().flat_map(|c|c.conversations.iter().map(move|v|(c,v))).find(|(_,v)|v.choice.key()==*key).map(|(c,v)|c.conversation_label(v,view.network_waiting))),"invitation_available":view.invitation.is_some(),"history":history,
            "history_model":self.history.iter().map(|(context,h)|json!({"context":context,"loaded":h.loaded,"loading":h.loading,"has_more":h.continuation.is_some(),"problem":h.problem,"last_query":h.last_query,"rows":h.rows.len()})).collect::<Vec<_>>(),
            "pending":view.pending.iter().map(|p|json!({"request_id":p.reference.request_id(),"context":p.reference.context_key(),"state":format!("{:?}",p.state),"event_id":p.event_id,"text":p.text.as_str()})).collect::<Vec<_>>(),
            "send_states":self.pending.values().map(|p|json!({"request_id":p.reference().request_id(),"context":p.reference().context_key(),"state":format!("{:?}",p.state()),"clear_pending":p.draft_clear_pending(),"blocks_new_message":p.blocks_new_message()})).collect::<Vec<_>>(),"draft_bytes":self.drafts.iter().map(|(k,d)|(k.clone(),d.text.len())).collect::<BTreeMap<_,_>>(),"unbound_bytes":self.unbound.text.len()});
        let extension = json!({
            "closing":self.closing,"draft_saving":self.draft_close.is_some()||self.close_after_draft_action,"draft_reconciling":self.draft_close_reconciling,"draft_close_error":self.draft_close_error,"draft_flush_confirmed":self.draft_flush_confirmed,"draft_explicit_unsaved":self.draft_explicit_unsaved,
            "composer_available":view.composers.as_ref().is_some_and(|s|s.available),"composer_loading":view.composers.as_ref().is_some_and(|s|s.loading),"composer_problem":view.composers.as_ref().and_then(|s|s.problem.clone()),
            "drafts":self.drafts.iter().map(|(key,d)|json!({"context":key,"revision":d.revision,"saved":view.composers.as_ref().is_some_and(|s|s.available)&&d.save_problem.is_none()&&d.reference.is_some()&&d.acknowledged==Some(d.revision),"status":d.status(),"bytes":d.text.len(),"text":d.text.as_str(),
                "reply_target":d.reply.map(|target|kilogram_first_dialog::artifact::hex(&target.reference().event)),
                "reply_version":d.reply.map(|target|target.reference().version)})).collect::<Vec<_>>(),
            "unbound_draft":{"revision":self.unbound.revision,"saved":view.composers.as_ref().is_some_and(|s|s.available)&&self.unbound.save_problem.is_none()&&self.unbound.reference.is_some()&&self.unbound.acknowledged==Some(self.unbound.revision),"text":self.unbound.text.as_str()}});
        if let (Some(base), Some(extra)) = (snapshot.as_object_mut(), extension.as_object()) {
            base.extend(extra.clone());
        }
        snapshot["scoped_upgrades"] = json!(view.scoped_upgrades);
        snapshot["scoped_invites"] = json!(view.scoped_invites);
        snapshot["scoped_advance"] = json!(view.scoped_advance);
        snapshot["scoped_recovery"] = json!(view.scoped_recovery);
        snapshot["scope_recovery_action"] = json!(self.scope_recovery_receipt.map(|(request, complete)| {
            json!({"request":request,"complete":complete})
        }));
        snapshot["recovery_discovery"] = json!(view.recovery_discovery.as_ref().map(|settings| {
            use kilogram_cli::peer_app::RoomReplacementChoice as Choice;
            let preparations = settings.preparations.iter().map(|item| json!({
                "card": item.target.relationship, "selected": item.displayed.is_some(),
                "ready": item.ready, "approved": item.approved, "waiting": item.waiting,
            })).collect::<Vec<_>>();
            let contacts = settings.contacts.iter().map(|item| json!({
                "card": item.card, "slot": item.slot, "allowed": item.allowed,
                "may_propose": item.may_propose, "propose_review": item.propose_review.is_some(),
                "final_review": item.final_review.is_some(), "reviewed": item.reviewed,
                "directions_ready": item.directions_ready, "peer_proven": item.peer_proven,
                "proposal_pending": item.proposal_pending,
            })).collect::<Vec<_>>();
            let rooms = settings.rooms.iter().map(|entry| json!({
                "room": entry.room, "listening": entry.listener.is_some(), "policy": entry.policy.as_ref().map(|policy| json!({
                    "allowed": policy.allowed, "holder": policy.holder_position, "allow_cut": policy.allow_cut,
                    "ready": policy.ready, "displayed": policy.displayed.is_some(),
                })),
                "legacy": entry.legacy.as_ref().map(|legacy| json!({
                    "state": legacy.state,
                    "actions": legacy.actions,
                })),
            })).collect::<Vec<_>>();
            let replacements = settings.room_replacements.iter().filter_map(|row| {
                let kilogram_cli::peer_app::RecoveryScope::Room { room, .. } = row.scope else { return None; };
                let room = kilogram_first_dialog::artifact::hex(&room);
                let (action, through, reader) = match &row.choice {
                    Some(Choice::ReserveCreator { .. }) => (Some("find"), None, None),
                    Some(Choice::ReserveMember { .. }) => (Some("return-member"), None, None),
                    Some(Choice::StageMemberIssuer { place, .. }) => (Some("stage-member"), None, Some(*place)),
                    Some(Choice::RenewMemberIssuer { place, .. }) => (Some("renew-member"), None, Some(*place)),
                    Some(Choice::ConfirmReturnedMember { .. }) => (Some("confirm-member"), None, None),
                    Some(Choice::StageHolder { .. }) => (Some("holder"), None, None),
                    Some(Choice::ApproveCreator { .. }) => (Some("confirm"), None, None),
                    Some(Choice::RenewHolder { .. }) => (Some("renew-holder"), None, None),
                    Some(Choice::RenewCreator { .. }) => (Some("renew-creator"), None, None),
                    Some(Choice::RequestCut { saved_through, .. }) => (Some("request-cut"), *saved_through, None),
                    Some(Choice::ResumeReaderRequest { saved_through, .. }) => (Some("resume-reader-request"), *saved_through, None),
                    Some(Choice::ResumeHolderOffer { saved_through, .. }) => (Some("resume-holder-offer"), *saved_through, None),
                    Some(Choice::ResumePublisherStage { saved_through, .. }) => (Some("resume-publisher-stage"), *saved_through, None),
                    Some(Choice::ResumePublisherRenew { saved_through, .. }) => (Some("resume-publisher-renew"), *saved_through, None),
                    Some(Choice::ResumeHolderConfirm { saved_through, .. }) => (Some("resume-holder-confirm"), *saved_through, None),
                    Some(Choice::ResumeReaderConfirm { saved_through, .. }) => (Some("resume-reader-confirm"), *saved_through, None),
                    Some(Choice::ApproveCut { saved_through, reader_position, .. }) => (Some("approve-cut"), *saved_through, Some(*reader_position)),
                    None => (None, None, None),
                };
                Some(json!({"room": room, "action": action, "saved_through": through, "reader": reader,
                    "changed": row.changed, "allowed": row.allowed, "show_permission": row.show_permission}))
            }).collect::<Vec<_>>();
            json!({"enabled": settings.enabled, "unavailable": settings.unavailable, "preparations": preparations,
                "contacts": contacts, "rooms": rooms, "replacements": replacements})
        }));
        snapshot["scoped_disclosure"] = json!(view.scoped_disclosure);
        snapshot["composer_context_capacity"] = json!(view.composers.as_ref().map(|drafts| drafts.context_capacity));
        if let Some(contacts) = snapshot["contacts"].as_array_mut() {
            for (record, contact) in contacts.iter_mut().zip(&view.contacts) {
                if let Some(lanes) = record["contexts"].as_array_mut() {
                    for (data, conversation) in lanes.iter_mut().zip(&contact.conversations) {
                        data["scoped"] = json!(conversation.scoped);
                        data["previous"] = json!(conversation.previous);
                    }
                }
            }
        }
        if let Some(files) = files {
            snapshot["file_action"] = json!(files.action);
            snapshot["file_action_id"] = json!(files.action_id);
            snapshot["files"] = json!(files.records.iter().map(|card|json!({"object":card.object,"attachment":card.attachment,
                "revision":card.revision,"name":card.name,"size":card.size,"state":card.state,"event":card.event,
                "chunks":card.chunks,"verification_reported":card.verification_reported})).collect::<Vec<_>>());
            snapshot["file_exports"] = json!(files.exports.iter().map(|export|json!({
                "id":export.id,"state":export.state,"cleanup":export.cleanup,
                "can_check":export.can_check,"can_discard":export.can_discard
            })).collect::<Vec<_>>());
        }
        snapshot["group_selection"] = json!(self.groups.selected);
        if !notification.is_null() { snapshot["notifications"] = notification; }
        snapshot["reading"] = self.reading.qualification_view();
        snapshot["search"] = self.search.qualification_view();
        snapshot["conversation_files"] = self.conversation_files.qualification_view();
        snapshot["forward"] = self.forwarding.qualification_view();
        snapshot["reply"] = self.replies.qualification_view();
        snapshot["modeled_reading_observation"] = json!(q.reading_observation());
        snapshot["groups"] = json!(self.handle.as_ref().and_then(AppHandle::groups));
        snapshot["group_drafts"] = json!(view.composers.iter().flat_map(|snapshot| &snapshot.groups).map(|draft| json!({
            "group":draft.group,"stamp":draft.stamp,"text":draft.text,
            "reply_target":draft.reply.map(|target|kilogram_first_dialog::artifact::hex(&target.reference().event)),
            "reply_version":draft.reply.map(|target|target.reference().version),
            "pending":draft.pending.as_ref().map(|intent|json!({"head":intent.head,"request":intent.request,"stamp":intent.stamp}))
        })).collect::<Vec<_>>());
        snapshot["revision_retraction"] = json!(self.revisions.retraction_preview());
        snapshot["revision_slots"] = json!(view.composers.iter().flat_map(|snapshot| &snapshot.revisions).map(|slot| json!({
            "address":slot.address,"event":slot.key(),"stamp":slot.stamp,"text":slot.text,
            "pending":slot.pending.as_ref().map(|original|json!({"request":original.intent.request,"stamp":original.stamp,"state":original.state}))
        })).collect::<Vec<_>>());
        snapshot["revision_notice"] = json!(self.revisions.notice());
        snapshot["revision_buffer"] = json!(self.revisions.buffer());
        q.snapshot(snapshot);
    }
}

fn attachment_history_row(row: &HistoryRow) -> Value {
    let mut value = json!({"event_id":row.event_id,"request_id":row.request_id,"role":row.role,
        "ordinal":row.ordinal,"incoming":row.incoming,"text":row.text.as_str(),"version":row.version,"reply":row.reply});
    if let Some(file) = &row.attachment {
        value["attachment"] = json!({"id":file.id,"name":file.name,"size":file.size});
    }
    value
}
