use crate::config::types::{
    MeetingCaptureError, PdfLayoutMode, PixelFormat, RawImageFrame, Result, SessionLifecycleStatus,
    SessionSummary, SlideRecord,
};
use crate::session::{SessionManager, SessionManifest};
use crate::storage::{ThumbnailCache, decode_png_to_rgba};
use crate::ui::dpi::{get_window_dpi, scale_for_dpi};
use crate::ui::win32_util::{
    OwnedGdiObject, WndCreateParams, adjust_window_size_for_dpi, copy_frame_to_clipboard_cf_dib,
    copy_utf16_z_truncated, create_ui_font, ensure_common_controls_initialized,
    frame_to_dib_hbitmap, get_module_instance, load_app_icons, open_path_in_shell,
    pick_folder_dialog, save_pdf_dialog, set_control_font, set_window_text, utf16_null,
    wnd_nccreate_install_rc, wnd_ncdestroy_reclaim_rc, wnd_pin_rc,
};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::OnceLock;

#[cfg(windows)]
use core::ffi::c_void;
#[cfg(windows)]
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
#[cfg(windows)]
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, COLOR_WINDOW, CreateSolidBrush,
    DIB_RGB_COLORS, DeleteObject, DrawTextW, EndPaint, FillRect, HALFTONE, HBITMAP, HBRUSH,
    InvalidateRect, PAINTSTRUCT, SetBkMode, SetStretchBltMode, SetTextColor, StretchDIBits,
    TRANSPARENT,
};
#[cfg(windows)]
use windows::Win32::UI::Controls::{
    HIMAGELIST, ILC_COLOR32, ImageList_Add, ImageList_Create, ImageList_Destroy, ImageList_Replace,
    LVCF_FMT, LVCF_TEXT, LVCF_WIDTH, LVCFMT_LEFT, LVCOLUMNW, LVIF_IMAGE, LVIF_TEXT, LVITEMW,
    LVM_DELETEALLITEMS, LVM_GETNEXTITEM, LVM_INSERTCOLUMNW, LVM_INSERTITEMW,
    LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETIMAGELIST, LVM_SETITEMCOUNT, LVM_SETITEMSTATE,
    LVN_GETDISPINFOW, LVN_ITEMCHANGED, LVN_ODCACHEHINT, LVN_ODSTATECHANGED, LVNI_SELECTED,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_ICON, LVS_OWNERDATA, LVS_REPORT,
    LVS_SHAREIMAGELISTS, LVS_SHOWSELALWAYS, LVSIL_NORMAL, NMHDR, NMLISTVIEW, NMLVCACHEHINT,
    NMLVDISPINFOW, NMLVODSTATECHANGE, WC_LISTVIEWW,
};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BS_AUTOCHECKBOX, BS_PUSHBUTTON, CS_HREDRAW, CS_VREDRAW, CreateWindowExW,
    DefWindowProcW, DestroyWindow, GetClientRect, IDC_ARROW, IsWindow, LoadCursorW,
    RegisterClassExW, SW_HIDE, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
    SendMessageW, SetForegroundWindow, SetWindowPos, ShowWindow, WM_CLOSE, WM_COMMAND,
    WM_ERASEBKGND, WM_NCCREATE, WM_NCDESTROY, WM_NOTIFY, WM_PAINT, WM_SIZE, WNDCLASSEXW, WS_BORDER,
    WS_CHILD, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE,
};
#[cfg(windows)]
use windows::core::PCWSTR;

pub const MAX_GALLERY_IMAGELIST_SLOTS: usize = 64;
const THUMB_SLOT_W: i32 = 160;
const THUMB_SLOT_H: i32 = 90;

const IDC_SESSION_LIST: i32 = 5001;
const IDC_SLIDE_LIST: i32 = 5002;
const IDC_BTN_SORT: i32 = 5003;
const IDC_BTN_COPY_DIB: i32 = 5004;
const IDC_BTN_OPEN_ORIG: i32 = 5005;
const IDC_BTN_DELETE: i32 = 5006;
const IDC_BTN_EXPORT_IMAGES: i32 = 5007;
const IDC_BTN_EXPORT_PDF: i32 = 5008;
const IDC_BTN_MERGE_PDF: i32 = 5009;
const IDC_BTN_REFRESH: i32 = 5010;
const IDC_CHK_A4_FIT: i32 = 5011;
const IDC_META_LABEL: i32 = 5012;

#[derive(Debug, Clone)]
pub enum GalleryAction {
    DeleteSlides {
        session_id: String,
        slide_ids: Vec<u64>,
    },
    ExportPdf {
        session_ids: Vec<String>,
        slide_ids: Option<Vec<u64>>,
        output_path: PathBuf,
        layout: PdfLayoutMode,
    },
    ExportImages {
        session_id: String,
        slide_ids: Vec<u64>,
        output_dir: PathBuf,
    },
    RequestRefresh(Option<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortDirection {
    Ascending,
    Descending,
}

type GalleryCallback = Rc<RefCell<Box<dyn FnMut(GalleryAction)>>>;

/// Fixed-slot LRU wrapper over a Win32 `HIMAGELIST` bounded to 64 entries.
#[cfg(windows)]
pub struct BoundedThumbnailImageList {
    himl: HIMAGELIST,
    slots: Vec<Option<(String, u64)>>,
    slide_to_slot: HashMap<(String, u64), usize>,
    lru_seq: Vec<u64>,
    next_seq: u64,
}

#[cfg(windows)]
impl BoundedThumbnailImageList {
    pub fn new() -> Result<Self> {
        // SAFETY: Creates an empty 32-bit color ImageList sized for 64 thumbnails.
        let himl = unsafe {
            ImageList_Create(
                THUMB_SLOT_W,
                THUMB_SLOT_H,
                ILC_COLOR32,
                MAX_GALLERY_IMAGELIST_SLOTS as i32,
                0,
            )
        };
        if himl.is_invalid() {
            return Err(MeetingCaptureError::Win32(
                "ImageList_Create failed for gallery".into(),
            ));
        }

        let blank_frame = make_solid_frame(THUMB_SLOT_W as u32, THUMB_SLOT_H as u32, 34, 38, 44);
        let blank_bmp = frame_to_dib_hbitmap(&blank_frame).ok_or_else(|| {
            unsafe {
                let _ = ImageList_Destroy(Some(himl));
            }
            MeetingCaptureError::Win32("Failed to create blank DIB for ImageList".into())
        })?;

        for _ in 0..MAX_GALLERY_IMAGELIST_SLOTS {
            // SAFETY: `ImageList_Add` copies bitmap pixels into the ImageList.
            let idx = unsafe { ImageList_Add(himl, HBITMAP(blank_bmp.0.0), None) };
            if idx < 0 {
                drop(blank_bmp);
                unsafe {
                    let _ = ImageList_Destroy(Some(himl));
                }
                return Err(MeetingCaptureError::Win32(
                    "ImageList_Add failed while preallocating slots".into(),
                ));
            }
        }
        drop(blank_bmp);

        Ok(Self {
            himl,
            slots: vec![None; MAX_GALLERY_IMAGELIST_SLOTS],
            slide_to_slot: HashMap::with_capacity(MAX_GALLERY_IMAGELIST_SLOTS),
            lru_seq: vec![0; MAX_GALLERY_IMAGELIST_SLOTS],
            next_seq: 1,
        })
    }

    pub fn handle(&self) -> HIMAGELIST {
        self.himl
    }

    pub fn active_count(&self) -> usize {
        self.slide_to_slot.len()
    }

    pub fn contains(&self, slide_id: u64) -> bool {
        self.slide_to_slot.keys().any(|(_, id)| *id == slide_id)
    }

    pub fn invalidate_all(&mut self) {
        self.slots.fill(None);
        self.slide_to_slot.clear();
        self.lru_seq.fill(0);
    }

    pub fn invalidate_slide(&mut self, slide_id: u64) {
        let keys: Vec<(String, u64)> = self
            .slide_to_slot
            .keys()
            .filter(|(_, id)| *id == slide_id)
            .cloned()
            .collect();
        for key in keys {
            if let Some(slot) = self.slide_to_slot.remove(&key) {
                self.slots[slot] = None;
                self.lru_seq[slot] = 0;
            }
        }
    }

    pub fn invalidate_slide_for_session(&mut self, session_id: &str, slide_id: u64) {
        let key = (session_id.to_string(), slide_id);
        if let Some(slot) = self.slide_to_slot.remove(&key) {
            self.slots[slot] = None;
            self.lru_seq[slot] = 0;
        }
    }

    pub fn get_or_load_slot(
        &mut self,
        slide_id: u64,
        thumb_path: &Path,
        slide_path: &Path,
        cache: &mut ThumbnailCache,
    ) -> usize {
        self.get_or_load_slot_for_session("", slide_id, thumb_path, slide_path, cache)
    }

    pub fn get_or_load_slot_for_session(
        &mut self,
        session_id: &str,
        slide_id: u64,
        thumb_path: &Path,
        slide_path: &Path,
        cache: &mut ThumbnailCache,
    ) -> usize {
        let key = (session_id.to_string(), slide_id);
        if let Some(&slot) = self.slide_to_slot.get(&key) {
            self.lru_seq[slot] = self.bump_seq();
            return slot;
        }

        let target_slot = self.allocate_slot_for(key);
        let replacement =
            match cache.get_or_load_for_session(session_id, slide_id, thumb_path, slide_path) {
                Ok(frame) => letterbox_to_slot(&frame, THUMB_SLOT_W as u32, THUMB_SLOT_H as u32),
                Err(_) => make_solid_frame(THUMB_SLOT_W as u32, THUMB_SLOT_H as u32, 34, 38, 44),
            };
        if let Some(hbmp) = frame_to_dib_hbitmap(&replacement) {
            // SAFETY: `ImageList_Replace` copies `hbmp` into `target_slot`; `hbmp` drops immediately after.
            unsafe {
                let _ = ImageList_Replace(self.himl, target_slot as i32, HBITMAP(hbmp.0.0), None);
            }
        }
        target_slot
    }

    fn allocate_slot_for(&mut self, key: (String, u64)) -> usize {
        let slot = if let Some(empty) = self.slots.iter().position(|s| s.is_none()) {
            empty
        } else {
            self.lru_seq
                .iter()
                .enumerate()
                .min_by_key(|&(_, seq)| *seq)
                .map(|(idx, _)| idx)
                .unwrap_or(0)
        };

        if let Some(evicted_key) = self.slots[slot].take() {
            self.slide_to_slot.remove(&evicted_key);
        }
        self.slots[slot] = Some(key.clone());
        self.slide_to_slot.insert(key, slot);
        self.lru_seq[slot] = self.bump_seq();
        slot
    }

    fn bump_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        seq
    }
}

#[cfg(windows)]
impl Drop for BoundedThumbnailImageList {
    fn drop(&mut self) {
        if !self.himl.is_invalid() {
            // SAFETY: Releases the Win32 `HIMAGELIST` and all internal GDI bitmaps.
            unsafe {
                let _ = ImageList_Destroy(Some(self.himl));
            }
            self.himl = HIMAGELIST::default();
        }
    }
}

struct PreviewBuffer {
    bgra_top_down: Vec<u8>,
    width: u32,
    height: u32,
}

struct PreviewPanelState {
    preview: Option<PreviewBuffer>,
}

struct GalleryState {
    hwnd: HWND,
    dpi: u32,
    font: OwnedGdiObject,
    data_dir: PathBuf,
    session_list: HWND,
    slide_list: HWND,
    preview_hwnd: HWND,
    preview_state: Rc<RefCell<PreviewPanelState>>,
    meta_label: HWND,
    btn_sort: HWND,
    btn_copy: HWND,
    btn_open: HWND,
    btn_delete: HWND,
    btn_export_img: HWND,
    btn_export_pdf: HWND,
    btn_merge_pdf: HWND,
    btn_refresh: HWND,
    chk_a4_fit: HWND,
    sessions: Vec<SessionSummary>,
    current_session_id: Option<String>,
    current_session_dir: Option<PathBuf>,
    current_manifest: Option<SessionManifest>,
    displayed_slides: Vec<SlideRecord>,
    sort_dir: SortDirection,
    thumb_cache: ThumbnailCache,
    image_list: BoundedThumbnailImageList,
    suppress_session_notify: Rc<Cell<bool>>,
    on_action: GalleryCallback,
}

impl GalleryState {
    fn layout(&self) {
        let mut rc = RECT::default();
        unsafe {
            if GetClientRect(self.hwnd, &mut rc).is_err() {
                return;
            }
        }
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        let pad = scale_for_dpi(10, self.dpi);
        let gap = scale_for_dpi(8, self.dpi);
        let toolbar_h = scale_for_dpi(30, self.dpi);
        let left_w = scale_for_dpi(280, self.dpi).min((w / 3).max(180));
        let right_x = pad + left_w + gap;
        let right_w = (w - right_x - pad).max(240);

        let move_ctrl = |ctrl: HWND, x: i32, y: i32, cw: i32, ch: i32| {
            if !ctrl.0.is_null() {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::MoveWindow(
                        ctrl, x, y, cw, ch, true,
                    );
                }
            }
        };

        // Top toolbar
        let mut bx = pad;
        let buttons = [
            (self.btn_refresh, scale_for_dpi(72, self.dpi)),
            (self.btn_sort, scale_for_dpi(90, self.dpi)),
            (self.btn_copy, scale_for_dpi(96, self.dpi)),
            (self.btn_open, scale_for_dpi(96, self.dpi)),
            (self.btn_delete, scale_for_dpi(72, self.dpi)),
            (self.btn_export_img, scale_for_dpi(108, self.dpi)),
            (self.btn_export_pdf, scale_for_dpi(92, self.dpi)),
            (self.btn_merge_pdf, scale_for_dpi(128, self.dpi)),
            (self.chk_a4_fit, scale_for_dpi(90, self.dpi)),
        ];
        for (btn, bw) in buttons {
            move_ctrl(btn, bx, pad, bw, toolbar_h);
            bx += bw + scale_for_dpi(6, self.dpi);
        }

        let body_top = pad + toolbar_h + gap;
        let body_h = (h - body_top - pad).max(180);
        move_ctrl(self.session_list, pad, body_top, left_w, body_h);

        let meta_h = scale_for_dpi(22, self.dpi);
        let list_h = ((body_h * 48) / 100).max(120);
        let preview_top = body_top + list_h + gap;
        let preview_h = (body_h - list_h - gap - meta_h - scale_for_dpi(4, self.dpi)).max(100);

        move_ctrl(self.slide_list, right_x, body_top, right_w, list_h);
        move_ctrl(self.meta_label, right_x, preview_top, right_w, meta_h);
        move_ctrl(
            self.preview_hwnd,
            right_x,
            preview_top + meta_h + scale_for_dpi(4, self.dpi),
            right_w,
            preview_h,
        );
    }

    fn prepare_reload_sessions(&mut self, sessions: Vec<SessionSummary>) -> Option<SlideRecord> {
        self.sessions = sessions;

        if let Some(active_id) = self.current_session_id.clone()
            && self.sessions.iter().any(|s| s.session_id == active_id)
        {
            self.prepare_session_slides(&active_id)
        } else if let Some(first) = self.sessions.first().map(|s| s.session_id.clone()) {
            self.prepare_session_slides(&first)
        } else {
            self.current_session_id = None;
            self.current_session_dir = None;
            self.current_manifest = None;
            self.displayed_slides.clear();
            self.image_list.invalidate_all();
            None
        }
    }

    fn prepare_session_slides(&mut self, session_id: &str) -> Option<SlideRecord> {
        let mgr = SessionManager::new(&self.data_dir);
        let Ok(session_dir) = mgr.resolve_session_dir(session_id) else {
            return None;
        };
        let Ok(manifest) = mgr.load_session(session_id) else {
            return None;
        };

        self.current_session_id = Some(manifest.session_id.clone());
        self.current_session_dir = Some(session_dir);
        self.displayed_slides = manifest.slides.clone();
        self.current_manifest = Some(manifest);
        self.image_list.invalidate_all();
        self.apply_sort();
        self.displayed_slides.first().cloned()
    }

    fn apply_sort(&mut self) {
        match self.sort_dir {
            SortDirection::Ascending => {
                self.displayed_slides.sort_by_key(|s| (s.index, s.slide_id));
            }
            SortDirection::Descending => {
                self.displayed_slides.sort_by(|a, b| {
                    b.index
                        .cmp(&a.index)
                        .then_with(|| b.slide_id.cmp(&a.slide_id))
                });
            }
        }
    }

    fn slide_paths(&self, slide: &SlideRecord) -> Option<(PathBuf, PathBuf)> {
        let dir = self.current_session_dir.as_ref()?;
        Some((
            dir.join("thumbnails").join(&slide.thumbnail_filename),
            dir.join("slides").join(&slide.filename),
        ))
    }

    fn selected_slide_indices(&self) -> Vec<usize> {
        let mut indices = Vec::new();
        if self.slide_list.0.is_null() {
            return indices;
        }
        unsafe {
            let mut idx: isize = -1;
            loop {
                idx = SendMessageW(
                    self.slide_list,
                    LVM_GETNEXTITEM,
                    Some(WPARAM(idx as usize)),
                    Some(LPARAM(LVNI_SELECTED as isize)),
                )
                .0;
                if idx < 0 {
                    break;
                }
                indices.push(idx as usize);
            }
        }
        indices
    }

    fn selected_slides(&self) -> Vec<SlideRecord> {
        self.selected_slide_indices()
            .into_iter()
            .filter_map(|i| self.displayed_slides.get(i).cloned())
            .collect()
    }

    fn selected_session_ids(&self) -> Vec<String> {
        let mut selected: Vec<&SessionSummary> = Vec::new();
        if !self.session_list.0.is_null() {
            unsafe {
                let mut idx: isize = -1;
                loop {
                    idx = SendMessageW(
                        self.session_list,
                        LVM_GETNEXTITEM,
                        Some(WPARAM(idx as usize)),
                        Some(LPARAM(LVNI_SELECTED as isize)),
                    )
                    .0;
                    if idx < 0 {
                        break;
                    }
                    if let Some(s) = self.sessions.get(idx as usize) {
                        selected.push(s);
                    }
                }
            }
        }
        // Sort chronologically (oldest -> newest) when merging multiple sessions into one PDF.
        if selected.len() > 1 {
            selected.sort_by(|a, b| {
                a.start_time_utc
                    .cmp(&b.start_time_utc)
                    .then_with(|| a.session_id.cmp(&b.session_id))
            });
        }
        let mut ids: Vec<String> = selected.into_iter().map(|s| s.session_id.clone()).collect();
        if ids.is_empty()
            && let Some(cur) = &self.current_session_id
        {
            ids.push(cur.clone());
        }
        ids
    }

    fn pdf_layout_mode(&self) -> PdfLayoutMode {
        let checked = unsafe { SendMessageW(self.chk_a4_fit, BM_GETCHECK, None, None).0 == 1 };
        if checked {
            PdfLayoutMode::A4Fit
        } else {
            PdfLayoutMode::OriginalAspect
        }
    }
}

#[cfg(windows)]
fn sync_session_list_ui(state_cell: &RefCell<GalleryState>) {
    let (session_list, sessions, current_session_id, suppress) = {
        let st = state_cell.borrow();
        (
            st.session_list,
            st.sessions.clone(),
            st.current_session_id.clone(),
            Rc::clone(&st.suppress_session_notify),
        )
    };
    if session_list.0.is_null() {
        return;
    }

    struct SuppressGuard(Rc<Cell<bool>>);
    impl Drop for SuppressGuard {
        fn drop(&mut self) {
            self.0.set(false);
        }
    }
    suppress.set(true);
    let _guard = SuppressGuard(suppress);

    // Zero `RefCell` borrows held across synchronous `SendMessageW` ListView notifications.
    unsafe {
        let _ = SendMessageW(session_list, LVM_DELETEALLITEMS, None, None);
        for (idx, sum) in sessions.iter().enumerate() {
            let status_tag = match sum.status {
                SessionLifecycleStatus::Active => "Active",
                SessionLifecycleStatus::Completed => "Done",
                SessionLifecycleStatus::RecoveredUnclean => "Recovered",
            };
            let mut name_w = utf16_null(&sum.meeting_name);
            let mut item = LVITEMW {
                mask: LVIF_TEXT,
                iItem: idx as i32,
                iSubItem: 0,
                pszText: windows::core::PWSTR(name_w.as_mut_ptr()),
                ..Default::default()
            };
            let row = SendMessageW(
                session_list,
                LVM_INSERTITEMW,
                None,
                Some(LPARAM(&mut item as *mut LVITEMW as isize)),
            )
            .0 as i32;
            if row < 0 {
                continue;
            }
            let count_str = sum.slide_count.to_string();
            let short_time = sum.start_time_utc.get(..19).unwrap_or(&sum.start_time_utc);
            for (col, val) in [count_str.as_str(), status_tag, short_time]
                .iter()
                .enumerate()
            {
                let mut w = utf16_null(val);
                let mut sub = LVITEMW {
                    mask: LVIF_TEXT,
                    iItem: row,
                    iSubItem: (col + 1) as i32,
                    pszText: windows::core::PWSTR(w.as_mut_ptr()),
                    ..Default::default()
                };
                let _ = SendMessageW(
                    session_list,
                    windows::Win32::UI::Controls::LVM_SETITEMTEXTW,
                    Some(WPARAM(row as usize)),
                    Some(LPARAM(&mut sub as *mut LVITEMW as isize)),
                );
            }
        }

        if let Some(cur_id) = &current_session_id
            && let Some(pos) = sessions.iter().position(|s| &s.session_id == cur_id)
        {
            let mut sel = LVITEMW {
                stateMask: windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(
                    windows::Win32::UI::Controls::LVIS_SELECTED.0
                        | windows::Win32::UI::Controls::LVIS_FOCUSED.0,
                ),
                state: windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(
                    windows::Win32::UI::Controls::LVIS_SELECTED.0
                        | windows::Win32::UI::Controls::LVIS_FOCUSED.0,
                ),
                ..Default::default()
            };
            let _ = SendMessageW(
                session_list,
                LVM_SETITEMSTATE,
                Some(WPARAM(pos)),
                Some(LPARAM(&mut sel as *mut LVITEMW as isize)),
            );
        }
    }
}

#[cfg(windows)]
fn sync_slide_count_ui(state_cell: &RefCell<GalleryState>) {
    let (slide_list, count) = {
        let st = state_cell.borrow();
        (st.slide_list, st.displayed_slides.len())
    };
    if !slide_list.0.is_null() {
        // Zero `RefCell` borrows held so synchronous `LVN_GETDISPINFOW` can borrow `state_cell`.
        unsafe {
            let _ = SendMessageW(slide_list, LVM_SETITEMCOUNT, Some(WPARAM(count)), None);
            let _ = InvalidateRect(Some(slide_list), None, false);
        }
    }
}

#[cfg(windows)]
fn sync_preview_ui(state_cell: &RefCell<GalleryState>, preview_slide: Option<SlideRecord>) {
    let (meta_label, preview_hwnd, preview_state, slide_and_path) = {
        let st = state_cell.borrow();
        let resolved = preview_slide.and_then(|s| st.slide_paths(&s).map(|(_, sp)| (s, sp)));
        (
            st.meta_label,
            st.preview_hwnd,
            Rc::clone(&st.preview_state),
            resolved,
        )
    };

    if let Some((slide, slide_path)) = slide_and_path {
        let meta = format!(
            "Slide #{:04} | {}x{} | {:?} | {:?} | Reappearances: {} | {}",
            slide.index,
            slide.width,
            slide.height,
            slide.capture_reason,
            slide.roi_source,
            slide.reappearances.len(),
            slide.captured_at_utc
        );
        set_window_text(meta_label, &meta);

        if let Ok(frame) = decode_png_to_rgba(&slide_path) {
            let bgra = frame_to_top_down_bgra(&frame);
            preview_state.borrow_mut().preview = Some(PreviewBuffer {
                bgra_top_down: bgra,
                width: frame.width,
                height: frame.height,
            });
            if !preview_hwnd.0.is_null() {
                unsafe {
                    let _ = InvalidateRect(Some(preview_hwnd), None, false);
                }
            }
            return;
        }
    }

    set_window_text(meta_label, "No slide selected.");
    preview_state.borrow_mut().preview = None;
    if !preview_hwnd.0.is_null() {
        unsafe {
            let _ = InvalidateRect(Some(preview_hwnd), None, false);
        }
    }
}

pub struct HistoryGalleryWindow {
    hwnd: HWND,
    state: Rc<RefCell<GalleryState>>,
}

impl HistoryGalleryWindow {
    pub fn new<F>(data_dir: PathBuf, thumb_cache_bytes: usize, on_action: F) -> Result<Self>
    where
        F: FnMut(GalleryAction) + 'static,
    {
        ensure_common_controls_initialized();
        register_gallery_classes()?;

        let dpi = 96u32;
        let preview_state = Rc::new(RefCell::new(PreviewPanelState { preview: None }));
        let image_list = BoundedThumbnailImageList::new()?;

        let state = Rc::new(RefCell::new(GalleryState {
            hwnd: HWND::default(),
            dpi,
            font: create_ui_font(dpi, 13, false),
            data_dir,
            session_list: HWND::default(),
            slide_list: HWND::default(),
            preview_hwnd: HWND::default(),
            preview_state,
            meta_label: HWND::default(),
            btn_sort: HWND::default(),
            btn_copy: HWND::default(),
            btn_open: HWND::default(),
            btn_delete: HWND::default(),
            btn_export_img: HWND::default(),
            btn_export_pdf: HWND::default(),
            btn_merge_pdf: HWND::default(),
            btn_refresh: HWND::default(),
            chk_a4_fit: HWND::default(),
            sessions: Vec::new(),
            current_session_id: None,
            current_session_dir: None,
            current_manifest: None,
            displayed_slides: Vec::new(),
            sort_dir: SortDirection::Ascending,
            thumb_cache: ThumbnailCache::new(thumb_cache_bytes),
            image_list,
            suppress_session_notify: Rc::new(Cell::new(false)),
            on_action: Rc::new(RefCell::new(Box::new(on_action))),
        }));

        let class_name = utf16_null(GALLERY_CLASS);
        let title = utf16_null("MeetingCapture - History Gallery");
        let hinstance = get_module_instance();
        let mut create_params = WndCreateParams::new(&state);

        // SAFETY: Creates hidden gallery window owned by UI thread.
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                100,
                80,
                scale_for_dpi(1100, dpi),
                scale_for_dpi(720, dpi),
                None,
                None,
                Some(hinstance),
                Some(create_params.as_lparam()),
            )
            .map_err(|e| {
                MeetingCaptureError::Win32(format!("CreateWindowExW HistoryGalleryWindow: {e}"))
            })?
        };

        let actual_dpi = get_window_dpi(hwnd);
        if actual_dpi != dpi {
            let (win_w, win_h) = adjust_window_size_for_dpi(
                1100,
                720,
                WS_OVERLAPPEDWINDOW,
                Default::default(),
                actual_dpi,
            );
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    win_w,
                    win_h,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        {
            let mut st = state.borrow_mut();
            st.hwnd = hwnd;
            if actual_dpi != st.dpi {
                st.dpi = actual_dpi;
                st.font = create_ui_font(actual_dpi, 13, false);
            }
            create_gallery_controls(&mut st, hinstance);
            st.layout();
        }

        Ok(Self { hwnd, state })
    }

    pub fn hwnd(&self) -> isize {
        self.hwnd.0 as isize
    }

    pub fn show(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    pub fn hide(&self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }

    pub fn refresh_from_disk(&self) {
        let data_dir = self.state.borrow().data_dir.clone();
        if let Ok(sessions) = SessionManager::new(&data_dir).list_sessions() {
            self.on_sessions_updated(sessions);
        }
    }

    pub fn on_sessions_updated(&self, sessions: Vec<SessionSummary>) {
        let first_slide = self.state.borrow_mut().prepare_reload_sessions(sessions);
        sync_session_list_ui(&self.state);
        sync_slide_count_ui(&self.state);
        sync_preview_ui(&self.state, first_slide);
    }

    pub fn on_slide_captured(&self, session_id: &str, slide: SlideRecord) {
        let (is_active_session, should_preview_first) = {
            let mut st = self.state.borrow_mut();
            let active = st.current_session_id.as_deref() == Some(session_id);
            let mut first = false;
            if active {
                st.displayed_slides.push(slide.clone());
                st.apply_sort();
                first = st.displayed_slides.len() == 1;
            }
            if let Some(sum) = st.sessions.iter_mut().find(|s| s.session_id == session_id) {
                sum.slide_count += 1;
            }
            (active, first)
        };
        if is_active_session {
            sync_slide_count_ui(&self.state);
            if should_preview_first {
                sync_preview_ui(&self.state, Some(slide));
            }
        }
        sync_session_list_ui(&self.state);
    }

    pub fn on_slides_deleted(&self, session_id: &str, slide_ids: &[u64]) {
        let (is_active_session, next_preview) = {
            let mut st = self.state.borrow_mut();
            for &id in slide_ids {
                st.thumb_cache.invalidate_for_session(session_id, id);
                st.image_list.invalidate_slide_for_session(session_id, id);
            }
            let active = st.current_session_id.as_deref() == Some(session_id);
            let mut preview = None;
            if active {
                let del: HashSet<u64> = slide_ids.iter().copied().collect();
                st.displayed_slides.retain(|s| !del.contains(&s.slide_id));
                preview = st.displayed_slides.first().cloned();
            }
            if let Some(sum) = st.sessions.iter_mut().find(|s| s.session_id == session_id) {
                sum.slide_count = sum.slide_count.saturating_sub(slide_ids.len());
            }
            (active, preview)
        };
        if is_active_session {
            sync_slide_count_ui(&self.state);
            sync_preview_ui(&self.state, next_preview);
        }
        sync_session_list_ui(&self.state);
    }

    pub fn set_thumbnail_cache_budget(&self, max_bytes: usize) {
        self.state.borrow_mut().thumb_cache.set_max_bytes(max_bytes);
    }
}

impl Drop for HistoryGalleryWindow {
    fn drop(&mut self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                if IsWindow(Some(self.hwnd)).as_bool() {
                    let _ = DestroyWindow(self.hwnd);
                }
            }
            self.hwnd = HWND::default();
        }
    }
}

#[cfg(windows)]
fn create_gallery_controls(
    st: &mut GalleryState,
    hinstance: windows::Win32::Foundation::HINSTANCE,
) {
    let btn_cls = utf16_null("BUTTON");
    let static_cls = utf16_null("STATIC");
    let preview_cls = utf16_null(PREVIEW_PANEL_CLASS);

    unsafe {
        let make_btn = |id: i32, text: &str| -> HWND {
            let w = utf16_null(text);
            let h = CreateWindowExW(
                Default::default(),
                PCWSTR(btn_cls.as_ptr()),
                PCWSTR(w.as_ptr()),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_TABSTOP
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_PUSHBUTTON as u32),
                0,
                0,
                80,
                28,
                Some(st.hwnd),
                Some(windows::Win32::UI::WindowsAndMessaging::HMENU(
                    id as isize as *mut c_void,
                )),
                Some(hinstance),
                None,
            )
            .unwrap_or_default();
            set_control_font(h, &st.font);
            h
        };

        st.btn_refresh = make_btn(IDC_BTN_REFRESH, "Refresh");
        st.btn_sort = make_btn(IDC_BTN_SORT, "Sort: Asc");
        st.btn_copy = make_btn(IDC_BTN_COPY_DIB, "Copy Image");
        st.btn_open = make_btn(IDC_BTN_OPEN_ORIG, "Open Original");
        st.btn_delete = make_btn(IDC_BTN_DELETE, "Delete");
        st.btn_export_img = make_btn(IDC_BTN_EXPORT_IMAGES, "Batch Export");
        st.btn_export_pdf = make_btn(IDC_BTN_EXPORT_PDF, "Export PDF");
        st.btn_merge_pdf = make_btn(IDC_BTN_MERGE_PDF, "Merge Sessions PDF");

        let a4_txt = utf16_null("A4 Fit");
        st.chk_a4_fit = CreateWindowExW(
            Default::default(),
            PCWSTR(btn_cls.as_ptr()),
            PCWSTR(a4_txt.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
            0,
            0,
            80,
            28,
            Some(st.hwnd),
            Some(windows::Win32::UI::WindowsAndMessaging::HMENU(
                IDC_CHK_A4_FIT as isize as *mut c_void,
            )),
            Some(hinstance),
            None,
        )
        .unwrap_or_default();
        set_control_font(st.chk_a4_fit, &st.font);

        st.session_list = CreateWindowExW(
            Default::default(),
            WC_LISTVIEWW,
            PCWSTR::null(),
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                    LVS_REPORT | LVS_SHOWSELALWAYS,
                ),
            0,
            0,
            260,
            400,
            Some(st.hwnd),
            Some(windows::Win32::UI::WindowsAndMessaging::HMENU(
                IDC_SESSION_LIST as isize as *mut c_void,
            )),
            Some(hinstance),
            None,
        )
        .unwrap_or_default();
        set_control_font(st.session_list, &st.font);

        if !st.session_list.0.is_null() {
            let ex = (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize;
            let _ = SendMessageW(
                st.session_list,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(ex as usize)),
                Some(LPARAM(ex)),
            );
            let cols = [
                ("Session", scale_for_dpi(110, st.dpi)),
                ("#", scale_for_dpi(38, st.dpi)),
                ("State", scale_for_dpi(66, st.dpi)),
                ("Start", scale_for_dpi(110, st.dpi)),
            ];
            for (i, (label, cw)) in cols.iter().enumerate() {
                let mut wide = utf16_null(label);
                let mut col = LVCOLUMNW {
                    mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                    fmt: LVCFMT_LEFT,
                    cx: *cw,
                    pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                    ..Default::default()
                };
                let _ = SendMessageW(
                    st.session_list,
                    LVM_INSERTCOLUMNW,
                    Some(WPARAM(i)),
                    Some(LPARAM(&mut col as *mut LVCOLUMNW as isize)),
                );
            }
        }

        // Virtual ListView with LVS_OWNERDATA + LVS_SHAREIMAGELISTS (so BoundedThumbnailImageList
        // owns HIMAGELIST lifetime exclusively and DestroyWindow never double-frees it).
        st.slide_list = CreateWindowExW(
            Default::default(),
            WC_LISTVIEWW,
            PCWSTR::null(),
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                    LVS_ICON | LVS_OWNERDATA | LVS_SHOWSELALWAYS | LVS_SHAREIMAGELISTS,
                ),
            0,
            0,
            600,
            300,
            Some(st.hwnd),
            Some(windows::Win32::UI::WindowsAndMessaging::HMENU(
                IDC_SLIDE_LIST as isize as *mut c_void,
            )),
            Some(hinstance),
            None,
        )
        .unwrap_or_default();
        set_control_font(st.slide_list, &st.font);

        if !st.slide_list.0.is_null() {
            let ex = LVS_EX_DOUBLEBUFFER as isize;
            let _ = SendMessageW(
                st.slide_list,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(ex as usize)),
                Some(LPARAM(ex)),
            );
            let _ = SendMessageW(
                st.slide_list,
                LVM_SETIMAGELIST,
                Some(WPARAM(LVSIL_NORMAL as usize)),
                Some(LPARAM(st.image_list.handle().0)),
            );
        }

        let meta_txt = utf16_null("No slide selected.");
        st.meta_label = CreateWindowExW(
            Default::default(),
            PCWSTR(static_cls.as_ptr()),
            PCWSTR(meta_txt.as_ptr()),
            WS_CHILD | WS_VISIBLE,
            0,
            0,
            600,
            22,
            Some(st.hwnd),
            Some(windows::Win32::UI::WindowsAndMessaging::HMENU(
                IDC_META_LABEL as isize as *mut c_void,
            )),
            Some(hinstance),
            None,
        )
        .unwrap_or_default();
        set_control_font(st.meta_label, &st.font);

        let mut pv_params = WndCreateParams::new(&st.preview_state);
        st.preview_hwnd = CreateWindowExW(
            Default::default(),
            PCWSTR(preview_cls.as_ptr()),
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE | WS_BORDER,
            0,
            0,
            600,
            300,
            Some(st.hwnd),
            None,
            Some(hinstance),
            Some(pv_params.as_lparam()),
        )
        .unwrap_or_default();
    }
}

const GALLERY_CLASS: &str = "MeetingCaptureHistoryGalleryClass";
const PREVIEW_PANEL_CLASS: &str = "MeetingCapturePreviewPanelClass";
static GALLERY_CLASSES_REG: OnceLock<std::result::Result<(), String>> = OnceLock::new();

fn register_gallery_classes() -> Result<()> {
    let res = GALLERY_CLASSES_REG.get_or_init(|| {
        let hinstance = get_module_instance();
        let gallery_name = utf16_null(GALLERY_CLASS);
        let preview_name = utf16_null(PREVIEW_PANEL_CLASS);
        unsafe {
            let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
            let (hicon, hicon_sm) = load_app_icons(hinstance);
            let wc_gallery = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(gallery_wnd_proc),
                hInstance: hinstance,
                hIcon: hicon,
                hIconSm: hicon_sm,
                hCursor: cursor,
                hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as isize as *mut c_void),
                lpszClassName: PCWSTR(gallery_name.as_ptr()),
                ..Default::default()
            };
            if RegisterClassExW(&wc_gallery) == 0 {
                return Err("RegisterClassExW(HistoryGallery) failed".to_string());
            }

            let wc_preview = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(preview_panel_wnd_proc),
                hInstance: hinstance,
                hCursor: cursor,
                lpszClassName: PCWSTR(preview_name.as_ptr()),
                ..Default::default()
            };
            if RegisterClassExW(&wc_preview) == 0 {
                return Err("RegisterClassExW(PreviewPanel) failed".to_string());
            }
        }
        Ok(())
    });

    match res {
        Ok(()) => Ok(()),
        Err(msg) => Err(MeetingCaptureError::Win32(msg.clone())),
    }
}

unsafe extern "system" fn gallery_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let res = std::panic::catch_unwind(|| unsafe {
        if msg == WM_NCCREATE {
            wnd_nccreate_install_rc::<RefCell<GalleryState>>(hwnd, lparam);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }

        let Some(state_rc) = wnd_pin_rc::<RefCell<GalleryState>>(hwnd) else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        let state_cell = state_rc.as_ref();

        match msg {
            WM_SIZE => {
                if let Ok(st) = state_cell.try_borrow() {
                    st.layout();
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = ShowWindow(hwnd, SW_HIDE);
                LRESULT(0)
            }
            WM_NOTIFY => {
                handle_gallery_notify(state_cell, lparam);
                LRESULT(0)
            }
            WM_COMMAND => {
                handle_gallery_command(hwnd, state_cell, (wparam.0 & 0xFFFF) as i32);
                LRESULT(0)
            }
            WM_NCDESTROY => {
                wnd_ncdestroy_reclaim_rc::<RefCell<GalleryState>>(hwnd);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    });
    res.unwrap_or(LRESULT(0))
}

#[cfg(windows)]
unsafe fn handle_gallery_notify(state_cell: &RefCell<GalleryState>, lparam: LPARAM) {
    if lparam.0 == 0 {
        return;
    }
    let nmhdr = unsafe { &*(lparam.0 as *const NMHDR) };
    let ctrl_id = nmhdr.idFrom as i32;

    if ctrl_id == IDC_SLIDE_LIST {
        match nmhdr.code {
            LVN_GETDISPINFOW => {
                let disp = unsafe { &mut *(lparam.0 as *mut NMLVDISPINFOW) };
                let item_idx = disp.item.iItem;
                if item_idx < 0 {
                    return;
                }
                let Ok(mut st) = state_cell.try_borrow_mut() else {
                    return;
                };
                let Some(slide) = st.displayed_slides.get(item_idx as usize).cloned() else {
                    return;
                };

                if (disp.item.mask.0 & LVIF_TEXT.0) != 0
                    && !disp.item.pszText.0.is_null()
                    && disp.item.cchTextMax > 0
                {
                    let time_short = slide
                        .captured_at_utc
                        .get(11..19)
                        .unwrap_or(&slide.captured_at_utc);
                    let label = if slide.reappearances.is_empty() {
                        format!("#{:03} {time_short}", slide.index)
                    } else {
                        format!(
                            "#{:03} {time_short} (x{})",
                            slide.index,
                            slide.reappearances.len() + 1
                        )
                    };
                    // SAFETY: ListView guarantees `pszText` points to at least `cchTextMax` u16s.
                    let dst = unsafe {
                        std::slice::from_raw_parts_mut(
                            disp.item.pszText.0,
                            disp.item.cchTextMax as usize,
                        )
                    };
                    copy_utf16_z_truncated(dst, &label);
                }

                if (disp.item.mask.0 & LVIF_IMAGE.0) != 0
                    && let Some((thumb_p, slide_p)) = st.slide_paths(&slide)
                {
                    let sid = st.current_session_id.clone().unwrap_or_default();
                    let GalleryState {
                        thumb_cache,
                        image_list,
                        ..
                    } = &mut *st;
                    let slot = image_list.get_or_load_slot_for_session(
                        &sid,
                        slide.slide_id,
                        &thumb_p,
                        &slide_p,
                        thumb_cache,
                    );
                    disp.item.iImage = slot as i32;
                }
            }
            LVN_ODCACHEHINT => {
                let hint = unsafe { &*(lparam.0 as *const NMLVCACHEHINT) };
                let from = hint.iFrom.max(0) as usize;
                let to = hint.iTo.max(0) as usize;
                let Ok(mut st) = state_cell.try_borrow_mut() else {
                    return;
                };
                let sid = st.current_session_id.clone().unwrap_or_default();
                let end = to.min(st.displayed_slides.len().saturating_sub(1));
                let capped_end = end.min(from.saturating_add(MAX_GALLERY_IMAGELIST_SLOTS - 1));
                for idx in from..=capped_end {
                    let Some(slide) = st.displayed_slides.get(idx).cloned() else {
                        continue;
                    };
                    if let Some((thumb_p, slide_p)) = st.slide_paths(&slide) {
                        let GalleryState {
                            thumb_cache,
                            image_list,
                            ..
                        } = &mut *st;
                        let _ = image_list.get_or_load_slot_for_session(
                            &sid,
                            slide.slide_id,
                            &thumb_p,
                            &slide_p,
                            thumb_cache,
                        );
                    }
                }
            }
            LVN_ITEMCHANGED => {
                let info = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
                if (info.uNewState & windows::Win32::UI::Controls::LVIS_SELECTED.0) != 0
                    && info.iItem >= 0
                {
                    let slide_opt = state_cell
                        .try_borrow()
                        .ok()
                        .and_then(|st| st.displayed_slides.get(info.iItem as usize).cloned());
                    if slide_opt.is_some() {
                        sync_preview_ui(state_cell, slide_opt);
                    }
                }
            }
            LVN_ODSTATECHANGED => {
                let info = unsafe { &*(lparam.0 as *const NMLVODSTATECHANGE) };
                if (info.uNewState.0 & windows::Win32::UI::Controls::LVIS_SELECTED.0) != 0
                    && info.iFrom >= 0
                {
                    let slide_opt = state_cell
                        .try_borrow()
                        .ok()
                        .and_then(|st| st.displayed_slides.get(info.iFrom as usize).cloned());
                    if slide_opt.is_some() {
                        sync_preview_ui(state_cell, slide_opt);
                    }
                }
            }
            _ => {}
        }
    } else if ctrl_id == IDC_SESSION_LIST && nmhdr.code == LVN_ITEMCHANGED {
        let info = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
        if (info.uNewState & windows::Win32::UI::Controls::LVIS_SELECTED.0) != 0 && info.iItem >= 0
        {
            let maybe_id = {
                let Ok(st) = state_cell.try_borrow() else {
                    return;
                };
                if st.suppress_session_notify.get() {
                    return;
                }
                st.sessions
                    .get(info.iItem as usize)
                    .map(|s| s.session_id.clone())
            };
            if let Some(sid) = maybe_id {
                let changed_first = {
                    let mut st = state_cell.borrow_mut();
                    if st.current_session_id.as_deref() != Some(sid.as_str()) {
                        Some(st.prepare_session_slides(&sid))
                    } else {
                        None
                    }
                };
                if let Some(first_slide) = changed_first {
                    sync_slide_count_ui(state_cell);
                    sync_preview_ui(state_cell, first_slide);
                }
            }
        }
    }
}

#[cfg(windows)]
fn handle_gallery_command(hwnd: HWND, state_cell: &RefCell<GalleryState>, ctrl_id: i32) {
    match ctrl_id {
        IDC_BTN_REFRESH => {
            let (cur_id, cb) = {
                let st = state_cell.borrow();
                (st.current_session_id.clone(), Rc::clone(&st.on_action))
            };
            (cb.borrow_mut())(GalleryAction::RequestRefresh(cur_id));
        }
        IDC_BTN_SORT => {
            let (btn_sort, label) = {
                let mut st = state_cell.borrow_mut();
                let (next_dir, lbl) = match st.sort_dir {
                    SortDirection::Ascending => (SortDirection::Descending, "Sort: Desc"),
                    SortDirection::Descending => (SortDirection::Ascending, "Sort: Asc"),
                };
                st.sort_dir = next_dir;
                st.apply_sort();
                (st.btn_sort, lbl)
            };
            set_window_text(btn_sort, label);
            sync_slide_count_ui(state_cell);
        }
        IDC_BTN_COPY_DIB => {
            let maybe_slide_path = {
                let st = state_cell.borrow();
                st.selected_slides()
                    .into_iter()
                    .next()
                    .or_else(|| st.displayed_slides.first().cloned())
                    .and_then(|slide| st.slide_paths(&slide).map(|(_, sp)| sp))
            };
            if let Some(slide_path) = maybe_slide_path
                && let Ok(frame) = decode_png_to_rgba(&slide_path)
            {
                let _ = copy_frame_to_clipboard_cf_dib(hwnd, &frame);
            }
        }
        IDC_BTN_OPEN_ORIG => {
            let maybe_slide_path = {
                let st = state_cell.borrow();
                st.selected_slides()
                    .into_iter()
                    .next()
                    .or_else(|| st.displayed_slides.first().cloned())
                    .and_then(|slide| st.slide_paths(&slide).map(|(_, sp)| sp))
            };
            if let Some(slide_path) = maybe_slide_path {
                let _ = open_path_in_shell(&slide_path);
            }
        }
        IDC_BTN_DELETE => {
            let (sid, ids, cb) = {
                let st = state_cell.borrow();
                let ids: Vec<u64> = st
                    .selected_slides()
                    .into_iter()
                    .map(|s| s.slide_id)
                    .collect();
                (st.current_session_id.clone(), ids, Rc::clone(&st.on_action))
            };
            if let Some(session_id) = sid
                && !ids.is_empty()
            {
                (cb.borrow_mut())(GalleryAction::DeleteSlides {
                    session_id,
                    slide_ids: ids,
                });
            }
        }
        IDC_BTN_EXPORT_IMAGES => {
            let (sid, ids, cb) = {
                let st = state_cell.borrow();
                let mut ids: Vec<u64> = st
                    .selected_slides()
                    .into_iter()
                    .map(|s| s.slide_id)
                    .collect();
                if ids.is_empty() {
                    ids = st.displayed_slides.iter().map(|s| s.slide_id).collect();
                }
                (st.current_session_id.clone(), ids, Rc::clone(&st.on_action))
            };
            if let Some(session_id) = sid
                && !ids.is_empty()
                && let Some(output_dir) =
                    pick_folder_dialog(hwnd, "Select Folder for Exported PNG Slides")
            {
                (cb.borrow_mut())(GalleryAction::ExportImages {
                    session_id,
                    slide_ids: ids,
                    output_dir,
                });
            }
        }
        IDC_BTN_EXPORT_PDF => {
            let (sid, selected_ids, layout, cb) = {
                let st = state_cell.borrow();
                let sel: Vec<u64> = st
                    .selected_slides()
                    .into_iter()
                    .map(|s| s.slide_id)
                    .collect();
                let slide_ids = if sel.is_empty() { None } else { Some(sel) };
                (
                    st.current_session_id.clone(),
                    slide_ids,
                    st.pdf_layout_mode(),
                    Rc::clone(&st.on_action),
                )
            };
            if let Some(session_id) = sid
                && let Some(output_path) = save_pdf_dialog(hwnd, "slides.pdf")
            {
                (cb.borrow_mut())(GalleryAction::ExportPdf {
                    session_ids: vec![session_id],
                    slide_ids: selected_ids,
                    output_path,
                    layout,
                });
            }
        }
        IDC_BTN_MERGE_PDF => {
            let (session_ids, layout, cb) = {
                let st = state_cell.borrow();
                (
                    st.selected_session_ids(),
                    st.pdf_layout_mode(),
                    Rc::clone(&st.on_action),
                )
            };
            if !session_ids.is_empty()
                && let Some(output_path) = save_pdf_dialog(hwnd, "merged_sessions.pdf")
            {
                (cb.borrow_mut())(GalleryAction::ExportPdf {
                    session_ids,
                    slide_ids: None,
                    output_path,
                    layout,
                });
            }
        }
        _ => {}
    }
}

unsafe extern "system" fn preview_panel_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let res = std::panic::catch_unwind(|| unsafe {
        if msg == WM_NCCREATE {
            wnd_nccreate_install_rc::<RefCell<PreviewPanelState>>(hwnd, lparam);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }

        let Some(pv_rc) = wnd_pin_rc::<RefCell<PreviewPanelState>>(hwnd) else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        let pv_cell = pv_rc.as_ref();

        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                if !hdc.is_invalid() {
                    struct EndPaintGuard(HWND, PAINTSTRUCT);
                    impl Drop for EndPaintGuard {
                        fn drop(&mut self) {
                            unsafe {
                                let _ = EndPaint(self.0, &self.1);
                            }
                        }
                    }
                    let _paint_guard = EndPaintGuard(hwnd, ps);

                    let mut rc = RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    let cw = (rc.right - rc.left).max(1);
                    let ch = (rc.bottom - rc.top).max(1);

                    let bg = CreateSolidBrush(COLORREF(0x001E_1A18));
                    let _ = FillRect(hdc, &rc, bg);
                    let _ = DeleteObject(bg.into());

                    if let Ok(pv) = pv_cell.try_borrow() {
                        if let Some(buf) = &pv.preview {
                            let scale = ((cw as f64) / (buf.width as f64))
                                .min((ch as f64) / (buf.height as f64));
                            let dst_w = ((buf.width as f64) * scale).round().max(1.0) as i32;
                            let dst_h = ((buf.height as f64) * scale).round().max(1.0) as i32;
                            let dst_x = (cw - dst_w) / 2;
                            let dst_y = (ch - dst_h) / 2;

                            let bmi = BITMAPINFO {
                                bmiHeader: BITMAPINFOHEADER {
                                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                                    biWidth: buf.width as i32,
                                    biHeight: -(buf.height as i32),
                                    biPlanes: 1,
                                    biBitCount: 32,
                                    biCompression: BI_RGB.0,
                                    ..Default::default()
                                },
                                ..Default::default()
                            };

                            let _ = SetStretchBltMode(hdc, HALFTONE);
                            let _ = StretchDIBits(
                                hdc,
                                dst_x,
                                dst_y,
                                dst_w,
                                dst_h,
                                0,
                                0,
                                buf.width as i32,
                                buf.height as i32,
                                Some(buf.bgra_top_down.as_ptr() as *const c_void),
                                &bmi,
                                DIB_RGB_COLORS,
                                windows::Win32::Graphics::Gdi::SRCCOPY,
                            );
                        } else {
                            let _ = SetBkMode(hdc, TRANSPARENT);
                            let _ = SetTextColor(hdc, COLORREF(0x00B0_B4BC));
                            let mut msg_w: Vec<u16> =
                                "Select a slide to preview".encode_utf16().collect();
                            let _ = DrawTextW(
                                hdc,
                                &mut msg_w,
                                &mut rc,
                                windows::Win32::Graphics::Gdi::DT_CENTER
                                    | windows::Win32::Graphics::Gdi::DT_VCENTER
                                    | windows::Win32::Graphics::Gdi::DT_SINGLELINE,
                            );
                        }
                    }
                }
                LRESULT(0)
            }
            WM_NCDESTROY => {
                wnd_ncdestroy_reclaim_rc::<RefCell<PreviewPanelState>>(hwnd);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    });
    res.unwrap_or(LRESULT(0))
}

fn make_solid_frame(width: u32, height: u32, r: u8, g: u8, b: u8) -> RawImageFrame {
    let mut data = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..(width * height) {
        data.extend_from_slice(&[b, g, r, 255]);
    }
    RawImageFrame {
        width,
        height,
        format: PixelFormat::Bgra8,
        data,
    }
}

fn frame_to_top_down_bgra(frame: &RawImageFrame) -> Vec<u8> {
    match frame.format {
        PixelFormat::Bgra8 => frame.data.clone(),
        PixelFormat::Rgba8 => {
            let mut out = Vec::with_capacity(frame.data.len());
            for px in frame.data.as_chunks::<4>().0 {
                out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
            }
            out
        }
    }
}

fn letterbox_to_slot(src: &RawImageFrame, target_w: u32, target_h: u32) -> RawImageFrame {
    let mut out = make_solid_frame(target_w, target_h, 30, 32, 38);
    if src.width == 0 || src.height == 0 || !src.is_valid() {
        return out;
    }

    let scale =
        ((target_w as f64) / (src.width as f64)).min((target_h as f64) / (src.height as f64));
    let dst_w = ((src.width as f64) * scale).round().max(1.0) as u32;
    let dst_h = ((src.height as f64) * scale).round().max(1.0) as u32;
    let off_x = (target_w.saturating_sub(dst_w)) / 2;
    let off_y = (target_h.saturating_sub(dst_h)) / 2;

    for dy in 0..dst_h {
        let sy = ((dy as u64 * src.height as u64) / dst_h as u64).min(src.height as u64 - 1) as u32;
        for dx in 0..dst_w {
            let sx =
                ((dx as u64 * src.width as u64) / dst_w as u64).min(src.width as u64 - 1) as u32;
            let s_idx = ((sy * src.width + sx) * 4) as usize;
            let d_idx = (((off_y + dy) * target_w + (off_x + dx)) * 4) as usize;
            match src.format {
                PixelFormat::Bgra8 => {
                    out.data[d_idx..d_idx + 4].copy_from_slice(&src.data[s_idx..s_idx + 4]);
                }
                PixelFormat::Rgba8 => {
                    out.data[d_idx] = src.data[s_idx + 2];
                    out.data[d_idx + 1] = src.data[s_idx + 1];
                    out.data[d_idx + 2] = src.data[s_idx];
                    out.data[d_idx + 3] = src.data[s_idx + 3];
                }
            }
        }
    }
    out
}
