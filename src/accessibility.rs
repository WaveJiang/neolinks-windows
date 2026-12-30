//! System accessibility settings (high contrast and reduced client-area motion).
//!
//! Both are read-only Win32 queries; nothing is changed on the system.

use std::ffi::c_void;
use windows::Win32::{
    Graphics::Gdi::{
        GetSysColor, COLOR_BTNFACE, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT,
        COLOR_HOTLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT,
    },
    UI::{
        Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
        WindowsAndMessaging::{
            SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SPI_GETHIGHCONTRAST,
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
        },
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HighContrastColors {
    pub window: u32,
    pub text: u32,
    pub button_face: u32,
    pub highlight: u32,
    pub highlight_text: u32,
    pub hotlight: u32,
    pub gray_text: u32,
}

/// Win32 COLORREF is 0x00BBGGRR; the painter uses 0xRRGGBB.
pub(crate) fn colorref_to_rgb(c: u32) -> u32 {
    ((c & 0xff) << 16) | (c & 0xff00) | ((c >> 16) & 0xff)
}

/// SPI_GETCLIENTAREAANIMATION returns a BOOL: 0 means animations are disabled.
pub(crate) fn reduce_motion_from_animation_enabled(enabled: u32) -> bool {
    enabled == 0
}

pub(crate) unsafe fn high_contrast_colors() -> Option<HighContrastColors> {
    let mut hc = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            hc.cbSize,
            Some(&mut hc as *mut HIGHCONTRASTW as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .ok()?;
    }
    if !hc.dwFlags.contains(HCF_HIGHCONTRASTON) {
        return None;
    }
    unsafe {
        Some(HighContrastColors {
            window: colorref_to_rgb(GetSysColor(COLOR_WINDOW)),
            text: colorref_to_rgb(GetSysColor(COLOR_WINDOWTEXT)),
            button_face: colorref_to_rgb(GetSysColor(COLOR_BTNFACE)),
            highlight: colorref_to_rgb(GetSysColor(COLOR_HIGHLIGHT)),
            highlight_text: colorref_to_rgb(GetSysColor(COLOR_HIGHLIGHTTEXT)),
            hotlight: colorref_to_rgb(GetSysColor(COLOR_HOTLIGHT)),
            gray_text: colorref_to_rgb(GetSysColor(COLOR_GRAYTEXT)),
        })
    }
}

pub(crate) fn system_reduce_motion() -> bool {
    let mut enabled: u32 = 1;
    unsafe {
        if SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            size_of::<u32>() as u32,
            Some(&mut enabled as *mut u32 as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
        {
            reduce_motion_from_animation_enabled(enabled)
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colorref_channels_swap_and_animation_zero_means_reduced_motion() {
        assert_eq!(colorref_to_rgb(0x00), 0x000000);
        assert_eq!(colorref_to_rgb(0x112233), 0x332211);
        assert_eq!(colorref_to_rgb(0x00ab12cd), 0xcd12ab);
        assert!(reduce_motion_from_animation_enabled(0));
        assert!(!reduce_motion_from_animation_enabled(1));
    }
}
