pub mod bridge;
pub mod dpi;
pub mod floating_bar;
pub mod gallery;
pub mod host;
pub mod roi_overlay;
pub mod settings_dialog;
pub mod tray;
mod win32_util;
pub mod window_picker;
pub mod workbench;

#[cfg(test)]
mod tests;

pub use bridge::{
    BRIDGE_WINDOW_CLASS, BridgeEvent, WM_APP_SHOW_MAIN, Win32PlatformBridge,
    bridge_window_title_for_data_dir, notify_running_instance_show_main,
    notify_running_instance_show_main_for_dir,
};
pub use dpi::{ComApartmentGuard, compute_floating_bar_rect, parse_hotkey, scale_for_dpi};
pub use floating_bar::{FloatingBar, FloatingBarAction};
pub use gallery::{
    BoundedThumbnailImageList, GalleryAction, HistoryGalleryWindow, MAX_GALLERY_IMAGELIST_SLOTS,
};
pub use host::{NativeUiHost, SystemPowerEvent, UiEventNotifier, UiSystemHooks, WM_APP_UI_EVENT};
pub use roi_overlay::{RoiOverlay, RoiOverlayEvent};
pub use settings_dialog::SettingsDialog;
pub use tray::{OwnedIcon, TrayIcon, TrayIconKind, TrayMenuAction, create_status_hicon};
pub use window_picker::{WindowPickerDialog, WindowPickerEvent};
pub use workbench::{WorkbenchTab, install_chinese_fonts, run_workbench_app};
