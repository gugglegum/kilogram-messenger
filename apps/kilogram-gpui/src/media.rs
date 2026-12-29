use super::*;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as BASE64};
use std::{
    collections::BTreeMap,
    io::{self, Read, Seek, SeekFrom},
    sync::Arc,
};

use kilogram_core_v2::direct::FILE_PART as PART;
const MAX_IMAGE: usize = 32 * 1024 * 1024;

#[derive(Default)]
pub struct Cache {
    pub images: BTreeMap<String, Option<Arc<Image>>>,
    pub loading: bool,
    pub scope: String,
}

pub struct Blob {
    pub len: usize,
    pub name: String,
    port: worker::Commands,
    scope: String,
    token: String,
    outgoing: bool,
    pos: usize,
    block: Option<(u32, Vec<u8>)>,
}

impl Read for Blob {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.len || out.is_empty() {
            return Ok(0);
        }
        let part = (self.pos / PART) as u32;
        if self.block.as_ref().is_none_or(|(p, _)| *p != part) {
            let data = self
                .port
                .block(&self.scope, &self.token, self.outgoing, part)
                .ok_or_else(|| io::Error::other("media unavailable"))?;
            if data.len() != (self.len - part as usize * PART).min(PART) {
                return Err(io::Error::other("part size"));
            }
            self.block = Some((part, data));
        }
        let bytes = &self.block.as_ref().unwrap().1[self.pos % PART..];
        let count = bytes.len().min(out.len());
        out[..count].copy_from_slice(&bytes[..count]);
        self.pos += count;
        Ok(count)
    }
}
impl Seek for Blob {
    fn seek(&mut self, how: SeekFrom) -> io::Result<u64> {
        let next = match how {
            SeekFrom::Start(n) => i128::from(n),
            SeekFrom::Current(n) => self.pos as i128 + i128::from(n),
            SeekFrom::End(n) => self.len as i128 + i128::from(n),
        };
        self.pos = usize::try_from(next).map_err(|_| io::Error::other("invalid seek"))?;
        Ok(self.pos as u64)
    }
}

fn kind(name: &str) -> &str {
    match name
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "png" | "jpeg" | "jpg" => "image",
        "mp4" | "mov" | "m4v" | "wmv" | "avi" | "mkv" | "webm" => "video",
        _ => "file",
    }
}

impl Blob {
    fn poster(self) -> Option<Arc<Image>> {
        let len = self.len as u64;
        let (w, h, pixels) = std::thread::Builder::new()
            .name("video-poster".into())
            .spawn(move || kilogram_native::video::poster(self, len).ok())
            .ok()?
            .join()
            .ok()??;
        let frame = image::RgbImage::from_raw(w, h, pixels)?;
        let frame = image::imageops::thumbnail(&frame, w.min(420), h.min((420 * h / w).max(1)));
        let mut bytes = io::Cursor::new(Vec::new());
        frame.write_to(&mut bytes, image::ImageFormat::Jpeg).ok()?;
        Some(Arc::new(Image::from_bytes(
            ImageFormat::Jpeg,
            bytes.into_inner(),
        )))
    }

    fn picture(self, preview: bool) -> Option<Arc<Image>> {
        use image::ImageDecoder as _;
        if self.len > MAX_IMAGE {
            return None;
        }
        let mut reader = image::ImageReader::new(io::BufReader::new(self))
            .with_guessed_format()
            .ok()?;
        if !matches!(
            reader.format(),
            Some(image::ImageFormat::Png | image::ImageFormat::Jpeg)
        ) {
            return None;
        }
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(120_000_000);
        reader.limits(limits);
        let mut decoder = reader.into_decoder().ok()?;
        let (w, h) = decoder.dimensions();
        if u64::from(w) * u64::from(h) > 25_000_000 || w.max(h) > 16384 {
            return None;
        }
        let rotation = decoder.orientation().ok()?;
        let mut photo = image::DynamicImage::from_decoder(decoder).ok()?;
        photo.apply_orientation(rotation);
        let max = if preview { 420 } else { 4096 };
        if photo.width().max(photo.height()) > max {
            photo = photo.thumbnail(max, max);
        }
        let mut bytes = io::Cursor::new(Vec::new());
        if preview {
            photo
                .to_rgb8()
                .write_to(&mut bytes, image::ImageFormat::Jpeg)
                .ok()?;
            Some(Arc::new(Image::from_bytes(
                ImageFormat::Jpeg,
                bytes.into_inner(),
            )))
        } else {
            photo.write_to(&mut bytes, image::ImageFormat::Png).ok()?;
            Some(Arc::new(Image::from_bytes(
                ImageFormat::Png,
                bytes.into_inner(),
            )))
        }
    }
}

pub fn label(text: &str) -> Option<(String, String)> {
    let (name, len) = kilogram_core_v2::direct::attachment_label(text)?;
    let size = if len < 1024 {
        format!("{len} Б")
    } else if len < 1024 * 1024 {
        format!("{} КиБ", len.div_ceil(1024))
    } else {
        format!("{:.1} МиБ", len as f32 / 1048576.)
    };
    Some((name, size))
}

impl Messenger {
    pub fn pick_file(&mut self, w: &mut Window, cx: &mut Cx) {
        let Some(id) = self.active else { return };
        let view = self.live.view;
        let choose = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Отправить файл".into()),
        });
        cx.spawn_in(w,async move |owner,cx|{
            let Ok(Ok(Some(paths)))=choose.await else{return};
            let Some(path)=paths.first().and_then(|path|path.to_str()) else{return};
            let _=owner.update(cx,|s,cx|{
                if s.active!=Some(id) || s.live.view!=view || !s.live.ready() || s.live.busy(){return}
                let mut key=[0;16];
                if getrandom::fill(&mut key).is_err(){s.alert("Не удалось создать номер сообщения.",cx);return}
                s.live.block=s.ask(json!({"op":"send_file","scope":s.chats[id].scope,"view":view,"request":BASE64.encode(key),"path":path}),Wait::Attach);
                cx.notify();
            });
        }).detach();
    }

    pub fn file_event(&mut self, event: &Value, _: &mut Window, cx: &mut Cx) {
        let Some(scope) = event["scope"].as_str() else {
            return;
        };
        if !self.chats.iter().any(|c| c.scope == scope) {
            return;
        }
        if event["event"] == "transfer" {
            self.transfer = Some((
                scope.into(),
                event["received"].as_u64().unwrap_or(0) as usize,
                event["total"].as_u64().unwrap_or(1) as usize,
            ));
            return;
        }
        if self.transfer.as_ref().is_some_and(|t| t.0 == scope) {
            self.transfer = None;
        }
        if event["event"] == "file_cached" {
            if let Some(id) = self.active.filter(|id| self.chats[*id].scope == scope) {
                let token = event["token"].as_str().unwrap_or_default();
                for m in &self.chats[id].rows {
                    if !m.mine() && m.text.contains(token) {
                        self.previews.images.remove(&m.event);
                    }
                }
                self.load_previews();
            }
        } else if event["event"] == "file_failed" {
            self.alert(
                "Файл не получен. Проверьте свободное место и повторите загрузку.",
                cx,
            );
        }
    }

    pub fn load_previews(&mut self) {
        if self.previews.loading || !self.live.ready() {
            return;
        }
        let Some(id) = self.active else { return };
        let chat = &self.chats[id];
        if chat.scope != self.previews.scope {
            self.previews.images.clear();
            self.previews.scope = chat.scope.clone();
        }
        self.previews
            .images
            .retain(|event, _| chat.rows.iter().any(|m| m.event == *event));
        let next = chat
            .rows
            .iter()
            .rev()
            .filter(|m| !self.previews.images.contains_key(&m.event))
            .find(|m| label(&m.text).is_some_and(|(name, _)| kind(&name) != "file"));
        if let Some(m) = next {
            let key = m.event.clone();
            let req = json!({"op":"get_file","scope":chat.scope,"view":self.live.view,"number":m.number,"outgoing":m.mine(),"inspect":true});
            let pending = self.ask(req, Wait::Inspect(key.clone(), true));
            if pending {
                self.previews.images.insert(key, None);
                self.previews.loading = true;
            }
        }
    }

    pub fn open_attachment(
        &mut self,
        event: String,
        name: String,
        number: u64,
        outgoing: bool,
        save: bool,
        w: &mut Window,
        cx: &mut Cx,
    ) {
        let Some(id) = self.active else { return };
        let scope = self.chats[id].scope.clone();
        let view = self.live.view;
        let mut req =
            json!({"op":"get_file","scope":scope,"view":view,"number":number,"outgoing":outgoing});
        if save || kind(&name) == "file" {
            let Ok(dir) = std::env::current_dir() else {
                return;
            };
            let choose = cx.prompt_for_new_path(&dir, Some(&name));
            cx.spawn_in(w, async move |owner, cx| {
                let Ok(Ok(Some(path))) = choose.await else {
                    return;
                };
                let _ = owner.update(cx, |s, cx| {
                    if s.live.view != view || s.active != Some(id) || !s.live.ready() {
                        return;
                    }
                    if path.exists() {
                        s.alert("Файл уже существует. Выберите другое имя.", cx);
                        return;
                    }
                    req["destination"] = json!(path);
                    s.ask(req, Wait::Download);
                    cx.notify();
                });
            })
            .detach();
        } else {
            req["inspect"] = json!(true);
            self.ask(req, Wait::Inspect(event, false));
        }
    }

    pub fn inspected(
        &mut self,
        msg: &Value,
        key: String,
        preview: bool,
        w: &mut Window,
        cx: &mut Cx,
    ) {
        if preview {
            self.previews.loading = false
        }
        let Some(id) = self.active else { return };
        let Some(m) = self.chats[id].rows.iter().find(|m| m.event == key) else {
            self.load_previews();
            return;
        };
        let Some(port) = self.live.port.as_ref() else {
            return;
        };
        if msg["event"] != "file_handle" || msg["scope"] != self.chats[id].scope {
            if !preview {
                self.ask(json!({"op":"get_file","scope":self.chats[id].scope,"view":self.live.view,"number":m.number,"outgoing":m.mine()}),Wait::Download);
            }
            self.load_previews();
            return;
        }
        let blob = Blob {
            len: msg["len"].as_u64().unwrap_or(0) as usize,
            name: msg["name"].as_str().unwrap_or_default().into(),
            scope: self.chats[id].scope.clone(),
            token: msg["token"].as_str().unwrap_or_default().into(),
            outgoing: m.mine(),
            port: port.send.clone(),
            pos: 0,
            block: None,
        };
        let name = blob.name.clone();
        if !preview && kind(&name) == "video" {
            viewer::show(name, viewer::Media::Video(blob), cx);
            return;
        }
        if preview {
            self.previews.loading = true;
        }
        cx.spawn_in(w, async move |owner, cx| {
            let photo = cx
                .background_executor()
                .spawn(async move {
                    if kind(&blob.name) == "video" {
                        blob.poster()
                    } else {
                        blob.picture(preview)
                    }
                })
                .await;
            let _ = owner.update(cx, |s, cx| {
                if preview {
                    s.previews.loading = false
                }
                if s.active
                    .is_some_and(|id| s.chats[id].rows.iter().any(|m| m.event == key))
                {
                    if preview {
                        s.previews.images.insert(key, photo);
                    } else if let Some(image) = photo {
                        viewer::show(name, viewer::Media::Image(image), cx);
                    } else {
                        s.alert("Не удалось открыть фото. Сохраните файл по стрелке.", cx);
                    }
                    cx.notify();
                }
                s.load_previews();
            });
        })
        .detach();
    }
}
