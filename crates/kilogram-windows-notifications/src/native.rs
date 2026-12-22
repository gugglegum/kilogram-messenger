use anyhow::{Context, Result, ensure};
use std::{
    ffi::{OsStr, OsString, c_void},
    fs::{self, File, OpenOptions},
    num::NonZeroIsize,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, SyncSender},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use windows::{
    Data::Xml::Dom::XmlDocument,
    Foundation::{DateTime, IReference, PropertyValue},
    UI::Notifications::{NotificationSetting, ToastNotification, ToastNotificationManager},
    Win32::{
        Foundation::{
            CLASS_E_NOAGGREGATION, CloseHandle, E_FAIL, E_INVALIDARG, ERROR_FILE_NOT_FOUND,
            ERROR_NOT_FOUND, ERROR_SUCCESS, HANDLE, HWND,
        },
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        Storage::EnhancedStorage::{PKEY_AppUserModel_ID, PKEY_AppUserModel_ToastActivatorCLSID},
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, CoCreateInstance, CoRegisterClassObject,
                CoRevokeClassObject, CoTaskMemFree, IClassFactory, IClassFactory_Impl,
                IPersistFile, REGCLS_MULTIPLEUSE, STGM_READ,
                StructuredStorage::{
                    InitPropVariantFromCLSID, PROPVARIANT, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
                    PropVariantClear, PropVariantToGUID, PropVariantToStringAlloc,
                },
            },
            Registry::{
                HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
                RRF_NOEXPAND, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteValueW,
                RegGetValueW, RegOpenKeyExW, RegSetValueExW,
            },
            Threading::{GetCurrentProcess, OpenProcessToken},
            Variant::VT_LPWSTR,
            WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
        },
        UI::{
            Notifications::{
                INotificationActivationCallback, INotificationActivationCallback_Impl,
                NOTIFICATION_USER_INPUT_DATA,
            },
            Shell::{
                FOLDERID_LocalAppData, FOLDERID_Programs, IShellLinkW, KNOWN_FOLDER_FLAG,
                PropertiesSystem::IPropertyStore, SHGetKnownFolderPath, SHStrDupW,
                SetCurrentProcessExplicitAppUserModelID, ShellLink,
            },
            WindowsAndMessaging::{
                GetForegroundWindow, GetShellWindow, GetWindowThreadProcessId, IsIconic,
            },
        },
    },
    core::{BOOL, Error, GUID, HSTRING, IUnknown, Interface, PCWSTR, Ref, implement},
};

const APP: &str = "Kilogram.Desktop";
const SERVER: GUID = GUID::from_u128(0xa6c1054b_0682_4105_8ff0_7b06c517261a);
const REGISTRATION: &str =
    "Software\\Classes\\CLSID\\{A6C1054B-0682-4105-8FF0-7B06C517261A}\\LocalServer32";
const COM_MODE: &str = "--toast-com-server";
const SHORTCUT: &str = "Kilogram Notifications.lnk";

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

struct Apartment(std::marker::PhantomData<std::rc::Rc<()>>);
impl Apartment {
    fn new() -> Result<Self> {
        // SAFETY: this initializes the current thread. The guard stays on the thread.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
        Ok(Self(std::marker::PhantomData))
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: each successful initialization is paired on the same thread.
        unsafe { RoUninitialize() }
    }
}

fn folder(id: &GUID) -> Result<PathBuf> {
    // SAFETY: SHGetKnownFolderPath returns a valid owned string on success.
    unsafe {
        let value = SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), None)?;
        let path = PathBuf::from(OsString::from_wide(value.as_wide()));
        CoTaskMemFree(Some(value.0.cast()));
        Ok(path)
    }
}

fn not_elevated() -> Result<()> {
    // SAFETY: fixed-size TokenElevation has the required output layout and handle lifetimes.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let mut elevated = TOKEN_ELEVATION::default();
        let mut count = 0;
        let result = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elevated as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut count,
        );
        let closed = CloseHandle(token);
        result?;
        closed?;
        ensure!(
            elevated.TokenIsElevated == 0,
            "Уведомления требуют обычного запуска Windows без повышения прав"
        );
    }
    Ok(())
}

fn shell_available() -> bool {
    // SAFETY: this reads the current interactive desktop's Shell HWND without holding it.
    cfg!(target_arch = "x86_64") && unsafe { !GetShellWindow().0.is_null() }
}

fn lock(create: bool) -> Result<File> {
    let directory = folder(&FOLDERID_LocalAppData)?
        .join("Kilogram")
        .join("Notifications");
    if create {
        fs::create_dir_all(&directory)?;
    }
    let handle = OpenOptions::new()
        .create(create)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory.join("registration.lock"))?;
    handle
        .try_lock()
        .context("Другая копия Kilogram использует подключение уведомлений")?;
    Ok(handle)
}

struct RegistryKey(HKEY);
impl Drop for RegistryKey {
    fn drop(&mut self) {
        // SAFETY: this guard only holds an owned open key, never HKCU itself.
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn registry_read(name: &str) -> Result<Option<String>> {
    let (path, name) = (wide(REGISTRATION), wide(name));
    let mut buffer = [0u16; 4096];
    let mut size = (buffer.len() * 2) as u32;
    // SAFETY: the two strings are terminated, and the output has the indicated byte capacity.
    unsafe {
        let status = RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(path.as_ptr()),
            PCWSTR(name.as_ptr()),
            RRF_RT_REG_SZ | RRF_NOEXPAND,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut size),
        );
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        status.ok()?;
    }
    let count = usize::try_from(size)? / 2;
    ensure!(
        size.is_multiple_of(2)
            && (1..=buffer.len()).contains(&count)
            && buffer[count - 1] == 0
            && !buffer[..count - 1].contains(&0),
        "Notification registration value shape"
    );
    Ok(Some(String::from_utf16(&buffer[..count - 1])?))
}

fn registry_change(name: &str, value: Option<&str>) -> Result<()> {
    let path = wide(REGISTRATION);
    let name = wide(name);
    let mut key = HKEY::default();
    // SAFETY: registry paths are terminated constants, and the key returned is owned locally.
    unsafe {
        if value.is_some() {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(path.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut key,
                None,
            )
            .ok()?;
        } else {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(path.as_ptr()),
                None,
                KEY_SET_VALUE,
                &mut key,
            )
            .ok()?;
        }
    }
    let key = RegistryKey(key);
    // SAFETY: key lives across the call; registry data uses explicit little-endian UTF-16 bytes.
    unsafe {
        if let Some(value) = value {
            let bytes: Vec<u8> = wide(value).into_iter().flat_map(u16::to_le_bytes).collect();
            RegSetValueExW(key.0, PCWSTR(name.as_ptr()), None, REG_SZ, Some(&bytes)).ok()?;
        } else {
            let status = RegDeleteValueW(key.0, PCWSTR(name.as_ptr()));
            if status != ERROR_FILE_NOT_FOUND && status != ERROR_SUCCESS {
                status.ok()?;
            }
        }
    }
    Ok(())
}

struct Variant(PROPVARIANT);
impl Drop for Variant {
    fn drop(&mut self) {
        // SAFETY: only initialized PROPVARIANT values reach this guard.
        unsafe {
            let _ = PropVariantClear(&mut self.0);
        }
    }
}

struct Registration {
    executable: String,
    command: String,
    shortcut: PathBuf,
}

impl Registration {
    fn current() -> Result<Self> {
        let exe = fs::canonicalize(std::env::current_exe()?)?;
        ensure!(
            exe.file_name()
                .is_some_and(|name| name == "kilogram-windows.exe")
                && exe
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|name| name == "app"),
            "Уведомления подключаются из папки app переносимого комплекта"
        );
        let raw = exe
            .to_str()
            .context("Notification executable path encoding")?;
        let executable = raw.strip_prefix(r"\\?\").unwrap_or(raw);
        ensure!(
            matches!(executable.as_bytes(), [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic())
                && !executable.contains('"')
                && executable.len() < 1024,
            "Notification executable must be on a local drive"
        );
        Ok(Self {
            executable: executable.to_owned(),
            command: format!("\"{executable}\" {COM_MODE}"),
            shortcut: folder(&FOLDERID_Programs)?.join(SHORTCUT),
        })
    }

    fn registry_state(&self) -> Result<[bool; 2]> {
        let mut state = [false; 2];
        for (index, (name, expected)) in
            [("", &self.command), ("ServerExecutable", &self.executable)]
                .into_iter()
                .enumerate()
        {
            if let Some(actual) = registry_read(name)? {
                ensure!(
                    &actual == expected,
                    "Регистрация уведомлений принадлежит другой копии Kilogram"
                );
                state[index] = true;
            }
        }
        Ok(state)
    }

    fn shortcut_state(&self) -> Result<bool> {
        match fs::symlink_metadata(&self.shortcut) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Ok(meta) => ensure!(
                meta.is_file() && !meta.file_type().is_symlink(),
                "Неподходящий ярлык уведомлений"
            ),
            Err(error) => return Err(error.into()),
        }
        let path = wide(&self.shortcut);
        // SAFETY: all interface pointers are from COM. The buffers have the supplied capacity.
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            let persist: IPersistFile = link.cast()?;
            persist.Load(PCWSTR(path.as_ptr()), STGM_READ)?;
            let mut target = [0u16; 2048];
            link.GetPath(&mut target, std::ptr::null_mut(), 0)?;
            let end = target
                .iter()
                .position(|code| *code == 0)
                .context("Notification shortcut target length")?;
            let mut arguments = [0u16; 64];
            link.GetArguments(&mut arguments)?;
            let properties: IPropertyStore = link.cast()?;
            let id = Variant(properties.GetValue(&PKEY_AppUserModel_ID)?);
            let id_string = PropVariantToStringAlloc(&id.0)?;
            let actual = OsString::from_wide(id_string.as_wide());
            CoTaskMemFree(Some(id_string.0.cast()));
            let clsid = Variant(properties.GetValue(&PKEY_AppUserModel_ToastActivatorCLSID)?);
            ensure!(
                OsString::from_wide(&target[..end]) == self.executable.as_str()
                    && arguments[0] == 0
                    && actual == APP
                    && PropVariantToGUID(&clsid.0)? == SERVER,
                "Ярлык уведомлений принадлежит другой копии Kilogram"
            );
        }
        Ok(true)
    }

    fn create_shortcut(&self) -> Result<()> {
        let parent = self
            .shortcut
            .parent()
            .context("Start Menu folder missing")?;
        let temporary = tempfile::Builder::new()
            .suffix(".lnk")
            .tempfile_in(parent)?
            .into_temp_path();
        let temporary_path: &Path = temporary.as_ref();
        let path = wide(temporary_path);
        let executable = wide(&self.executable);
        let app = wide(APP);
        // SAFETY: ShellLink and property store are from COM; VT_LPWSTR owns the SHStrDupW result.
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            link.SetPath(PCWSTR(executable.as_ptr()))?;
            let properties: IPropertyStore = link.cast()?;
            let mut id = Variant(PROPVARIANT::default());
            id.0.Anonymous.Anonymous = std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_LPWSTR,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    pwszVal: SHStrDupW(PCWSTR(app.as_ptr()))?,
                },
            });
            let clsid = Variant(InitPropVariantFromCLSID(&SERVER)?);
            properties.SetValue(&PKEY_AppUserModel_ID, &id.0)?;
            properties.SetValue(&PKEY_AppUserModel_ToastActivatorCLSID, &clsid.0)?;
            properties.Commit()?;
            let persist: IPersistFile = link.cast()?;
            persist.Save(PCWSTR(path.as_ptr()), true)?;
        }
        temporary.persist_noclobber(&self.shortcut)?;
        Ok(())
    }

    fn ready(&self) -> Result<bool> {
        Ok(self.registry_state()? == [true, true] && self.shortcut_state()?)
    }
}

// The cold entry point never starts normal Options or the account. A native
// call that stalls cannot turn this short-lived process into a background app.
fn run_cold() -> Result<()> {
    let (complete, wait) = mpsc::sync_channel(1);
    let worker = std::thread::Builder::new()
        .name("cold-notification-com".into())
        .spawn(move || {
            let result = (|| -> Result<()> {
                let _apartment = Apartment::new()?;
                not_elevated()?;
                if !shell_available() {
                    return Ok(());
                }
                let _lock = lock(false)?;
                if Registration::current()?.ready()? {
                    let (send, receive) = mpsc::sync_channel(1);
                    let class = Class::new(send, false)?;
                    let _ = receive.recv_timeout(Duration::from_secs(3));
                    class.close()?;
                }
                Ok(())
            })();
            let _ = complete.send(result);
        })?;
    let result = wait
        .recv_timeout(Duration::from_secs(5))
        .context("Cold notification COM deadline")?;
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("Cold notification COM failed"))?;
    result
}

/// Explicit opt-in setup and the cold COM entry point, before examination of any profile.
pub fn dispatch(args: &[OsString]) -> Result<bool> {
    let exact = |wanted: &[&str]| {
        args.len() == wanted.len()
            && args
                .iter()
                .zip(wanted)
                .all(|(value, expected)| value == *expected)
    };
    if exact(&[COM_MODE, "-Embedding"]) {
        run_cold()?;
        return Ok(true);
    }
    if args
        .iter()
        .any(|arg| arg == COM_MODE || arg == "-Embedding")
    {
        anyhow::bail!("Недопустимый режим COM уведомлений");
    }
    let register = exact(&["--register-notifications"]);
    let unregister = exact(&["--unregister-notifications"]);
    let status = exact(&["--notification-registration-status"]);
    if !(register || unregister || status) {
        ensure!(
            !args.iter().any(|arg| matches!(
                arg.to_str(),
                Some(
                    "--register-notifications"
                        | "--unregister-notifications"
                        | "--notification-registration-status"
                )
            )),
            "Режим подключения уведомлений не принимает других параметров"
        );
        return Ok(false);
    }
    let _apartment = Apartment::new()?;
    not_elevated()?;
    if register || status {
        ensure!(
            shell_available(),
            "Нет поддерживаемой интерактивной оболочки Windows"
        );
    }
    let _lock = lock(register)?;
    let registration = Registration::current()?;
    let [command, executable] = registration.registry_state()?;
    let shortcut = registration.shortcut_state()?;
    if register {
        if !shortcut {
            registration.create_shortcut()?;
        }
        if !executable {
            registry_change("ServerExecutable", Some(&registration.executable))?;
        }
        if !command {
            registry_change("", Some(&registration.command))?;
        }
        ensure!(
            registration.ready()?,
            "Регистрация уведомлений не подтверждена"
        );
    } else if unregister {
        if command {
            registry_change("", None)?;
        }
        if executable {
            registry_change("ServerExecutable", None)?;
        }
        if shortcut {
            fs::remove_file(&registration.shortcut)?;
        }
        ensure!(
            registration.registry_state()? == [false, false] && !registration.shortcut_state()?,
            "Удаление регистрации уведомлений не подтверждено"
        );
    } else {
        ensure!(
            command && executable && shortcut,
            "Уведомления Windows не подключены"
        );
    }
    Ok(true)
}

/// Read and validate the desktop registration without changing the app identity.
pub fn probe_window(profile: &Path) -> Result<bool> {
    let _apartment = Apartment::new()?;
    not_elevated()?;
    if !shell_available() || !Registration::current()?.ready()? {
        return Ok(false);
    }
    let exe = fs::canonicalize(std::env::current_exe()?)?;
    let directory = exe
        .parent()
        .and_then(Path::parent)
        .context("Notification profile location")?;
    if profile.file_name() != Some(OsStr::new("profile"))
        || profile
            .parent()
            .map(fs::canonicalize)
            .transpose()?
            .as_deref()
            != Some(directory)
    {
        return Ok(false);
    }
    match fs::symlink_metadata(profile) {
        Ok(_) if fs::canonicalize(profile)? != directory.join("profile") => return Ok(false),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(true)
}

/// Bind the accepted registration on the startup thread before creating a window.
pub fn bind_window() -> Result<()> {
    let app = wide(APP);
    // SAFETY: app is a terminated and immutable process-wide AppUserModelID.
    unsafe { SetCurrentProcessExplicitAppUserModelID(PCWSTR(app.as_ptr()))? };
    Ok(())
}

fn callback_field(input: &PCWSTR, limit: usize) -> Option<String> {
    if input.is_null() {
        return None;
    }
    let mut text = String::new();
    for index in 0..=limit {
        // SAFETY: the COM contract supplies a readable terminated PCWSTR for the call.
        // Never keep its pointer or scan farther than the fixed protocol limit.
        let character = unsafe { *input.0.add(index) };
        if character == 0 {
            return Some(text);
        }
        if character > 0x7f || index == limit {
            return None;
        }
        text.push(char::from(character as u8));
    }
    None
}

fn valid_token(token: &str) -> bool {
    token.strip_prefix("n1.").is_some_and(|hex| {
        hex.len() == 32
            && hex
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    })
}

#[implement(INotificationActivationCallback)]
struct Activation {
    channel: SyncSender<String>,
    live: bool,
}

impl INotificationActivationCallback_Impl for Activation_Impl {
    fn Activate(
        &self,
        app: &PCWSTR,
        arguments: &PCWSTR,
        _: *const NOTIFICATION_USER_INPUT_DATA,
        count: u32,
    ) -> windows_core::Result<()> {
        if !self.live {
            let _ = self.channel.try_send(String::new());
            return Err(Error::from_hresult(E_FAIL));
        }
        if count != 0 || callback_field(app, 128).as_deref() != Some(APP) {
            return Err(Error::from_hresult(E_INVALIDARG));
        }
        let token = callback_field(arguments, 35)
            .filter(|token| valid_token(token))
            .ok_or_else(|| Error::from_hresult(E_INVALIDARG))?;
        self.channel
            .try_send(token)
            .map_err(|_| Error::from_hresult(E_FAIL))
    }
}

#[implement(IClassFactory)]
struct Factory {
    channel: SyncSender<String>,
    live: bool,
}

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outside: Ref<'_, IUnknown>,
        iid: *const GUID,
        output: *mut *mut c_void,
    ) -> windows_core::Result<()> {
        if iid.is_null() || output.is_null() {
            return Err(Error::from_hresult(E_INVALIDARG));
        }
        // SAFETY: COM supplies a checked nonnull out pointer, and query adds the caller's reference.
        unsafe { *output = std::ptr::null_mut() };
        if !outside.is_null() {
            return Err(Error::from_hresult(CLASS_E_NOAGGREGATION));
        }
        let object: INotificationActivationCallback = Activation {
            channel: self.channel.clone(),
            live: self.live,
        }
        .into();
        // SAFETY: the receiver is a live COM object and the input/output pointers belong to this COM call.
        unsafe { object.query(iid, output).ok() }
    }

    fn LockServer(&self, _locked: BOOL) -> windows_core::Result<()> {
        Ok(())
    }
}

struct Class(Option<u32>);
impl Class {
    fn new(channel: SyncSender<String>, live: bool) -> Result<Self> {
        let factory: IClassFactory = Factory { channel, live }.into();
        // SAFETY: registered only in an initialized apartment with a live factory retained by COM.
        let cookie = unsafe {
            CoRegisterClassObject(&SERVER, &factory, CLSCTX_LOCAL_SERVER, REGCLS_MULTIPLEUSE)?
        };
        Ok(Self(Some(cookie)))
    }

    fn close(mut self) -> Result<()> {
        if let Some(cookie) = self.0.take() {
            // SAFETY: the cookie was created by this guard on the current thread.
            unsafe { CoRevokeClassObject(cookie)? };
        }
        Ok(())
    }
}
impl Drop for Class {
    fn drop(&mut self) {
        if let Some(cookie) = self.0.take() {
            // SAFETY: only this guard revokes its live cookie on the owning thread.
            unsafe {
                let _ = CoRevokeClassObject(cookie);
            }
        }
    }
}

pub enum Outcome {
    Accepted,
    Skipped,
    Blocked,
    Unknown,
}

fn submit_once<T>(
    setting: windows::core::Result<NotificationSetting>,
    prepare: impl FnOnce() -> Result<T>,
    current: impl FnOnce() -> bool,
    show: impl FnOnce(T) -> windows::core::Result<()>,
) -> Outcome {
    match setting {
        Ok(NotificationSetting::Enabled) => {}
        // A newly registered AUMID can lack a Setting entry. Let Windows
        // decide the ordinary Show call under the same final guard.
        Err(error) if error.code() == ERROR_NOT_FOUND.to_hresult() => {}
        Ok(_) => return Outcome::Blocked,
        Err(_) => return Outcome::Skipped,
    }
    let Ok(prepared) = prepare() else {
        return Outcome::Skipped;
    };
    if !current() {
        return Outcome::Skipped;
    }
    if show(prepared).is_ok() {
        Outcome::Accepted
    } else {
        Outcome::Unknown
    }
}

pub struct Live {
    class: Class,
    activation: Receiver<String>,
    _lock: File,
    _apartment: Apartment,
}

impl Live {
    pub fn open(current: impl FnOnce() -> bool) -> Result<Self> {
        let apartment = Apartment::new()?;
        not_elevated()?;
        ensure!(
            shell_available(),
            "Нет поддерживаемой интерактивной оболочки Windows"
        );
        let lock = lock(false)?;
        ensure!(
            Registration::current()?.ready()?,
            "Уведомления Windows не подключены"
        );
        ensure!(current(), "Срок подключения уведомлений истёк");
        let (send, activation) = mpsc::sync_channel(1);
        let class = Class::new(send, true)?;
        Ok(Self {
            class,
            activation,
            _lock: lock,
            _apartment: apartment,
        })
    }

    pub fn activation(&self) -> Option<String> {
        self.activation.try_recv().ok()
    }

    pub fn close(self) -> Result<()> {
        self.class.close()
    }

    pub fn show(&self, token: &str, sound: bool, current: impl FnOnce() -> bool) -> Outcome {
        if !valid_token(token) || !shell_available() {
            return Outcome::Skipped;
        }
        let Ok(notifier) = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP))
        else {
            return Outcome::Skipped;
        };
        let prepare = || -> Result<_> {
            let audio = if sound {
                ""
            } else {
                "<audio silent=\"true\"/>"
            };
            let xml = XmlDocument::new()?;
            xml.LoadXml(&HSTRING::from(format!("<toast launch=\"{token}\"><visual><binding template=\"ToastGeneric\"><text>Новое сообщение</text></binding></visual>{audio}</toast>")))?;
            let toast = ToastNotification::CreateToastNotification(&xml)?;
            let until = SystemTime::now().duration_since(UNIX_EPOCH)? + Duration::from_secs(300);
            let ticks = i64::try_from(until.as_nanos() / 100)?
                .checked_add(116_444_736_000_000_000)
                .context("Notification expiration bound")?;
            let boxed: IReference<DateTime> = PropertyValue::CreateDateTime(DateTime {
                UniversalTime: ticks,
            })?
            .cast()?;
            toast.SetExpirationTime(&boxed)?;
            Ok(toast)
        };
        submit_once(notifier.Setting(), prepare, current, |toast| {
            notifier.Show(&toast)
        })
    }
}

pub fn foreground(handle: NonZeroIsize) -> bool {
    let window = HWND(handle.get() as *mut c_void);
    let mut process = 0;
    // SAFETY: HWND is an opaque value. A stale HWND fails the current-process and foreground checks.
    unsafe {
        GetWindowThreadProcessId(window, Some(&mut process)) != 0
            && process == std::process::id()
            && GetForegroundWindow() == window
            && !IsIconic(window).as_bool()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, mem::discriminant};
    use windows::core::HRESULT;

    #[test]
    fn setting_error_not_found_obeys_final_guard_and_submits_once() {
        // Use the raw HRESULT observed on Setting so the mapping is also tested.
        let absent = HRESULT(0x8007_0490_u32 as i32);
        let cases = [
            (
                "enabled",
                Ok(NotificationSetting::Enabled),
                true,
                true,
                Ok(()),
                Outcome::Accepted,
                &["prepare", "guard", "show"][..],
            ),
            (
                "application disabled",
                Ok(NotificationSetting::DisabledForApplication),
                true,
                true,
                Ok(()),
                Outcome::Blocked,
                &[][..],
            ),
            (
                "user disabled",
                Ok(NotificationSetting::DisabledForUser),
                true,
                true,
                Ok(()),
                Outcome::Blocked,
                &[][..],
            ),
            (
                "group policy disabled",
                Ok(NotificationSetting::DisabledByGroupPolicy),
                true,
                true,
                Ok(()),
                Outcome::Blocked,
                &[][..],
            ),
            (
                "manifest disabled",
                Ok(NotificationSetting::DisabledByManifest),
                true,
                true,
                Ok(()),
                Outcome::Blocked,
                &[][..],
            ),
            (
                "unknown setting",
                Ok(NotificationSetting(i32::MAX)),
                true,
                true,
                Ok(()),
                Outcome::Blocked,
                &[][..],
            ),
            (
                "unrelated setting error",
                Err(Error::from_hresult(E_FAIL)),
                true,
                true,
                Ok(()),
                Outcome::Skipped,
                &[][..],
            ),
            (
                "different not-found error",
                Err(Error::from_hresult(ERROR_FILE_NOT_FOUND.to_hresult())),
                true,
                true,
                Ok(()),
                Outcome::Skipped,
                &[][..],
            ),
            (
                "setting absent",
                Err(Error::from_hresult(absent)),
                true,
                true,
                Ok(()),
                Outcome::Accepted,
                &["prepare", "guard", "show"][..],
            ),
            (
                "same HRESULT in preparation",
                Err(Error::from_hresult(absent)),
                false,
                true,
                Ok(()),
                Outcome::Skipped,
                &["prepare"][..],
            ),
            (
                "expired final guard",
                Err(Error::from_hresult(absent)),
                true,
                false,
                Ok(()),
                Outcome::Skipped,
                &["prepare", "guard"][..],
            ),
            (
                "same HRESULT after Show",
                Err(Error::from_hresult(absent)),
                true,
                true,
                Err(Error::from_hresult(absent)),
                Outcome::Unknown,
                &["prepare", "guard", "show"][..],
            ),
        ];
        for (case, setting, prepared, allowed, result, expected, steps) in cases {
            let calls = RefCell::new(Vec::new());
            let outcome = submit_once(
                setting,
                || {
                    calls.borrow_mut().push("prepare");
                    if prepared {
                        Ok(42)
                    } else {
                        Err(Error::from_hresult(absent).into())
                    }
                },
                || {
                    calls.borrow_mut().push("guard");
                    allowed
                },
                |toast| {
                    assert_eq!(toast, 42, "{case}");
                    calls.borrow_mut().push("show");
                    result
                },
            );
            assert_eq!(discriminant(&outcome), discriminant(&expected), "{case}");
            assert_eq!(calls.into_inner(), steps, "{case}");
        }
    }
}
