//! Turning a `StartRequest` into something launchable: find the DHU, choose the device.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use opendhu_core::{Error, Result};
use opendhu_dhu::{DhuBackend, DhuLaunch, adb, discovery};
use opendhu_native::{NativeBackend, NativeLaunch};

use crate::api::{BackendKind, StartRequest};
use crate::backend::AnyBackend;

/// How long to wait for a phone that has just dropped off adb. After a DHU session ends the
/// phone leaves USB accessory mode and is briefly invisible to adb.
const DEVICE_WAIT: Duration = Duration::from_secs(10);

pub struct LaunchedBackend {
    pub backend: AnyBackend,
    pub serial: String,
    pub transport: &'static str,
    pub emulator: Option<opendhu_dhu::device::EmulatorConnection>,
}

/// Start the head unit the request asks for. Returns it with the phone's adb serial, which the
/// session needs for tunnels and status.
pub fn launch_backend(req: &StartRequest) -> Result<LaunchedBackend> {
    if let Some(resolution) = req.native_resolution.as_deref() {
        if req.backend != BackendKind::Native {
            return Err(Error::InvalidArgs(
                "`nativeResolution` belongs to the native backend".into(),
            ));
        }
        if !matches!(resolution, "480p" | "720p" | "1080p") {
            return Err(Error::InvalidArgs(
                "`nativeResolution` must be 480p, 720p or 1080p".into(),
            ));
        }
    }
    if let Some(tcp) = &req.native_tcp {
        if req.backend != BackendKind::Native {
            return Err(Error::InvalidArgs(
                "`nativeTcp` belongs to the native backend".into(),
            ));
        }
        opendhu_native::validate_tcp_endpoint(tcp)?;
    }
    match req.backend {
        BackendKind::Dhu => {
            let launch = resolve(req)?;
            let backend = DhuBackend::launch(&launch)?;
            Ok(LaunchedBackend {
                backend: AnyBackend::Dhu(backend),
                serial: launch.serial,
                transport: "usb",
                emulator: None,
            })
        }
        BackendKind::Native => {
            let (mut launch, serial) = resolve_native(req)?;
            let emulator = if launch.tcp.is_none() && serial.starts_with("emulator-") {
                let connection =
                    opendhu_dhu::device::EmulatorConnection::prepare(&adb_path()?, &serial)?;
                launch.tcp = Some(connection.endpoint());
                Some(connection)
            } else {
                None
            };
            let transport = if launch.tcp.is_some() { "tcp" } else { "usb" };
            if launch.tcp.is_none()
                && opendhu_dhu::device::release_stale_accessory(&adb_path()?, &serial)?
            {
                crate::log::info(
                    "usb.accessory_released",
                    serde_json::json!({ "serial": serial }),
                );
            }
            let backend = NativeBackend::launch(&launch)?;
            Ok(LaunchedBackend {
                backend: AnyBackend::Native(backend),
                serial,
                transport,
                emulator,
            })
        }
    }
}

/// Where the native head unit program is: `OPENDHU_NATIVE_HU`, next to this executable, or on `PATH`.
pub fn find_native_hu(
    env: Option<PathBuf>,
    exe_dir: Option<PathBuf>,
    path: Option<&str>,
) -> std::result::Result<PathBuf, Vec<PathBuf>> {
    const NAME: &str = "opendhu-native-hu";
    let mut tried = Vec::new();
    // A path the user named is a statement of intent: do not quietly use another one.
    if let Some(p) = env {
        return if p.is_file() { Ok(p) } else { Err(vec![p]) };
    }
    let mut candidates: Vec<PathBuf> = exe_dir.into_iter().map(|d| d.join(NAME)).collect();
    if let Some(path) = path {
        candidates.extend(std::env::split_paths(path).map(|d| d.join(NAME)));
    }
    for c in candidates {
        if c.is_file() {
            return Ok(c);
        }
        tried.push(c);
    }
    Err(tried)
}

fn resolve_native(req: &StartRequest) -> Result<(NativeLaunch, String)> {
    if req.dhu_path.is_some() || req.headless {
        return Err(Error::InvalidArgs(
            "`dhuPath` and `headless` belong to the dhu backend; the native backend has no use for them"
                .into(),
        ));
    }
    // A DHU `.ini` gives the native head unit the car's screen: video size, margins and dpi.
    let screen = match &req.config {
        Some(_) if req.native_resolution.is_some() => {
            return Err(Error::InvalidArgs(
                "`config` and `nativeResolution` both set the screen; give one".into(),
            ));
        }
        Some(path) => Some(opendhu_native::dhu_ini::read(path)?),
        None => None,
    };
    let env = std::env::var_os("OPENDHU_NATIVE_HU")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(PathBuf::from));
    let program = find_native_hu(env, exe_dir, std::env::var("PATH").ok().as_deref()).map_err(
        |tried| {
            let list: Vec<String> = tried.iter().map(|p| p.display().to_string()).collect();
            Error::BackendUnavailable(format!(
                "opendhu-native-hu not found (build it with `cargo build -p opendhu-native-hu`, or set OPENDHU_NATIVE_HU). Tried: {}",
                list.join(", ")
            ))
        },
    )?;
    let serial = match &req.serial {
        Some(s) if s.trim().is_empty() => {
            return Err(Error::InvalidArgs("`serial` is empty".into()));
        }
        Some(s) => s.clone(),
        None => pick_device()?,
    };
    // The native head unit takes whichever Android phone is on USB, so a second phone would make
    // the choice ambiguous. Refuse instead of guessing.
    if req.native_tcp.is_none()
        && !serial.starts_with("emulator-")
        && let Ok(adb) = adb_path()
        && let Ok(devices) = adb::list_devices(&adb)
        && devices.iter().filter(|d| d.usb).count() > 1
    {
        return Err(Error::InvalidArgs(
            "several phones are attached; the native backend cannot choose between them, so unplug the others"
                .into(),
        ));
    }
    Ok((
        NativeLaunch {
            program,
            serial: Some(serial.clone()),
            tcp: req.native_tcp.clone(),
            resolution: screen
                .as_ref()
                .map(|s| s.resolution.to_string())
                .or_else(|| req.native_resolution.clone()),
            margins: screen.as_ref().map(|s| s.margins),
            dpi: screen.and_then(|s| s.dpi),
        },
        serial,
    ))
}

pub fn resolve(req: &StartRequest) -> Result<DhuLaunch> {
    let env = discovery::Env::from_process(req.dhu_path.clone());
    let found = discovery::find_dhu(&env).map_err(|tried| {
        let list: Vec<String> = tried.iter().map(|p| p.display().to_string()).collect();
        Error::BackendUnavailable(format!(
            "DHU executable not found (install extras;google;auto or pass --dhu-path). Tried: {}",
            list.join(", ")
        ))
    })?;
    let serial = match &req.serial {
        Some(s) if s.trim().is_empty() => {
            return Err(Error::InvalidArgs("`serial` is empty".into()));
        }
        Some(s) => s.clone(),
        None => pick_device()?,
    };
    Ok(DhuLaunch {
        program: found.path,
        serial,
        config: req.config.clone(),
        headless: req.headless,
    })
}

/// Pick the only authorized device. `Ok(None)` means none yet; several is always an error.
pub fn select_device(devices: &[adb::AdbDevice]) -> Result<Option<String>> {
    let ready: Vec<_> = devices.iter().filter(|d| d.state == "device").collect();
    match ready.as_slice() {
        [] => Ok(None),
        [one] => Ok(Some(one.serial.clone())),
        many => Err(Error::InvalidArgs(format!(
            "multiple devices attached ({}); pass a serial",
            many.iter()
                .map(|d| d.serial.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

pub fn adb_path() -> Result<PathBuf> {
    adb::find_adb(
        std::env::var("PATH").ok().as_deref(),
        &adb::sdk_roots_from_env(),
    )
    .ok_or_else(|| {
        Error::BackendUnavailable("adb not found; pass a serial or install platform-tools".into())
    })
}

/// Choose the device only when there is exactly one authorized candidate, waiting a bounded time
/// for it to appear.
fn pick_device() -> Result<String> {
    let adb = adb_path()?;
    let deadline = Instant::now() + DEVICE_WAIT;
    loop {
        let devices = adb::list_devices(&adb)
            .map_err(|e| Error::BackendUnavailable(format!("adb failed: {e}")))?;
        if let Some(serial) = select_device(&devices)? {
            return Ok(serial);
        }
        if Instant::now() >= deadline {
            return Err(Error::DeviceDisconnected(format!(
                "no authorized adb device appeared within {}s",
                DEVICE_WAIT.as_secs()
            )));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_hu_lookup_prefers_env_then_exe_dir_then_path_and_never_falls_back_from_env() {
        let dir = std::env::temp_dir().join(format!("al-nhu-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let hu = dir.join("opendhu-native-hu");
        std::fs::write(&hu, "").unwrap();
        assert_eq!(
            find_native_hu(None, Some(dir.clone()), None).unwrap(),
            hu,
            "next to the executable"
        );
        let on_path = dir.to_str().unwrap().to_string();
        assert_eq!(find_native_hu(None, None, Some(&on_path)).unwrap(), hu);
        let missing = dir.join("nope");
        assert_eq!(
            find_native_hu(Some(missing.clone()), Some(dir.clone()), Some(&on_path)).unwrap_err(),
            vec![missing],
            "an explicit path that is missing is an error, not a fallback"
        );
        assert!(find_native_hu(None, None, None).unwrap_err().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn dev(serial: &str, state: &str) -> adb::AdbDevice {
        adb::AdbDevice {
            serial: serial.into(),
            state: state.into(),
            model: None,
            usb: true,
        }
    }

    #[test]
    fn selects_only_a_single_authorized_device() {
        assert_eq!(select_device(&[]).unwrap(), None);
        assert_eq!(
            select_device(&[dev("A", "unauthorized")]).unwrap(),
            None,
            "unauthorized is never chosen"
        );
        assert_eq!(
            select_device(&[dev("A", "device"), dev("B", "offline")]).unwrap(),
            Some("A".into())
        );
    }

    #[test]
    fn several_authorized_devices_is_an_error_not_a_guess() {
        let err = select_device(&[dev("A", "device"), dev("B", "device")]).unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("A, B"));
    }

    #[test]
    fn an_explicit_dhu_path_that_does_not_exist_is_an_error_listing_it() {
        let req = StartRequest {
            dhu_path: Some("/no/such/dhu".into()),
            serial: Some("S".into()),
            ..Default::default()
        };
        let err = resolve(&req).unwrap_err();
        assert_eq!(err.exit_code(), 3);
        assert!(err.to_string().contains("/no/such/dhu"));
    }

    #[test]
    fn tcp_is_rejected_for_dhu_before_discovery_or_device_access() {
        let req = StartRequest {
            native_tcp: Some("127.0.0.1:5277".into()),
            ..Default::default()
        };
        let err = launch_backend(&req).err().unwrap();
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("native backend"));
    }

    #[test]
    fn non_loopback_tcp_is_rejected_before_discovery_or_device_access() {
        let req = StartRequest {
            backend: BackendKind::Native,
            native_tcp: Some("192.168.1.2:5277".into()),
            ..Default::default()
        };
        assert_eq!(launch_backend(&req).err().unwrap().exit_code(), 2);
    }

    #[test]
    fn an_empty_serial_is_rejected() {
        let req = StartRequest {
            serial: Some("  ".into()),
            dhu_path: Some("/bin/sh".into()),
            ..Default::default()
        };
        assert_eq!(resolve(&req).unwrap_err().exit_code(), 2);
    }
}
