//! Rustglide Camera, the app's side (Windows 11): set the virtual camera
//! up once (admin), show it while Rustglide runs, and hand it frames.
//!
//! The camera's media source is `rustglide_vcam.dll`, loaded by Windows'
//! Frame Server. It must be registered machine-wide and sit where that
//! service can read it and only admins can change it, so setup copies it
//! to `%ProgramFiles%\Rustglide\` and registers it there, elevated.
//! (Not ProgramData: any user may create folders there, and could swap
//! the DLL a service loads.)

use std::path::PathBuf;
use windows::Win32::Media::MediaFoundation::*;
use windows::core::{HSTRING, PCWSTR};

pub const DLL: &str = "rustglide_vcam.dll";

/// Where setup puts the DLL (readable by Frame Server, admin-only writes).
fn installed_dll() -> Option<PathBuf> {
    std::env::var_os("ProgramFiles").map(|p| PathBuf::from(p).join("Rustglide").join(DLL))
}

/// The DLL next to the exe (what setup copies).
fn bundled_dll() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(|d| d.join(DLL))
}

/// The camera source is registered (HKLM) and its file is there.
pub fn installed() -> bool {
    use windows::Win32::System::Registry::*;
    let key = HSTRING::from(format!("Software\\Classes\\CLSID\\{}\\InprocServer32", rustglide_vcam::CLSID_STR));
    let ok = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, &key, PCWSTR::null(), RRF_RT_REG_SZ, None, None, None) }.is_ok();
    ok && installed_dll().is_some_and(|p| p.exists())
}

/// Windows 11 (build 22000+): the virtual camera API exists.
pub fn supported() -> bool {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    unsafe {
        let Ok(lib) = LoadLibraryW(windows::core::w!("mfsensorgroup.dll")) else { return false };
        GetProcAddress(lib, windows::core::s!("MFCreateVirtualCamera")).is_some()
    }
}

fn log(msg: &str) {
    let p = crate::config::dir().join("camera.log");
    let line = format!("{:?} {msg}\n", std::time::SystemTime::now());
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = f.write_all(line.as_bytes());
    }
}

/// Set the camera up (or remove it): runs this exe elevated with
/// `--camera-setup install|remove` (one UAC prompt). Returns once that
/// finished; true when the camera is now as asked.
pub fn setup(install: bool) -> bool {
    use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    let Ok(exe) = std::env::current_exe() else { return false };
    let exe = HSTRING::from(exe.as_os_str());
    let args = HSTRING::from(if install { "--camera-setup install" } else { "--camera-setup remove" });
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: windows::core::w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: 0,
        ..Default::default()
    };
    unsafe {
        if ShellExecuteExW(&mut info).is_err() {
            log("setup: elevation refused");
            return false;
        }
        if !info.hProcess.is_invalid() {
            WaitForSingleObject(info.hProcess, INFINITE);
            let mut code = 1u32;
            let _ = GetExitCodeProcess(info.hProcess, &mut code);
            let _ = windows::Win32::Foundation::CloseHandle(info.hProcess);
        }
    }
    installed() == install
}

/// The elevated half of `setup` (`--camera-setup install|remove`):
/// copy + regsvr32, or regsvr32 /u + delete. Exit code 0 on success.
pub fn setup_elevated(install: bool) -> i32 {
    let (Some(dst), Some(src)) = (installed_dll(), bundled_dll()) else { return 2 };
    let regsvr = std::env::var_os("SystemRoot").map(|r| PathBuf::from(r).join("System32").join("regsvr32.exe")).unwrap_or_else(|| "regsvr32.exe".into());
    if install {
        if let Some(d) = dst.parent()
            && std::fs::create_dir_all(d).is_err()
        {
            return 3;
        }
        // A camera in use keeps the old DLL loaded: replace it by renaming.
        if dst.exists() {
            let old = dst.with_extension("dll.old");
            let _ = std::fs::remove_file(&old);
            let _ = std::fs::rename(&dst, &old);
        }
        if let Err(e) = std::fs::copy(&src, &dst) {
            log(&format!("setup: copy {} → {}: {e}", src.display(), dst.display()));
            return 4;
        }
        let ok = std::process::Command::new(&regsvr).arg("/s").arg(&dst).status().is_ok_and(|s| s.success());
        log(&format!("setup: registered {} ({ok})", dst.display()));
        if ok { 0 } else { 5 }
    } else {
        let _ = std::process::Command::new(&regsvr).arg("/s").arg("/u").arg(&dst).status();
        let _ = std::fs::remove_file(&dst);
        let _ = std::fs::remove_file(dst.with_extension("dll.old"));
        if let Some(d) = dst.parent() {
            let _ = std::fs::remove_dir(d);
        }
        0
    }
}

/// The virtual camera, shown to apps while this lives (session lifetime:
/// it goes away with Rustglide).
pub struct VirtualCamera {
    cam: IMFVirtualCamera,
    map: Option<rustglide_vcam::Mapping>,
}

impl VirtualCamera {
    pub fn start() -> windows::core::Result<VirtualCamera> {
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
            let cam = MFCreateVirtualCamera(
                MFVirtualCameraType_SoftwareCameraSource,
                MFVirtualCameraLifetime_Session,
                MFVirtualCameraAccess_CurrentUser,
                &HSTRING::from("Rustglide Camera"),
                &HSTRING::from(rustglide_vcam::CLSID_STR),
                None,
            )?;
            cam.Start(None)?;
            Ok(VirtualCamera { cam, map: None })
        }
    }

    /// Show this NV12 frame (`rustglide_vcam::shm::FRAME` bytes). Before
    /// any app opens the camera there is nowhere to put it: dropped.
    pub fn frame(&mut self, nv12: &[u8]) {
        if self.map.is_none() {
            self.map = rustglide_vcam::Mapping::open();
        }
        if let Some(m) = &self.map {
            let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
            unsafe { rustglide_vcam::shm::write(m.base, nv12, now) };
        }
    }
}

impl Drop for VirtualCamera {
    fn drop(&mut self) {
        unsafe {
            let _ = self.cam.Remove();
            let _ = self.cam.Shutdown();
        }
    }
}

/// `--camera-test`: show the camera (test pattern) for ten minutes, so it
/// can be checked in the Camera app, Teams or Zoom. Logs to camera.log.
pub fn test() -> i32 {
    log(&format!("test: supported={} installed={}", supported(), installed()));
    match VirtualCamera::start() {
        Ok(cam) => {
            log("test: virtual camera started (test pattern)");
            std::thread::sleep(std::time::Duration::from_secs(600));
            drop(cam);
            log("test: done");
            0
        }
        Err(e) => {
            log(&format!("test: MFCreateVirtualCamera/Start failed: {e}"));
            1
        }
    }
}
