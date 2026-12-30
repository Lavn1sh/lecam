//! Windows user-mode Virtual Camera shared-memory publisher.
//!
//! Works hand-in-hand with `lecam_vcam_win.dll` (COM DirectShow Video Capture Source filter,
//! zero kernel driver, zero paid signing fees — compatible with Windows 10 & Windows 11 in
//! OBS Studio, Chrome, Google Meet, Discord, Zoom, and Microsoft Teams).
//!
//! Protocol (`Local\LeCamVirtualCamSharedMem_v1`, 16 MiB total):
//! - Bytes `0..64`: [`VcamShmHeader`] (`#[repr(C)]`, 64 bytes)
//! - Slot 0: bytes `64 .. 64 + VCAM_SHM_SLOT_BYTES` (8 MiB, up to 1920×1080 BGRA)
//! - Slot 1: bytes `64 + VCAM_SHM_SLOT_BYTES .. 64 + 2 * VCAM_SHM_SLOT_BYTES`
//!
//! Writer always writes the full BGRA frame into `1 - active_slot`, then atomically publishes
//! `width`, `height`, `fps`, `active_slot` (`Release`), and increments `frame_seq` (`Release`).

use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use anyhow::Result;

/// Shared memory mapping name opened by both `lecam.exe` (publisher) and `lecam_vcam_win.dll` (reader).
pub const VCAM_SHM_NAME: &str = r"Local\LeCamVirtualCamSharedMem_v1";
/// CLSID string of the registered DirectShow Capture Source filter (`lecam_vcam_win.dll`).
pub const VCAM_CLSID_STR: &str = "{E7A4B920-6C4E-4B18-9F53-8A2C6D14E301}";
/// FourCC magic identifying a valid LeCam shared memory header (`"LCAM"`).
pub const VCAM_SHM_MAGIC: u32 = 0x4C43_414D;
pub const VCAM_SHM_VERSION: u32 = 1;
pub const VCAM_SHM_FMT_BGRA: u32 = 2;
pub const VCAM_SHM_HEADER_BYTES: usize = 64;
/// 8 MiB per frame slot (holds 1920×1080×4 = 8,294,400 bytes with headroom).
pub const VCAM_SHM_SLOT_BYTES: usize = 8 * 1024 * 1024;
pub const VCAM_SHM_TOTAL_BYTES: usize = VCAM_SHM_HEADER_BYTES + VCAM_SHM_SLOT_BYTES * 2;

/// Lock-free 64-byte header mirrored identically in `packaging/windows/vcam-dll/lecam_vcam_win.cpp`.
#[repr(C)]
pub struct VcamShmHeader {
    pub magic: u32,
    pub version: u32,
    pub width: AtomicU32,
    pub height: AtomicU32,
    pub fps: AtomicU32,
    pub pixel_format: AtomicU32,
    pub active_slot: AtomicU32,
    pub is_live: AtomicU32,
    pub frame_seq: AtomicU64,
    pub slot_stride: u32,
    pub _reserved: [u32; 5],
}

/// Returns the byte offset of double-buffer slot `slot` (`0` or `1`) inside the shared mapping.
#[inline]
pub const fn slot_byte_offset(slot: u32) -> usize {
    VCAM_SHM_HEADER_BYTES + ((slot as usize) & 1) * VCAM_SHM_SLOT_BYTES
}

/// Writes one BGRA frame into an in-memory double-buffered shared memory block following the exact
/// lock-free protocol shared with `lecam_vcam_win.dll`.
///
/// # Safety
/// `base` must point to a valid writable allocation of at least `VCAM_SHM_TOTAL_BYTES` bytes
/// aligned to at least 8 bytes.
pub unsafe fn publish_bgra_to_shm(base: *mut u8, bgra: &[u8], width: u32, height: u32, fps: u32) {
    let expected = (width as usize) * (height as usize) * 4;
    if expected == 0 || expected > VCAM_SHM_SLOT_BYTES || bgra.len() < expected {
        return;
    }
    let hdr = unsafe { &*(base as *const VcamShmHeader) };
    let next_slot = (hdr.active_slot.load(Ordering::Relaxed) ^ 1) & 1;
    let dst = unsafe { base.add(slot_byte_offset(next_slot)) };
    unsafe {
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), dst, expected);
    }
    hdr.width.store(width, Ordering::Relaxed);
    hdr.height.store(height, Ordering::Relaxed);
    hdr.fps.store(fps.max(1), Ordering::Relaxed);
    hdr.pixel_format.store(VCAM_SHM_FMT_BGRA, Ordering::Relaxed);
    hdr.is_live.store(1, Ordering::Relaxed);
    hdr.active_slot.store(next_slot, Ordering::Release);
    hdr.frame_seq.fetch_add(1, Ordering::Release);
}

/// Checks whether `lecam_vcam_win.dll` is registered in Windows COM (`HKCR\CLSID\{...}`).
pub fn is_windows_vcam_registered() -> bool {
    #[cfg(target_os = "windows")]
    {
        use std::{ffi::OsStr, os::windows::ffi::OsStrExt};
        use windows::{
            Win32::System::Registry::{
                HKEY, HKEY_CLASSES_ROOT, KEY_READ, RegCloseKey, RegOpenKeyExW,
            },
            core::PCWSTR,
        };

        let subkey = format!(r"CLSID\{VCAM_CLSID_STR}\InprocServer32");
        let wide: Vec<u16> = OsStr::new(&subkey)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut hkey = HKEY::default();
        let ok = unsafe {
            RegOpenKeyExW(
                HKEY_CLASSES_ROOT,
                PCWSTR(wide.as_ptr()),
                Some(0),
                KEY_READ,
                &mut hkey,
            )
            .is_ok()
        };
        if ok {
            unsafe {
                let _ = RegCloseKey(hkey);
            }
        }
        ok
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// Attempts to register `lecam_vcam_win.dll` located next to the running `lecam.exe` via `regsvr32`.
pub fn register_windows_vcam_dll() -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        use anyhow::{Context, bail};
        let exe = std::env::current_exe().context("failed locating lecam.exe")?;
        let dll = exe
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("lecam_vcam_win.dll");
        if !dll.is_file() {
            bail!(
                "Virtual camera DLL not found at {}. Reinstall LeCam or place lecam_vcam_win.dll next to lecam.exe.",
                dll.display()
            );
        }
        let status = std::process::Command::new("regsvr32.exe")
            .arg("/s")
            .arg(&dll)
            .status()
            .context("failed launching regsvr32.exe")?;
        if !status.success() {
            bail!(
                "regsvr32.exe exited with {:?} — run LeCam installer or an elevated PowerShell (`regsvr32 \"{}\"`)",
                status.code(),
                dll.display()
            );
        }
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        anyhow::bail!("Windows virtual camera registration is only available on Windows")
    }
}

/// Active Windows Virtual Camera shared-memory publisher handle.
#[cfg(target_os = "windows")]
pub struct WindowsVirtualCam {
    width: u32,
    height: u32,
    fps: u32,
    mapping: windows::Win32::Foundation::HANDLE,
    view: windows::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS,
    paused_bgra: Vec<u8>,
    last_live_bgra: Vec<u8>,
}

#[cfg(target_os = "windows")]
unsafe impl Send for WindowsVirtualCam {}

#[cfg(target_os = "windows")]
impl WindowsVirtualCam {
    pub fn start(
        width: u32,
        height: u32,
        fps: u32,
        paused_image_path: Option<&Path>,
    ) -> Result<Self> {
        use anyhow::{Context, bail};
        use std::{ffi::OsStr, os::windows::ffi::OsStrExt};
        use windows::{
            Win32::{
                Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
                System::Memory::{
                    CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile,
                    PAGE_READWRITE,
                },
            },
            core::PCWSTR,
        };

        // Clamp to 1920x1080 max so every BGRA frame fits comfortably within VCAM_SHM_SLOT_BYTES.
        let mut w = (width & !1).clamp(16, 1920);
        let mut h = (height & !1).clamp(16, 1080);
        while (w as usize) * (h as usize) * 4 > VCAM_SHM_SLOT_BYTES {
            w = (w / 2) & !1;
            h = (h / 2) & !1;
        }
        let fps = fps.clamp(1, 60);

        let name_w: Vec<u16> = OsStr::new(VCAM_SHM_NAME)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mapping = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                0,
                VCAM_SHM_TOTAL_BYTES as u32,
                PCWSTR(name_w.as_ptr()),
            )
        }
        .context("CreateFileMappingW failed for Windows Virtual Camera shared memory")?;

        let view = unsafe {
            MapViewOfFile(
                mapping,
                FILE_MAP_READ | FILE_MAP_WRITE,
                0,
                0,
                VCAM_SHM_TOTAL_BYTES,
            )
        };
        if view.Value.is_null() {
            unsafe {
                let _ = CloseHandle(mapping);
            }
            bail!("MapViewOfFile failed for Windows Virtual Camera shared memory");
        }

        let base = view.Value as *mut u8;
        unsafe {
            let hdr = &mut *(base as *mut VcamShmHeader);
            hdr.magic = VCAM_SHM_MAGIC;
            hdr.version = VCAM_SHM_VERSION;
            hdr.width.store(w, Ordering::Relaxed);
            hdr.height.store(h, Ordering::Relaxed);
            hdr.fps.store(fps, Ordering::Relaxed);
            hdr.pixel_format.store(VCAM_SHM_FMT_BGRA, Ordering::Relaxed);
            hdr.active_slot.store(0, Ordering::Relaxed);
            hdr.is_live.store(1, Ordering::Relaxed);
            hdr.slot_stride = VCAM_SHM_SLOT_BYTES as u32;
            hdr._reserved = [0; 5];
        }

        let paused_bgra = crate::vcam_loopback::build_paused_bgra_frame(w, h, paused_image_path);
        unsafe {
            publish_bgra_to_shm(base, &paused_bgra, w, h, fps);
        }

        Ok(Self {
            width: w,
            height: h,
            fps,
            mapping,
            view,
            paused_bgra,
            last_live_bgra: Vec::new(),
        })
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn set_paused_image(&mut self, paused_image_path: Option<&Path>) {
        self.paused_bgra = crate::vcam_loopback::build_paused_bgra_frame(
            self.width,
            self.height,
            paused_image_path,
        );
    }

    pub fn push_bgra(&mut self, bgra: &[u8], width: u32, height: u32, paused: bool) {
        let base = self.view.Value as *mut u8;
        if paused {
            unsafe {
                publish_bgra_to_shm(base, &self.paused_bgra, self.width, self.height, self.fps);
            }
            return;
        }
        let expected = (self.width as usize) * (self.height as usize) * 4;
        if width == self.width && height == self.height && bgra.len() >= expected {
            if self.last_live_bgra.len() != expected {
                self.last_live_bgra.resize(expected, 0);
            }
            self.last_live_bgra.copy_from_slice(&bgra[..expected]);
            unsafe {
                publish_bgra_to_shm(base, &bgra[..expected], self.width, self.height, self.fps);
            }
        }
    }

    pub fn push_keepalive(&mut self, show_slate: bool) {
        let base = self.view.Value as *mut u8;
        let frame = if show_slate || self.last_live_bgra.is_empty() {
            &self.paused_bgra
        } else {
            &self.last_live_bgra
        };
        unsafe {
            publish_bgra_to_shm(base, frame, self.width, self.height, self.fps);
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for WindowsVirtualCam {
    fn drop(&mut self) {
        use windows::Win32::{Foundation::CloseHandle, System::Memory::UnmapViewOfFile};
        let base = self.view.Value as *mut u8;
        if !base.is_null() {
            unsafe {
                let hdr = &*(base as *const VcamShmHeader);
                hdr.is_live.store(0, Ordering::Release);
                let _ = UnmapViewOfFile(self.view);
            }
        }
        unsafe {
            let _ = CloseHandle(self.mapping);
        }
    }
}

/// Stub handle on non-Windows hosts so shared engine code stays cleanly typed.
#[cfg(not(target_os = "windows"))]
pub struct WindowsVirtualCam {
    width: u32,
    height: u32,
}

#[cfg(not(target_os = "windows"))]
impl WindowsVirtualCam {
    pub fn start(
        _width: u32,
        _height: u32,
        _fps: u32,
        _paused_image_path: Option<&Path>,
    ) -> Result<Self> {
        anyhow::bail!("WindowsVirtualCam is only available on Windows")
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn set_paused_image(&mut self, _paused_image_path: Option<&Path>) {}

    pub fn push_bgra(&mut self, _bgra: &[u8], _width: u32, _height: u32, _paused: bool) {}

    pub fn push_keepalive(&mut self, _show_slate: bool) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_vcam_shm_header_is_64_bytes_and_double_buffers_cleanly() {
        assert_eq!(std::mem::size_of::<VcamShmHeader>(), VCAM_SHM_HEADER_BYTES);
        assert_eq!(slot_byte_offset(0), 64);
        assert_eq!(slot_byte_offset(1), 64 + VCAM_SHM_SLOT_BYTES);

        // Allocate an 8-byte aligned heap buffer mirroring the Windows shared memory block
        let mut backing = vec![0u64; VCAM_SHM_TOTAL_BYTES / 8];
        let base = backing.as_mut_ptr() as *mut u8;
        unsafe {
            let hdr = &mut *(base as *mut VcamShmHeader);
            hdr.magic = VCAM_SHM_MAGIC;
            hdr.version = VCAM_SHM_VERSION;
            hdr.slot_stride = VCAM_SHM_SLOT_BYTES as u32;
        }

        let f1 = vec![0xAAu8; 32 * 16 * 4];
        let f2 = vec![0x55u8; 32 * 16 * 4];
        unsafe {
            publish_bgra_to_shm(base, &f1, 32, 16, 30);
        }
        let hdr = unsafe { &*(base as *const VcamShmHeader) };
        assert_eq!(hdr.active_slot.load(Ordering::Acquire), 1);
        assert_eq!(hdr.frame_seq.load(Ordering::Acquire), 1);
        assert_eq!(hdr.width.load(Ordering::Relaxed), 32);
        assert_eq!(hdr.height.load(Ordering::Relaxed), 16);
        let slot1 = unsafe { std::slice::from_raw_parts(base.add(slot_byte_offset(1)), f1.len()) };
        assert_eq!(slot1, f1.as_slice());

        unsafe {
            publish_bgra_to_shm(base, &f2, 32, 16, 30);
        }
        assert_eq!(hdr.active_slot.load(Ordering::Acquire), 0);
        assert_eq!(hdr.frame_seq.load(Ordering::Acquire), 2);
        let slot0 = unsafe { std::slice::from_raw_parts(base.add(slot_byte_offset(0)), f2.len()) };
        assert_eq!(slot0, f2.as_slice());
    }
}
