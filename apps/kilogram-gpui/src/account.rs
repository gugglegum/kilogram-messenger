use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{
    fs,
    io::{self, Write},
    path::Path,
    sync::Arc,
};

pub struct Account {
    pub ticket: Entity<TextareaState>,
    pub fields: [Entity<InputState>; 2],
    pub saved: Value,
    pub remote: Value,
    pub avatar: String,
    pub creating: bool,
}

impl Account {
    pub fn new(w: &mut Window, cx: &mut Cx) -> Self {
        Self {
            ticket: cx.new(|cx| {
                TextareaState::new(w, cx)
                    .auto_grow(4, 16)
                    .placeholder("Вставьте приглашение целиком")
            }),
            fields: ["Имя · до 48 знаков", "О себе · необязательно"]
                .map(|s| cx.new(|cx| InputState::new(w, cx).placeholder(s))),
            saved: Value::Null,
            remote: Value::Null,
            avatar: String::new(),
            creating: false,
        }
    }

    pub fn data(&self, cx: &Cx) -> Option<Value> {
        let [name, about] = self
            .fields
            .each_ref()
            .map(|f| f.read(cx).value().trim().to_owned());
        (!name.is_empty() && name.chars().count() <= 48 && about.chars().count() <= 160)
            .then(|| json!({"op":"set_profile","name":name,"about":about,"avatar":self.avatar}))
    }
}

pub fn dark() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|p| fs::read(p.with_file_name("settings.json")).ok())
        .and_then(|s| serde_json::from_slice::<Value>(&s).ok())
        .is_some_and(|s| s["theme"] == "dark")
}

pub fn left_corner() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|p| fs::read(p.with_file_name("settings.json")).ok())
        .and_then(|s| serde_json::from_slice::<Value>(&s).ok())
        .is_some_and(|s| s["notification_corner"] == "left")
}
pub fn save_theme(dark: bool, left: bool) -> io::Result<()> {
    let path = std::env::current_exe()?.with_file_name("settings.json");
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut out = fs::File::create_new(&temp)?;
    writeln!(
        out,
        "{}",
        json!({"theme":if dark{"dark"}else{"light"},"notification_corner":if left{"left"}else{"right"}})
    )?;
    out.sync_all()?;
    drop(out);
    fs::rename(temp, path)
}

pub fn photo(data: &str) -> Option<Arc<Image>> {
    if data.is_empty() || data.len() > 4096 {
        return None;
    }
    let bytes = STANDARD.decode(data).ok()?;
    let (x, y) = image::ImageReader::with_format(io::Cursor::new(&bytes), image::ImageFormat::Jpeg)
        .into_dimensions()
        .ok()?;
    (x <= 96 && y <= 96).then(|| Arc::new(Image::from_bytes(ImageFormat::Jpeg, bytes)))
}

fn thumbnail(path: &Path) -> Option<String> {
    use image::{ImageDecoder as _, codecs::jpeg::JpegEncoder, imageops::FilterType};
    if path.metadata().ok()?.len() > 16 * 1024 * 1024 {
        return None;
    }
    let reader = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    if !matches!(
        reader.format(),
        Some(image::ImageFormat::Jpeg | image::ImageFormat::Png)
    ) {
        return None;
    }
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().ok()?;
    let (w, h) = decoder.dimensions();
    if u64::from(w) * u64::from(h) > 25_000_000 {
        return None;
    }
    let mut photo = image::DynamicImage::from_decoder(decoder).ok()?;
    photo.apply_orientation(orientation);
    for size in [80, 56, 40] {
        let small = photo
            .resize_to_fill(size, size, FilterType::Triangle)
            .into_rgb8();
        let mut bytes = vec![];
        JpegEncoder::new_with_quality(&mut bytes, 76)
            .encode_image(&small)
            .ok()?;
        if bytes.len() <= 3072 {
            return Some(STANDARD.encode(bytes));
        }
    }
    None
}

fn import(from: &Path, to: &Path) -> io::Result<()> {
    if to.exists()
        || from.join("history.db-wal").exists()
        || from.join("history.db-journal").exists()
    {
        return Err(io::Error::other("not closed"));
    }
    let lock = fs::File::open(from.join("writer.lock"))?;
    lock.try_lock()?;
    if from.join("history.db-wal").exists() || from.join("history.db-journal").exists() {
        return Err(io::Error::other("not closed"));
    }
    let tmp = to.with_file_name(format!(
        "Import-{}-{}",
        std::process::id(),
        jiff::Timestamp::now().as_millisecond()
    ));
    fs::create_dir(&tmp)?;
    let result = (|| {
        // The lease belongs to the new directory. SQLCipher requires it on
        // reopen, even when the profile was restored from a closed copy.
        fs::File::create_new(tmp.join("writer.lock"))?;
        for file in ["device.dpapi", "key.dpapi", "history.db"] {
            let path = from.join(file);
            if !path.symlink_metadata()?.is_file() {
                return Err(io::Error::other("expected regular file"));
            }
            let mut out = fs::File::create_new(tmp.join(file))?;
            io::copy(&mut fs::File::open(path)?, &mut out)?;
            out.sync_all()?;
        }
        kilogram_core_v2::direct::Network::check_copy(&tmp)
            .map_err(|_| io::Error::other("copy failed validation"))?;
        fs::rename(&tmp, to)
    })();
    if result.is_err() {
        for file in [
            "device.dpapi",
            "key.dpapi",
            "history.db",
            "history.db-wal",
            "history.db-shm",
            "writer.lock",
        ] {
            let _ = fs::remove_file(tmp.join(file));
        }
        let _ = fs::remove_dir(tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "requires a closed test profile for this Windows account"]
    fn import_closed_profile_without_helper() -> std::io::Result<()> {
        let from = std::path::PathBuf::from(
            std::env::var_os("KILOGRAM_IMPORT_FIXTURE").expect("test profile"),
        );
        let dir = tempfile::tempdir()?;
        let copy = dir.path().join("Data");
        super::import(&from, &copy)?;
        assert!(super::import(&from, &copy).is_err());
        kilogram_core_v2::direct::Network::check_copy(&copy).map_err(std::io::Error::other)
    }
}

impl Messenger {
    pub fn edit_account(&mut self, w: &mut Window, cx: &mut Cx) {
        self.account.avatar = self.account.saved["avatar"]
            .as_str()
            .unwrap_or_default()
            .into();
        for (f, key) in self.account.fields.iter().zip(["name", "about"]) {
            let text = self.account.saved[key]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            f.update(cx, |field, cx| field.set_value(text, w, cx));
        }
        self.live.flow = Flow::Account;
        self.account.fields[0].update(cx, |field, cx| field.focus(w, cx));
    }

    pub fn save_account(&mut self, cx: &mut Cx) {
        if let Some(data) = self.account.data(cx) {
            self.live.block = self.ask(data, Wait::SaveProfile);
        } else {
            self.alert("Введите имя до 48 знаков и описание до 160 знаков.", cx)
        }
    }

    pub fn pick_account_data(&mut self, restore: bool, w: &mut Window, cx: &mut Cx) {
        let Some(dest) = self.live.path.clone() else {
            return;
        };
        let dialog = cx.prompt_for_paths(PathPromptOptions {
            files: !restore,
            directories: restore,
            multiple: false,
            prompt: Some(
                if restore {
                    "Выбрать папку Data"
                } else {
                    "Выбрать фото"
                }
                .into(),
            ),
        });
        self.live.block = true;
        cx.spawn_in(w,async move |owner,cx|{
            let path=dialog.await.ok().and_then(Result::ok).flatten().and_then(|v|v.into_iter().next());
            let cancelled=path.is_none();
            let result=cx.background_executor().spawn(async move{
                let path=path?;
                if restore{import(&path,&dest).ok().map(|_|String::new())}else{thumbnail(&path)}
            }).await;
            let _=owner.update_in(cx,|s,w,cx|{
                s.live.block=false;
                if !cancelled {
                    match result{
                        Some(_) if restore=>s.launch(worker::Start::Resume,w,cx),
                        Some(photo)=>s.account.avatar=photo,
                        None=>s.alert(if restore{"Закройте исходный клиент и выберите целую папку Data этой учётной записи Windows."}else{"Выберите PNG или JPEG до 16 МиБ и 25 мегапикселей."},cx)
                    }
                }
                cx.notify();
            });
        }).detach();
    }
}
