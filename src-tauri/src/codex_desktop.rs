use crate::store::AppState;
mod proxy;
pub use proxy::CardProxy;
pub(crate) use proxy::{protect_legacy_addresses, redact_legacy_addresses_in_copy};

#[tauri::command]
pub async fn open_codex_desktop(
    state: tauri::State<'_, AppState>,
    #[allow(non_snake_case)] providerId: String,
) -> Result<(), String> {
    #[cfg(not(windows))]
    {
        let _ = (state, providerId);
        Err("Launching Codex Desktop with a provider proxy requires Windows.".into())
    }
    #[cfg(windows)]
    {
        let state = state.inner().clone();
        tauri::async_runtime::spawn_blocking(move || launch_selected(&state, &providerId))
            .await
            .map_err(|_| "无法完成 Codex 桌面版启动任务。".to_string())?
    }
}

#[cfg(windows)]
fn launch_selected(state: &AppState, provider_id: &str) -> Result<(), String> {
    use crate::app_config::AppType;
    use crate::mode::{
        self,
        current::{self, Purpose},
    };

    static LAUNCH: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _launch = LAUNCH.try_lock().map_err(|_| "正在启动 Codex 桌面版。")?;
    let app = AppType::Codex;
    let _switch =
        mode::controller::lock_settled_blocking(state, &app).map_err(|error| error.to_string())?;
    let device = crate::live::engine::DeviceStore::for_device();
    if mode::state::mode_state(&device, app.as_str())
        .map_err(|err| err.to_string())?
        .is_proxy()
    {
        return Err("请先将 Codex 切换到直连模式。".into());
    }
    let active =
        current::provider_for(&state.db, &app, Purpose::Direct).map_err(|err| err.to_string())?;
    if active.as_deref() != Some(provider_id) {
        return Err("请先切换到这张供应商卡片，再启动 Codex 桌面版。".into());
    }
    let provider = state
        .db
        .get_provider_by_id(provider_id, &app)
        .map_err(|err| err.to_string())?
        .ok_or_else(|| "该供应商已不存在。".to_string())?;
    if crate::tray::provider_needs_routing(&app, &provider) {
        return Err("此供应商需要 CC Switch 本地路由。".into());
    }
    let provider_proxy = provider
        .meta
        .as_ref()
        .and_then(|meta| meta.codex_desktop_proxy_url.as_ref());
    let global_proxy = crate::proxy::http_client::get_current_proxy_url();
    let proxy = proxy::select(provider_proxy, global_proxy.as_deref())?;
    windows::activate(proxy, crate::codex_config::get_codex_config_dir())
}

#[cfg(windows)]
pub use windows::run_helper;

#[cfg(windows)]
mod windows {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use serde::{Deserialize, Serialize};
    use std::{
        ffi::OsString,
        io::Write,
        os::windows::{ffi::OsStringExt, io::AsRawHandle, process::CommandExt},
        path::PathBuf,
        process::{Command, Stdio},
    };
    use windows_sys::Win32::{
        Foundation::WAIT_OBJECT_0,
        System::Threading::{WaitForSingleObject, CREATE_NO_WINDOW},
    };

    const HELPER: &str = "--cc-switch-codex-desktop";
    const FAMILY: &str = "OpenAI.Codex_2p2nqsd0c76g0";
    const ENTRY: &str = r"app\ChatGPT.exe";
    const LAUNCH: &str = r#"
$ErrorActionPreference = 'Stop'
try {
    $package = Get-AppxPackage -Name 'OpenAI.Codex' |
        Where-Object PackageFamilyName -eq 'OpenAI.Codex_2p2nqsd0c76g0' |
        Select-Object -First 1
    if (-not $package) { exit 2 }
    $manifest = Get-AppxPackageManifest -Package $package.PackageFullName
    $entry = $manifest.Package.Applications.Application |
        Where-Object Id -eq 'App' | Select-Object -First 1
    if (-not $entry -or $entry.Executable.Replace('/', '\') -ine 'app\ChatGPT.exe') {
        exit 2
    }
    $client = Join-Path $package.InstallLocation $entry.Executable
    $session = [Diagnostics.Process]::GetCurrentProcess().SessionId
    $peers = Get-Process -Name 'ChatGPT' -ErrorAction SilentlyContinue |
        Where-Object SessionId -eq $session
    if ($peers | Where-Object Path -eq $client) { exit 3 }
    if ($peers | Where-Object { -not $_.Path }) { exit 4 }
    $activation = @{
        PackageFamilyName = $package.PackageFamilyName
        AppId = 'App'
        Command = $env:CC_SWITCH_CODEX_DESKTOP_HELPER
        Args = '--cc-switch-codex-desktop ' + $env:CC_SWITCH_CODEX_DESKTOP_TICKET
        PreventBreakaway = $true
    }
    Invoke-CommandInDesktopPackage @activation | Out-Null
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $desktop = $null
    while ($clock.Elapsed.TotalSeconds -lt 25) {
        if (-not $desktop) {
            $receipt = Get-Content -LiteralPath $env:CC_SWITCH_CODEX_DESKTOP_RECEIPT -Raw -ErrorAction SilentlyContinue
            if ($receipt -eq 'failed') { exit 5 }
            if ($receipt) {
                $desktop = Get-Process -Id ([int]$receipt) -ErrorAction SilentlyContinue
                if (-not $desktop -or $desktop.Path -ine $client) { exit 6 }
            }
        }
        if ($desktop) {
            $desktop.Refresh()
            if ($desktop.HasExited) { exit 6 }
            if ($desktop.MainWindowHandle -ne [IntPtr]::Zero) { exit 0 }
        }
        Start-Sleep -Milliseconds 100
    }
    exit 7
} catch {
    exit 1
}
"#;

    #[derive(Serialize, Deserialize)]
    struct Launch {
        proxy_url: String,
        codex_home: PathBuf,
        receipt: PathBuf,
    }

    pub(super) fn activate(proxy: url::Url, codex_home: PathBuf) -> Result<(), String> {
        let folder = tempfile::Builder::new()
            .prefix("cc-switch-codex-launch-")
            .tempdir()
            .map_err(|_| "无法创建 Codex 启动状态目录。")?;
        let receipt = folder.path().join("status");
        let payload = serde_json::to_vec(&Launch {
            proxy_url: proxy.into(),
            codex_home,
            receipt: receipt.clone(),
        })
        .map_err(|_| "无法准备 Codex 启动配置。")?;
        let ticket = URL_SAFE_NO_PAD.encode(protect(&payload, true)?);
        let executable = std::env::current_exe().map_err(|_| "无法定位 CC Switch。")?;
        let powershell =
            PathBuf::from(std::env::var_os("SystemRoot").ok_or("找不到 Windows 系统目录。")?)
                .join("System32/WindowsPowerShell/v1.0/powershell.exe");
        let mut activation = Command::new(powershell)
            .args(["-NoProfile", "-NonInteractive", "-Command", LAUNCH])
            .env("CC_SWITCH_CODEX_DESKTOP_HELPER", executable)
            .env("CC_SWITCH_CODEX_DESKTOP_TICKET", ticket)
            .env("CC_SWITCH_CODEX_DESKTOP_RECEIPT", receipt)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "无法调用 Windows 应用启动服务。")?;
        // Bound package lookup and activation as well as the window check; this call holds the mode lock.
        if unsafe { WaitForSingleObject(activation.as_raw_handle(), 35_000) } != WAIT_OBJECT_0 {
            if activation.kill().is_ok() {
                let _ = activation.wait();
            }
            return Err("尚未确认 Codex 桌面版的启动状态，请检查窗口后再试。".into());
        }
        match activation.wait().ok().and_then(|status| status.code()) {
            Some(0) => Ok(()),
            Some(2) => Err("找不到受支持的 Microsoft Store 版 Codex。".into()),
            Some(3) => Err("请先完全退出已运行的 Codex 桌面版，然后重新启动。".into()),
            Some(4) => Err("无法确认当前 Windows 会话中的 ChatGPT 进程是否属于 Codex。".into()),
            Some(5) => Err("Codex 桌面版创建进程失败。".into()),
            Some(6) => Err("新启动的 Codex 进程已退出，请检查是否有其他实例正在运行。".into()),
            Some(7) => Err("尚未确认新进程已打开 Codex 窗口，请检查桌面。".into()),
            _ => Err("Windows 无法启动 Codex 桌面版。".into()),
        }
    }

    pub fn run_helper() -> Option<i32> {
        let mut args = std::env::args_os().skip(1);
        if args.next().as_deref() != Some(std::ffi::OsStr::new(HELPER)) {
            return None;
        }
        let result = (|| {
            let ticket = args
                .next()
                .and_then(|value| value.into_string().ok())
                .filter(|value| value.len() <= 16_384 && args.next().is_none())
                .ok_or("Codex 启动参数无效。")?;
            let encrypted = URL_SAFE_NO_PAD
                .decode(ticket)
                .map_err(|_| "Codex 启动参数无效。")?;
            let launch: Launch = serde_json::from_slice(&protect(&encrypted, false)?)
                .map_err(|_| "Codex 启动参数无效。")?;
            if package_string(GetCurrentPackageFamilyName)? != OsString::from(FAMILY) {
                return Err("Windows Codex 包身份校验失败。".into());
            }
            let mut receipt = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&launch.receipt)
                .map_err(|_| "无法写入 Codex 启动状态。")?;
            let launched = spawn_client(&launch);
            let status = launched
                .as_ref()
                .map(u32::to_string)
                .unwrap_or_else(|_| "failed".into());
            receipt
                .write_all(status.as_bytes())
                .map_err(|_| "无法写入 Codex 启动状态。")?;
            launched.map(|_| ())
        })();
        Some(i32::from(result.is_err()))
    }

    fn spawn_client(launch: &Launch) -> Result<u32, String> {
        let client = PathBuf::from(package_string(GetCurrentPackagePath)?).join(ENTRY);
        Command::new(client)
            .env("CODEX_HOME", &launch.codex_home)
            .env_remove("CC_SWITCH_CODEX_DESKTOP_TICKET")
            .env_remove("CC_SWITCH_CODEX_DESKTOP_HELPER")
            .env_remove("CC_SWITCH_CODEX_DESKTOP_RECEIPT")
            .envs(
                ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"]
                    .map(|key| (key, launch.proxy_url.as_str())),
            )
            .env("NO_PROXY", "localhost,127.0.0.1,::1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|client| client.id())
            .map_err(|_| "无法创建 Codex 桌面进程。".to_string())
    }

    fn package_string(
        query: unsafe extern "system" fn(*mut u32, *mut u16) -> i32,
    ) -> Result<OsString, String> {
        let error = "无法验证 Codex 的 Windows 应用包。";
        let mut length = 0;
        // The first call reports the length including the terminator.
        if unsafe { query(&mut length, std::ptr::null_mut()) } != 122
            || !(1..=32_768).contains(&length)
        {
            return Err(error.into());
        }
        let mut buffer = vec![0; length as usize];
        if unsafe { query(&mut length, buffer.as_mut_ptr()) } != 0 {
            return Err(error.into());
        }
        let end = buffer.iter().position(|&unit| unit == 0).ok_or(error)?;
        Ok(OsString::from_wide(&buffer[..end]))
    }

    // Package activation rebuilds the environment. DPAPI lets the helper
    // receive launch data for this Windows user without exposing proxy credentials in argv.
    pub(super) fn protect(bytes: &[u8], encrypt: bool) -> Result<Vec<u8>, String> {
        let input = Blob {
            size: u32::try_from(bytes.len()).map_err(|_| "Codex 启动参数过长。")?,
            data: bytes.as_ptr() as *mut u8,
        };
        let mut output = Blob {
            size: 0,
            data: std::ptr::null_mut(),
        };
        let ok = unsafe {
            if encrypt {
                CryptProtectData(
                    &input,
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1,
                    &mut output,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1,
                    &mut output,
                )
            }
        };
        if ok == 0 || output.data.is_null() {
            return Err("无法保护 Codex 启动参数。".into());
        }
        let result =
            unsafe { std::slice::from_raw_parts(output.data, output.size as usize) }.to_vec();
        unsafe { LocalFree(output.data.cast()) };
        Ok(result)
    }

    #[repr(C)]
    struct Blob {
        size: u32,
        data: *mut u8,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentPackageFamilyName(length: *mut u32, value: *mut u16) -> i32;
        fn GetCurrentPackagePath(length: *mut u32, value: *mut u16) -> i32;
        fn LocalFree(memory: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    }

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptProtectData(
            input: *const Blob,
            description: *const u16,
            entropy: *const Blob,
            reserved: *const std::ffi::c_void,
            prompt: *const std::ffi::c_void,
            flags: u32,
            output: *mut Blob,
        ) -> i32;
        fn CryptUnprotectData(
            input: *const Blob,
            description: *mut *mut u16,
            entropy: *const Blob,
            reserved: *const std::ffi::c_void,
            prompt: *const std::ffi::c_void,
            flags: u32,
            output: *mut Blob,
        ) -> i32;
    }

    #[cfg(test)]
    #[test]
    fn package_ticket_keeps_proxy_credentials_out_of_activation_arguments() {
        let original = b"http://fixture:password@127.0.0.1:35472";
        let sealed = protect(original, true).unwrap();
        assert!(!sealed
            .windows(original.len())
            .any(|window| window == original));
        assert_eq!(protect(&sealed, false).unwrap(), original);
    }
}

#[cfg(test)]
mod tests {
    use super::proxy::select;
    use super::CardProxy;
    use crate::{app_config::AppType, database::Database, provider::Provider};
    use serde_json::json;

    #[test]
    fn desktop_proxy_prefers_the_card_without_silently_falling_back() {
        let global = "http://127.0.0.1:7890";
        let card = serde_json::from_value(json!("http://127.0.0.1:35472")).unwrap();
        assert_eq!(
            select(Some(&card), Some(global)).unwrap().port(),
            Some(35472)
        );
        assert_eq!(select(None, Some(global)).unwrap().port(), Some(7890));
        assert!(serde_json::from_value::<CardProxy>(json!("not a proxy")).is_err());
        let foreign = serde_json::from_value(
            json!({"address":"http://127.0.0.1:35472","dpapi":"unreadable"}),
        )
        .unwrap();
        assert!(select(Some(&foreign), Some(global)).is_err());
        assert!(select(None, None).is_err());
    }

    #[test]
    fn editing_the_desktop_proxy_preserves_the_provider_config() {
        let db = Database::memory().unwrap();
        let config = serde_json::json!({
            "config": "[model_providers.fixture]\nbase_url = 'https://example.invalid/v1'\n"
        });
        let mut card = Provider::with_id("fixture".into(), "Fixture".into(), config.clone(), None);
        let proxy = "http://127.0.0.1:35472";
        for value in [Some(proxy), None] {
            card.meta
                .get_or_insert_with(Default::default)
                .codex_desktop_proxy_url = serde_json::from_value(json!(value)).unwrap();
            db.save_provider(&AppType::Codex, &card).unwrap();
            card = db
                .get_provider_by_id("fixture", &AppType::Codex)
                .unwrap()
                .unwrap();
            assert_eq!(card.settings_config, config);
            assert_eq!(
                serde_json::to_value(&card.meta).unwrap()["codexDesktopProxyUrl"],
                json!(value)
            );
        }
    }

    #[cfg(windows)]
    #[test]
    #[serial_test::serial]
    fn credentials_are_sealed_before_save_export_and_sync_and_survive_reopening() {
        let _home = crate::test_support::TestHome::new();
        let url = "http://fixture-account:fixture-password@127.0.0.1:35472";
        let db = Database::memory().unwrap();
        let card: Provider = serde_json::from_value(json!({
            "id":"fixture", "name":"Fixture", "settingsConfig":{},
            "meta":{"codexDesktopProxyUrl":url}
        }))
        .unwrap();
        db.save_provider(&AppType::Codex, &card).unwrap();
        let card = db
            .get_provider_by_id("fixture", &AppType::Codex)
            .unwrap()
            .unwrap();
        let sealed = serde_json::to_value(&card).unwrap()["meta"]["codexDesktopProxyUrl"].clone();
        assert_eq!(sealed["address"], "http://127.0.0.1:35472");
        assert!(sealed["dpapi"]
            .as_str()
            .is_some_and(|blob| !blob.is_empty()));
        for data in [
            serde_json::to_string(&card).unwrap(),
            db.export_sql_string().unwrap(),
            db.export_sql_string_for_sync().unwrap(),
        ] {
            assert!(!data.contains("fixture-account"));
            assert!(!data.contains("fixture-password"));
            assert!(data.contains(sealed["dpapi"].as_str().unwrap()));
        }
        let reopened: CardProxy = serde_json::from_value(sealed).unwrap();
        let resolved = select(Some(&reopened), None).unwrap();
        assert_eq!(resolved.username(), "fixture-account");
        assert_eq!(resolved.password(), Some("fixture-password"));
        assert_eq!(resolved.port(), Some(35472));

        // An old SQL backup may still contain the draft format. Use the real
        // staging import to check its conversion before the replacement DB is published.
        let legacy_sql = db.export_sql_string().unwrap().replace(
            &serde_json::to_string(&reopened).unwrap(),
            &serde_json::to_string(url).unwrap(),
        );
        assert!(legacy_sql.contains("fixture-password"));
        db.import_sql_string(&legacy_sql).unwrap();
        assert!(!db
            .export_sql_string_for_sync()
            .unwrap()
            .contains("fixture-password"));
        let imported = db
            .get_provider_by_id("fixture", &AppType::Codex)
            .unwrap()
            .unwrap();
        assert_eq!(
            select(
                imported.meta.unwrap().codex_desktop_proxy_url.as_ref(),
                None
            )
            .unwrap(),
            resolved
        );
    }

    #[test]
    #[serial_test::serial]
    fn legacy_proxy_in_export_and_restore_requires_reentry_without_changing_the_source() {
        let _home = crate::test_support::TestHome::new();
        let db = Database::memory().unwrap();
        let raw = "http://fixture-account:fixture-password@127.0.0.1:35472";
        let meta = json!({"codexDesktopProxyUrl": raw, "otherMetadata": "preserve-me"});
        db.conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO providers (id, app_type, name, settings_config, meta)
             VALUES ('legacy', 'codex', 'Legacy', '{}', ?1)",
                [meta.to_string()],
            )
            .unwrap();

        let pending = json!({"address":"http://127.0.0.1:35472","dpapi":null});
        let full = db.export_sql_string().unwrap();
        for export in [&full, &db.export_sql_string_for_sync().unwrap()] {
            assert!(!export.contains("fixture-account"));
            assert!(!export.contains("fixture-password"));
            assert!(export.contains(&pending.to_string()));
            assert!(export.contains("preserve-me"));
        }
        let source: String = db
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT meta FROM providers WHERE id = 'legacy' AND app_type = 'codex'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(source, meta.to_string());

        let restored = Database::memory().unwrap();
        let malformed = serde_json::to_string(&format!("{raw}/invalid-path")).unwrap();
        let legacy_sql = full.replace(&pending.to_string(), &malformed);
        restored.import_sql_string(&legacy_sql).unwrap();
        let card = restored
            .get_provider_by_id("legacy", &AppType::Codex)
            .unwrap()
            .unwrap();
        let proxy = card.meta.unwrap().codex_desktop_proxy_url.unwrap();
        assert_eq!(
            serde_json::to_value(&proxy).unwrap(),
            json!({"address":"","dpapi":null})
        );
        assert!(select(Some(&proxy), Some("http://127.0.0.1:7890")).is_err());
        assert!(!restored
            .export_sql_string()
            .unwrap()
            .contains("fixture-password"));
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires the Microsoft Store Codex desktop to be running in this Windows session"]
    #[serial_test::serial]
    fn running_desktop_rejects_the_selected_card_over_ipc() {
        use serde_json::json;
        use std::sync::Arc;

        let _home = crate::test_support::TestHome::new();
        let db = Arc::new(Database::memory().unwrap());
        let mut card = Provider::with_id("fixture".into(), "Fixture".into(), json!({}), None);
        card.meta
            .get_or_insert_with(Default::default)
            .codex_desktop_proxy_url = serde_json::from_value(json!("http://127.0.0.1:9")).unwrap();
        db.save_provider(&AppType::Codex, &card).unwrap();
        db.set_current_provider(&AppType::Codex, &card.id).unwrap();
        let app = tauri::test::mock_builder()
            .manage(crate::store::AppState::new(db))
            .invoke_handler(tauri::generate_handler![super::open_codex_desktop])
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        for (id, error) in [
            (
                "previous-card",
                "请先切换到这张供应商卡片，再启动 Codex 桌面版。",
            ),
            (
                "fixture",
                "请先完全退出已运行的 Codex 桌面版，然后重新启动。",
            ),
        ] {
            let result = tauri::test::get_ipc_response(
                &window,
                tauri::webview::InvokeRequest {
                    cmd: "open_codex_desktop".into(),
                    callback: tauri::ipc::CallbackFn(0),
                    error: tauri::ipc::CallbackFn(1),
                    url: "http://tauri.localhost".parse().unwrap(),
                    body: tauri::ipc::InvokeBody::Json(json!({ "providerId": id })),
                    headers: Default::default(),
                    invoke_key: tauri::test::INVOKE_KEY.into(),
                },
            );
            assert_eq!(result.unwrap_err(), json!(error));
        }
    }
}
