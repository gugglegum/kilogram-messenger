use super::{
    image_decode::{self, Problem},
    *,
};
use eframe::egui::{ColorImage, TextureHandle, TextureOptions};
use kilogram_cli::peer_app::{GroupPhase, ImageAccess};
use kilogram_runtime_ipc::account3::preview::{
    ENCODED_LIMIT, LIFETIME, Nonce, PART_LIMIT, Refusal, Reply, Source, Target, Ticket,
};
use std::{
    thread::{self, JoinHandle},
    time::Instant,
};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct Surface {
    navigation: u64,
    search: Option<u64>,
    reply: Option<u64>,
    files: Option<(u64, u64)>,
}

struct Shown {
    serial: u64,
    surface: Surface,
    source: Source,
    name: String,
    focus: Option<egui::Id>,
    direct_generation: Option<u64>,
    content: Content,
    zoom: Option<f32>,
}

enum Content {
    Loading,
    Pixels(TextureHandle),
    Failed(Problem),
}

struct Running {
    serial: u64,
    cancel: Arc<AtomicBool>,
    thread: JoinHandle<std::result::Result<ColorImage, Problem>>,
}

#[derive(Default)]
pub(super) struct ImageViewer {
    next: u64,
    running: Option<Running>,
    shown: Option<Shown>,
    closed_frame: Option<u64>,
}

impl ImageViewer {
    pub fn covered(&self, frame: u64) -> bool {
        self.shown.is_some() || self.closed_frame == Some(frame)
    }

    pub fn running(&self) -> bool {
        self.running.is_some()
    }

    pub fn close(&mut self, ctx: &egui::Context, frame: u64, restore: bool) {
        if let Some(shown) = self.shown.take() {
            self.closed_frame = Some(frame);
            if restore && let Some(focus) = shown.focus {
                ctx.memory_mut(|memory| memory.request_focus(focus));
            }
        }
        if let Some(running) = &self.running {
            running.cancel.store(true, Ordering::Release);
        }
    }

    pub fn open(
        &mut self,
        ui: &egui::Ui,
        frame: u64,
        surface: Surface,
        direct_generation: Option<u64>,
        name: &str,
        access: ImageAccess,
    ) {
        if self.covered(frame) {
            return;
        }
        let Some(serial) = self.next.checked_add(1) else {
            return;
        };
        self.next = serial;
        let focus = ui.memory(|memory| memory.focused());
        if let Some(focus) = focus {
            ui.memory_mut(|memory| memory.surrender_focus(focus));
        }
        let mut shown = Shown {
            serial,
            surface,
            source: access.source(),
            name: safe(name),
            focus,
            direct_generation,
            content: Content::Loading,
            zoom: None,
        };
        if self.running.is_some() {
            shown.content = Content::Failed(Problem::Busy);
        } else {
            let ctx = ui.ctx().clone();
            let side = ctx.input(|input| input.max_texture_side);
            let cancel = Arc::new(AtomicBool::new(false));
            let signal = cancel.clone();
            let worker = thread::Builder::new()
                .name("kilogram-image-preview".into())
                .spawn(move || {
                    let result = preview_worker(access, side, &signal, serial);
                    ctx.request_repaint();
                    result
                });
            match worker {
                Ok(thread) => {
                    self.running = Some(Running {
                        serial,
                        cancel,
                        thread,
                    })
                }
                Err(_) => shown.content = Content::Failed(Problem::Unavailable),
            }
        }
        self.shown = Some(shown);
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if !self
            .running
            .as_ref()
            .is_some_and(|job| job.thread.is_finished())
        {
            return;
        }
        let Some(running) = self.running.take() else {
            return;
        };
        let result = running.thread.join().unwrap_or(Err(Problem::Unavailable));
        let Some(shown) = self.shown.as_mut().filter(|shown| {
            shown.serial == running.serial && !running.cancel.load(Ordering::Acquire)
        }) else {
            return;
        };
        shown.content = match result {
            Ok(image) => {
                let side =
                    image_decode::TEXTURE_SIDE.min(ctx.input(|input| input.max_texture_side));
                let [w, h] = image.size;
                if w == 0
                    || h == 0
                    || w > side
                    || h > side
                    || w.checked_mul(h) != Some(image.pixels.len())
                    || image.pixels.len() > image_decode::TEXTURE_PIXELS
                {
                    Content::Failed(Problem::TooLarge)
                } else {
                    trace_phase(shown.serial, "texture-submit");
                    Content::Pixels(ctx.load_texture(
                        "conversation-image",
                        image,
                        TextureOptions::LINEAR,
                    ))
                }
            }
            Err(error) => Content::Failed(error),
        };
    }

    fn paint(
        &mut self,
        ctx: &egui::Context,
        frame: u64,
        #[cfg(debug_assertions)] mut qualification: Option<&mut qualification::Qualification>,
    ) {
        self.poll(ctx);
        if self.running() {
            ctx.request_repaint_after(Duration::from_millis(32));
        }
        let Some(shown) = &mut self.shown else { return };
        let available = ctx.content_rect().size();
        let limits = egui::vec2(
            (available.x - 56.0).clamp(120.0, 900.0),
            (available.y - 156.0).max(64.0),
        );
        let fit_scale = match &shown.content {
            Content::Pixels(texture) => {
                let dimensions = texture.size_vec2();
                (limits.x / dimensions.x)
                    .min(limits.y / dimensions.y)
                    .min(1.0)
            }
            _ => 1.0,
        };
        let width = match &shown.content {
            Content::Pixels(texture) => (texture.size_vec2().x * shown.zoom.unwrap_or(fit_scale))
                .max(280.0)
                .min(limits.x),
            _ => 400.0_f32.min(limits.x),
        };
        let modal =
            egui::Modal::new(egui::Id::new(("image-viewer", shown.serial))).show(ctx, |ui| {
                ui.set_width(width);
                let caption = ui.add(egui::Label::new(&shown.name).truncate());
                #[cfg(debug_assertions)]
                if let Some(q) = qualification.as_deref_mut() {
                    q.record("image-caption", &caption);
                }
                let _ = &caption;
                let mut close = false;
                ui.horizontal_wrapped(|ui| {
                    let back = ui.button("Назад");
                    #[cfg(debug_assertions)]
                    if let Some(q) = qualification.as_deref_mut() {
                        q.record("image-back", &back);
                    }
                    close = back.clicked();
                    if let Content::Pixels(_) = &shown.content {
                        let fit = ui.button("По размеру окна");
                        let smaller = ui.button("−");
                        let larger = ui.button("+");
                        #[cfg(debug_assertions)]
                        if let Some(q) = qualification.as_deref_mut() {
                            q.record("image-fit", &fit);
                            q.record("image-smaller", &smaller);
                            q.record("image-larger", &larger);
                        }
                        if fit.clicked() {
                            shown.zoom = None;
                        }
                        if smaller.clicked() {
                            shown.zoom = Some((shown.zoom.unwrap_or(fit_scale) / 1.4).max(0.02));
                        }
                        if larger.clicked() {
                            shown.zoom = Some((shown.zoom.unwrap_or(fit_scale) * 1.4).min(2.0));
                        }
                    }
                });
                match &shown.content {
                    Content::Loading => {
                        ui.spinner();
                        ui.label("Открываю проверенное изображение…");
                    }
                    Content::Failed(problem) => {
                        let response = ui.label(problem.message());
                        #[cfg(debug_assertions)]
                        if let Some(q) = qualification.as_deref_mut() {
                            q.record("image-error", &response);
                        }
                        let _ = response;
                    }
                    Content::Pixels(texture) => {
                        let dimensions = texture.size_vec2();
                        let size = dimensions * shown.zoom.unwrap_or(fit_scale);
                        let height = size.y.min(limits.y).max(1.0);
                        egui::ScrollArea::both()
                            .id_salt(("image-scroll", shown.serial))
                            .max_width(width)
                            .min_scrolled_width(width)
                            .max_height(height)
                            // A modal first lays out in a small provisional rect. Reserve
                            // the actual preview viewport before the scroll area clips it.
                            .min_scrolled_height(height)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.add_space(((width - size.x) * 0.5).max(0.0));
                                    let response = ui.add(
                                        egui::Image::new((texture.id(), size))
                                            .fit_to_exact_size(size),
                                    );
                                    #[cfg(debug_assertions)]
                                    if let Some(q) = qualification.as_deref_mut() {
                                        q.record("image-pixels", &response);
                                    }
                                    let _ = response;
                                })
                            });
                    }
                }
                close
            });
        if modal.inner || modal.should_close() {
            self.close(ctx, frame, true);
        }
    }
}

impl Drop for ImageViewer {
    fn drop(&mut self) {
        if let Some(running) = self.running.take() {
            running.cancel.store(true, Ordering::Release);
            let _ = running.thread.join();
        }
    }
}

#[cfg(test)]
#[path = "image_viewer_tests.rs"]
mod tests;

fn refusal(reason: Refusal) -> Problem {
    match reason {
        Refusal::Busy => Problem::Busy,
        Refusal::TooLarge => Problem::TooLarge,
        Refusal::Integrity => Problem::Damaged,
        Refusal::Expired | Refusal::SourceChanged => Problem::Unavailable,
    }
}

fn trace_phase(_serial: u64, _phase: &str) {
    #[cfg(debug_assertions)]
    if std::env::var_os("KILOGRAM_GUI_QUALIFICATION").is_some_and(|value| value == "1")
        && let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
    {
        eprintln!(
            "image_phase serial={_serial} phase={_phase} unix_ns={}",
            now.as_nanos()
        );
    }
}

fn preview_worker(
    access: ImageAccess,
    side: usize,
    cancel: &AtomicBool,
    serial: u64,
) -> std::result::Result<ColorImage, Problem> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| Problem::Unavailable)?;
    let mut nonce: Nonce = [0; 16];
    getrandom::fill(&mut nonce).map_err(|_| Problem::Unavailable)?;
    let deadline = Instant::now() + LIFETIME;
    let cancelled =
        || cancel.load(Ordering::Acquire) || access.stopping() || Instant::now() >= deadline;
    let result = runtime.block_on(async {
        trace_phase(serial, "read-ipc-begin");
        let (ticket, encoded) = obtain(&access, nonce, &cancelled).await?;
        trace_phase(serial, "read-ipc-end");
        if cancelled() {
            return Err(Problem::Cancelled);
        }
        trace_phase(serial, "decode-begin");
        let (image, orientation) = image_decode::raster(&encoded)?;
        drop(encoded);
        let image = image_decode::texture(image, orientation, side, &cancelled)?;
        trace_phase(serial, "decode-end");
        if cancelled() {
            return Err(Problem::Cancelled);
        }
        match access
            .seal(ticket)
            .await
            .map_err(|_| Problem::Unavailable)?
        {
            Reply::Sealed(returned) if ticket == returned && !cancelled() => Ok(image),
            Reply::Refused(reason) => Err(refusal(reason)),
            _ => Err(Problem::Unavailable),
        }
    });
    if result.is_err() {
        let _ = runtime.block_on(async {
            tokio::time::timeout(Duration::from_millis(400), access.cancel(nonce)).await
        });
    }
    result
}

async fn obtain(
    access: &ImageAccess,
    nonce: Nonce,
    cancelled: &impl Fn() -> bool,
) -> std::result::Result<(Ticket, Zeroizing<Vec<u8>>), Problem> {
    if cancelled() {
        return Err(Problem::Cancelled);
    }
    let (ticket, total, digest) = match access
        .begin(nonce)
        .await
        .map_err(|_| Problem::Unavailable)?
    {
        Reply::Begun {
            ticket,
            total,
            digest,
        } if ticket.nonce == nonce => (ticket, total as usize, digest),
        Reply::Refused(reason) => return Err(refusal(reason)),
        _ => return Err(Problem::Unavailable),
    };
    if !(1..=ENCODED_LIMIT).contains(&total) {
        return Err(Problem::TooLarge);
    }
    let mut encoded = Zeroizing::new(Vec::new());
    encoded
        .try_reserve_exact(total)
        .map_err(|_| Problem::TooLarge)?;
    let mut hasher = blake3::Hasher::new();
    while encoded.len() < total {
        if cancelled() {
            return Err(Problem::Cancelled);
        }
        let expected = encoded.len();
        let response = access
            .read(ticket, expected as u32)
            .await
            .map_err(|_| Problem::Unavailable)?;
        match &response {
            Reply::Loading if expected == 0 => tokio::time::sleep(Duration::from_millis(50)).await,
            Reply::Part {
                ticket: returned,
                offset,
                encoded: bytes,
            } if *returned == ticket
                && *offset as usize == expected
                && bytes.len() == (total - expected).min(PART_LIMIT) =>
            {
                hasher.update(bytes);
                encoded.extend_from_slice(bytes);
            }
            Reply::Refused(reason) => return Err(refusal(*reason)),
            _ => return Err(Problem::Damaged),
        }
    }
    if hasher.finalize().as_bytes() != &digest {
        return Err(Problem::Damaged);
    }
    Ok((ticket, encoded))
}

pub(super) fn action(
    ui: &mut egui::Ui,
    name: &str,
    enabled: bool,
    key: impl std::hash::Hash,
) -> (bool, egui::Response) {
    ui.push_id(key, |ui| {
        if name.rsplit_once('.').is_some_and(|(_, ext)| {
            ["png", "jpg", "jpeg"]
                .iter()
                .any(|value| ext.eq_ignore_ascii_case(value))
        }) {
            let response = ui.add_enabled(enabled, egui::Button::new("Открыть изображение"));
            (response.clicked(), response)
        } else {
            let response = ui
                .add_enabled_ui(enabled, |ui| {
                    ui.menu_button("Файл…", |ui| {
                        let open = ui.button("Открыть изображение");
                        if open.clicked() {
                            ui.close();
                        }
                        open.clicked()
                    })
                })
                .inner;
            (response.inner.unwrap_or(false), response.response)
        }
    })
    .inner
}

impl AccountDesktopApp {
    pub(super) fn image_surface(&self) -> Surface {
        let files = self.conversation_files.image_surface();
        Surface {
            navigation: self.navigation_epoch,
            search: files.is_none().then(|| self.search.preview().map(|preview| preview.serial)).flatten(),
            reply: files.is_none().then(|| self.replies.image_surface()).flatten(),
            files,
        }
    }

    pub(super) fn image_can_open(&self) -> bool {
        !self.image_viewer.covered(self.frame) && !self.image_modal_blocked()
    }

    pub(super) fn image_modal_blocked(&self) -> bool {
        self.closing
            || self.close_prompt
            || self.add_open
            || self.problem.is_some()
            || self.help_open
            || self.details_open
            || self.decision_open
            || self.scope_recovery_open
            || self.scope_invite_open
            || self.forwarding.open()
            || self.file_picker.is_some()
            || self.image_export_conflict()
            || self.conversation_files.conflict_visible()
            || !self.groups.reading_uncovered(self.frame)
            || !self.revisions.reading_uncovered()
    }

    fn image_source_retiring(&self, source: Source) -> bool {
        use kilogram_first_dialog::artifact::hex;
        let Some(handle) = &self.handle else {
            return true;
        };
        match source.target {
            Target::Direct { .. } => self
                .target
                .as_ref()
                .and_then(|target| handle.file_status(target))
                .is_some_and(|view| {
                    view.records.iter().any(|copy| {
                        copy.object == hex(&source.object)
                            && copy.attachment == hex(&source.attachment)
                            && copy.state == "retiring"
                    })
                }),
            Target::Room { group, head } => handle.groups().is_some_and(|view| {
                let id = hex(&group);
                view.groups
                    .iter()
                    .any(|room| room.id == id && room.phase == GroupPhase::Retiring)
                    || view
                        .page
                        .as_ref()
                        .filter(|page| page.id == id && page.head == head)
                        .is_some_and(|page| {
                            page.rows.iter().any(|row| {
                                row.id == hex(&source.event)
                                    && row.file.as_ref().is_some_and(|file| {
                                        file.attachment.as_deref() == Some(&hex(&source.attachment))
                                            && (file.object.is_none() || file.status == "retiring")
                                    })
                            })
                        })
            }),
        }
    }

    pub(super) fn paint_image(&mut self, ctx: &egui::Context, view: Option<&AccountView>) {
        if let Some(shown) = &self.image_viewer.shown {
            let valid =
                shown.surface == self.image_surface()
                    && view.is_some_and(|view| view.lifecycle == Lifecycle::Ready)
                    && match shown.source.target {
                        Target::Direct { context, .. } => {
                            self.groups.selected.is_none()
                                && self.active.as_deref()
                                    == Some(&kilogram_first_dialog::artifact::hex(&context))
                                && view.and_then(|view| view.selected.as_ref()).is_some_and(
                                    |offer| Some(offer.generation()) == shown.direct_generation,
                                )
                        }
                        Target::Room { group, head } => {
                            self.groups.selected.as_deref()
                                == Some(&kilogram_first_dialog::artifact::hex(&group))
                                && self.groups.reply_head() == Some(head)
                        }
                    };
            if !valid || self.image_modal_blocked() || self.image_source_retiring(shown.source) {
                self.image_viewer.close(ctx, self.frame, valid);
            }
        }
        self.image_viewer.paint(
            ctx,
            self.frame,
            #[cfg(debug_assertions)]
            self.qualification.as_mut(),
        );
    }
}
