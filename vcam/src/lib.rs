//! Rustglide Camera: a Media Foundation virtual camera source.
//!
//! Windows 11's Frame Server loads this DLL (as Local Service) once
//! Rustglide calls `MFCreateVirtualCamera` with [`CLSID`]. Frames come
//! from the Rustglide app through shared memory ([`shm`]); with no recent
//! frame the camera shows a test pattern.
//!
//! Registered machine-wide (HKLM, admin): Frame Server never reads HKCU.
//! The DLL must sit where the services can read it (not a user profile).
//!
//! Nothing here may panic: the release profile aborts on panic, which
//! would take Frame Server down with it.

pub mod shm;

#[cfg(windows)]
mod source;

/// The camera source's class id (registered under HKLM\Software\Classes\CLSID).
pub const CLSID_STR: &str = "{6A3C2E41-8F1B-4C7A-9E2D-52474C440001}";
#[cfg(windows)]
pub const CLSID: windows_core::GUID = windows_core::GUID::from_u128(0x6A3C2E41_8F1B_4C7A_9E2D_52474C440001);

/// The camera's size and rate (the app sends frames in exactly this).
pub const WIDTH: u32 = 1280;
pub const HEIGHT: u32 = 720;
pub const FPS: u32 = 30;

#[cfg(windows)]
pub use source::exports::*;
