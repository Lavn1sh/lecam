//! Native macOS zero-entitlement Virtual Camera output:
//! - Publishes live GPU-processed BGRA frames via our zero-dependency **Syphon v1/v2** server
//!   (`IOSurface` + `CFMessagePort` + `NSDistributedNotificationCenter`), appearing directly in
//!   OBS Studio's built-in **Syphon Client** source with `$0` paid Apple entitlements.
//! - Simultaneously supports custom & default privacy slates when paused.

#[cfg(not(target_os = "macos"))]
use std::path::Path;

#[cfg(not(target_os = "macos"))]
use anyhow::Result;

#[cfg(target_os = "macos")]
mod imp {
    use std::{
        ffi::{CString, c_char, c_void},
        path::Path,
    };

    use anyhow::{Result, bail};

    unsafe extern "C" {
        fn lecam_syphon_start(name: *const c_char, width: u32, height: u32) -> *mut c_void;
        fn lecam_syphon_publish_bgra(handle: *mut c_void, bgra: *const u8, width: u32, height: u32);
        fn lecam_syphon_stop(handle: *mut c_void);
    }

    pub struct MacOsVirtualCam {
        width: u32,
        height: u32,
        handle: *mut c_void,
        paused_bgra: Vec<u8>,
        last_live_bgra: Vec<u8>,
    }

    unsafe impl Send for MacOsVirtualCam {}

    impl MacOsVirtualCam {
        pub fn start(
            width: u32,
            height: u32,
            _fps: u32,
            paused_image_path: Option<&Path>,
        ) -> Result<Self> {
            let w = (width & !1).clamp(16, 3840);
            let h = (height & !1).clamp(16, 2160);
            let name = CString::new("LeCam").expect("static name");
            let handle = unsafe { lecam_syphon_start(name.as_ptr(), w, h) };
            if handle.is_null() {
                bail!("Failed initializing macOS Syphon IOSurface server");
            }
            let paused_bgra =
                crate::vcam_loopback::build_paused_bgra_frame(w, h, paused_image_path);
            unsafe {
                lecam_syphon_publish_bgra(handle, paused_bgra.as_ptr(), w, h);
            }
            Ok(Self {
                width: w,
                height: h,
                handle,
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
            if paused {
                unsafe {
                    lecam_syphon_publish_bgra(
                        self.handle,
                        self.paused_bgra.as_ptr(),
                        self.width,
                        self.height,
                    );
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
                    lecam_syphon_publish_bgra(self.handle, bgra.as_ptr(), self.width, self.height);
                }
            }
        }

        pub fn push_keepalive(&mut self, show_slate: bool) {
            let frame = if show_slate || self.last_live_bgra.is_empty() {
                &self.paused_bgra
            } else {
                &self.last_live_bgra
            };
            unsafe {
                lecam_syphon_publish_bgra(self.handle, frame.as_ptr(), self.width, self.height);
            }
        }
    }

    impl Drop for MacOsVirtualCam {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                unsafe {
                    lecam_syphon_stop(self.handle);
                }
                self.handle = std::ptr::null_mut();
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub use imp::MacOsVirtualCam;

#[cfg(not(target_os = "macos"))]
pub struct MacOsVirtualCam {
    width: u32,
    height: u32,
}

#[cfg(not(target_os = "macos"))]
impl MacOsVirtualCam {
    pub fn start(
        _width: u32,
        _height: u32,
        _fps: u32,
        _paused_image_path: Option<&Path>,
    ) -> Result<Self> {
        anyhow::bail!("MacOsVirtualCam is only available on macOS")
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn set_paused_image(&mut self, _paused_image_path: Option<&Path>) {}

    pub fn push_bgra(&mut self, _bgra: &[u8], _width: u32, _height: u32, _paused: bool) {}

    pub fn push_keepalive(&mut self, _show_slate: bool) {}
}
