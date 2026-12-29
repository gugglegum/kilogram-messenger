use super::*;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as BASE64};
use std::{
    io::{self, Write},
    os::windows::process::CommandExt,
    process::{Command, Stdio},
};

pub fn helper(mode: &str, name: &[u8], bytes: &[u8]) -> io::Result<()> {
    let mut child = Command::new(std::env::current_exe()?.with_file_name("Kilogram.Media.exe"))
        .creation_flags(0x0800_0000)
        .arg(mode)
        .arg(std::process::id().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    if mode == "show" {
        let mut input = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("no pipe"))?;
        input.write_all(&(name.len() as u32).to_le_bytes())?;
        input.write_all(name)?;
        input.write_all(&(bytes.len() as u32).to_le_bytes())?;
        input.write_all(bytes)?;
        drop(input);
        if !child.wait()?.success() {
            return Err(io::Error::other("viewer failed"));
        }
    }
    Ok(())
}

pub fn label(text: &str) -> Option<(String, String)> {
    let (name, meta) = text.strip_prefix("📎 ")?.split_once("\n\u{1f}kg-file-1 ")?;
    let len = meta.split_whitespace().next()?.parse::<usize>().ok()?;
    if name.chars().any(char::is_control)
        || name.len() > 1024
        || !(1..=16 * 1024 * 1024).contains(&len)
    {
        return None;
    }
    let size = if len < 1024 {
        format!("{len} Б")
    } else if len < 1024 * 1024 {
        format!("{} КиБ", len.div_ceil(1024))
    } else {
        format!("{:.1} МиБ", len as f32 / 1048576.)
    };
    Some((name.into(), size))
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

    pub fn file_event(&mut self, event: &Value, w: &mut Window, cx: &mut Cx) {
        let Some(scope) = event["scope"].as_str() else {
            return;
        };
        if !self.chats.iter().any(|c| c.scope == scope) {
            return;
        }
        if event["event"] == "transfer" {
            self.transfer = Some((
                scope.into(),
                event["received"].as_u64().unwrap_or_default() as usize,
                event["total"].as_u64().unwrap_or(1) as usize,
            ));
            return;
        }
        if self.transfer.as_ref().is_some_and(|t| t.0 == scope) {
            self.transfer = None;
        }
        if event["event"] != "file_ready" {
            self.alert(
                "Файл не получен. Проверьте, что отправитель в сети, и нажмите на файл ещё раз.",
                cx,
            );
            return;
        }
        let Some(name) = event["name"].as_str().map(String::from) else {
            return;
        };
        let Some(data) = event["data"].as_str().map(String::from) else {
            return;
        };
        cx.spawn_in(w, async move |owner, cx| {
            let ok = cx
                .background_executor()
                .spawn(async move {
                    BASE64
                        .decode(data)
                        .is_ok_and(|bytes| helper("show", name.as_bytes(), &bytes).is_ok())
                })
                .await;
            if !ok {
                let _ = owner.update(cx, |s, cx| {
                    s.alert(
                        "Не удалось открыть просмотрщик. Проверьте Kilogram.Media.exe.",
                        cx,
                    )
                });
            }
        })
        .detach();
    }
}
